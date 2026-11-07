//! The `logging` configuration section.
//!
//! # Lines
//!
//! Each line carries the span of the work it was written in: a `request` span
//! with the request's `id`, `method`, `path`, and `route`, a `command` span
//! with the command's name, a `scheduled_task` span with the task's
//! description, or a `job` span with the job's ID, name, connection, queue,
//! and attempt. In the `json` format, that span is the first object in the
//! line's `spans` list, and the line's `span` object when the line isn't in a
//! span of the application's own. Values added with
//! [`context::add`](crate::context::add) are the line's `context` object.
//!
//! When a command fails, the `stdout` and `stderr` channels leave out the
//! reported error, because the command already displays it. With
//! `APP_ENV=local`, text lines on those channels show a finished request as
//! `GET /users 200 12ms`. Files, JSON, and added layers keep the full fields.
//!
//! Queries, cache operations, Redis commands, and mail also run in `debug`
//! spans of their own, for tracing. The channels leave those spans and
//! OpenTelemetry attributes out. A layer added with
//! [`with_logging`](crate::foundation::ApplicationBuilder::with_logging)
//! receives every field. Field names are stable. Message wording may change.
//!
//! # Colors
//!
//! Text lines on `stdout` and `stderr` are colored when they go to a terminal.
//! `FORCE_COLOR=1` keeps colors when output is piped, and a nonempty
//! `NO_COLOR` turns them off, even with `FORCE_COLOR`. Files and JSON are never
//! colored.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use tracing_subscriber::EnvFilter;

use super::{Env, Section, UnknownValue};

/// Logging: the default level and format, and the channels that receive each line.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `level` | `RUST_LOG`, or else `LOG_LEVEL` | `info` |
/// | `format` | `LOG_FORMAT` | `text` |
/// | `channels` | `LOG_CHANNEL`, such as `daily,stderr`, with `stack` read from `LOG_STACK` | `stderr` |
/// | a channel's `level` | `LOG_DAILY_LEVEL`, `LOG_STDERR_LEVEL`, `LOG_STDOUT_LEVEL` | `level` |
/// | `path` | | `storage/logs` |
/// | `days` | `LOG_DAILY_DAYS` | `14` |
///
/// Every channel receives every line. A channel may have a level and format of its own:
///
/// ```
/// use laravel::config::logging::{LogChannel, LogFormat, Logging};
///
/// fn logging(logging: &mut Logging) {
///     logging.channels = vec![
///         LogChannel::stderr(),
///         LogChannel::daily().level("warn").format(LogFormat::Json),
///     ];
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Logging {
    /// What's logged, unless a channel says otherwise: a level such as
    /// `debug`, or a filter such as `info,my_app=debug`, in
    /// [`tracing`'s syntax](tracing_subscriber::EnvFilter).
    #[env("RUST_LOG", "LOG_LEVEL")]
    pub level: LogLevel,
    /// How lines are written, unless a channel says otherwise.
    #[env("LOG_FORMAT")]
    pub format: LogFormat,
    /// Where lines are written. Every channel gets every line.
    #[env(with = channels_from_env, default = default_channels())]
    pub channels: Vec<LogChannel>,
    /// Where the `daily` channel keeps its files, in the application's
    /// [base path](super::app::App::base_path) unless absolute.
    #[section(default = "storage/logs")]
    pub path: PathBuf,
    /// How many days of files the `daily` channel keeps, or `0` to keep every day's.
    #[env("LOG_DAILY_DAYS", default = 14)]
    pub days: usize,
}

/// The channels `LOG_CHANNEL` lists, each with the level its own variable gives it. `stack` stands for
/// the channels `LOG_STACK` lists.
#[expect(
    clippy::unnecessary_wraps,
    reason = "`#[env(with = ..)]` takes a function that returns an `Option`"
)]
fn channels_from_env(env: &Env) -> Option<Vec<LogChannel>> {
    let channels = match env.get::<Names>("LOG_CHANNEL") {
        Some(Names(names)) => names
            .into_iter()
            .flat_map(|name| match name {
                Name::Channel(channel) => vec![channel],
                Name::Stack => env
                    .get::<Stack>("LOG_STACK")
                    .map_or_else(default_channels, |stack| stack.0),
                Name::Nightwatch => Vec::new(),
            })
            .collect(),
        None => default_channels(),
    };

    Some(
        channels
            .into_iter()
            .map(|channel| channel.with_env_level(env))
            .collect(),
    )
}

fn default_channels() -> Vec<LogChannel> {
    vec![LogChannel::stderr()]
}

impl Logging {
    pub(crate) fn duplicate_destination(&self) -> Option<Destination> {
        self.channels.iter().enumerate().find_map(|(index, channel)| {
            self.channels[..index]
                .iter()
                .any(|earlier| earlier.destination == channel.destination)
                .then_some(channel.destination)
        })
    }
}

/// What's logged: a level, or a filter of levels per module. Parsing checks
/// the value, so a typo stops the application instead of silencing the logs.
///
/// Besides `tracing`'s levels, `notice` is `info`, `warning` is `warn`, and
/// `critical`, `alert`, and `emergency` are `error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLevel(String);

impl LogLevel {
    /// Returns the level or filter, as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn filter(&self) -> EnvFilter {
        EnvFilter::new(&self.0)
    }
}

impl Default for LogLevel {
    fn default() -> Self {
        Self("info".to_owned())
    }
}

/// Each directive without a `=` must be a level. `tracing` would read a typo such as
/// `verbose` as the name of a module, and log nothing else.
impl FromStr for LogLevel {
    type Err = InvalidLogLevel;

    fn from_str(filter: &str) -> Result<Self, Self::Err> {
        const LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "off"];

        // `tracing` reads spaces around a comma as part of a module's name, which matches nothing...
        let directives = filter
            .split(',')
            .map(str::trim)
            .filter(|directive| !directive.is_empty())
            .map(|directive| match directive.rsplit_once('=') {
                Some((target, level)) => Ok(format!("{target}={}", level_name(level))),
                None => {
                    let level = level_name(directive);
                    if LEVELS.iter().any(|known| known.eq_ignore_ascii_case(level)) {
                        Ok(level.to_owned())
                    } else {
                        Err(InvalidLogLevel(format!(
                            "`{directive}` isn't one of: {}, or a filter such as `info,my_app=debug`",
                            LEVELS.join(", ")
                        )))
                    }
                }
            });
        let filter = directives.collect::<Result<Vec<_>, _>>()?.join(",");

        EnvFilter::try_new(&filter).map_err(|error| InvalidLogLevel(error.to_string()))?;

        Ok(Self(filter))
    }
}

/// Syslog level names, such as `notice` and `critical`, as their closest `tracing` level.
fn level_name(level: &str) -> &str {
    match level.to_ascii_lowercase().as_str() {
        "notice" => "info",
        "warning" => "warn",
        "critical" | "alert" | "emergency" => "error",
        _ => level,
    }
}

/// A log level that isn't a level, or a filter that doesn't parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidLogLevel(String);

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How each log line is written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LogFormat {
    /// One readable line per event, for people.
    #[default]
    Text,
    /// One JSON object per line, for log aggregators.
    Json,
}

impl FromStr for LogFormat {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            _ => Err(UnknownValue::new(value, "text, json")),
        }
    }
}

/// A destination for log lines, with its own level and format when they
/// differ from the defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct LogChannel {
    /// Where the channel writes.
    pub destination: Destination,
    /// The channel's level, or `None` to use [`Logging::level`].
    pub level: Option<LogLevel>,
    /// The channel's format, or `None` to use [`Logging::format`].
    pub format: Option<LogFormat>,
}

/// Where a channel writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// Standard error, where process managers and containers collect logs.
    Stderr,
    /// Standard output.
    Stdout,
    /// A file per day, in [`Logging::path`], keeping [`Logging::days`] of them.
    Daily,
}

impl Destination {
    /// Returns the destination's name, as `LOG_CHANNEL` lists it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stderr => "stderr",
            Self::Stdout => "stdout",
            Self::Daily => "daily",
        }
    }
}

impl LogChannel {
    /// Returns a channel that writes to standard error, where process managers and containers
    /// collect logs.
    pub const fn stderr() -> Self {
        Self::to(Destination::Stderr)
    }

    /// Returns a channel that writes to standard output.
    pub const fn stdout() -> Self {
        Self::to(Destination::Stdout)
    }

    /// Returns a channel that writes a file per day, in [`Logging::path`], keeping
    /// [`Logging::days`] of them.
    pub const fn daily() -> Self {
        Self::to(Destination::Daily)
    }

    fn with_env_level(mut self, env: &Env) -> Self {
        let key = format!("LOG_{}_LEVEL", self.destination.name().to_ascii_uppercase());
        self.level = env.get(&key).or(self.level);

        self
    }

    const fn to(destination: Destination) -> Self {
        Self {
            destination,
            level: None,
            format: None,
        }
    }

    /// Writes only lines at this level and above, or matching this filter,
    /// such as `warn`, instead of the default level.
    ///
    /// # Panics
    ///
    /// Panics when `level` isn't a level or filter. Config files run when the
    /// application starts, so this panic can't happen while serving requests.
    #[track_caller]
    pub fn level(mut self, level: &str) -> Self {
        match level.parse() {
            Ok(level) => self.level = Some(level),
            Err(error) => panic!("{error}"),
        }

        self
    }

    /// Writes lines in this format, instead of the default one.
    pub const fn format(mut self, format: LogFormat) -> Self {
        self.format = Some(format);

        self
    }
}

impl FromStr for LogChannel {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stderr" => Ok(Self::stderr()),
            "stdout" => Ok(Self::stdout()),
            "daily" => Ok(Self::daily()),
            _ => Err(UnknownValue::new(value, "stderr, stdout, daily")),
        }
    }
}

/// A name `LOG_CHANNEL` may list: a channel, or one of the names that Laravel Cloud sets.
enum Name {
    Channel(LogChannel),
    /// The channels `LOG_STACK` lists.
    Stack,
    /// No channel: Nightwatch receives logs through its own reporting.
    Nightwatch,
}

const NAMES: &str = "stderr, stdout, daily, stack, single, laravel-cloud-socket, nightwatch";

impl FromStr for Name {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stack" => Ok(Self::Stack),
            "nightwatch" => Ok(Self::Nightwatch),
            "single" => Ok(Self::Channel(LogChannel::daily())),
            // Laravel Cloud collects standard error...
            "laravel-cloud-socket" => Ok(Self::Channel(LogChannel::stderr())),
            _ => value
                .parse()
                .map(Self::Channel)
                .map_err(|_| UnknownValue::new(value, NAMES)),
        }
    }
}

struct Names(Vec<Name>);

impl FromStr for Names {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .split(',')
            .filter(|name| !name.trim().is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

/// The channels `LOG_STACK` lists, which may not list `stack` itself.
struct Stack(Vec<LogChannel>);

impl FromStr for Stack {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let Names(names) = value.parse()?;

        names
            .into_iter()
            .filter_map(|name| match name {
                Name::Channel(channel) => Some(Ok(channel)),
                Name::Nightwatch => None,
                Name::Stack => Some(Err(UnknownValue::new(
                    value,
                    "stderr, stdout, daily, single, laravel-cloud-socket, nightwatch",
                ))),
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_log_wins_over_log_level() {
        let env = Env::from_iter([("RUST_LOG", "debug"), ("LOG_LEVEL", "warn")]);

        assert_eq!(Logging::from_env(&env).level.as_str(), "debug");
    }

    #[test]
    fn words_that_arent_levels_are_invalid() {
        let env = Env::from_iter([("LOG_LEVEL", "verbose")]);
        Logging::from_env(&env);

        assert!(env.validate().is_err());
    }

    #[test]
    fn php_laravels_levels_are_their_closest_level() {
        for (level, closest) in [
            ("notice", "info"),
            ("WARNING", "warn"),
            ("critical", "error"),
            ("emergency", "error"),
        ] {
            assert_eq!(level.parse::<LogLevel>().unwrap().as_str(), closest);
        }
    }

    #[test]
    fn filters_may_have_spaces_around_their_commas() {
        for filter in ["info ,my_app=debug", "info, my_app=debug", " info , my_app=debug "] {
            assert_eq!(
                filter.parse::<LogLevel>().unwrap().as_str(),
                "info,my_app=debug",
                "{filter:?}"
            );
        }
    }

    #[test]
    fn levels_in_filters_are_levels_too() {
        assert_eq!(
            "warning,my_app=notice".parse::<LogLevel>().unwrap().as_str(),
            "warn,my_app=info"
        );
        assert!("info,verbose".parse::<LogLevel>().is_err());
    }

    #[test]
    fn filters_that_dont_parse_are_invalid() {
        assert!("info,my_app=loud".parse::<LogLevel>().is_err());
    }

    #[test]
    fn channels_are_listed() {
        let env = Env::from_iter([("LOG_CHANNEL", "daily, stderr,")]);

        assert_eq!(
            Logging::from_env(&env).channels,
            [LogChannel::daily(), LogChannel::stderr()]
        );
    }

    #[test]
    fn unknown_channels_are_invalid() {
        let env = Env::from_iter([("LOG_CHANNEL", "daily,slack")]);
        Logging::from_env(&env);

        assert!(env.validate().is_err());
    }

    #[test]
    fn laravel_clouds_names_are_channels() {
        let env = Env::from_iter([
            ("LOG_CHANNEL", "stack"),
            ("LOG_STACK", "laravel-cloud-socket,nightwatch"),
        ]);
        assert_eq!(Logging::from_env(&env).channels, [LogChannel::stderr()]);
        env.validate().unwrap();

        let env = Env::from_iter([("LOG_CHANNEL", "single,nightwatch")]);
        assert_eq!(Logging::from_env(&env).channels, [LogChannel::daily()]);

        let env = Env::from_iter([("LOG_CHANNEL", "stack")]);
        assert_eq!(
            Logging::from_env(&env).channels,
            [LogChannel::stderr()],
            "an unset stack is the default"
        );
    }

    #[test]
    fn a_stack_listing_unknown_channels_or_itself_is_invalid() {
        for stack in ["daily,slack", "stderr,stack"] {
            let env = Env::from_iter([("LOG_CHANNEL", "stack"), ("LOG_STACK", stack)]);
            Logging::from_env(&env);

            assert!(env.validate().is_err(), "{stack}");
        }
    }

    #[test]
    fn channels_read_levels_of_their_own() {
        let env = Env::from_iter([
            ("LOG_CHANNEL", "stderr,daily"),
            ("LOG_LEVEL", "debug"),
            ("LOG_DAILY_LEVEL", "warn"),
        ]);

        assert_eq!(
            Logging::from_env(&env).channels,
            [LogChannel::stderr(), LogChannel::daily().level("warn")]
        );
    }

    #[test]
    fn invalid_channel_levels_are_invalid() {
        let env = Env::from_iter([("LOG_STDERR_LEVEL", "loud")]);
        Logging::from_env(&env);

        assert!(env.validate().is_err());
    }
}
