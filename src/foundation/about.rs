use crate::console::ConsoleInternals as _;

use comfy_table::Cell;

use crate::config::Config;
use crate::config::filesystems::DiskConfig;
use crate::config::session;
use crate::console::theme::Tone;
use crate::console::{Console, clap};

/// Show the application's environment, drivers, and enabled features.
#[derive(clap::Parser)]
#[command(name = "about")]
pub(super) struct About {
    /// Print the information as JSON.
    #[arg(long)]
    json: bool,
    /// Only show this section, such as `drivers`.
    #[arg(long, value_name = "SECTION")]
    only: Option<String>,
}

#[crate::console::command]
impl About {
    async fn handle(self, console: &mut Console) -> crate::Result<()> {
        let config = crate::config();
        let mut sections = sections(&config);
        if let Some(only) = &self.only {
            let only = only.to_ascii_lowercase();
            sections.retain(|section| section.name.eq_ignore_ascii_case(&only));
            if sections.is_empty() {
                return Err(crate::error::fail(format!(
                    "there is no `{only}` section; choose environment, drivers, or features"
                )));
            }
        }

        if self.json {
            let json: serde_json::Map<String, serde_json::Value> = sections
                .iter()
                .map(|section| {
                    let entries = section
                        .entries
                        .iter()
                        .map(|entry| (entry.key.to_lowercase().replace(' ', "_"), entry.value.clone().into()))
                        .collect::<serde_json::Map<_, _>>();
                    (section.name.to_lowercase(), entries.into())
                })
                .collect();
            console.line(serde_json::to_string_pretty(&json)?);
            return Ok(());
        }

        let colors = console.stdout_colors();
        for (index, section) in sections.into_iter().enumerate() {
            if index > 0 {
                console.new_line();
            }
            console.listing(
                vec![section.name, ""],
                section.entries.into_iter().map(|entry| {
                    let value = Cell::new(entry.value);
                    vec![
                        Cell::new(entry.key),
                        match entry.tone {
                            Some(tone) => value.fg(tone.table(colors)),
                            None => value,
                        },
                    ]
                }),
            );
        }
        Ok(())
    }
}

struct Section {
    name: &'static str,
    entries: Vec<Entry>,
}

struct Entry {
    key: &'static str,
    value: String,
    tone: Option<Tone>,
}

fn entry(key: &'static str, value: impl Into<String>) -> Entry {
    Entry {
        key,
        value: value.into(),
        tone: None,
    }
}

fn sections(config: &Config) -> Vec<Section> {
    let app = &config.app;
    let mut debug = entry("Debug mode", if app.debug { "enabled" } else { "off" });
    if app.debug && app.env.is_production() {
        debug.tone = Some(Tone::Error);
    }
    let mut key = entry("Encryption key", if app.key.is_some() { "set" } else { "missing" });
    if app.key.is_none() {
        key.tone = Some(Tone::Warning);
    }

    let environment = Section {
        name: "Environment",
        entries: vec![
            entry("Application name", app.name.clone()),
            entry("Laravel version", crate::VERSION),
            entry("Environment", app.env.to_string()),
            debug,
            entry("URL", app.url.clone()),
            entry("Base path", app.base_path.display().to_string()),
            key,
        ],
    };

    let mut drivers = vec![
        entry("Broadcasting", config.broadcasting.default.clone()),
        entry(
            "Cache",
            config
                .cache
                .stores
                .get(&config.cache.default)
                .map_or_else(|| config.cache.default.clone(), |store| store.driver().to_owned()),
        ),
    ];
    #[cfg(feature = "database")]
    drivers.push(entry("Database", database_driver(config)));
    drivers.extend([
        entry(
            "Filesystem",
            config.filesystems.disks.get(&config.filesystems.default).map_or_else(
                || config.filesystems.default.clone(),
                |disk| disk_driver(disk).to_owned(),
            ),
        ),
        entry(
            "Logs",
            config
                .logging
                .channels
                .iter()
                .map(|channel| channel.destination.name())
                .collect::<Vec<_>>()
                .join(", "),
        ),
        entry(
            "Mail",
            config
                .mail
                .mailers
                .get(&config.mail.default)
                .map_or_else(|| config.mail.default.clone(), |mailer| mailer.driver().to_owned()),
        ),
        entry(
            "Queue",
            config
                .queue
                .connections
                .get(&config.queue.default)
                .map_or_else(|| config.queue.default.clone(), |queue| queue.driver().to_owned()),
        ),
        entry("Session", session_driver(&config.session.driver)),
    ]);

    let features = Section {
        name: "Features",
        entries: features()
            .into_iter()
            .map(|(name, enabled)| {
                let mut entry = entry(name, if enabled { "enabled" } else { "off" });
                if enabled {
                    entry.tone = Some(Tone::Success);
                } else {
                    entry.tone = Some(Tone::Muted);
                }
                entry
            })
            .collect(),
    };

    vec![
        environment,
        Section {
            name: "Drivers",
            entries: drivers,
        },
        features,
    ]
}

/// The driver of the default database connection, from its URL's scheme or its typed options.
#[cfg(feature = "database")]
fn database_driver(config: &Config) -> String {
    use crate::config::database::Source;

    let database = &config.database;
    let Some(connection) = database.connections.get(&database.default) else {
        return database.default.clone();
    };
    match &connection.source {
        Source::Url(url) => match url.split_once(':').map(|(scheme, _)| scheme) {
            Some("postgresql") => "postgres".to_owned(),
            Some(scheme) => scheme.to_owned(),
            None => database.default.clone(),
        },
        #[cfg(feature = "database-sqlite")]
        Source::Sqlite(_) => "sqlite".to_owned(),
        #[cfg(feature = "database-postgres")]
        Source::Postgres(_) => "postgres".to_owned(),
        #[cfg(feature = "database-mysql")]
        Source::MySql(_) => "mysql".to_owned(),
        #[cfg(feature = "database-mysql")]
        Source::MariaDb(_) => "mariadb".to_owned(),
        #[allow(unreachable_patterns, reason = "`Source` is non-exhaustive")]
        _ => database.default.clone(),
    }
}

const fn disk_driver(disk: &DiskConfig) -> &'static str {
    match disk {
        DiskConfig::Local(_) => "local",
        DiskConfig::S3(_) => "s3",
        DiskConfig::LaravelCloud(_) => "laravel-cloud",
        DiskConfig::ReadThrough(_) => "read-through",
    }
}

fn session_driver(driver: &session::Driver) -> &str {
    match driver {
        session::Driver::File => "file",
        session::Driver::Database => "database",
        session::Driver::Redis => "redis",
        session::Driver::Cookie => "cookie",
        session::Driver::Memory => "memory",
        session::Driver::Custom(name) => name,
    }
}

/// The framework's Cargo features, and whether the application compiled each one in.
const fn features() -> [(&'static str, bool); 12] {
    [
        ("database-sqlite", cfg!(feature = "database-sqlite")),
        ("database-postgres", cfg!(feature = "database-postgres")),
        ("database-mysql", cfg!(feature = "database-mysql")),
        ("redis", cfg!(feature = "redis")),
        ("inertia", cfg!(feature = "inertia")),
        ("minijinja", cfg!(feature = "minijinja")),
        ("reverb", cfg!(feature = "reverb")),
        ("search", cfg!(feature = "search")),
        ("s3", cfg!(feature = "s3")),
        ("sqs", cfg!(feature = "sqs")),
        ("ses", cfg!(feature = "ses")),
        ("opentelemetry", cfg!(feature = "opentelemetry")),
    ]
}
