//! Configuration: typed sections read from the environment.
//!
//! Your application needs different settings on your machine and in production, such as the
//! memory cache locally and Redis on the server. [`Config`] holds every setting as a typed
//! field, one section per subsystem, so a misspelled setting doesn't compile. Read it anywhere
//! with [`config()`].
//!
//! Each section's `from_env` reads its variables from an [`Env`] over its [`Default`]. To
//! change a section in code, write a config file: a function marked
//! [`#[config::section]`](macro@section) that returns the section:
//!
//! ```
//! use laravel::config::session::{Driver, Session};
//! use laravel::config::{self, Env};
//!
//! #[config::section]
//! fn session(env: &Env) -> Session {
//!     Session {
//!         driver: env.get("SESSION_DRIVER").unwrap_or(Driver::File),
//!         ..Session::from_env(env)
//!     }
//! }
//! ```
//!
//! The application's own sections, such as the credentials of third-party services, are types
//! that derive [`Section`](derive@Section). Read them with [`Config::section`] or as a
//! [`struct@Section`] handler argument.
//!
//! A variable set to a value that doesn't parse keeps the field's default, and the application
//! refuses to start, listing every invalid variable. See the
//! [configuration guide](https://github.com/laravel/rust-framework/blob/1.x/docs/configuration.md).

use std::any::TypeId;

use indexmap::IndexMap;

pub mod app;
pub mod broadcasting;
pub mod cache;
pub mod cors;
#[cfg(feature = "database")]
pub mod database;
#[doc(hidden)]
pub mod dotenv;
mod driver_settings;
mod env;
pub mod features;
pub mod filesystems;
pub mod hashing;
#[cfg(feature = "inertia")]
pub mod inertia;
pub mod logging;
pub mod mail;
#[cfg(feature = "opentelemetry")]
pub mod opentelemetry;
pub mod queue;
pub mod redis;
#[doc(hidden)]
pub mod section;
pub mod server;
pub mod session;
pub mod slack;
pub mod sms;
pub mod social;
mod unknown_value;
pub mod workflow;

pub use self::driver_settings::DriverSettings;
use self::env::Problems;
pub use self::env::{Env, InvalidEnv};
pub use self::section::Section;
use self::section::Sections;
#[doc(hidden)]
pub use self::section::{__Builtin, __Minutes, __Registration, __Seconds, __configure, __split};

pub use self::unknown_value::UnknownValue;

/// Replaces one of the framework's sections, such as [`Cache`](cache::Cache), with what the
/// function returns. The function takes the [`Env`], or nothing:
///
/// ```
/// use laravel::config::cache::{Cache, StoreConfig};
/// use laravel::config::{self, Env};
///
/// #[config::section]
/// fn cache(env: &Env) -> Cache {
///     let mut cache = Cache::from_env(env);
///     cache.add_store("memory", StoreConfig::Memory);
///
///     cache
/// }
/// ```
///
/// The application discovers these functions in its `app` library crate, as it discovers
/// [derived sections](derive@Section), so you register nothing. Declare the function's module,
/// or Rust doesn't compile it. The functions run after providers' config defaults and before
/// `with_config` callbacks. Packages opt in with [`Config::discover`]. For a section of the
/// application's own, derive [`Section`](derive@Section). Returning a type that isn't one of the
/// framework's sections doesn't compile:
///
/// ```compile_fail
/// #[laravel::config::section]
/// fn services() -> String {
///     String::new()
/// }
/// ```
pub use laravel_rust_macros::config_section as section;

/// Derives a config section that reads its fields from the environment, over defaults declared
/// on them.
///
/// Each field names the variable it's read from with `#[env(..)]`, and its default with
/// `default = ..`. The derive writes the section's [`Default`] and its `from_env`, whose
/// documentation lists every variable:
///
/// ```
/// use laravel::config::{Env, Section};
/// use laravel::time::{ExactDuration, ToSpan};
///
/// #[derive(Clone, Section)]
/// pub struct Services {
///     /// Stripe's secret key: the application won't start without it.
///     #[env("STRIPE_KEY", required)]
///     pub stripe_key: String,
///     /// The domain Mailgun sends from, if any.
///     #[env("MAILGUN_DOMAIN")]
///     pub mailgun_domain: Option<String>,
///     /// How long to wait for a third-party API.
///     #[env("SERVICES_TIMEOUT", seconds, default = 10)]
///     pub timeout: ExactDuration,
///     /// Webhook sources to accept.
///     #[env("WEBHOOK_SOURCES", separator = ",", default = vec!["stripe".to_owned()])]
///     pub webhook_sources: Vec<String>,
/// }
///
/// let env = Env::from_iter([("STRIPE_KEY", "sk_test"), ("SERVICES_TIMEOUT", "30")]);
/// let services = Services::from_env(&env);
/// assert_eq!(services.timeout, 30.seconds());
/// assert_eq!(services.webhook_sources, ["stripe"]);
/// ```
///
/// | `#[env(..)]` option | Reads |
/// | --- | --- |
/// | `"NAME"`, `"NAME", "FALLBACK"` | The first variable that's set, parsed as the field's type, or the `Option`'s |
/// | `required` | One variable, which must be set. The application won't start without it |
/// | `seconds`, `minutes` | A whole number, as an [`ExactDuration`](crate::time::ExactDuration) or a [`Duration`](std::time::Duration) |
/// | `separator = ","` | A list of strings, each trimmed, leaving out empty items |
/// | `with = function` | Whatever `fn(&Env) -> Option<T>` returns, for values worked out from several variables |
/// | `default = ..` | The field's default, such as `8000`. A string literal converts into the field's type, as `"127.0.0.1"` does for a `String` |
///
/// A field without `#[env(..)]` keeps its default, which `#[section(default = ..)]` sets.
/// Fields without a default use their type's. The `Env` records invalid values and missing
/// required ones, and the application lists them when it refuses to start.
///
/// The application discovers the sections in its `app` library crate, so you register
/// nothing. It sets them from the environment after providers' config defaults and before the
/// application's config files. Packages opt in with [`Config::discover`]. Don't derive or
/// implement `Default` yourself, since the derive writes it. A misspelled option doesn't compile:
///
/// ```compile_fail
/// #[derive(laravel::config::Section)]
/// struct Invalid {
///     #[env("PORT", requird)]
///     port: u16,
/// }
/// ```
pub use laravel_rust_macros::Section;

/// Returns the application's configuration, from anywhere in the application.
///
/// ```no_run
/// let name = &laravel::config().app.name;
/// let lifetime = laravel::config().session.lifetime;
/// ```
///
/// Read the application's own sections with
/// [`section`](Config::section): `laravel::config().section::<Services>()`. `section` returns
/// the framework's sections too, so `section::<App>()` is the same as `.app`.
/// The configuration is shared, so getting it clones an `Arc`.
///
/// # Panics
///
/// Panics outside the application. While the application is being
/// configured, providers read the configuration as `app.config()`.
#[track_caller]
#[must_use]
pub fn config() -> std::sync::Arc<Config> {
    std::sync::Arc::clone(crate::context::Context::expect("laravel::config()").config())
}

/// The application's configuration: a field for each framework section, and the application's
/// own sections by type.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// The application: name, environment, URL and encryption key.
    pub app: app::App,
    /// Named broadcast connections and delivery queue routing.
    pub broadcasting: broadcasting::Broadcasting,
    /// Sessions.
    pub session: session::Session,
    /// Named cache stores.
    pub cache: cache::Cache,
    /// Named local, S3, and read-through disks.
    pub filesystems: filesystems::Filesystems,
    /// Named database connections.
    #[cfg(feature = "database")]
    pub database: database::Database,
    /// Cross-origin resource sharing, for the paths that allow it.
    pub cors: cors::Cors,
    /// Where feature flag values are stored.
    pub features: features::Features,
    /// Password hashing.
    pub hashing: hashing::Hashing,
    /// Inertia.
    #[cfg(feature = "inertia")]
    pub inertia: inertia::Inertia,
    /// Logging.
    pub logging: logging::Logging,
    /// Named mailers and the default sender.
    pub mail: mail::Mail,
    /// Exporting traces to OpenTelemetry.
    #[cfg(feature = "opentelemetry")]
    pub opentelemetry: opentelemetry::OpenTelemetry,
    /// Named queue connections.
    pub queue: queue::Queue,
    /// Named Redis connections.
    pub redis: redis::Redis,
    /// Serving the application: its address, and how it shuts down.
    pub server: server::Server,
    /// The Slack bot token and signing secret.
    pub slack: slack::Slack,
    /// Named SMS senders and the default `from` number.
    pub sms: sms::Sms,
    /// The OAuth clients for social login.
    pub social: social::Social,
    /// The stores that keep workflow runs.
    pub workflow: workflow::Workflow,
    /// The application's own sections, by type.
    sections: Sections,
    /// The environment problems of each derived section, until the section is replaced.
    section_problems: IndexMap<TypeId, Problems>,
}

impl Config {
    /// Reads every framework section from the environment, over its defaults.
    ///
    /// A field with an invalid value keeps its default, and `env` records
    /// the problem for [`Env::validate`].
    pub fn from_env(env: &Env) -> Self {
        Self {
            app: app::App::from_env(env),
            broadcasting: broadcasting::Broadcasting::from_env(env),
            session: session::Session::from_env(env),
            cache: cache::Cache::from_env(env),
            filesystems: filesystems::Filesystems::from_env(env),
            #[cfg(feature = "database")]
            database: database::Database::from_env(env),
            cors: cors::Cors::default(),
            features: features::Features::from_env(env),
            hashing: hashing::Hashing::from_env(env),
            #[cfg(feature = "inertia")]
            inertia: inertia::Inertia::from_env(env),
            logging: logging::Logging::from_env(env),
            mail: mail::Mail::from_env(env),
            #[cfg(feature = "opentelemetry")]
            opentelemetry: opentelemetry::OpenTelemetry::from_env(env),
            queue: queue::Queue::from_env(env),
            redis: redis::Redis::from_env(env),
            server: server::Server::from_env(env),
            slack: slack::Slack::from_env(env),
            sms: sms::Sms::from_env(env),
            social: social::Social::from_env(env),
            workflow: workflow::Workflow::from_env(env),
            sections: Sections::default(),
            section_problems: IndexMap::new(),
        }
    }

    /// Adds a section of the application's own, replacing any section of the same type, or
    /// replaces one of the framework's sections. Returns `self` to chain more sections.
    /// Sections that [derive `Section`](derive@Section) are set for you, so `set` is for a
    /// section built in code, such as from a provider's
    /// [`config`](crate::foundation::ServiceProvider::config) method:
    ///
    /// ```
    /// use laravel::config::{Config, Env};
    /// use laravel::foundation::ServiceProvider;
    ///
    /// pub struct Services {
    ///     pub stripe_key: String,
    ///     pub mailgun_domain: Option<String>,
    /// }
    ///
    /// pub struct ServicesProvider;
    ///
    /// impl ServiceProvider for ServicesProvider {
    ///     fn config(&self, config: &mut Config, env: &Env) {
    ///         config.set(Services {
    ///             stripe_key: env.require("STRIPE_KEY"),
    ///             mailgun_domain: env.get("MAILGUN_DOMAIN"),
    ///         });
    ///     }
    /// }
    /// ```
    ///
    /// Replacing a derived section drops the invalid and missing variables recorded when it was
    /// read, so they no longer stop the application from starting.
    pub fn set<T: Send + Sync + 'static>(&mut self, section: T) -> &mut Self {
        if let Some(builtin) = section::builtin_mut(self) {
            *builtin = section;
        } else {
            self.sections.insert(section);
            self.section_problems.shift_remove(&TypeId::of::<T>());
        }

        self
    }

    /// Sets a crate's [derived](derive@Section) sections from the environment.
    ///
    /// The application discovers its `app` crate automatically, after every provider's
    /// `config`. A package opts in from its provider's
    /// [`config`](crate::foundation::ServiceProvider::config) method, so the application's
    /// config files can still change what it sets:
    ///
    /// ```
    /// use laravel::config::{Config, Env};
    /// use laravel::foundation::ServiceProvider;
    ///
    /// struct InspireServiceProvider;
    ///
    /// impl ServiceProvider for InspireServiceProvider {
    ///     fn config(&self, config: &mut Config, env: &Env) {
    ///         config.discover(env!("CARGO_CRATE_NAME"), env);
    ///     }
    /// }
    /// ```
    pub fn discover(&mut self, crate_name: &str, env: &Env) -> &mut Self {
        section::discover(self, env, crate_name);

        self
    }

    #[doc(hidden)]
    pub fn validate_env(&self, env: &Env) -> Result<(), InvalidEnv> {
        for problems in self.section_problems.values() {
            env.record_all(problems);
        }

        env.validate()
    }

    /// Returns a section of the application's own, or `None` when it isn't set. Returns one of
    /// the framework's sections too, as its field does.
    #[must_use]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        section::builtin(self).or_else(|| self.sections.get())
    }

    /// Returns a section of the application's own, or one of the framework's.
    ///
    /// ```
    /// # use laravel::config::Config;
    /// # struct Services { stripe_key: String }
    /// # fn charge() {
    /// let key = &laravel::config().section::<Services>().stripe_key;
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the section isn't [set](Config::set). Use [`get`](Config::get) for a section
    /// that may be missing.
    #[track_caller]
    #[must_use]
    pub fn section<T: Send + Sync + 'static>(&self) -> &T {
        let Some(section) = self.get() else {
            panic!("{}", section::missing::<T>())
        };

        section
    }

    /// Returns a section of the application's own to change, or `None` when it
    /// isn't set. Returns one of the framework's sections too, as its field does.
    pub fn get_mut<T: Clone + Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        if section::builtin::<T>(self).is_some() {
            return section::builtin_mut(self);
        }

        self.sections.make_mut()
    }

    /// Returns a section of the application's own to change, such as one
    /// setting of a package's, leaving the rest as the package set them:
    ///
    /// ```
    /// # use laravel::Application;
    /// # #[derive(Clone, laravel::config::Section)]
    /// # struct InspireConfig { #[env("INSPIRE_HEADER", default = true)] header: bool }
    /// Application::configure().with_config(|config, _env| {
    ///     config.section_mut::<InspireConfig>().header = false;
    /// });
    /// ```
    ///
    /// A config's clones share its sections. `section_mut` copies a shared
    /// section before changing it, so the other clones don't see the change.
    /// While the application is being configured, nothing else holds its
    /// config, so sections change in place.
    ///
    /// # Panics
    ///
    /// Panics when the section isn't [set](Config::set).
    #[track_caller]
    pub fn section_mut<T: Clone + Send + Sync + 'static>(&mut self) -> &mut T {
        let Some(section) = self.get_mut() else {
            panic!("{}", section::missing::<T>())
        };

        section
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Services {
        stripe_key: &'static str,
    }

    #[derive(Debug, PartialEq)]
    struct Billing {
        currency: &'static str,
    }

    #[test]
    fn sections_are_found_by_type() {
        let mut config = Config::default();
        config
            .set(Services { stripe_key: "sk_test" })
            .set(Billing { currency: "usd" });

        assert_eq!(config.section::<Services>().stripe_key, "sk_test");
        assert_eq!(config.section::<Billing>().currency, "usd");
    }

    #[test]
    fn setting_a_section_again_replaces_it() {
        let mut config = Config::default();
        config
            .set(Services { stripe_key: "old" })
            .set(Services { stripe_key: "new" });

        assert_eq!(config.section::<Services>().stripe_key, "new");
    }

    #[test]
    fn missing_sections_are_none() {
        assert_eq!(Config::default().get::<Services>(), None);
    }

    #[test]
    #[should_panic(expected = "isn't set: derive `laravel::config::Section` for it, or set it with `config.set(..)`")]
    fn reading_a_missing_section_panics() {
        let _ = Config::default().section::<Services>();
    }

    #[test]
    fn changing_a_shared_section_leaves_other_clones_alone() {
        let mut config = Config::default();
        config.set(Services { stripe_key: "sk_test" });
        let original = config.clone();

        config.section_mut::<Services>().stripe_key = "sk_live";

        assert_eq!(config.section::<Services>().stripe_key, "sk_live");
        assert_eq!(original.section::<Services>().stripe_key, "sk_test");
    }

    #[test]
    fn missing_sections_cant_be_changed() {
        assert_eq!(Config::default().get_mut::<Services>(), None);
    }

    #[test]
    #[should_panic(expected = "isn't set: derive `laravel::config::Section` for it, or set it with `config.set(..)`")]
    fn changing_a_missing_section_panics() {
        Config::default().section_mut::<Services>();
    }

    #[test]
    fn invalid_values_keep_the_default() {
        let env = Env::from_iter([("SESSION_LIFETIME", "forever")]);

        assert_eq!(Config::from_env(&env).session.lifetime, Duration::from_mins(120));
        assert!(env.validate().is_err());
    }

    #[test]
    fn laravel_cloud_says_so_in_the_environment() {
        assert!(!Config::default().app.laravel_cloud);
        assert!(
            Config::from_env(&Env::from_iter([("LARAVEL_CLOUD", "1")]))
                .app
                .laravel_cloud
        );
    }

    #[test]
    fn the_environment_selects_the_discard_queue_connection_and_cache_store() {
        let config = Config::from_env(&Env::from_iter([
            ("QUEUE_CONNECTION", "discard"),
            ("CACHE_STORE", "discard"),
        ]));

        assert_eq!(config.queue.connections[&config.queue.default].driver(), "discard");
        assert_eq!(config.cache.stores[&config.cache.default].driver(), "discard");
    }

    #[test]
    fn lifetimes_too_long_to_hold_are_invalid() {
        let env = Env::from_iter([("SESSION_LIFETIME", u64::MAX.to_string())]);

        assert_eq!(Config::from_env(&env).session.lifetime, Duration::from_mins(120));
        assert!(env.validate().unwrap_err().to_string().contains("too many minutes"));
    }

    #[test]
    fn lengths_of_time_that_arent_whole_numbers_name_their_unit() {
        let env = Env::from_iter([("SESSION_LIFETIME", "2h"), ("SERVER_SHUTDOWN_TIMEOUT", "30s")]);
        Config::from_env(&env);

        assert_eq!(
            env.validate().unwrap_err().to_string(),
            "the environment is invalid:\n  \
             - `SESSION_LIFETIME` is set to `2h`, which is invalid: it isn't a whole number of minutes\n  \
             - `SERVER_SHUTDOWN_TIMEOUT` is set to `30s`, which is invalid: it isn't a whole number of seconds"
        );
    }

    #[test]
    fn debug_output_names_the_sections() {
        let mut config = Config::default();
        config.set(Services { stripe_key: "sk_test" });

        assert!(format!("{config:?}").contains("Services"));
    }
}
