//! Task scheduling: console commands and closures that run on a schedule,
//! like PHP Laravel's `Schedule`.
//!
//! Define the schedule in `src/app.rs`, or in a provider's
//! [`schedule`](crate::foundation::ServiceProvider::schedule) hook:
//!
//! ```
//! use laravel::Application;
//! use laravel::container::Inject;
//! # pub struct Reports;
//! # impl Reports { async fn prune(&self) -> laravel::Result<()> { Ok(()) } }
//!
//! Application::configure()
//!     .with_schedule(|schedule, _config| {
//!         schedule.command("inspire").hourly();
//!
//!         schedule
//!             .call(|reports: Inject<Reports>| async move { reports.prune().await })
//!             .daily_at("2:00")
//!             .name("prune-reports");
//!     })
//!     # ;
//! ```
//!
//! Then run `schedule:work` to run tasks as they come due, or `schedule:run`
//! from cron every minute. `schedule:list` shows each task and when it next runs.

mod commands;
mod cron;
mod runner;
mod task;

pub use task::Task;

use std::any::type_name;
use std::fmt;
use std::future::Future;
use std::panic::Location;
use std::sync::Arc;

use jiff::tz::TimeZone;

use self::task::Action;
use crate::config::Config;
use crate::console::Commands;
use crate::container::{self, Inject};
use crate::context::Context;
use crate::error::Result;
use crate::foundation::ServiceProvider;

/// The application's scheduled tasks.
///
/// Add tasks in [`with_schedule`](crate::foundation::ApplicationBuilder::with_schedule),
/// or a provider's [`schedule`](crate::foundation::ServiceProvider::schedule)
/// hook. Once the application is created, the schedule is fixed:
/// [`Application::schedule`](crate::Application::schedule) inspects it.
pub struct Schedule {
    tasks: Vec<Task>,
    zone: (String, TimeZone),
    environment: String,
}

impl Schedule {
    pub(crate) fn new(config: &Config) -> Self {
        Self {
            tasks: Vec::new(),
            zone: (
                config.app.timezone.name().to_owned(),
                config.app.timezone.zone().clone(),
            ),
            environment: config.app.env.as_str().to_owned(),
        }
    }

    /// Schedule a registered console command, with its arguments, as you'd
    /// type them after `cargo run --`. Arguments are quoted as in a shell,
    /// without running one.
    ///
    /// ```
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule.command("emails:send 42 --queue=high").daily();
    /// # }
    /// ```
    ///
    /// The command must be registered, and its arguments must parse: a
    /// mistake stops the application from starting. Each run gets a fresh
    /// application context and doesn't prompt; its output is discarded.
    pub fn command(&mut self, command: &str) -> &mut Task {
        let arguments =
            shlex::split(command).ok_or_else(|| "the command line contains an unmatched quote or escape".to_owned());
        self.push(Action::Command {
            line: command.trim().to_owned(),
            arguments,
        })
    }

    /// Schedule an async closure or function. Like an event listener, it
    /// takes up to fifteen [`Inject<T>`] services and returns `()` or
    /// [`laravel::Result<()>`](crate::Result):
    ///
    /// ```
    /// use laravel::container::Inject;
    /// # pub struct Sessions;
    /// # impl Sessions { async fn prune(&self) -> laravel::Result<()> { Ok(()) } }
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule
    ///     .call(|sessions: Inject<Sessions>| async move { sessions.prune().await })
    ///     .hourly();
    /// # }
    /// ```
    ///
    /// Each run gets a fresh application context, so helpers such as
    /// [`config`](crate::config()) and [`once`](crate::once) work.
    #[track_caller]
    pub fn call<Args, C: Callback<Args>>(&mut self, callback: C) -> &mut Task {
        let location = Location::caller();
        let callback = Arc::new(callback);
        self.push(Action::Call {
            location,
            run: Arc::new(move || {
                let callback = Arc::clone(&callback);
                Box::pin(async move { callback.call().await })
            }),
        })
    }

    /// Every task, in the order they were scheduled.
    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    /// The tasks `schedule:run` would run now, by the application's clock:
    /// those due this minute whose [`when`](Task::when) and
    /// [`skip`](Task::skip) conditions allow them to run.
    ///
    /// It reads the clock [time travel](crate::Application::travel_to)
    /// moves, so it needs the application's context: an application test,
    /// or [`Application::scope`](crate::Application::scope).
    ///
    /// # Panics
    ///
    /// Panics outside the application's context, where the clock would be
    /// the system's and time travel would be ignored.
    #[track_caller]
    pub fn due(&self) -> Vec<&Task> {
        self.due_now("Schedule::due()").1
    }

    /// Assert that a task is scheduled, by its [name](Task::name), its
    /// command line, or its command's name.
    ///
    /// ```
    /// # use laravel::Application;
    /// let app = Application::configure()
    ///     .with_env(laravel::config::Env::default())
    ///     .with_schedule(|schedule, _| {
    ///         schedule.command("list").daily();
    ///     })
    ///     .create();
    ///
    /// app.schedule().assert_scheduled("list");
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when no task has that name, listing the tasks that do exist.
    #[track_caller]
    pub fn assert_scheduled(&self, name: &str) -> &Self {
        if !self.tasks.iter().any(|task| task.is_named(name)) {
            panic!(
                "Expected a task named `{name}` to be scheduled. Scheduled tasks: {:?}.",
                self.names()
            );
        }
        self
    }

    /// Assert that a task would run now, by the application's clock, as
    /// [`due`](Self::due) decides.
    ///
    /// ```
    /// use laravel::time::civil;
    /// # use laravel::Application;
    /// # let app = Application::configure()
    /// #     .with_env(laravel::config::Env::default())
    /// #     .with_schedule(|schedule, _| { schedule.command("list").daily_at("9:00").weekdays(); })
    /// #     .create();
    ///
    /// # laravel::testing::__run(app.scope(async {
    /// app.travel_to(civil::date(2026, 10, 5).at(9, 0, 0, 0).in_tz("UTC").unwrap());
    /// app.schedule().assert_due("list");
    ///
    /// app.travel_to(civil::date(2026, 10, 10).at(9, 0, 0, 0).in_tz("UTC").unwrap());
    /// app.schedule().assert_not_due("list");
    /// # }));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics outside the application's context, when no task has that
    /// name, or when none with it is due.
    #[track_caller]
    pub fn assert_due(&self, name: &str) -> &Self {
        let (now, due) = self.due_now("Schedule::assert_due()");
        self.assert_scheduled(name);
        if !due.iter().any(|task| task.is_named(name)) {
            let due: Vec<String> = due.into_iter().map(Task::get_name).collect();
            panic!("Expected `{name}` to be due at {now}. Due tasks: {due:?}.");
        }
        self
    }

    /// Assert that a scheduled task wouldn't run now, by the application's
    /// clock, as [`due`](Self::due) decides.
    ///
    /// # Panics
    ///
    /// Panics outside the application's context, when no task has that
    /// name, or when one with it is due.
    #[track_caller]
    pub fn assert_not_due(&self, name: &str) -> &Self {
        let (now, due) = self.due_now("Schedule::assert_not_due()");
        self.assert_scheduled(name);
        if due.iter().any(|task| task.is_named(name)) {
            panic!("Expected `{name}` not to be due at {now}.");
        }
        self
    }

    /// The application's time, and the tasks due then.
    #[track_caller]
    fn due_now(&self, helper: &str) -> (crate::time::Zoned, Vec<&Task>) {
        Context::expect(helper);
        let now = crate::now();
        let due = self
            .tasks
            .iter()
            .filter(|task| task.is_due(&now) && task.passes_conditions())
            .collect();
        (now, due)
    }

    /// Check every task, once providers and the application have scheduled them.
    pub(crate) fn finish(&mut self, commands: &Commands) -> Result<(), Vec<String>> {
        let definition = commands.definition();
        let errors: Vec<String> = self
            .tasks
            .iter_mut()
            .flat_map(|task| task.finish(&definition))
            .collect();
        if errors.is_empty() { Ok(()) } else { Err(errors) }
    }

    fn push(&mut self, action: Action) -> &mut Task {
        let task = Task::new(action, (&self.zone.0, &self.zone.1), &self.environment);
        self.tasks.push(task);
        self.tasks
            .last_mut()
            .unwrap_or_else(|| unreachable!("a task was just added"))
    }

    fn names(&self) -> Vec<String> {
        self.tasks.iter().map(Task::get_name).collect()
    }
}

impl fmt::Debug for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Schedule")
            .field("tasks", &self.tasks)
            .finish_non_exhaustive()
    }
}

/// An async function or closure a [`Schedule`] can [`call`](Schedule::call):
/// it takes up to fifteen [`Inject<T>`] services and returns `()` or
/// [`laravel::Result<()>`](crate::Result).
///
/// Implemented automatically for supported signatures. `Args` lets Rust
/// infer the services' types.
pub trait Callback<Args>: Send + Sync + 'static {
    /// Run the callback, resolving its services in the current context.
    fn call(&self) -> impl Future<Output = Result<()>> + Send;
}

/// What a scheduled callback may return: `()` or `laravel::Result<()>`.
pub trait CallbackResult: sealed::Result {
    /// Normalize the callback's result.
    #[doc(hidden)]
    fn into_result(self) -> Result<()>;
}

impl CallbackResult for () {
    fn into_result(self) -> Result<()> {
        Ok(())
    }
}

impl CallbackResult for Result<()> {
    fn into_result(self) -> Result<()> {
        self
    }
}

mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for crate::Result<()> {}
}

fn inject<T: Send + Sync + 'static>(callback: &str) -> Result<Inject<T>> {
    Context::expect("scheduled task injection")
        .services()
        .and_then(container::inject)
        .ok_or_else(|| {
            container::boot_error(format!(
                "Injecting scheduled task `{callback}` failed: {}",
                container::missing::<T>()
            ))
        })
}

macro_rules! callback {
    ($($service:ident),*) => {
        impl<H, F, R, $($service,)*> Callback<($(Inject<$service>,)*)> for H
        where
            H: Fn($(Inject<$service>),*) -> F + Send + Sync + 'static,
            F: Future<Output = R> + Send,
            R: CallbackResult,
            $($service: Send + Sync + 'static,)*
        {
            async fn call(&self) -> Result<()> {
                self($(inject::<$service>(type_name::<H>())?),*).await.into_result()
            }
        }
    };
}

callback!();
callback!(T1);
callback!(T1, T2);
callback!(T1, T2, T3);
callback!(T1, T2, T3, T4);
callback!(T1, T2, T3, T4, T5);
callback!(T1, T2, T3, T4, T5, T6);
callback!(T1, T2, T3, T4, T5, T6, T7);
callback!(T1, T2, T3, T4, T5, T6, T7, T8);
callback!(T1, T2, T3, T4, T5, T6, T7, T8, T9);
callback!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
callback!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);
callback!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12);
callback!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13);
callback!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14);
callback!(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15);

/// Registers the `schedule:*` commands.
pub(crate) struct ScheduleServiceProvider;

impl ServiceProvider for ScheduleServiceProvider {
    fn commands(&self, commands: &mut Commands, _: &Config) {
        commands.add::<commands::ScheduleRun>();
        commands.add::<commands::ScheduleWork>();
        commands.add::<commands::ScheduleList>();
    }
}
