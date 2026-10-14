//! Configuration: typed sections read from the environment.
//!
//! Each section's `from_env` overlays variables from an [`Env`] on its [`Default`].
//! Applications override what they need in their own config files, which are plain functions:
//!
//! ```
//! use laravel::config::session::{Driver, Session};
//! use laravel::config::{Config, Env};
//!
//! pub fn session(env: &Env) -> Session {
//!     Session {
//!         driver: env.get("SESSION_DRIVER").unwrap_or(Driver::File),
//!         ..Session::from_env(env)
//!     }
//! }
//!
//! pub fn configure(config: &mut Config, env: &Env) {
//!     config.session = session(env);
//! }
//! ```
//!
//! Sections of the application's own, such as the credentials of
//! third-party services, are types too: [set](Config::set) them in the same
//! function, and read them with [`Config::section`] or as a [`Section`]
//! handler argument.

pub mod app;
pub mod cache;
pub mod cors;
#[cfg(feature = "database")]
pub mod database;
pub(crate) mod dotenv;
mod env;
#[cfg(feature = "inertia")]
pub mod inertia;
pub mod logging;
pub(crate) mod section;
pub mod server;
pub mod session;
mod unknown_value;

pub use self::app::App;
pub use self::cache::Cache;
pub use self::cors::Cors;
pub use self::env::{Env, InvalidEnv};
#[cfg(feature = "inertia")]
pub use self::inertia::Inertia;
pub use self::logging::Logging;
pub use self::section::Section;
use self::section::Sections;
#[doc(hidden)]
pub use self::section::{__Minutes, __Registration, __Seconds, __split};
#[doc(hidden)]
pub use inventory as __inventory;

pub use self::server::Server;
pub use self::session::Session;
pub use self::unknown_value::UnknownValue;
/// Read a config section from the environment, over defaults declared on its fields.
///
/// Each field names the variable it's read from with `#[env(..)]`, and its default with
/// `default = ..`. The derive writes the section's [`Default`] and its `from_env`, whose
/// documentation lists every variable:
///
/// ```
/// use std::time::Duration;
/// use laravel::config::{Env, Section};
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
///     pub timeout: Duration,
///     /// Webhook sources to accept.
///     #[env("WEBHOOK_SOURCES", separator = ",", default = vec!["stripe".to_owned()])]
///     pub webhook_sources: Vec<String>,
/// }
///
/// let env = Env::from_iter([("STRIPE_KEY", "sk_test"), ("SERVICES_TIMEOUT", "30")]);
/// let services = Services::from_env(&env);
/// assert_eq!(services.timeout, Duration::from_secs(30));
/// assert_eq!(services.webhook_sources, ["stripe"]);
/// ```
///
/// | `#[env(..)]` option | Reads |
/// | --- | --- |
/// | `"NAME"`, `"NAME", "FALLBACK"` | The first variable that's set, parsed as the field's type, or the `Option`'s |
/// | `required` | One variable, which must be set: the application won't start without it |
/// | `seconds`, `minutes` | A whole number, as a [`Duration`](std::time::Duration) |
/// | `separator = ","` | A list of strings, each trimmed, leaving out empty items |
/// | `with = function` | Whatever `fn(&Env) -> Option<T>` returns, for values worked out from several variables |
/// | `default = ..` | The field's default, such as `8000`. A string literal converts into the field's type, as `"127.0.0.1"` does for a `String` |
///
/// A field without `#[env(..)]` keeps its default, which `#[section(default = ..)]` sets.
/// Fields without a default use their type's. Invalid values and missing required ones are
/// recorded in the `Env` and listed when the application refuses to start.
///
/// The application's own sections, in its `app` library crate, are discovered: they're set from
/// the environment after providers' config defaults and before the application's config files,
/// with nothing to register. Packages opt in with [`Config::discover`].
///
/// ```compile_fail
/// #[derive(laravel::config::Section)]
/// struct Invalid {
///     #[env("PORT", requird)]
///     port: u16,
/// }
/// ```
pub use laravel_omega_macros::Section;

/// The application's configuration, from anywhere in the application,
/// with typed fields for its keys, so a typo doesn't compile.
///
/// ```no_run
/// let name = &laravel::config().app.name;
/// let lifetime = laravel::config().session.lifetime;
/// ```
///
/// Sections of the application's own are read with
/// [`section`](Config::section): `laravel::config().section::<Services>()`.
/// The configuration is shared, so getting it costs a reference count.
///
/// # Panics
///
/// Panics outside of the application: while it's being configured,
/// providers read it as `app.config()`.
#[track_caller]
#[must_use]
pub fn config() -> std::sync::Arc<Config> {
    std::sync::Arc::clone(crate::context::Context::expect("laravel::config()").config())
}

/// The application's configuration, by section.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// The application: name, environment, URL and encryption key.
    pub app: App,
    /// Sessions.
    pub session: Session,
    /// Named cache stores.
    pub cache: Cache,
    /// Named database connections.
    #[cfg(feature = "database")]
    pub database: database::Database,
    /// Cross-origin resource sharing, for the paths that allow it.
    pub cors: Cors,
    /// Inertia.
    #[cfg(feature = "inertia")]
    pub inertia: Inertia,
    /// Logging.
    pub logging: Logging,
    /// Serving the application: its address, and how it shuts down.
    pub server: Server,
    /// The application's own sections, by type.
    sections: Sections,
}

impl Config {
    /// Read every section from the environment, over its defaults.
    ///
    /// Invalid values are recorded in `env`, for [`Env::validate`], and
    /// the section keeps its default.
    pub fn from_env(env: &Env) -> Self {
        Self {
            app: App::from_env(env),
            session: Session::from_env(env),
            cache: Cache::from_env(env),
            #[cfg(feature = "database")]
            database: database::Database::from_env(env),
            cors: Cors::default(),
            #[cfg(feature = "inertia")]
            inertia: Inertia::from_env(env),
            logging: Logging::from_env(env),
            server: Server::from_env(env),
            sections: Sections::default(),
        }
    }

    /// Add a section of the application's own, replacing any section of
    /// the same type.
    ///
    /// ```
    /// use laravel::config::{Config, Env};
    ///
    /// pub struct Services {
    ///     pub stripe_key: String,
    ///     pub mailgun_domain: Option<String>,
    /// }
    ///
    /// pub fn configure(config: &mut Config, env: &Env) {
    ///     config.set(Services {
    ///         stripe_key: env.require("STRIPE_KEY"),
    ///         mailgun_domain: env.get("MAILGUN_DOMAIN"),
    ///     });
    /// }
    /// ```
    pub fn set<T: Send + Sync + 'static>(&mut self, section: T) -> &mut Self {
        self.sections.insert(section);

        self
    }

    /// Set this crate's [derived](Section) sections from the environment.
    ///
    /// The application's `app` crate is discovered automatically, after every provider's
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

    /// A section of the application's own, or `None` when it wasn't set.
    #[must_use]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.sections.get()
    }

    /// A section of the application's own.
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
    /// Panics when the section wasn't [set](Config::set).
    #[track_caller]
    #[must_use]
    pub fn section<T: Send + Sync + 'static>(&self) -> &T {
        let Some(section) = self.get() else {
            panic!("{}", section::missing::<T>())
        };

        section
    }

    /// A section of the application's own, to change, or `None` when it
    /// wasn't set.
    pub fn get_mut<T: Clone + Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        self.sections.make_mut()
    }

    /// A section of the application's own, to change, such as one setting of
    /// a package's, leaving the rest as the package set them:
    ///
    /// ```
    /// # use laravel::config::{Config, Env};
    /// # #[derive(Clone, Default)]
    /// # struct InspireConfig { header: bool }
    /// pub fn configure(config: &mut Config, _env: &Env) {
    ///     config.section_mut::<InspireConfig>().header = false;
    /// }
    /// # let mut config = Config::default();
    /// # config.set(InspireConfig::default());
    /// # configure(&mut config, &Env::default());
    /// ```
    ///
    /// Sections are shared by a config's clones, so a section that's shared
    /// is copied before it changes, and its other holders don't see the
    /// change. While the application is being configured, nothing else holds
    /// its config, and sections change in place.
    ///
    /// # Panics
    ///
    /// Panics when the section wasn't [set](Config::set).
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
    #[should_panic(expected = "isn't set: add it in your config files with `config.set(..)`")]
    fn reading_a_missing_section_panics() {
        let _ = Config::default().section::<Services>();
    }

    #[test]
    fn clones_share_sections() {
        let mut config = Config::default();
        config.set(Services { stripe_key: "sk_test" });

        assert_eq!(
            config.clone().get::<Services>(),
            Some(&Services { stripe_key: "sk_test" })
        );
    }

    #[test]
    fn sections_change_in_place() {
        let mut config = Config::default();
        config.set(Services { stripe_key: "sk_test" });

        config.section_mut::<Services>().stripe_key = "sk_live";

        assert_eq!(config.section::<Services>().stripe_key, "sk_live");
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
    #[should_panic(expected = "isn't set: add it in your config files with `config.set(..)`")]
    fn changing_a_missing_section_panics() {
        Config::default().section_mut::<Services>();
    }

    #[test]
    fn sections_are_read_from_the_environment() {
        let env = Env::from_iter([("APP_NAME", "My App"), ("SESSION_LIFETIME", "60")]);
        let config = Config::from_env(&env);

        assert_eq!(config.app.name, "My App");
        assert_eq!(config.session.lifetime, Duration::from_mins(60));
        assert_eq!(config.session.cookie, "my_app_session");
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
    fn lifetimes_too_long_to_hold_are_invalid() {
        let env = Env::from_iter([("SESSION_LIFETIME", u64::MAX.to_string())]);

        assert_eq!(Config::from_env(&env).session.lifetime, Duration::from_mins(120));
        assert!(env.validate().unwrap_err().to_string().contains("too many minutes"));
    }

    #[test]
    fn debug_output_names_the_sections() {
        let mut config = Config::default();
        config.set(Services { stripe_key: "sk_test" });

        assert!(format!("{config:?}").contains("Services"));
    }
}
