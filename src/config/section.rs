//! The application's own config sections, stored by type.

use std::any::{TypeId, type_name};
use std::fmt;
use std::num::ParseIntError;
use std::ops::Deref;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::FromRequestParts;
use http::request::Parts;

use crate::error::{Error, abort_with};
use crate::http::request::config_of;

use super::{Config, Env};
use crate::type_map::TypeMap;

/// Config sections, keyed by their type.
pub(super) type Sections = TypeMap;

/// A config section of the application's own, as a handler argument.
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
/// Responds with a server error when the section was never
/// [set](super::Config::set).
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
        config_of(&parts.extensions)
            .sections
            .shared()
            .map(Section)
            .ok_or_else(|| abort_with(500, missing::<T>()))
    }
}

impl<T: Send + Sync + 'static> Section<T> {
    /// The section in `config`, or a server error naming it when it was never set.
    pub(crate) fn of(config: &Config) -> Result<Self, Error> {
        config
            .sections
            .shared()
            .map(Section)
            .ok_or_else(|| abort_with(500, missing::<T>()))
    }
}

impl<T: Send + Sync + 'static> crate::container::__Dependency for Section<T> {
    async fn resolve(resolver: &crate::container::Resolver) -> Result<Self, Error> {
        Self::of(resolver.config())
    }
}

/// Why a section can't be found, and how to add it.
pub(super) fn missing<T>() -> String {
    format!(
        "The config section `{}` isn't set: add it in your config files with `config.set(..)`",
        type_name::<T>()
    )
}

/// A section [`#[derive(Section)]`](super::Section) registers for discovery.
#[doc(hidden)]
pub struct __Registration {
    pub crate_name: &'static str,
    pub name: fn() -> &'static str,
    pub configure: fn(&mut Config, &Env),
}
inventory::collect!(__Registration);

/// Set a derived section from the environment, keeping the problems that reading it records with
/// it, so replacing the section with [`Config::set`] drops them.
#[doc(hidden)]
pub fn __configure<T: Send + Sync + 'static>(config: &mut Config, env: &Env, from_env: fn(&Env) -> T) {
    let (section, problems) = env.read_apart(from_env);
    config.set(section);
    config.section_problems.insert(TypeId::of::<T>(), problems);
}

/// Set this crate's derived sections from the environment, in Rust-path order.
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
pub struct __Seconds(pub Duration);

impl FromStr for __Seconds {
    type Err = ParseIntError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(|seconds| Self(Duration::from_secs(seconds)))
    }
}

/// A number of minutes, the format that a `#[env(.., minutes)]` field reads.
#[doc(hidden)]
pub struct __Minutes(pub Duration);

impl FromStr for __Minutes {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let minutes: u64 = value.parse().map_err(|error: ParseIntError| error.to_string())?;

        u64::checked_mul(minutes, 60)
            .map(|seconds| Self(Duration::from_secs(seconds)))
            .ok_or_else(|| "it's too many minutes".to_owned())
    }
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
