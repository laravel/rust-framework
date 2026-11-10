//! Seeders: functions marked [`#[seeder]`](crate::db::seeder) that fill a database with rows.
//!
//! A seeding run calls one seeder in a transaction on the default connection. Every seeder it calls
//! runs at most once in the run, and a failure rolls the whole run back.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::DatabaseManager;
use super::migrations::commands::{confirmed, on_database};
use crate::Result;
use crate::console::theme::elapsed;
use crate::console::{Commands, Console, clap};
use crate::container::Inject;

/// A seeder, registered by [`#[seeder]`](crate::db::seeder) for discovery.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Seeder {
    pub crate_name: &'static str,
    pub name: &'static str,
    pub path: fn() -> &'static str,
    pub default: bool,
    pub run: fn() -> BoxFuture<'static, Result<()>>,
}
inventory::collect!(__Seeder);

/// The seeders that `db:seed` and `migrate --seed` can run by name. Applications discover the
/// seeders in their `app` crate, and add others with
/// [`with_seeders`](crate::foundation::ApplicationBuilder::with_seeders).
#[derive(Debug, Default)]
pub struct Seeders {
    seeders: BTreeMap<&'static str, &'static __Seeder>,
    discovered: HashSet<String>,
    conflicts: Vec<String>,
}

impl Seeders {
    /// Add the [`#[seeder]`](macro@crate::db::seeder) functions of the crate named `crate_name`.
    /// Discovering a crate again does nothing. Returns `self` for more crates.
    ///
    /// ```
    /// laravel::Application::configure().with_seeders(|seeders, _| {
    ///     seeders.discover(env!("CARGO_CRATE_NAME"));
    /// });
    /// ```
    pub fn discover(&mut self, crate_name: &str) -> &mut Self {
        if !self.discovered.insert(crate_name.to_owned()) {
            return self;
        }

        let mut seeders: Vec<_> = inventory::iter::<__Seeder>
            .into_iter()
            .filter(|seeder| seeder.crate_name == crate_name)
            .collect();
        seeders.sort_unstable_by_key(|seeder| (seeder.path)());
        for seeder in seeders {
            if let Some(previous) = self.seeders.insert(seeder.name, seeder) {
                self.conflicts.push(format!(
                    "seeder `{}` is defined by both `{}` and `{}`",
                    seeder.name,
                    (previous.path)(),
                    (seeder.path)()
                ));
            }
        }

        self
    }

    /// Fails when two seeders share a name, or more than one is the default.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if let Some(conflict) = self.conflicts.first() {
            return Err(conflict.clone());
        }
        let defaults: Vec<_> = self
            .seeders
            .values()
            .filter(|seeder| seeder.default)
            .map(|seeder| format!("`{}`", (seeder.path)()))
            .collect();
        if defaults.len() > 1 {
            return Err(format!(
                "only one seeder may be `#[seeder(default)]`, but {} are",
                defaults.join(" and ")
            ));
        }
        Ok(())
    }

    /// The seeder named `name`, or the default seeder without one.
    pub(crate) fn find(&self, name: Option<&str>) -> Result<&'static __Seeder> {
        let found = match name {
            Some(name) => self.seeders.get(name),
            None => self.seeders.values().find(|seeder| seeder.default),
        };
        found.copied().ok_or_else(|| {
            let message = match (name, self.seeders.is_empty()) {
                (_, true) => "there are no seeders; mark an async function with `#[seeder]`".to_owned(),
                (None, false) => "there's no default seeder; mark one with `#[seeder(default)]`".to_owned(),
                (Some(name), false) => {
                    let names: Vec<_> = self.seeders.keys().map(|name| format!("`{name}`")).collect();
                    format!("seeder `{name}` isn't defined; the seeders are {}", names.join(", "))
                }
            };
            crate::abort_with(500, message)
        })
    }
}

tokio::task_local! {
    static RUN: Arc<Run>;
}

/// One seeding run: the seeders that have run, and where to report each one as it finishes.
struct Run {
    ran: Mutex<BTreeSet<String>>,
    failed: AtomicBool,
    finished: Option<UnboundedSender<Finished>>,
}

/// A seeder that finished, for the console to show.
pub(crate) struct Finished {
    name: &'static str,
    duration: Duration,
    failed: bool,
}

/// Run a seeder's body once per run, muting model events if it asked to. Outside a run, such as when
/// a command calls a seeder, the body runs every time.
#[doc(hidden)]
pub async fn __seed(name: &'static str, without_events: bool, body: impl Future<Output = Result<()>>) -> Result<()> {
    let body = async {
        if without_events {
            crate::model::without_events(body).await
        } else {
            body.await
        }
    };
    let Ok(run) = RUN.try_with(Arc::clone) else {
        return body.await;
    };
    if !run
        .ran
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(name.to_owned())
    {
        return Ok(());
    }

    let started = Instant::now();
    let result = body.await;
    if let Some(finished) = &run.finished {
        let _ = finished.send(Finished {
            name,
            duration: started.elapsed(),
            failed: result.is_err(),
        });
    }
    result.map_err(|error| match run.failed.swap(true, Ordering::Relaxed) {
        true => error,
        false => error.context(format!("seeder `{name}` failed")),
    })
}

/// Run a seeder, and the seeders it calls, in one transaction on the default connection. The seeders
/// in `ran` count as already run. Returns them with every seeder that ran.
///
/// The seeder's future is boxed, because seeders' futures are large in debug builds, and a run nests
/// inside the boot, command, and test futures, which a test thread's 2 MiB stack can't hold.
pub(crate) async fn run(
    seeder: BoxFuture<'static, Result<()>>,
    ran: BTreeSet<String>,
    finished: Option<UnboundedSender<Finished>>,
) -> Result<BTreeSet<String>> {
    let run = Arc::new(Run {
        ran: Mutex::new(ran),
        failed: AtomicBool::new(false),
        finished,
    });
    Box::pin(super::transaction(async |_| RUN.scope(Arc::clone(&run), seeder).await)).await?;

    let mut ran = run.ran.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(std::mem::take(&mut *ran))
}

/// Seed a test's database, inside its transaction. The seeders that seeded the database before, with
/// `seed_once` or earlier in the test, count as already run.
///
/// # Errors
///
/// Fails without [`refresh_database`](crate::foundation::ApplicationBuilder::refresh_database), so a
/// test never seeds a development database, or when the seeder fails.
pub(crate) async fn seed_test(manager: &DatabaseManager, seeder: BoxFuture<'static, Result<()>>) -> Result<()> {
    let Some(seeded) = manager.seeded() else {
        return Err(crate::abort_with(
            500,
            "seeding a test needs `refresh_database`, so it can't write to your development database",
        ));
    };
    manager.add_seeded(run(seeder, seeded, None).await?);
    Ok(())
}

/// The registration of a [`#[seeder]`](crate::db::seeder) function, found by its type.
pub(crate) fn registered<S>(_: &S) -> Option<&'static __Seeder> {
    let path = std::any::type_name::<S>();
    inventory::iter::<__Seeder>
        .into_iter()
        .find(|seeder| (seeder.path)() == path)
}

/// The seeder that seeds each test database once, set by
/// [`ApplicationBuilder::seed_once`](crate::foundation::ApplicationBuilder::seed_once).
pub(crate) struct SeedOnce(pub(crate) &'static __Seeder);

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<Seed>();
}

/// Seed the database.
#[derive(clap::Parser)]
#[command(name = "db:seed")]
struct Seed {
    /// The seeder to run, instead of the default.
    seeder: Option<String>,
    /// The database connection to use.
    #[arg(long, value_name = "CONNECTION")]
    database: Option<String>,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
}

#[crate::console::command]
impl Seed {
    async fn handle(
        self,
        manager: Inject<DatabaseManager>,
        seeders: Inject<Seeders>,
        console: &mut Console,
    ) -> Result<u8> {
        let seeder = seeders.find(self.seeder.as_deref())?;
        if let Some(database) = &self.database {
            manager.connection(database)?;
        }
        if !confirmed(self.force, console).await? {
            return Ok(1);
        }

        on_database(&manager, self.database, seed(seeder, console))
            .await
            .map(|()| 0)
    }
}

/// Run a seeder for a console command, with a line for it and each seeder it calls as each finishes.
pub(crate) async fn seed(seeder: &'static __Seeder, console: &mut Console) -> Result<()> {
    let (sender, mut receiver) = unbounded_channel();
    let seeding = run((seeder.run)(), BTreeSet::new(), Some(sender));
    let showing = async {
        while let Some(finished) = receiver.recv().await {
            let duration = console.muted(&elapsed(finished.duration));
            match finished.failed {
                false => console.success(format!("{}  {duration}", finished.name)),
                true => console.error(format!("{} failed  {duration}", finished.name)),
            }
        }
    };
    let (seeded, ()) = tokio::join!(seeding, showing);
    seeded?;

    console.success("Database seeded.");
    Ok(())
}
