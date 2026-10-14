//! The `logging` configuration section.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use tracing_subscriber::EnvFilter;

use super::{Env, UnknownValue};

/// Logging.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `level` | `RUST_LOG`, or else `LOG_LEVEL` | `info` |
/// | `format` | `LOG_FORMAT` | `text` |
/// | `channels` | `LOG_CHANNEL`, such as `daily,stderr` | `stderr` |
/// | a channel's `level` | `LOG_DAILY_LEVEL`, `LOG_STDERR_LEVEL`, `LOG_STDOUT_LEVEL` | `level` |
/// | `path` | | `storage/logs` |
/// | `days` | `LOG_DAILY_DAYS` | `14` |
///
/// Lines are written to every channel. A channel
/// may have a level and format of its own:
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Logging {
    /// What's logged, unless a channel says otherwise: a level such as
    /// `debug`, or a filter such as `info,my_app=debug`, in
    /// [`tracing`'s syntax](tracing_subscriber::EnvFilter).
    pub level: LogLevel,
    /// How lines are written, unless a channel says otherwise.
    pub format: LogFormat,
    /// Where lines are written: every channel gets them.
    pub channels: Vec<LogChannel>,
    /// Where the `daily` channel keeps its files, in the application's
    /// [base path](super::App::base_path) unless absolute.
    pub path: PathBuf,
    /// How many days of files the `daily` channel keeps, or `0` to keep every day's.
    pub days: usize,
}

impl Default for Logging {
    fn default() -> Self {
        Self {
            level: LogLevel::default(),
            format: LogFormat::default(),
            channels: vec![LogChannel::stderr()],
            path: PathBuf::from("storage/logs"),
            days: 14,
        }
    }
}

impl Logging {
    /// Read the section from the environment, over its defaults. `RUST_LOG`,
    /// which Rust developers reach for first, wins over `LOG_LEVEL`. Each
    /// channel may have a level of its own, such as `LOG_DAILY_LEVEL`.
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();

        Self {
            level: env
                .get("RUST_LOG")
                .or_else(|| env.get("LOG_LEVEL"))
                .unwrap_or(default.level),
            format: env.get("LOG_FORMAT").unwrap_or(default.format),
            channels: env
                .get::<Channels>("LOG_CHANNEL")
                .map_or(default.channels, |channels| channels.0)
                .into_iter()
                .map(|channel| channel.with_env_level(env))
                .collect(),
            days: env.get("LOG_DAILY_DAYS").unwrap_or(default.days),
            ..default
        }
    }

    /// A destination two channels write to, if there is one: each may have
    /// one channel, since every line at both channels' levels would be
    /// written twice.
    pub(crate) fn duplicate_destination(&self) -> Option<Destination> {
        self.channels.iter().enumerate().find_map(|(index, channel)| {
            self.channels[..index]
                .iter()
                .any(|earlier| earlier.destination == channel.destination)
                .then_some(channel.destination)
        })
    }
}

/// What's logged: a level, or a filter of levels per module, checked when
/// it's read, so a typo stops the application instead of silencing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLevel(String);

impl LogLevel {
    /// The filter, as written.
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

/// A single word must be a level: `tracing` would read a typo such as
/// `verbose` as the name of a module, and quietly log nothing else.
impl FromStr for LogLevel {
    type Err = InvalidLogLevel;

    fn from_str(filter: &str) -> Result<Self, Self::Err> {
        const LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "off"];

        // `tracing` reads spaces around a comma as part of a module's name, which matches nothing...
        let filter = filter.split(',').map(str::trim).collect::<Vec<_>>().join(",");

        // Map conventional severity names to the levels supported by `tracing`...
        let filter = match filter.to_ascii_lowercase().as_str() {
            "notice" => "info",
            "warning" => "warn",
            "critical" | "alert" | "emergency" => "error",
            _ => &filter,
        };

        let is_level = LEVELS.iter().any(|level| level.eq_ignore_ascii_case(filter));
        let is_filter = filter.contains(['=', ',']);

        if !is_level && !is_filter {
            return Err(InvalidLogLevel(format!(
                "`{filter}` isn't one of: {}, or a filter such as `info,my_app=debug`",
                LEVELS.join(", ")
            )));
        }

        EnvFilter::try_new(filter).map_err(|error| InvalidLogLevel(error.to_string()))?;

        Ok(Self(filter.to_owned()))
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

/// Somewhere log lines are written, with the level and format they're
/// written at there, when they differ from the defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct LogChannel {
    /// Where it writes.
    pub destination: Destination,
    /// Its level, when it differs from [`Logging::level`].
    pub level: Option<LogLevel>,
    /// Its format, when it differs from [`Logging::format`].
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
    /// Its name, as `LOG_CHANNEL` lists it.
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
    /// Standard error, where process managers and containers collect logs.
    pub const fn stderr() -> Self {
        Self::to(Destination::Stderr)
    }

    /// Standard output.
    pub const fn stdout() -> Self {
        Self::to(Destination::Stdout)
    }

    /// A file per day, in [`Logging::path`], keeping [`Logging::days`] of them.
    pub const fn daily() -> Self {
        Self::to(Destination::Daily)
    }

    /// The channel's level from the environment, such as `LOG_DAILY_LEVEL`,
    /// when it's set.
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

    /// Write only lines at this level and above, or matching this filter,
    /// such as `warn`, instead of the default level.
    ///
    /// # Panics
    ///
    /// Panics when it isn't a level or filter. Config files run when the
    /// application starts, so it never panics while serving.
    #[track_caller]
    pub fn level(mut self, level: &str) -> Self {
        match level.parse() {
            Ok(level) => self.level = Some(level),
            Err(error) => panic!("{error}"),
        }

        self
    }

    /// Write lines in this format, instead of the default one.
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

/// Channels as `LOG_CHANNEL` lists them: `daily,stderr`.
struct Channels(Vec<LogChannel>);

impl FromStr for Channels {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .split(',')
            .filter(|channel| !channel.trim().is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_may_have_one_channel_each() {
        let mut logging = Logging::default();
        assert_eq!(logging.duplicate_destination(), None);

        logging.channels = vec![
            LogChannel::stderr(),
            LogChannel::daily(),
            LogChannel::stderr().level("warn"),
        ];
        assert_eq!(logging.duplicate_destination(), Some(Destination::Stderr));
    }

    #[test]
    fn rust_log_wins_over_log_level() {
        let env = Env::from_iter([("RUST_LOG", "debug"), ("LOG_LEVEL", "warn")]);

        assert_eq!(Logging::from_env(&env).level.as_str(), "debug");
    }

    #[test]
    fn filters_per_module_are_levels_too() {
        assert!("info,my_app=debug".parse::<LogLevel>().is_ok());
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

    #[test]
    fn channels_have_levels_of_their_own() {
        let channel = LogChannel::daily().level("warn");

        assert_eq!(channel.level.as_ref().map(LogLevel::as_str), Some("warn"));
    }
}
