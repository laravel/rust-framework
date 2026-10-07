//! A scheduled task: what runs, and when.

use std::ffi::OsString;
use std::fmt;
use std::panic::Location;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future::BoxFuture;
use jiff::civil::{Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};

use super::cron::{self, Cron};
use crate::Application;
use crate::console::Console;
use crate::error::{Error, Result};

pub(super) type Run = Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;
type Condition = Box<dyn Fn() -> bool + Send + Sync>;

/// A task in the [`Schedule`](super::Schedule): a console command or a
/// closure, and when it runs. Every method returns the task, so they chain:
///
/// ```
/// # use laravel::schedule::Schedule;
/// # fn schedule(schedule: &mut Schedule) {
/// schedule
///     .command("reports:send --force")
///     .weekdays()
///     .daily_at("8:30")
///     .timezone("America/Chicago")
///     .without_overlapping();
/// # }
/// ```
///
/// A task runs every minute until a frequency says otherwise. Frequencies
/// change the fields of its cron expression, so later methods refine
/// earlier ones: `.weekdays().daily_at("8:30")` is `30 8 * * 1-5`.
///
/// Mistakes, such as `daily_at("25:00")` or an unknown time zone, stop the
/// application from starting, listing every problem in the schedule.
pub struct Task {
    action: Action,
    expression: String,
    cron: Option<Cron>,
    zone: TimeZone,
    zone_name: String,
    environment: String,
    environments: Vec<String>,
    windows: Vec<Window>,
    conditions: Vec<(bool, Condition)>,
    name: Option<String>,
    description: Option<String>,
    without_overlapping: bool,
    in_background: bool,
    running: Arc<AtomicBool>,
    errors: Vec<String>,
}

pub(super) enum Action {
    Command {
        line: String,
        arguments: Result<Vec<String>, String>,
    },
    Call {
        location: &'static Location<'static>,
        run: Run,
    },
}

/// A time of day a task must be inside, or outside, of.
struct Window {
    start: Time,
    end: Time,
    inside: bool,
}

impl Window {
    fn passes(&self, time: Time) -> bool {
        let within = if self.start <= self.end {
            self.start <= time && time <= self.end
        } else {
            // An overnight window, such as 22:00 to 06:00.
            time >= self.start || time <= self.end
        };
        within == self.inside
    }
}

impl Task {
    pub(super) fn new(action: Action, zone: (&str, &TimeZone), environment: &str) -> Self {
        let mut errors = Vec::new();
        if let Action::Command {
            arguments: Err(error), ..
        } = &action
        {
            errors.push(error.clone());
        }
        Self {
            action,
            expression: "* * * * *".to_owned(),
            cron: None,
            zone: zone.1.clone(),
            zone_name: zone.0.to_owned(),
            environment: environment.to_owned(),
            environments: Vec::new(),
            windows: Vec::new(),
            conditions: Vec::new(),
            name: None,
            description: None,
            without_overlapping: false,
            in_background: false,
            running: Arc::default(),
            errors,
        }
    }

    /// Run on a cron expression's schedule: five fields, for the minute,
    /// hour, day of the month, month and day of the week, or a macro such as
    /// `@daily`. Fields take lists, ranges, steps and names, as in
    /// `*/15 9-17 * * MON-FRI`, and `L` for the last day of the month.
    ///
    /// ```
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule.command("reports:send").cron("0 9 * * 1");
    /// # }
    /// ```
    pub fn cron(&mut self, expression: &str) -> &mut Self {
        expression.trim().clone_into(&mut self.expression);
        self
    }

    /// Run every minute, the default.
    pub fn every_minute(&mut self) -> &mut Self {
        self.splice(0, "*")
    }

    /// Run every two minutes.
    pub fn every_two_minutes(&mut self) -> &mut Self {
        self.splice(0, "*/2")
    }

    /// Run every three minutes.
    pub fn every_three_minutes(&mut self) -> &mut Self {
        self.splice(0, "*/3")
    }

    /// Run every four minutes.
    pub fn every_four_minutes(&mut self) -> &mut Self {
        self.splice(0, "*/4")
    }

    /// Run every five minutes.
    pub fn every_five_minutes(&mut self) -> &mut Self {
        self.splice(0, "*/5")
    }

    /// Run every ten minutes.
    pub fn every_ten_minutes(&mut self) -> &mut Self {
        self.splice(0, "*/10")
    }

    /// Run every fifteen minutes.
    pub fn every_fifteen_minutes(&mut self) -> &mut Self {
        self.splice(0, "*/15")
    }

    /// Run every thirty minutes.
    pub fn every_thirty_minutes(&mut self) -> &mut Self {
        self.splice(0, "*/30")
    }

    /// Run at the start of every hour.
    pub fn hourly(&mut self) -> &mut Self {
        self.splice(0, "0")
    }

    /// Run every hour, at this many minutes past it.
    ///
    /// ```
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule.command("feeds:refresh").hourly_at(17);
    /// # }
    /// ```
    pub fn hourly_at(&mut self, minute: u8) -> &mut Self {
        if minute > 59 {
            return self.invalid(format!("`hourly_at({minute})` needs a minute from 0 to 59"));
        }
        self.splice(0, &minute.to_string()).splice(1, "*")
    }

    /// Run every day at midnight.
    pub fn daily(&mut self) -> &mut Self {
        self.splice(0, "0").splice(1, "0")
    }

    /// Run every day at a time, such as `"13:00"` or `"8:30"`, in the
    /// task's [time zone](Self::timezone).
    pub fn daily_at(&mut self, time: &str) -> &mut Self {
        match parse_time(time) {
            Ok(time) => self
                .splice(0, &time.minute().to_string())
                .splice(1, &time.hour().to_string()),
            Err(error) => self.invalid(error),
        }
    }

    /// Run every day at the start of two hours, such as `1` and `13`.
    pub fn twice_daily(&mut self, first: u8, second: u8) -> &mut Self {
        if first > 23 || second > 23 {
            return self.invalid(format!("`twice_daily({first}, {second})` needs hours from 0 to 23"));
        }
        self.splice(0, "0").splice(1, &format!("{first},{second}"))
    }

    /// Run every Sunday at midnight.
    pub fn weekly(&mut self) -> &mut Self {
        self.splice(0, "0").splice(1, "0").splice(4, "0")
    }

    /// Run every week on a day, at a time such as `"8:00"`.
    ///
    /// ```
    /// use laravel::time::civil::Weekday;
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule.command("reports:send").weekly_on(Weekday::Monday, "8:00");
    /// # }
    /// ```
    pub fn weekly_on(&mut self, day: Weekday, time: &str) -> &mut Self {
        self.daily_at(time).days([day])
    }

    /// Run on the first day of every month, at midnight.
    pub fn monthly(&mut self) -> &mut Self {
        self.splice(0, "0").splice(1, "0").splice(2, "1")
    }

    /// Run every month on a day, at a time such as `"8:00"`. Months without
    /// that day, such as February for the 30th, are skipped: use
    /// [`last_day_of_month`](Self::last_day_of_month) for the end of every month.
    pub fn monthly_on(&mut self, day: u8, time: &str) -> &mut Self {
        if !(1..=31).contains(&day) {
            return self.invalid(format!("`monthly_on({day}, ..)` needs a day from 1 to 31"));
        }
        self.daily_at(time).splice(2, &day.to_string())
    }

    /// Run on the last day of every month, at a time such as `"23:00"`.
    pub fn last_day_of_month(&mut self, time: &str) -> &mut Self {
        self.daily_at(time).splice(2, "L")
    }

    /// Run on the first day of every quarter, at midnight.
    pub fn quarterly(&mut self) -> &mut Self {
        self.splice(0, "0").splice(1, "0").splice(2, "1").splice(3, "1-12/3")
    }

    /// Run on the first day of every year, at midnight.
    pub fn yearly(&mut self) -> &mut Self {
        self.splice(0, "0").splice(1, "0").splice(2, "1").splice(3, "1")
    }

    /// Run only on these days of the week.
    ///
    /// ```
    /// use laravel::time::civil::Weekday;
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule.command("backups:run").daily_at("2:00").days([Weekday::Tuesday, Weekday::Friday]);
    /// # }
    /// ```
    pub fn days(&mut self, days: impl IntoIterator<Item = Weekday>) -> &mut Self {
        let days: Vec<String> = days
            .into_iter()
            .map(|day| day.to_sunday_zero_offset().to_string())
            .collect();
        if days.is_empty() {
            return self.invalid("`days` needs at least one day".to_owned());
        }
        self.splice(4, &days.join(","))
    }

    /// Run only Monday to Friday.
    pub fn weekdays(&mut self) -> &mut Self {
        self.splice(4, "1-5")
    }

    /// Run only on Saturdays and Sundays.
    pub fn weekends(&mut self) -> &mut Self {
        self.splice(4, "6,0")
    }

    /// Run only on Mondays.
    pub fn mondays(&mut self) -> &mut Self {
        self.days([Weekday::Monday])
    }

    /// Run only on Tuesdays.
    pub fn tuesdays(&mut self) -> &mut Self {
        self.days([Weekday::Tuesday])
    }

    /// Run only on Wednesdays.
    pub fn wednesdays(&mut self) -> &mut Self {
        self.days([Weekday::Wednesday])
    }

    /// Run only on Thursdays.
    pub fn thursdays(&mut self) -> &mut Self {
        self.days([Weekday::Thursday])
    }

    /// Run only on Fridays.
    pub fn fridays(&mut self) -> &mut Self {
        self.days([Weekday::Friday])
    }

    /// Run only on Saturdays.
    pub fn saturdays(&mut self) -> &mut Self {
        self.days([Weekday::Saturday])
    }

    /// Run only on Sundays.
    pub fn sundays(&mut self) -> &mut Self {
        self.days([Weekday::Sunday])
    }

    /// Run only between two times of day, including both, such as `"9:00"`
    /// and `"17:00"`. A window that ends before it starts, such as `"22:00"`
    /// to `"6:00"`, runs overnight.
    ///
    /// ```
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule.command("orders:sync").every_five_minutes().between("9:00", "17:00");
    /// # }
    /// ```
    pub fn between(&mut self, start: &str, end: &str) -> &mut Self {
        self.window(start, end, true)
    }

    /// Run only outside two times of day, such as `"23:00"` and `"4:00"`.
    pub fn unless_between(&mut self, start: &str, end: &str) -> &mut Self {
        self.window(start, end, false)
    }

    /// The time zone the task's times are in, such as `"America/Chicago"`:
    /// the application's (`APP_TIMEZONE`) unless set. Daylight saving time
    /// follows the zone's rules; see [the guide](https://github.com/laravel/omega-framework/blob/main/docs/scheduling.md#time-zones).
    pub fn timezone(&mut self, name: &str) -> &mut Self {
        match TimeZone::get(name) {
            Ok(zone) => {
                self.zone = zone;
                name.clone_into(&mut self.zone_name);
            }
            Err(_) => self.errors.push(format!(
                "`{name}` isn't a time zone, such as `UTC` or `America/Chicago`"
            )),
        }
        self
    }

    /// Run only in these environments, by `APP_ENV`.
    ///
    /// ```
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule.command("backups:run").daily().environments(["production", "staging"]);
    /// # }
    /// ```
    pub fn environments<S: Into<String>>(&mut self, environments: impl IntoIterator<Item = S>) -> &mut Self {
        self.environments.extend(environments.into_iter().map(Into::into));
        self
    }

    /// Run only when a condition is true, checked just before the task runs.
    /// Conditions run in the task's application context, so helpers such as
    /// [`resolve`](crate::resolve) and [`config`](crate::config()) work.
    ///
    /// ```
    /// # fn schedule(schedule: &mut laravel::schedule::Schedule) {
    /// schedule
    ///     .command("emails:digest")
    ///     .daily()
    ///     .when(|| laravel::config().app.env.is_production());
    /// # }
    /// ```
    pub fn when(&mut self, condition: impl Fn() -> bool + Send + Sync + 'static) -> &mut Self {
        self.conditions.push((true, Box::new(condition)));
        self
    }

    /// Skip the task when a condition is true, checked just before it runs.
    pub fn skip(&mut self, condition: impl Fn() -> bool + Send + Sync + 'static) -> &mut Self {
        self.conditions.push((false, Box::new(condition)));
        self
    }

    /// Name the task, for listings, output and finding it in tests. Commands
    /// are named by their command line, and closures by where they're scheduled.
    pub fn name(&mut self, name: impl Into<String>) -> &mut Self {
        self.name = Some(name.into());
        self
    }

    /// Describe the task, for `schedule:list`.
    pub fn description(&mut self, description: impl Into<String>) -> &mut Self {
        self.description = Some(description.into());
        self
    }

    /// Skip a run while the previous one is still running in this process,
    /// as with `schedule:work`, whose minutes can overlap. It doesn't
    /// coordinate separate processes, such as `schedule:run` started by
    /// cron each minute, or several servers.
    pub fn without_overlapping(&mut self) -> &mut Self {
        self.without_overlapping = true;
        self
    }

    /// Run alongside the minute's other tasks, rather than after the one
    /// before it finishes.
    pub fn run_in_background(&mut self) -> &mut Self {
        self.in_background = true;
        self
    }

    /// The task's name: the one it was given, or else its command line, or
    /// where its closure was scheduled, such as `Closure at src/app.rs:12`.
    pub fn get_name(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        match &self.action {
            Action::Command { line, .. } => line.clone(),
            Action::Call { location, .. } => format!("Closure at {}:{}", location.file(), location.line()),
        }
    }

    /// The task's description, if it has one.
    pub fn get_description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// The cron expression the task runs on.
    pub fn get_expression(&self) -> &str {
        &self.expression
    }

    /// The name of the time zone the task's times are in.
    pub fn get_timezone(&self) -> &str {
        &self.zone_name
    }

    /// Whether the task is due in the minute a time is in: its expression,
    /// environments and time windows match. Its [`when`](Self::when) and
    /// [`skip`](Self::skip) conditions are checked separately, just before
    /// it runs.
    pub fn is_due(&self, at: &Zoned) -> bool {
        let Some(cron) = &self.cron else { return false };
        self.runs_in_environment() && cron.is_due(at.timestamp(), &self.zone) && self.in_windows(at.timestamp())
    }

    /// The next time the task is due after a time, in its time zone, by its
    /// expression and time windows: `None` when it doesn't run in this
    /// environment. Its `when` and `skip` conditions can't be known ahead.
    pub fn next_due(&self, after: &Zoned) -> Option<Zoned> {
        let cron = self.cron.as_ref().filter(|_| self.runs_in_environment())?;
        let mut after = after.timestamp();
        // A window can rule out a day of minutes for an every-minute task.
        for _ in 0..(60 * 24 * 2) {
            let next = cron.next_after(after, &self.zone)?;
            if self.in_windows(next) {
                return Some(next.to_zoned(self.zone.clone()));
            }
            after = next;
        }
        None
    }

    /// Whether the task's `when` and `skip` conditions allow it to run.
    pub(super) fn passes_conditions(&self) -> bool {
        self.conditions
            .iter()
            .all(|(expected, condition)| condition() == *expected)
    }

    /// Whether the task's name, or command, is this.
    pub(super) fn is_named(&self, name: &str) -> bool {
        self.get_name() == name
            || matches!(&self.action, Action::Command { arguments: Ok(arguments), .. }
                if arguments.first().is_some_and(|command| command == name))
    }

    pub(super) fn runs_in_background(&self) -> bool {
        self.in_background
    }

    /// Mark the task as running, unless it prevents overlaps and already is.
    pub(super) fn claim(&self) -> Option<Claim> {
        if !self.without_overlapping {
            return Some(Claim(None));
        }
        (!self.running.swap(true, Ordering::AcqRel)).then(|| Claim(Some(Arc::clone(&self.running))))
    }

    /// Run the task once, in the current context.
    pub(super) async fn run(&self, app: &Application) -> Result<()> {
        match &self.action {
            Action::Call { run, .. } => run().await,
            Action::Command { line, arguments } => {
                let arguments = arguments.clone().map_err(|error| Error::msg(500, error))?;
                let mut console = Console::captured();
                console.disable_interaction();
                let code = app
                    .shared()
                    .commands
                    .run(
                        app,
                        OsString::from("app"),
                        arguments.into_iter().map(OsString::from).collect(),
                        &mut console,
                    )
                    .await?;
                if code == 0 {
                    return Ok(());
                }
                // The last line the command wrote to stderr usually says why.
                let (_, errors) = console.into_output();
                let detail = errors
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(|line| format!(": {line}"))
                    .unwrap_or_default();
                Err(Error::msg(
                    500,
                    format!("The scheduled command `{line}` exited with status {code}{detail}"),
                ))
            }
        }
    }

    /// Parse the expression and check the command, once the schedule is complete.
    pub(super) fn finish(&mut self, definition: &crate::console::clap::Command) -> Vec<String> {
        match Cron::parse(&self.expression) {
            Ok(cron) => self.cron = Some(cron),
            Err(error) => self.errors.push(error),
        }
        if let Action::Command {
            arguments: Ok(arguments),
            ..
        } = &self.action
            && let Err(error) = check_command(definition, arguments)
        {
            self.errors.push(error);
        }
        let name = self.get_name();
        self.errors
            .drain(..)
            .map(|error| format!("`{name}`: {error}"))
            .collect()
    }

    pub(super) fn runs_in_environment(&self) -> bool {
        self.environments.is_empty() || self.environments.contains(&self.environment)
    }

    fn in_windows(&self, at: Timestamp) -> bool {
        if self.windows.is_empty() {
            return true;
        }
        let time = at.to_zoned(self.zone.clone()).time();
        let minute = Time::new(time.hour(), time.minute(), 0, 0).unwrap_or(time);
        self.windows.iter().all(|window| window.passes(minute))
    }

    fn window(&mut self, start: &str, end: &str, inside: bool) -> &mut Self {
        match (parse_time(start), parse_time(end)) {
            (Ok(start), Ok(end)) => self.windows.push(Window { start, end, inside }),
            (Err(error), _) | (_, Err(error)) => self.errors.push(error),
        }
        self
    }

    /// Replace one of the expression's five fields.
    fn splice(&mut self, field: usize, value: &str) -> &mut Self {
        let expanded = cron::expand(&self.expression).unwrap_or(&self.expression);
        let mut fields: Vec<&str> = expanded.split_whitespace().collect();
        if fields.len() == 5 {
            fields[field] = value;
            self.expression = fields.join(" ");
        }
        self
    }

    fn invalid(&mut self, error: String) -> &mut Self {
        self.errors.push(error);
        self
    }
}

/// Marks a task that prevents overlaps as running, until it's dropped.
pub(super) struct Claim(Option<Arc<AtomicBool>>);

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(running) = &self.0 {
            running.store(false, Ordering::Release);
        }
    }
}

/// A time of day, such as `13:00` or `8:30`.
fn parse_time(text: &str) -> Result<Time, String> {
    let invalid = || format!("`{text}` isn't a time of day, such as `13:00` or `8:30`");
    let (hour, minute) = text.trim().split_once(':').unwrap_or((text.trim(), "0"));
    let hour: i8 = hour.parse().map_err(|_| invalid())?;
    let minute: i8 = minute.parse().map_err(|_| invalid())?;
    Time::new(hour, minute, 0, 0).map_err(|_| invalid())
}

/// Whether a command line names a registered command and its arguments parse.
fn check_command(definition: &crate::console::clap::Command, arguments: &[String]) -> Result<(), String> {
    let Some(name) = arguments.first() else {
        return Err("a scheduled command needs a command name".to_owned());
    };
    if definition.find_subcommand(name).is_none() {
        return Err(format!("`{name}` isn't a registered command"));
    }
    definition
        .clone()
        .try_get_matches_from(std::iter::once("app").chain(arguments.iter().map(String::as_str)))
        .map(|_| ())
        .map_err(|error| {
            let error = error.to_string();
            let line = error.lines().next().unwrap_or_default();
            line.strip_prefix("error: ").unwrap_or(line).to_owned()
        })
}

impl fmt::Debug for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task")
            .field("name", &self.get_name())
            .field("expression", &self.expression)
            .field("timezone", &self.zone_name)
            .finish_non_exhaustive()
    }
}
