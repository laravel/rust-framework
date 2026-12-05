use std::io::IsTerminal;

use crate::config::Config;
use crate::config::broadcasting::ConnectionConfig as BroadcastConnection;
use crate::config::features::Store as FeatureStore;
use crate::config::filesystems::DiskConfig;
use crate::config::logging::LogFormat;
use crate::config::session::Driver as SessionDriver;
use crate::config::sms::SenderConfig as SmsSender;
use crate::console::ConsoleInternals as _;
use crate::console::color::Colors;
use crate::console::markup::clean;
use crate::console::theme::Tone;
use crate::console::{Console, clap};

use super::Application;

/// Display basic information about your application.
#[derive(clap::Parser)]
#[command(name = "about")]
pub(super) struct About {
    /// The sections to display, separated by commas.
    #[arg(long, value_name = "SECTIONS", value_delimiter = ',')]
    only: Option<Vec<String>>,
    /// Output the information as JSON.
    #[arg(long)]
    json: bool,
}

#[crate::console::command]
impl About {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<u8> {
        let sections = collect_sections(app.config());
        let selected = match filter_sections(&sections, self.only.as_deref()) {
            Ok(selected) => selected,
            Err(message) => return Ok(console.usage_error("about", message)),
        };

        if self.json {
            console.line(serde_json::to_string(&to_json(&selected))?);
            return Ok(0);
        }

        render_text(&selected, console);
        Ok(0)
    }
}

struct AboutSection {
    key: &'static str,
    title: &'static str,
    entries: Vec<AboutEntry>,
}

struct AboutEntry {
    key: &'static str,
    label: &'static str,
    value: EntryValue,
}

enum EntryValue {
    Text(String),
    Bool { enabled: bool, enabled_tone: Tone },
}

impl EntryValue {
    fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    const fn bool(enabled: bool, enabled_tone: Tone) -> Self {
        Self::Bool { enabled, enabled_tone }
    }

    fn display(&self, colors: Colors) -> (String, usize) {
        match self {
            Self::Text(text) => {
                let sanitized = sanitize_inline(text);
                let width = console::measure_text_width(&sanitized);
                (sanitized, width)
            }
            Self::Bool { enabled, enabled_tone } => {
                let (label, tone) = if *enabled {
                    ("ENABLED", *enabled_tone)
                } else {
                    ("OFF", Tone::Muted)
                };
                (tone.paint(label, colors), label.len())
            }
        }
    }
}

fn collect_sections(config: &Config) -> Vec<AboutSection> {
    vec![
        environment_section(config),
        drivers_section(config),
        features_section(config),
    ]
}

fn environment_section(config: &Config) -> AboutSection {
    let entries = vec![
        AboutEntry {
            key: "application_name",
            label: "Application Name",
            value: EntryValue::text(&config.app.name),
        },
        AboutEntry {
            key: "laravel_version",
            label: "Laravel Version",
            value: EntryValue::text(crate::VERSION),
        },
        AboutEntry {
            key: "environment",
            label: "Environment",
            value: EntryValue::text(config.app.env.as_str()),
        },
        AboutEntry {
            key: "debug_mode",
            label: "Debug Mode",
            value: EntryValue::bool(config.app.debug, Tone::Warning),
        },
        AboutEntry {
            key: "url",
            label: "URL",
            value: EntryValue::text(&config.app.url),
        },
        AboutEntry {
            key: "timezone",
            label: "Timezone",
            value: EntryValue::text("UTC"),
        },
        AboutEntry {
            key: "cipher",
            label: "Cipher",
            value: EntryValue::text(config.app.cipher.to_string()),
        },
        AboutEntry {
            key: "base_path",
            label: "Base Path",
            value: EntryValue::text(config.app.base_path.display().to_string()),
        },
    ];

    AboutSection {
        key: "environment",
        title: "Environment",
        entries,
    }
}

fn drivers_section(config: &Config) -> AboutSection {
    let mut entries = vec![
        AboutEntry {
            key: "broadcasting",
            label: "Broadcasting",
            value: EntryValue::text(broadcasting_driver(config)),
        },
        AboutEntry {
            key: "cache",
            label: "Cache",
            value: EntryValue::text(cache_driver(config)),
        },
    ];

    #[cfg(feature = "database")]
    entries.push(AboutEntry {
        key: "database",
        label: "Database",
        value: EntryValue::text(database_driver(&config.database)),
    });

    entries.extend([
        AboutEntry {
            key: "feature_flags",
            label: "Feature Flags",
            value: EntryValue::text(feature_flags_driver(config)),
        },
        AboutEntry {
            key: "filesystem",
            label: "Filesystem",
            value: EntryValue::text(filesystem_driver(config)),
        },
        AboutEntry {
            key: "hashing",
            label: "Hashing",
            value: EntryValue::text(format!("bcrypt ({} rounds)", config.hashing.rounds)),
        },
        AboutEntry {
            key: "logs",
            label: "Logs",
            value: EntryValue::text(logs_driver(config)),
        },
        AboutEntry {
            key: "mail",
            label: "Mail",
            value: EntryValue::text(mail_driver(config)),
        },
        AboutEntry {
            key: "queue",
            label: "Queue",
            value: EntryValue::text(queue_driver(config)),
        },
    ]);

    #[cfg(feature = "search")]
    entries.push(AboutEntry {
        key: "search",
        label: "Search",
        value: EntryValue::text(search_driver(config)),
    });

    entries.extend([
        AboutEntry {
            key: "session",
            label: "Session",
            value: EntryValue::text(session_driver(config)),
        },
        AboutEntry {
            key: "sms",
            label: "SMS",
            value: EntryValue::text(sms_driver(config)),
        },
        AboutEntry {
            key: "workflow",
            label: "Workflow",
            value: EntryValue::text(workflow_driver(config)),
        },
    ]);

    AboutSection {
        key: "drivers",
        title: "Drivers",
        entries,
    }
}

fn features_section(config: &Config) -> AboutSection {
    #[cfg(not(any(feature = "inertia", feature = "opentelemetry")))]
    let _ = config;

    let mut entries = vec![AboutEntry {
        key: "inertia",
        label: "Inertia",
        value: EntryValue::bool(cfg!(feature = "inertia"), Tone::Success),
    }];

    #[cfg(feature = "inertia")]
    entries.push(AboutEntry {
        key: "inertia_ssr",
        label: "Inertia SSR",
        value: EntryValue::bool(config.inertia.ssr, Tone::Success),
    });

    #[cfg(feature = "opentelemetry")]
    let otel_enabled = config.opentelemetry.endpoint.is_some();
    #[cfg(not(feature = "opentelemetry"))]
    let otel_enabled = false;

    entries.extend([
        AboutEntry {
            key: "minijinja",
            label: "MiniJinja",
            value: EntryValue::bool(cfg!(feature = "minijinja"), Tone::Success),
        },
        AboutEntry {
            key: "opentelemetry",
            label: "OpenTelemetry",
            value: EntryValue::bool(otel_enabled, Tone::Success),
        },
        AboutEntry {
            key: "redis",
            label: "Redis",
            value: EntryValue::bool(cfg!(feature = "redis"), Tone::Success),
        },
        AboutEntry {
            key: "reverb",
            label: "Reverb",
            value: EntryValue::bool(cfg!(feature = "reverb"), Tone::Success),
        },
        AboutEntry {
            key: "s3",
            label: "S3",
            value: EntryValue::bool(cfg!(feature = "s3"), Tone::Success),
        },
        AboutEntry {
            key: "search",
            label: "Search",
            value: EntryValue::bool(cfg!(feature = "search"), Tone::Success),
        },
        AboutEntry {
            key: "ses",
            label: "SES",
            value: EntryValue::bool(cfg!(feature = "ses"), Tone::Success),
        },
        AboutEntry {
            key: "sqs",
            label: "SQS",
            value: EntryValue::bool(cfg!(feature = "sqs"), Tone::Success),
        },
    ]);

    AboutSection {
        key: "features",
        title: "Features",
        entries,
    }
}

fn broadcasting_driver(config: &Config) -> String {
    let driver = config
        .broadcasting
        .connections
        .get(&config.broadcasting.default)
        .and_then(|connection| match connection {
            BroadcastConnection::Reverb(_) => Some("reverb"),
            BroadcastConnection::Log => Some("log"),
            BroadcastConnection::Discard => Some("discard"),
            _ => None,
        });

    format_named_driver(&config.broadcasting.default, driver)
}

fn cache_driver(config: &Config) -> String {
    let driver = config
        .cache
        .stores
        .get(&config.cache.default)
        .map(crate::config::cache::StoreConfig::driver);

    format_named_driver(&config.cache.default, driver)
}

#[cfg(feature = "database")]
fn database_driver(database: &crate::config::database::Database) -> String {
    use crate::config::database::Source;

    let driver = database
        .connections
        .get(&database.default)
        .and_then(|connection| match &connection.source {
            Source::Url(url) => database_scheme_driver(url),
            #[cfg(feature = "database-sqlite")]
            Source::Sqlite(_) => Some("sqlite"),
            #[cfg(feature = "database-postgres")]
            Source::Postgres(_) => Some("postgres"),
            #[cfg(feature = "database-mysql")]
            Source::MySql(_) => Some("mysql"),
            #[cfg(feature = "database-mysql")]
            Source::MariaDb(_) => Some("mariadb"),
            _ => None,
        });

    format_named_driver(&database.default, driver)
}

#[cfg(feature = "database")]
fn database_scheme_driver(url: &str) -> Option<&'static str> {
    let scheme = url.split_once(':')?.0;
    match scheme.to_ascii_lowercase().as_str() {
        "sqlite" => Some("sqlite"),
        "postgres" | "postgresql" => Some("postgres"),
        "mysql" => Some("mysql"),
        "mariadb" => Some("mariadb"),
        _ => None,
    }
}

fn feature_flags_driver(config: &Config) -> String {
    match &config.features.store {
        FeatureStore::Memory => "memory".to_owned(),
        FeatureStore::Database => "database".to_owned(),
        FeatureStore::Custom(name) => name.clone(),
    }
}

fn filesystem_driver(config: &Config) -> String {
    let driver = config
        .filesystems
        .disks
        .get(&config.filesystems.default)
        .map(|disk| match disk {
            DiskConfig::Local(_) => "local",
            DiskConfig::S3(_) => "s3",
            DiskConfig::LaravelCloud(_) => "laravel-cloud",
            DiskConfig::ReadThrough(_) => "read-through",
        });

    format_named_driver(&config.filesystems.default, driver)
}

fn logs_driver(config: &Config) -> String {
    let channels = if config.logging.channels.is_empty() {
        "none".to_owned()
    } else {
        config
            .logging
            .channels
            .iter()
            .map(|channel| channel.destination.name())
            .collect::<Vec<_>>()
            .join(", ")
    };

    match config.logging.format {
        LogFormat::Text => format!("{channels} ({})", config.logging.level),
        LogFormat::Json => format!("{channels} ({}, json)", config.logging.level),
    }
}

fn mail_driver(config: &Config) -> String {
    let driver = config
        .mail
        .mailers
        .get(&config.mail.default)
        .map(crate::config::mail::MailerConfig::driver);

    format_named_driver(&config.mail.default, driver)
}

fn queue_driver(config: &Config) -> String {
    let driver = config
        .queue
        .connections
        .get(&config.queue.default)
        .map(crate::config::queue::ConnectionConfig::driver);

    format_named_driver(&config.queue.default, driver)
}

#[cfg(feature = "search")]
fn search_driver(config: &Config) -> String {
    config
        .get::<crate::config::search::Search>()
        .map_or("database", |search| search.engine.driver())
        .to_owned()
}

fn session_driver(config: &Config) -> String {
    match &config.session.driver {
        SessionDriver::File => "file".to_owned(),
        SessionDriver::Database => "database".to_owned(),
        SessionDriver::Redis => "redis".to_owned(),
        SessionDriver::Cookie => "cookie".to_owned(),
        SessionDriver::Memory => "memory".to_owned(),
        SessionDriver::Custom(name) => name.clone(),
    }
}

fn sms_driver(config: &Config) -> String {
    let driver = config
        .sms
        .senders
        .get(&config.sms.default)
        .and_then(|sender| match sender {
            SmsSender::Telnyx(_) => Some("telnyx"),
            SmsSender::Log => Some("log"),
            _ => None,
        });

    format_named_driver(&config.sms.default, driver)
}

fn workflow_driver(config: &Config) -> String {
    let driver = config
        .workflow
        .stores
        .get(&config.workflow.default)
        .map(crate::config::workflow::StoreConfig::driver);

    format_named_driver(&config.workflow.default, driver)
}

fn format_named_driver(name: &str, driver: Option<&str>) -> String {
    match driver {
        Some(driver) if !driver.is_empty() && !driver.eq_ignore_ascii_case(name) => {
            format!("{name} ({driver})")
        }
        _ => name.to_owned(),
    }
}

fn filter_sections<'a>(sections: &'a [AboutSection], only: Option<&[String]>) -> Result<Vec<&'a AboutSection>, String> {
    let Some(requested) = only else {
        return Ok(sections.iter().collect());
    };

    let available = sections
        .iter()
        .map(|section| section.key)
        .collect::<Vec<_>>()
        .join(", ");

    let mut normalized = Vec::new();
    for raw in requested {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if !sections.iter().any(|section| section.key == lower) {
            return Err(format!("unknown section `{trimmed}`; available sections: {available}"));
        }
        normalized.push(lower);
    }

    if normalized.is_empty() {
        return Err(format!(
            "`--only` requires at least one section; available sections: {available}"
        ));
    }

    Ok(sections
        .iter()
        .filter(|section| normalized.iter().any(|name| name == section.key))
        .collect())
}

fn to_json(sections: &[&AboutSection]) -> serde_json::Value {
    let mut root = serde_json::Map::with_capacity(sections.len());
    for section in sections {
        let mut entries = serde_json::Map::with_capacity(section.entries.len());
        for entry in &section.entries {
            let value = match &entry.value {
                EntryValue::Text(text) => serde_json::Value::String(text.clone()),
                EntryValue::Bool { enabled, .. } => serde_json::Value::Bool(*enabled),
            };
            entries.insert(entry.key.to_owned(), value);
        }
        root.insert(section.key.to_owned(), serde_json::Value::Object(entries));
    }
    serde_json::Value::Object(root)
}

fn render_text(sections: &[&AboutSection], console: &mut Console) {
    let colors = console.stdout_colors();
    let width = output_width(console);

    for (index, section) in sections.iter().enumerate() {
        if index > 0 {
            console.new_line();
        }
        console.line(Tone::Accent.paint(section.title, colors));
        for entry in &section.entries {
            console.line(format_row(entry.label, &entry.value, width, colors));
        }
    }
}

fn format_row(label: &str, value: &EntryValue, width: usize, colors: Colors) -> String {
    let (rendered_value, value_width) = value.display(colors);
    let label_width = console::measure_text_width(label);
    let dots_len = width.saturating_sub(label_width + value_width + 2).max(3);
    let dots = Tone::Muted.paint(".".repeat(dots_len), colors);
    format!("{label} {dots} {rendered_value}")
}

fn output_width(console: &Console) -> usize {
    const DEFAULT_WIDTH: usize = 80;
    const MIN_WIDTH: usize = 40;
    const MAX_WIDTH: usize = 120;

    if !console.is_captured() && std::io::stdout().is_terminal() {
        let columns = usize::from(console::Term::stdout().size().1);
        if columns > 0 {
            return columns.clamp(MIN_WIDTH, MAX_WIDTH);
        }
    }
    DEFAULT_WIDTH
}

fn sanitize_inline(text: &str) -> String {
    clean(text)
        .chars()
        .map(|ch| if matches!(ch, '\n' | '\r' | '\t') { ' ' } else { ch })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_driver_omits_redundant_parenthetical_case_insensitively() {
        assert_eq!(format_named_driver("sqlite", Some("sqlite")), "sqlite");
        assert_eq!(format_named_driver("SQLite", Some("sqlite")), "SQLite");
        assert_eq!(format_named_driver("main", Some("postgres")), "main (postgres)");
        assert_eq!(format_named_driver("custom", None), "custom");
        assert_eq!(format_named_driver("custom", Some("")), "custom");
    }

    #[cfg(feature = "database")]
    #[test]
    fn database_scheme_extracts_driver_without_leaking_credentials() {
        assert_eq!(
            database_scheme_driver("postgres://admin:supersecret@db.internal:5432/prod"),
            Some("postgres")
        );
        assert_eq!(
            database_scheme_driver("postgresql://user:pass@localhost/app"),
            Some("postgres")
        );
        assert_eq!(database_scheme_driver("sqlite::memory:"), Some("sqlite"));
        assert_eq!(
            database_scheme_driver("mysql://root:hunter2@127.0.0.1/app"),
            Some("mysql")
        );
        assert_eq!(
            database_scheme_driver("mariadb://root:hunter2@127.0.0.1/app"),
            Some("mariadb")
        );
        assert_eq!(database_scheme_driver("unknown://secret:pass@host/db"), None);
        assert_eq!(database_scheme_driver("not-a-url"), None);
    }

    #[test]
    fn format_row_aligns_to_width_and_keeps_minimum_dots() {
        let row = format_row("Application Name", &EntryValue::text("Laravel"), 80, Colors::Plain);
        assert_eq!(row.len(), 80);
        assert!(row.starts_with("Application Name "));
        assert!(row.ends_with(" Laravel"));

        let long = format_row(
            "Base Path",
            &EntryValue::text("/a/very/long/path/that/exceeds/the/configured/terminal/width/easily"),
            40,
            Colors::Plain,
        );
        assert!(long.contains(" ... "), "{long}");
    }

    #[test]
    fn format_row_paints_ansi_when_color_enabled_and_strips_control_sequences() {
        let styled = format_row("Debug Mode", &EntryValue::bool(true, Tone::Warning), 40, Colors::Ansi);
        assert!(styled.contains('\x1b'));
        assert!(styled.contains("ENABLED"));

        let plain = format_row("Debug Mode", &EntryValue::bool(false, Tone::Warning), 40, Colors::Plain);
        assert!(!plain.contains('\x1b'));
        assert!(plain.ends_with(" OFF"));

        let sanitized = sanitize_inline("My\x1b[31mApp\nName\tHere");
        assert_eq!(sanitized, "MyApp Name Here");
    }
}
