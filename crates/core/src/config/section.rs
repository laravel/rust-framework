use std::any::{Any, TypeId, type_name};
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::extract::FromRequestParts;
use http::request::Parts;

use crate::error::Error;

use super::{Config, Env};
use crate::type_map::TypeMap;

pub(super) type Sections = TypeMap;

static DEFAULT_CONFIG: LazyLock<Arc<Config>> = LazyLock::new(Arc::default);

/// The configuration of the application handling a request.
#[doc(hidden)]
pub fn config_of(extensions: &http::Extensions) -> &Arc<Config> {
    extensions.get::<Arc<Config>>().unwrap_or(&DEFAULT_CONFIG)
}

/// A config section as a handler argument: one of the application's own, or one of the
/// framework's, such as [`App`](super::app::App).
///
/// `Section<T>` dereferences to `T`. Service factories, `#[inject]` fields, jobs,
/// listeners, and scheduled callbacks take it the same way.
///
/// ```
/// use laravel::config::Section;
///
/// pub struct Services {
///     pub stripe_key: String,
/// }
///
/// async fn checkout(services: Section<Services>) -> String {
///     format!("Charging with {}", services.stripe_key)
/// }
/// ```
///
/// When the section isn't [set](super::Config::set), the request fails with a server error.
pub struct Section<T>(Arc<T>);

impl<T> Deref for Section<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Clone for Section<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: fmt::Debug> fmt::Debug for Section<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<S, T> FromRequestParts<S> for Section<T>
where
    S: Send + Sync,
    T: Send + Sync + 'static,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Self::of(config_of(&parts.extensions))
    }
}

impl<T: Send + Sync + 'static> Section<T> {
    pub(crate) fn of(config: &Config) -> Result<Self, Error> {
        config
            .sections
            .shared()
            .or_else(|| shared_builtin(config))
            .map(Section)
            .ok_or_else(|| crate::error::fail(missing::<T>()))
    }
}

impl<T: Send + Sync + 'static> crate::container::__Dependency for Section<T> {
    async fn resolve(container: &crate::container::Container) -> Result<Self, Error> {
        Self::of(container.config())
    }
}

pub(super) fn missing<T>() -> String {
    format!(
        "the config section `{}` isn't set: derive `laravel::config::Section` for it, or set it with \
         `config.set(..)` in `with_config`",
        type_name::<T>()
    )
}

/// A section [`#[derive(Section)]`](super::Section) registers for discovery.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    pub crate_name: &'static str,
    pub name: fn() -> &'static str,
    pub configure: fn(&mut Config, &Env),
}
inventory::collect!(__Registration);

/// A framework section that a [`#[config::section]`](macro@super::section) function returns, and
/// the field of [`Config`] it replaces.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't one of the framework's config sections",
    note = "derive `laravel::config::Section` for a section of the application's own"
)]
pub trait __Builtin {
    fn __assign(self, config: &mut Config);
}

macro_rules! builtin {
    ($($(#[$cfg:meta])* $field:ident: $section:ty,)*) => {
        $(
            $(#[$cfg])*
            impl __Builtin for $section {
                fn __assign(self, config: &mut Config) {
                    config.$field = self;
                }
            }
        )*

        /// The framework section of type `T`, or `None` when `T` is an application's own.
        pub(super) fn builtin<T: 'static>(config: &Config) -> Option<&T> {
            $(
                $(#[$cfg])*
                if let Some(section) = (&config.$field as &dyn Any).downcast_ref() {
                    return Some(section);
                }
            )*

            None
        }

        pub(super) fn builtin_mut<T: 'static>(config: &mut Config) -> Option<&mut T> {
            $(
                $(#[$cfg])*
                if let Some(section) = (&mut config.$field as &mut dyn Any).downcast_mut() {
                    return Some(section);
                }
            )*

            None
        }

        /// A copy of the framework section of type `T`, for a [`Section`] argument.
        fn shared_builtin<T: Send + Sync + 'static>(config: &Config) -> Option<Arc<T>> {
            $(
                $(#[$cfg])*
                if TypeId::of::<T>() == TypeId::of::<$section>() {
                    let section: Arc<dyn Any + Send + Sync> = Arc::new(config.$field.clone());

                    return section.downcast().ok();
                }
            )*

            None
        }
    };
}

builtin! {
    app: super::app::App,
    broadcasting: super::broadcasting::Broadcasting,
    session: super::session::Session,
    cache: super::cache::Cache,
    filesystems: super::filesystems::Filesystems,
    #[cfg(feature = "database")]
    database: super::database::Database,
    cors: super::cors::Cors,
    features: super::features::Features,
    hashing: super::hashing::Hashing,
    #[cfg(feature = "inertia")]
    inertia: super::inertia::Inertia,
    logging: super::logging::Logging,
    mail: super::mail::Mail,
    #[cfg(feature = "opentelemetry")]
    opentelemetry: super::opentelemetry::OpenTelemetry,
    queue: super::queue::Queue,
    redis: super::redis::Redis,
    server: super::server::Server,
    slack: super::slack::Slack,
    sms: super::sms::Sms,
    social: super::social::Social,
    workflow: super::workflow::Workflow,
}

/// Set a derived section from the environment, keeping the problems that reading it records with
/// it, so replacing the section with [`Config::set`] drops them.
#[doc(hidden)]
pub fn __configure<T: Send + Sync + 'static>(config: &mut Config, env: &Env, from_env: fn(&Env) -> T) {
    let (section, problems) = env.read_apart(from_env);
    config.set(section);
    config.section_problems.insert(TypeId::of::<T>(), problems);
}

pub(super) fn discover(config: &mut Config, env: &Env, crate_name: &str) {
    let mut sections: Vec<_> = inventory::iter::<__Registration>
        .into_iter()
        .filter(|section| section.crate_name == crate_name)
        .collect();
    sections.sort_unstable_by_key(|section| (section.name)());

    for section in sections {
        (section.configure)(config, env);
    }
}

/// A number of seconds, the format that a `#[env(.., seconds)]` field reads.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Seconds(pub Duration);

impl FromStr for __Seconds {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        whole(value, "seconds", 1).map(Self)
    }
}

/// A number of minutes, the format that a `#[env(.., minutes)]` field reads.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Minutes(pub Duration);

impl FromStr for __Minutes {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        whole(value, "minutes", 60).map(Self)
    }
}

/// A whole number of `unit`s, each `seconds` long.
fn whole(value: &str, unit: &str, seconds: u64) -> Result<Duration, String> {
    let count: u64 = value
        .parse()
        .map_err(|_| format!("it isn't a whole number of {unit}"))?;

    count
        .checked_mul(seconds)
        .map(Duration::from_secs)
        .ok_or_else(|| format!("it's too many {unit}"))
}

/// Splits a list given in one variable, as a `#[env(.., separator = ",")]` field reads it. It trims
/// each item and leaves out empty items.
#[doc(hidden)]
#[must_use]
pub fn __split(list: &str, separator: &str) -> Vec<String> {
    list.split(separator)
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foundation::ServiceProvider;

    #[test]
    fn every_framework_section_can_be_replaced() {
        // Destructuring without `..` fails to compile when `Config` gains a section, so add it to `builtin!` too...
        let Config {
            app,
            broadcasting,
            session,
            cache,
            filesystems,
            #[cfg(feature = "database")]
            database,
            cors,
            features,
            hashing,
            #[cfg(feature = "inertia")]
            inertia,
            logging,
            mail,
            #[cfg(feature = "opentelemetry")]
            opentelemetry,
            queue,
            redis,
            server,
            slack,
            sms,
            social,
            workflow,
            sections: _,
            section_problems: _,
        } = Config::default();
        let mut config = Config::default();

        app.__assign(&mut config);
        broadcasting.__assign(&mut config);
        session.__assign(&mut config);
        cache.__assign(&mut config);
        filesystems.__assign(&mut config);
        #[cfg(feature = "database")]
        database.__assign(&mut config);
        cors.__assign(&mut config);
        features.__assign(&mut config);
        hashing.__assign(&mut config);
        #[cfg(feature = "inertia")]
        inertia.__assign(&mut config);
        logging.__assign(&mut config);
        mail.__assign(&mut config);
        #[cfg(feature = "opentelemetry")]
        opentelemetry.__assign(&mut config);
        queue.__assign(&mut config);
        redis.__assign(&mut config);
        server.__assign(&mut config);
        slack.__assign(&mut config);
        sms.__assign(&mut config);
        social.__assign(&mut config);
        workflow.__assign(&mut config);
    }

    #[derive(Clone)]
    struct Discovered(&'static str);

    inventory::submit! {
        __Registration {
            crate_name: "app",
            name: || "app::Discovered",
            configure: |config, _env| { config.set(Discovered("discovered")); },
        }
    }

    #[test]
    fn app_sections_are_set_after_providers_and_before_config_files() {
        struct Package;
        impl ServiceProvider for Package {
            fn config(&self, config: &mut Config, _env: &Env) {
                config.set(Discovered("provider"));
            }
        }
        let app = crate::Application::configure()
            .replace_env(Env::default())
            .with_providers(|providers| {
                providers.add(Package);
            })
            .with_config(|config, _| {
                assert_eq!(config.section::<Discovered>().0, "discovered");
                config.section_mut::<Discovered>().0 = "config file";
            })
            .create();

        assert_eq!(app.config().section::<Discovered>().0, "config file");
    }

    #[test]
    fn lists_are_trimmed_without_empty_items() {
        assert_eq!(__split(" a, b,,c ,", ","), ["a", "b", "c"]);
        assert_eq!(__split("", ","), Vec::<String>::new());
    }
}
