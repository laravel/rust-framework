//! Migrations, which change the database schema in order and record each change in a `migrations`
//! table.
//!
//! As an application grows, its tables change, and every machine that runs it needs the same
//! changes in the same order. A migration is a Rust file with a `migrate` function, and the
//! `migrate` command runs the ones that haven't run yet. The
//! [migrations guide](https://github.com/laravel/rust-framework/blob/1.x/docs/migrations.md)
//! covers writing and running them. Migrations only run forward, so to undo a
//! change, add a new migration. [`migrations!`](crate::db::migrations!) compiles a directory of them
//! into the binary:
//!
//! ```ignore
//! // database/migrations/2026_10_27_143000_create_posts_table.rs
//! use laravel::db::AnyTransaction;
//!
//! pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
//!     tx.query("CREATE TABLE posts (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL)").statement().await?;
//!     Ok(())
//! }
//! ```

#[doc(hidden)]
pub mod database;
#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
mod missing_database;
#[doc(hidden)]
pub mod refresh;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
use self::missing_database::MissingDatabase;
use super::{AnyConnection, AnyTransaction};
use crate::Result;

/// The migrations an application runs, in name order.
///
/// Two migrations with the same name stop the application from starting. Each `migrate` run records
/// its migrations with one batch number, one higher than the previous run's.
///
/// `migrate:fresh` drops every table and view, whatever created it, regardless of foreign keys. On
/// PostgreSQL it drops those in every schema on the search path, and leaves sequences no table owns
/// and types such as enums. When a PostgreSQL or MySQL database is missing, `migrate` and
/// `migrate:fresh` offer to create it. `--force` creates it
/// without asking, and `--no-interaction` without `--force` leaves it missing and fails.
///
/// Build a set with [`migrations!`](crate::db::migrations!), then register it with
/// [`ApplicationBuilder::with_migrations`](crate::foundation::ApplicationBuilder::with_migrations),
/// or from a package with [`Registrar::migrations`](crate::container::Registrar::migrations).
#[derive(Clone, Debug, Default)]
pub struct Migrations {
    migrations: Vec<Migration>,
    /// One number for each `migrations!` call, new each time its crate compiles.
    builds: Vec<u64>,
    /// Whether a `migrations!` call was compiled into its crate's own unit tests. Cargo compiles
    /// that crate twice for `cargo test`, with different builds, so those tests get their own test
    /// databases.
    pub(in crate::db) unit_tests: bool,
}

impl Migrations {
    /// Add the migrations of another set, such as a package's.
    ///
    /// ```
    /// use laravel::db::Migrations;
    ///
    /// let mut migrations = Migrations::default();
    /// migrations.add(Migrations::default());
    /// ```
    pub fn add(&mut self, migrations: Self) -> &mut Self {
        self.migrations.extend(migrations.migrations);
        self.builds.extend(migrations.builds);
        self.unit_tests |= migrations.unit_tests;
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __new(build: u64, unit_tests: bool, migrations: Vec<Migration>) -> Self {
        Self {
            migrations,
            builds: vec![build],
            unit_tests,
        }
    }

    #[doc(hidden)]
    pub fn validate(&self) -> Result<(), String> {
        let mut names = BTreeSet::new();
        let duplicates: BTreeSet<_> = self
            .migrations
            .iter()
            .filter(|migration| !names.insert(migration.name))
            .map(|migration| format!("`{}`", migration.name))
            .collect();
        if duplicates.is_empty() {
            Ok(())
        } else {
            let duplicates: Vec<_> = duplicates.into_iter().collect();
            Err(format!(
                "migrations are registered more than once: {}",
                duplicates.join(", ")
            ))
        }
    }

    #[doc(hidden)]
    pub fn by_name(&self) -> BTreeMap<&'static str, &Migration> {
        self.migrations
            .iter()
            .map(|migration| (migration.name, migration))
            .collect()
    }
}

/// One migration, created by [`migrations!`](crate::db::migrations!).
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Migration {
    name: &'static str,
    step: Step,
}

impl Migration {
    #[doc(hidden)]
    #[must_use]
    pub const fn __new(name: &'static str, step: Step) -> Self {
        Self { name, step }
    }
}

#[doc(hidden)]
pub type StepFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

/// How `migrate` runs, chosen by its parameter.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum Step {
    /// `&mut AnyTransaction<'_>`: in a transaction, together with the `migrations` row.
    Transaction(for<'a, 'b> fn(&'a mut AnyTransaction<'b>) -> StepFuture<'a>),
    /// `&AnyConnection`: without a transaction. The row is written once the step succeeds.
    Connection(for<'a> fn(&'a AnyConnection) -> StepFuture<'a>),
}

/// A row of the `migrations` table.
#[doc(hidden)]
#[derive(Debug)]
pub struct Ran {
    #[doc(hidden)]
    pub name: String,
    #[doc(hidden)]
    pub batch: i64,
}

/// Runs migrations on one connection and records them in its `migrations` table.
#[doc(hidden)]
pub struct Migrator<'m> {
    #[doc(hidden)]
    pub connection: AnyConnection,
    #[doc(hidden)]
    pub migrations: &'m Migrations,
}

impl<'m> std::fmt::Debug for Migrator<'m> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Migrator").finish_non_exhaustive()
    }
}

impl<'m> Migrator<'m> {
    async fn create_table(&self) -> Result<()> {
        if self.table_exists().await? {
            return Ok(());
        }

        self.connection
            .schema()
            .create("migrations", |table| {
                table.increments("id");
                table.string("migration");
                table.integer("batch");
            })
            .await
    }

    async fn table_exists(&self) -> Result<bool> {
        self.connection.schema().has_table("migrations").await
    }

    /// The connection's database, when it doesn't exist, as on a new machine.
    #[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
    #[doc(hidden)]
    pub async fn missing_database(&self) -> Result<Option<MissingDatabase>> {
        let Err(error) = self.table_exists().await else {
            return Ok(None);
        };
        match MissingDatabase::from_error(&self.connection, &error)? {
            Some(missing) => Ok(Some(missing)),
            None => Err(error),
        }
    }

    /// Run the pending migrations in one batch, after the latest, calling `starting` with each
    /// one's name before it runs. Returns how many ran.
    #[doc(hidden)]
    pub async fn migrate(&self, mut starting: impl FnMut(&str)) -> Result<usize> {
        self.create_table().await?;
        let ran = self.ran().await?;
        let pending = self.pending(&ran);
        let batch = ran.iter().map(|ran| ran.batch).max().unwrap_or(0) + 1;
        for migration in &pending {
            starting(migration.name);
            self.run(migration, batch).await?;
        }
        Ok(pending.len())
    }

    /// The recorded migrations, oldest first. Without a `migrations` table, nothing has run.
    #[doc(hidden)]
    pub async fn ran(&self) -> Result<Vec<Ran>> {
        if !self.table_exists().await? {
            return Ok(Vec::new());
        }

        let rows = self
            .connection
            .query("SELECT migration, batch FROM migrations ORDER BY batch, migration")
            .use_write_connection()
            .select()
            .await?;
        rows.iter()
            .map(|row| {
                Ok(Ran {
                    name: row.try_get("migration")?,
                    batch: row.try_get("batch")?,
                })
            })
            .collect()
    }

    /// The registered migrations that haven't run, in name order.
    fn pending(&self, ran: &[Ran]) -> Vec<&'m Migration> {
        let ran: BTreeSet<_> = ran.iter().map(|ran| ran.name.as_str()).collect();
        self.migrations
            .by_name()
            .into_values()
            .filter(|migration| !ran.contains(migration.name))
            .collect()
    }

    /// Run a migration, then record it in `batch`. In a transaction step, both commit together.
    async fn run(&self, migration: &Migration, batch: i64) -> Result<()> {
        let name = migration.name;
        let run = async {
            match migration.step {
                Step::Transaction(step) => {
                    super::schema::transaction(&self.connection, async |tx| {
                        step(tx).await?;
                        record(tx, name, batch).await
                    })
                    .await
                }
                Step::Connection(step) => {
                    step(&self.connection).await?;
                    self.connection
                        .transaction(async |tx| record(tx, name, batch).await)
                        .await
                }
            }
        };
        run.await
            .map_err(|error| error.for_boot(format!("migration `{name}` failed")))
    }
}

async fn record(tx: &mut AnyTransaction<'_>, name: &str, batch: i64) -> Result<()> {
    crate::db::query!(tx, "INSERT INTO migrations (migration, batch) VALUES ({name}, {batch})")
        .insert()
        .await?;
    Ok(())
}
