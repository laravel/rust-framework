//! Feature flags let you ship code before everyone sees it, such as a new API that staff get
//! first, then one customer in a hundred.
//!
//! A feature is a function marked [`#[flag]`](macro@flag). It decides the feature's first value
//! for a scope, such as a user, a team, or the whole application. The store keeps that value, so
//! later checks read it back instead of running the function again:
//!
//! ```no_run,standalone_crate
//! use laravel::auth::Authenticated;
//! use laravel::feature::flag;
//! use laravel::lottery::Lottery;
//! use laravel::prelude::*;
//!
//! # #[derive(Clone, laravel::auth::Authenticatable)]
//! # pub struct User {
//! #     id: i64,
//! #     is_staff: bool,
//! #     password: Option<laravel::hash::PasswordHash>,
//! #     remember_token: Option<laravel::auth::RememberToken>,
//! # }
//! /// Staff get the new API, then one customer in a hundred.
//! #[flag]
//! pub fn new_api(user: &User) -> bool {
//!     user.is_staff || Lottery::odds(1, 100).draw()
//! }
//!
//! async fn servers(Authenticated(user): Authenticated<User>) -> laravel::Result<&'static str> {
//!     Ok(if user.features().active(new_api).await? { "new" } else { "legacy" })
//! }
//! ```
//!
//! Every [`Authenticatable`] user has features through [`HasFeatures`], and other scopes, such
//! as teams, implement it. The free functions, such as [`active`], check application-wide
//! features, and [`guest`] checks features for a visitor who isn't logged in.
//! [`EnsureFeatureIsActive`] guards a route, and [`ShareFeatures`] shares a user's features
//! with templates. In tests, [`fake`] and [`fake_using`] pin a feature's value.
//!
//! The store files a user's values under the type's name and the user's ID, as `User|42`, so
//! renaming the user type loses its stored values. Within one request, command, or
//! [`Application::scope`](crate::Application::scope), every check of a feature for one scope sees
//! the same value: the first check reads the store, and later checks reuse it. When two requests
//! check a feature for the same scope for the first time at once, both run the function, and both
//! use the value the first one stored.
//!
//! The `database` store's table must exist before the first check, which otherwise fails with the
//! database's error. When `FEATURE_STORE` names a store no one registered, the application doesn't
//! boot.
//!
//! [`ShareFeatures`] checks every feature of the user's type on each request. In an HTTP test,
//! those checks may take the results of [`Lottery::fix`](crate::lottery::Lottery::fix) before
//! the feature you're testing, so prefer [`fake`] when one feature's value matters.
//!
//! The [feature flags guide](https://github.com/laravel/rust-framework/blob/main/docs/feature-flags.md)
//! covers setup, the features table, and rollouts.

mod any;
mod check;
mod middleware;
mod provider;
mod store;

use std::any::{Any, TypeId};
use std::fmt;
use std::future::Future;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::auth::Authenticatable;
use crate::context::Context;
use crate::error::Result;

pub use self::any::{AnyFlag, defined, find};
pub(crate) use self::check::{Fakes, Memos};
pub(crate) use self::middleware::Shared;
#[cfg(feature = "minijinja")]
pub(crate) use self::middleware::shared;
pub use self::middleware::{__RequestScope, EnsureFeatureIsActive, ShareFeatures};
pub(crate) use self::provider::FeatureServiceProvider;
use self::store::Store;
pub use self::store::{Drivers, FeatureStore, StoredValues};

/// Make a function a feature. The function decides the feature's first value for a scope, and
/// becomes a unit struct of the same name that the [`feature`](self) functions take:
///
/// ```no_run,standalone_crate
/// use laravel::feature::flag;
/// use laravel::lottery::Lottery;
///
/// # pub struct User { pub is_staff: bool }
/// # impl laravel::feature::HasFeatures for User {
/// #     fn feature_key(&self) -> laravel::feature::ScopeKey { laravel::feature::ScopeKey::new("User", 1) }
/// # }
/// # pub struct Flags { pub checkout_paused: bool, pub maintenance: bool }
/// #[derive(Clone, serde::Serialize, serde::Deserialize)]
/// #[serde(rename_all = "kebab-case")]
/// pub enum ButtonColor { BlueSapphire, SeafoamGreen, TartOrange }
///
/// #[flag]
/// pub async fn new_api(user: &User) -> bool {
///     user.is_staff || Lottery::odds(1, 100).draw()
/// }
///
/// #[flag(name = "purchase-button")]
/// pub fn purchase_button(_user: &User) -> Option<ButtonColor> {
///     Some(ButtonColor::SeafoamGreen)
/// }
///
/// #[flag(before = new_checkout_paused)]
/// pub fn new_checkout(_user: &User) -> bool {
///     true
/// }
///
/// fn new_checkout_paused(user: &User) -> Option<bool> {
///     laravel::config().section::<Flags>().checkout_paused.then_some(user.is_staff)
/// }
///
/// #[flag]
/// pub fn holiday_banner(user: Option<&User>) -> bool {
///     user.is_none()
/// }
///
/// #[flag(before = maintenance_from_config)]
/// pub fn maintenance_banner() -> bool {
///     false
/// }
///
/// fn maintenance_from_config() -> Option<bool> {
///     laravel::config().section::<Flags>().maintenance.then_some(true)
/// }
/// ```
///
/// The first parameter decides the feature's scope:
///
/// - `&User` checks the feature for a user. A guest has it inactive, and neither the function
///   nor its `before` hook runs for guests.
/// - `Option<&User>` runs for guests too, with `None`. Every guest shares one value.
/// - Without a scope parameter, the feature has one value for the whole application.
///
/// The other parameters are [`Inject<T>`](crate::container::Inject) services and
/// [`Section<T>`](struct@crate::config::Section) config sections, in any order. They're resolved only
/// when the function runs, so a check that finds a stored value doesn't resolve them, and a
/// stored value doesn't change when the config does.
///
/// The function returns `bool`, or `Option<T>` for a rich value, where `None` is inactive. It may
/// return a `laravel::Result` of either, and may be async. Rich values are stored as JSON, so
/// `T` implements `Serialize`, `Deserialize`, and `Clone`.
///
/// `name = ".."` sets the stored name, which defaults to the function's name. Keep it stable,
/// since renaming it orphans every stored value. The application fails to boot when two features
/// share a name.
///
/// `before = function` runs on every check, before the stored value is read. It takes the
/// feature's scope parameter, or no parameters for an application-wide feature, and returns an
/// `Option` of the feature's value. `Some` wins over the stored value without replacing it, and
/// `None` lets the stored value decide. To follow config on every check, read it in the hook, as
/// `maintenance_from_config` does.
///
/// A feature checks one scope type, so checking it for another doesn't compile:
///
/// ```compile_fail,E0271
/// use laravel::feature::{flag, HasFeatures, ScopeKey};
///
/// pub struct User;
/// pub struct Team;
/// # impl HasFeatures for User {
/// #     fn feature_key(&self) -> ScopeKey { ScopeKey::new("User", 1) }
/// # }
/// # impl HasFeatures for Team {
/// #     fn feature_key(&self) -> ScopeKey { ScopeKey::new("Team", 1) }
/// # }
///
/// #[flag]
/// pub fn new_api(_user: &User) -> bool { true }
///
/// async fn check(team: Team) -> laravel::Result<bool> {
///     team.features().active(new_api).await
/// }
/// ```
///
/// A rich feature activates with a value, so [`activate`] doesn't take one:
///
/// ```compile_fail,E0271
/// use laravel::feature::{self, flag};
///
/// #[flag]
/// pub fn greeting() -> Option<String> { None }
///
/// async fn launch() -> laravel::Result<()> {
///     feature::activate(greeting).await
/// }
/// ```
///
/// Only the scope is borrowed. A parameter after it that isn't `Inject<T>` or `Section<T>`
/// doesn't compile:
///
/// ```compile_fail,E0277
/// # use laravel::feature::{HasFeatures, ScopeKey};
/// # pub struct User;
/// # impl HasFeatures for User {
/// #     fn feature_key(&self) -> ScopeKey { ScopeKey::new("User", 1) }
/// # }
/// pub struct Plans;
///
/// #[laravel::feature::flag]
/// pub fn new_api(_user: &User, _plans: Plans) -> bool { true }
/// ```
pub use laravel_rust_macros::flag;

/// A feature flag, which [`#[flag]`](macro@flag) implements for the unit struct it makes from a
/// function. Don't implement it yourself, because its hidden methods belong to the attribute.
pub trait Feature: Copy + Send + Sync + 'static {
    /// The stored name, which is the function's name unless `#[flag(name = "..")]` sets another.
    const NAME: &'static str;

    /// What the feature is checked for. It's the type the function borrows, or `()` when the
    /// function takes no scope.
    type Scope: HasFeatures;

    /// What the feature resolves to, which is `bool`, or `Option<T>` for a rich value.
    type Value: Value;

    /// What the function receives for a scope: `&Scope`, `Option<&Scope>`, or `()`.
    #[doc(hidden)]
    type __Input<'a>;

    /// `None` when the function doesn't run for this scope, which is a guest when it takes `&Scope`.
    #[doc(hidden)]
    fn __input(scope: Option<&Self::Scope>) -> Option<Self::__Input<'_>>;

    #[doc(hidden)]
    fn __before(scope: Option<&Self::Scope>) -> Option<Self::Value>;

    /// `None` when the function doesn't run for this scope, which is a guest when it takes `&Scope`.
    #[doc(hidden)]
    fn __resolve(scope: Option<&Self::Scope>) -> Option<impl Future<Output = Result<Self::Value>> + Send>;
}

/// A feature's value, which is `bool`, or `Option<T>` for a rich value such as a button color.
///
/// `false` and `None` are inactive, and the store keeps both as JSON `false`. `Some(value)` is
/// stored as the value's JSON. A stored value that no longer decodes, such as an enum variant
/// you removed, is resolved again and replaced.
pub trait Value: Clone + Send + Sync + 'static + sealed::Sealed {}

impl Value for bool {}

impl<T> Value for Option<T> where T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static {}

mod sealed {
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use serde_json::Value as Json;

    pub trait Sealed: Sized {
        const RICH: bool;

        fn is_active(&self) -> bool;

        fn inactive() -> Self;

        fn to_json(&self) -> crate::Result<Json>;

        /// `None` when the JSON doesn't fit the type, so the feature resolves again.
        fn from_json(json: &Json) -> Option<Self>;

        /// The value an `AnyFlag` writes, which must fit the type exactly.
        fn decode(json: Json) -> serde_json::Result<Self>;
    }

    impl Sealed for bool {
        const RICH: bool = false;

        fn is_active(&self) -> bool {
            *self
        }

        fn inactive() -> Self {
            false
        }

        fn to_json(&self) -> crate::Result<Json> {
            Ok(Json::Bool(*self))
        }

        fn from_json(json: &Json) -> Option<Self> {
            Some(*json != Json::Bool(false))
        }

        fn decode(json: Json) -> serde_json::Result<Self> {
            serde_json::from_value(json)
        }
    }

    impl<T: Serialize + DeserializeOwned> Sealed for Option<T> {
        const RICH: bool = true;

        fn is_active(&self) -> bool {
            self.is_some()
        }

        fn inactive() -> Self {
            None
        }

        fn to_json(&self) -> crate::Result<Json> {
            let Some(value) = self else {
                return Ok(Json::Bool(false));
            };

            let json = serde_json::to_value(value)?;
            if json == Json::Bool(false) {
                return Err(crate::abort_with(
                    500,
                    "a rich feature value can't serialize to `false`, which is stored as inactive",
                ));
            }

            Ok(json)
        }

        fn from_json(json: &Json) -> Option<Self> {
            if *json == Json::Bool(false) {
                return Some(None);
            }

            T::deserialize(json).ok().map(Some)
        }

        fn decode(json: Json) -> serde_json::Result<Self> {
            if json == Json::Bool(false) {
                return Ok(None);
            }

            serde_json::from_value(json).map(Some)
        }
    }
}

/// What a `#[flag]` function may return: a [`Value`], or a `laravel::Result` of one.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "a feature can't return `{Self}`",
    note = "return `bool`, `Option<T>` for a rich value, or a `laravel::Result` of either"
)]
pub trait __Outcome {
    type Value: Value;

    fn into_result(self) -> Result<Self::Value>;
}

impl<V: Value> __Outcome for V {
    type Value = V;

    fn into_result(self) -> Result<V> {
        Ok(self)
    }
}

impl<V: Value> __Outcome for Result<V> {
    type Value = V;

    fn into_result(self) -> Result<V> {
        self
    }
}

/// A flag that the [`feature`](self) functions take: a `#[flag]`, checked when it compiles, or an
/// [`AnyFlag`], checked when it runs.
#[doc(hidden)]
pub trait __Flag: Copy + Send + Sync + 'static {
    /// The flag's [`Value`], or its JSON for an `AnyFlag`.
    type Value: Send;

    fn __is_active(value: &Self::Value) -> bool;

    fn __inactive() -> Self::Value;

    fn __write_everyone(self, value: Option<Self::Value>) -> impl Future<Output = Result<()>> + Send;
}

/// A flag that [`Features`] of the scope type `S` take.
#[doc(hidden)]
pub trait __For<S: HasFeatures>: __Flag {
    fn __value(self, scope: Option<&S>) -> impl Future<Output = Result<Self::Value>> + Send;

    /// Store `Some(value)`, or delete the stored value.
    fn __write(self, scope: Option<&S>, value: Option<Self::Value>) -> impl Future<Output = Result<()>> + Send;
}

/// A flag that `activate` stores `true` for.
#[doc(hidden)]
pub trait __Activate: __Flag {
    fn __active(self) -> Result<Self::Value>;
}

/// A flag that `activate_with` stores a `T` for.
#[doc(hidden)]
pub trait __ActivateWith<T>: __Flag {
    fn __with(self, value: T) -> Result<Self::Value>;
}

/// A flag that the application-wide functions, such as [`active`], take.
#[doc(hidden)]
pub trait __Global: __Flag {
    type Scope: __ApplicationWide;
}

impl<F: Feature> __Flag for F {
    type Value = F::Value;

    fn __is_active(value: &F::Value) -> bool {
        sealed::Sealed::is_active(value)
    }

    fn __inactive() -> F::Value {
        sealed::Sealed::inactive()
    }

    async fn __write_everyone(self, value: Option<F::Value>) -> Result<()> {
        check::write_everyone::<F>(value).await
    }
}

impl<S: HasFeatures, F: Feature<Scope = S>> __For<S> for F {
    async fn __value(self, scope: Option<&S>) -> Result<F::Value> {
        check::value::<F>(scope).await
    }

    async fn __write(self, scope: Option<&S>, value: Option<F::Value>) -> Result<()> {
        check::write::<F>(scope, value).await
    }
}

impl<F: Feature<Value = bool>> __Activate for F {
    fn __active(self) -> Result<bool> {
        Ok(true)
    }
}

pub(crate) struct Input<T>(T);

impl<T> From<T> for Input<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T: Clone> From<&T> for Input<T> {
    fn from(value: &T) -> Self {
        Self(value.clone())
    }
}

impl<T: Send + Sync, I: Into<Input<T>>, F: Feature<Value = Option<T>>> __ActivateWith<I> for F {
    fn __with(self, value: I) -> Result<Option<T>> {
        Ok(Some(value.into().0))
    }
}

impl<F: Feature> __Global for F
where
    F::Scope: __ApplicationWide,
{
    type Scope = F::Scope;
}

/// A type that features are checked for, such as a user or a team. Check and change its features
/// through [`features`](Self::features).
///
/// Every [`Authenticatable`] user has features, keyed by the type's name and the user's ID, as
/// `User|42`. Implement it for other scopes:
///
/// ```no_run
/// use laravel::feature::{HasFeatures, ScopeKey};
///
/// pub struct Team {
///     pub id: i64,
/// }
///
/// impl HasFeatures for Team {
///     fn feature_key(&self) -> ScopeKey {
///         ScopeKey::new("Team", self.id)
///     }
/// }
/// ```
///
/// Laravel also implements it for `()`, the scope of application-wide features. The
/// prelude imports it, for `features`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't have features",
    note = "implement `laravel::feature::HasFeatures` for `{Self}`, with its `feature_key`"
)]
pub trait HasFeatures: Sized + Send + Sync + 'static {
    /// The key the store keeps this scope's values under. Keep it stable across deploys, since
    /// changing it orphans every stored value of the type.
    fn feature_key(&self) -> ScopeKey;

    /// Check and change features for this scope.
    ///
    /// ```no_run,standalone_crate
    /// # use laravel::feature::{flag, HasFeatures, ScopeKey};
    /// # pub struct Team;
    /// # impl HasFeatures for Team {
    /// #     fn feature_key(&self) -> ScopeKey { ScopeKey::new("Team", 1) }
    /// # }
    /// # #[flag] fn billing_v2(_team: &Team) -> bool { true }
    /// # async fn example(team: Team) -> laravel::Result<()> {
    /// if team.features().active(billing_v2).await? {
    ///     // ...
    /// }
    /// # Ok(()) }
    /// ```
    fn features(&self) -> Features<'_, Self> {
        Features { scope: Some(self) }
    }
}

impl<U: Authenticatable> HasFeatures for U {
    /// # Panics
    ///
    /// Panics when the user's ID doesn't serialize to JSON.
    fn feature_key(&self) -> ScopeKey {
        let id = crate::auth::id_string(&self.auth_id())
            .unwrap_or_else(|error| panic!("the user's ID doesn't serialize: {error}"));

        ScopeKey::new(short_type_name::<U>(), id)
    }
}

impl HasFeatures for () {
    fn feature_key(&self) -> ScopeKey {
        ScopeKey("__laravel_global".to_owned())
    }
}

/// `User` for `app::models::User`, and `Account` for `app::Account<Admin>`.
fn short_type_name<T>() -> &'static str {
    let path = std::any::type_name::<T>();
    let path = path.split_once('<').map_or(path, |(path, _)| path);

    path.rsplit_once("::").map_or(path, |(_, name)| name)
}

/// The scope of application-wide features, which the free functions check.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "this function checks application-wide features, not `{Self}` features",
    note = "check a `{Self}` feature through its scope, as `user.features().active(new_api)`, or through `feature::guest::<{Self}>()` for a guest"
)]
pub trait __ApplicationWide: HasFeatures {
    const SCOPE: &'static Self;
}

impl __ApplicationWide for () {
    const SCOPE: &'static Self = &();
}

/// How the store identifies a scope, by its kind and ID, as `User|42`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeKey(String);

impl ScopeKey {
    /// The key of the `kind` value with this ID. Use a short kind that stays stable, such as the
    /// type's name, rather than a Rust path.
    ///
    /// ```
    /// use laravel::feature::ScopeKey;
    ///
    /// assert_eq!(ScopeKey::new("Team", 42).as_str(), "Team|42");
    /// ```
    pub fn new(kind: &str, id: impl fmt::Display) -> Self {
        Self(format!("{kind}|{id}"))
    }

    pub(crate) fn guest() -> Self {
        Self("__laravel_null".to_owned())
    }

    /// The key as stored.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ScopeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether the application-wide feature is active, meaning `true`, or `Some` for a rich value.
///
/// ```no_run,standalone_crate
/// # use laravel::feature::{self, flag};
/// # #[flag] fn maintenance_banner() -> bool { false }
/// # async fn example() -> laravel::Result<()> {
/// if feature::active(maintenance_banner).await? {
///     // ...
/// }
/// # Ok(()) }
/// ```
///
/// Check a feature of another scope through the scope, as `user.features().active(new_api)`:
///
/// ```compile_fail,E0277
/// # use laravel::feature::{self, flag, HasFeatures, ScopeKey};
/// # pub struct User;
/// # impl HasFeatures for User {
/// #     fn feature_key(&self) -> ScopeKey { ScopeKey::new("User", 1) }
/// # }
/// #[flag]
/// pub fn new_api(_user: &User) -> bool { true }
///
/// async fn check() -> laravel::Result<bool> {
///     feature::active(new_api).await
/// }
/// ```
///
/// # Errors
///
/// Fails when the store or the feature's function fails, or for an [`AnyFlag`] that doesn't fit.
///
/// # Panics
///
/// Panics outside the application.
pub async fn active<F>(feature: F) -> Result<bool>
where
    F: __Global + __For<<F as __Global>::Scope>,
{
    F::Scope::SCOPE.features().active(feature).await
}

/// The application-wide feature's value, which is `bool`, or `Option<T>` for a rich value. For
/// an [`AnyFlag`], it's the value's JSON, and `false` when inactive.
///
/// # Errors
///
/// Fails as [`active`] does.
///
/// # Panics
///
/// Panics outside the application.
pub async fn value<F>(feature: F) -> Result<F::Value>
where
    F: __Global + __For<<F as __Global>::Scope>,
{
    F::Scope::SCOPE.features().value(feature).await
}

/// Store `true` for the application-wide feature.
///
/// # Errors
///
/// Fails when the store fails, or for an [`AnyFlag`] that doesn't fit.
///
/// # Panics
///
/// Panics outside the application.
pub async fn activate<F>(feature: F) -> Result<()>
where
    F: __Global + __For<<F as __Global>::Scope> + __Activate,
{
    F::Scope::SCOPE.features().activate(feature).await
}

/// Store `Some(value)` for the application-wide feature.
///
/// Takes an owned value or a reference to it. Owned values move into storage; borrowed values are
/// cloned. An [`AnyFlag`] takes owned or borrowed JSON instead.
///
/// ```no_run,standalone_crate
/// # use laravel::feature::{self, flag};
/// # #[flag(name = "purchase-button")] fn purchase_button() -> Option<String> { None }
/// # async fn example() -> laravel::Result<()> {
/// let color = "tart-orange".to_owned();
/// feature::activate_with(purchase_button, &color).await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails when the value doesn't serialize or the store fails, or for an [`AnyFlag`] that doesn't fit.
///
/// # Panics
///
/// Panics outside the application.
pub async fn activate_with<F, T>(feature: F, value: T) -> Result<()>
where
    F: __Global + __For<<F as __Global>::Scope> + __ActivateWith<T>,
{
    F::Scope::SCOPE.features().activate_with(feature, value).await
}

/// Store the inactive value, `false` or `None`, for the application-wide feature.
///
/// # Errors
///
/// Fails when the store fails, or for an [`AnyFlag`] that doesn't fit.
///
/// # Panics
///
/// Panics outside the application.
pub async fn deactivate<F>(feature: F) -> Result<()>
where
    F: __Global + __For<<F as __Global>::Scope>,
{
    F::Scope::SCOPE.features().deactivate(feature).await
}

/// Delete the application-wide feature's stored value, so the next check resolves it again.
///
/// # Errors
///
/// Fails when the store fails, or for an [`AnyFlag`] that doesn't fit.
///
/// # Panics
///
/// Panics outside the application.
pub async fn forget<F>(feature: F) -> Result<()>
where
    F: __Global + __For<<F as __Global>::Scope>,
{
    F::Scope::SCOPE.features().forget(feature).await
}

/// The value of every application-wide feature, keyed by stored name, as JSON. Inactive values
/// are `false`. A scope's [`Features::all`] lists that scope's features.
///
/// # Errors
///
/// Fails as [`active`] does, for any of the features.
///
/// # Panics
///
/// Panics outside the application.
pub async fn all() -> Result<serde_json::Map<String, serde_json::Value>> {
    ().features().all().await
}

/// Features for a visitor who isn't logged in, of the scope type `S`. A feature that takes
/// `Option<&User>` runs for guests with `None`, and every guest shares its value. A feature that
/// takes `&User` is inactive for guests, and changing it for one fails.
///
/// ```no_run,standalone_crate
/// # use laravel::feature::{self, flag, HasFeatures, ScopeKey};
/// # pub struct User;
/// # impl HasFeatures for User {
/// #     fn feature_key(&self) -> ScopeKey { ScopeKey::new("User", 1) }
/// # }
/// # #[flag] fn holiday_banner(user: Option<&User>) -> bool { user.is_none() }
/// # async fn example(user: Option<User>) -> laravel::Result<()> {
/// let features = match &user {
///     Some(user) => user.features(),
///     None => feature::guest::<User>(),
/// };
/// let banner = features.active(holiday_banner).await?;
/// # Ok(()) }
/// ```
#[must_use]
pub fn guest<S: HasFeatures>() -> Features<'static, S> {
    Features { scope: None }
}

/// Read the feature's values for many scopes with one store query, and resolve the missing ones,
/// so later checks for those scopes in this context don't query. Scopes this context already
/// checked keep their values.
///
/// ```no_run,standalone_crate
/// # use laravel::feature::{self, flag, HasFeatures, ScopeKey};
/// # pub struct Team;
/// # impl HasFeatures for Team {
/// #     fn feature_key(&self) -> ScopeKey { ScopeKey::new("Team", 1) }
/// # }
/// # #[flag] fn billing_v2(_team: &Team) -> bool { true }
/// # async fn example(teams: Vec<Team>) -> laravel::Result<()> {
/// feature::load(billing_v2, &teams).await?;
///
/// for team in &teams {
///     let billing = team.features().active(billing_v2).await?;
///     // ...
/// }
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails when the store or the feature's function fails.
///
/// # Panics
///
/// Panics outside the application.
pub async fn load<'s, F: Feature>(feature: F, scopes: impl IntoIterator<Item = &'s F::Scope>) -> Result<()> {
    let _ = feature;

    check::load::<F>(scopes).await
}

/// Change a feature's stored values for every scope at once, as
/// `feature::everyone().forget(new_api)`. See [`Everyone`].
pub fn everyone() -> Everyone {
    Everyone(())
}

/// Make every check of the feature return this value, for every scope, for the rest of the
/// application's life, without reading or writing the store. Meant for tests, where each test
/// gets an application of its own.
///
/// ```no_run,standalone_crate
/// # use laravel::feature::{self, flag};
/// # #[flag] fn new_api() -> bool { false }
/// # async fn example() {
/// feature::fake(new_api, true);
/// # }
/// ```
///
/// # Panics
///
/// Panics outside the application, or when the value doesn't serialize.
#[track_caller]
#[expect(
    clippy::needless_pass_by_value,
    reason = "callers pin a value, as in `fake(new_api, true)`"
)]
pub fn fake<F: Feature>(feature: F, value: F::Value) {
    let _ = feature;
    let json = sealed::Sealed::to_json(&value)
        .unwrap_or_else(|error| panic!("the fake value of the `{}` feature doesn't serialize: {error}", F::NAME));

    Context::expect("laravel::feature::fake()")
        .feature_fakes()
        .insert(F::NAME, check::Fake::Value(json));
}

/// Make every check of the feature return what the closure returns, for the rest of the
/// application's life, so a test gives scopes different values. The closure takes what the
/// feature's function takes, such as `&User`, and returns the feature's value:
///
/// ```no_run,standalone_crate
/// # use laravel::feature::{self, flag};
/// # pub struct User { id: i64 }
/// # impl laravel::feature::HasFeatures for User {
/// #     fn feature_key(&self) -> laravel::feature::ScopeKey { laravel::feature::ScopeKey::new("User", self.id) }
/// # }
/// # #[flag] fn new_api(_user: &User) -> bool { false }
/// # async fn example() {
/// feature::fake_using(new_api, |user| user.id == 1);
/// # }
/// ```
///
/// The closure runs on every check, as the feature's `before` hook does, and nothing is stored.
/// Like the function, it doesn't run for a guest when the feature takes `&User`, so the feature is
/// inactive for guests.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn fake_using<F: Feature>(feature: F, using: impl for<'a> Fn(F::__Input<'a>) -> F::Value + Send + Sync + 'static) {
    let _ = feature;
    let using: check::Using<F> = Box::new(using);

    Context::expect("laravel::feature::fake_using()")
        .feature_fakes()
        .insert(F::NAME, check::Fake::Using(std::sync::Arc::new(using)));
}

/// Features for one scope, from [`HasFeatures::features`], or for a guest, from [`guest`]. Each
/// method takes a feature of the scope's type, which the compiler checks, or an [`AnyFlag`],
/// whose scope type the method checks when it runs.
#[derive(Debug, Clone, Copy)]
pub struct Features<'a, S> {
    scope: Option<&'a S>,
}

impl<S: HasFeatures> Features<'_, S> {
    /// Whether the feature is active for this scope, meaning `true`, or `Some` for a rich value.
    ///
    /// # Errors
    ///
    /// Fails when the store or the feature's function fails, or for an [`AnyFlag`] that doesn't fit.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn active<F: __For<S>>(&self, feature: F) -> Result<bool> {
        Ok(F::__is_active(&self.value(feature).await?))
    }

    /// The feature's value for this scope, which is `bool`, or `Option<T>` for a rich value. For an
    /// [`AnyFlag`], it's the value's JSON, and `false` when inactive.
    ///
    /// # Errors
    ///
    /// Fails as [`active`](Self::active) does.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn value<F: __For<S>>(&self, feature: F) -> Result<F::Value> {
        feature.__value(self.scope).await
    }

    /// Store `true` for this scope.
    ///
    /// # Errors
    ///
    /// Fails when the store fails, or for a guest when the feature doesn't run for guests. Fails for
    /// an [`AnyFlag`] that doesn't fit.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn activate<F: __For<S> + __Activate>(&self, feature: F) -> Result<()> {
        feature.__write(self.scope, Some(feature.__active()?)).await
    }

    /// Store `Some(value)` for this scope.
    ///
    /// Takes an owned value or a reference to it. Owned values move into storage; borrowed values
    /// are cloned. An [`AnyFlag`] takes owned or borrowed JSON instead.
    ///
    /// # Errors
    ///
    /// Fails as [`activate`](Self::activate) does, or when the value doesn't serialize.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn activate_with<F, T>(&self, feature: F, value: T) -> Result<()>
    where
        F: __For<S> + __ActivateWith<T>,
    {
        feature.__write(self.scope, Some(feature.__with(value)?)).await
    }

    /// Store the inactive value, `false` or `None`, for this scope.
    ///
    /// # Errors
    ///
    /// Fails as [`activate`](Self::activate) does.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn deactivate<F: __For<S>>(&self, feature: F) -> Result<()> {
        feature.__write(self.scope, Some(F::__inactive())).await
    }

    /// Delete this scope's stored value, so the next check resolves it again.
    ///
    /// # Errors
    ///
    /// Fails as [`activate`](Self::activate) does.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn forget<F: __For<S>>(&self, feature: F) -> Result<()> {
        feature.__write(self.scope, None).await
    }

    /// The value of every feature of this scope's type, keyed by stored name, as JSON. Inactive
    /// values are `false`. One store query reads the stored values. Share it with pages, such as
    /// Inertia's shared props. [`ShareFeatures`] shares a user's features with templates.
    ///
    /// ```no_run
    /// # #[derive(Clone, laravel::auth::Authenticatable)]
    /// # pub struct User { id: i64, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
    /// use laravel::feature::HasFeatures;
    ///
    /// # async fn example(user: User) -> laravel::Result<()> {
    /// let features = user.features().all().await?;
    /// let new_api = features["new_api"] == true;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails as [`active`](Self::active) does, for any of the features.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn all(&self) -> Result<serde_json::Map<String, serde_json::Value>> {
        all_for(self.scope).await
    }

    /// The flag with this stored name: one the application defines, as [`find`] returns, or an
    /// external flag that the [store](FeatureStore::defined_for) defines for this scope, such as a
    /// feature flag service's. `None` when neither defines it.
    ///
    /// ```no_run
    /// # #[derive(Clone, laravel::auth::Authenticatable)]
    /// # pub struct User { id: i64, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
    /// use laravel::feature::HasFeatures;
    ///
    /// # async fn example(user: User) -> laravel::Result<()> {
    /// if let Some(flag) = user.features().find("new-onboarding").await? {
    ///     let active = user.features().active(flag).await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store fails.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn find(&self, name: &str) -> Result<Option<AnyFlag>> {
        if let Some(flag) = find(name) {
            return Ok(Some(flag));
        }

        let store = crate::resolve::<Store>().await?;
        let defined = store.defined_for(&check::key_of(self.scope)).await?;

        Ok(defined
            .into_iter()
            .find(|defined| defined == name)
            .map(|name| AnyFlag::external(any::intern(name))))
    }
}

/// Changes to a feature's stored values for every scope, from [`everyone`]. Scopes without a
/// stored value still resolve the feature on their next check, so change its function too when a
/// rollout is final.
#[derive(Debug)]
pub struct Everyone(());

impl Everyone {
    /// Store `true` over every stored value.
    ///
    /// # Errors
    ///
    /// Fails when the store fails, or for an [`AnyFlag`] that doesn't fit.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn activate<F: __Activate>(&self, feature: F) -> Result<()> {
        feature.__write_everyone(Some(feature.__active()?)).await
    }

    /// Store `Some(value)` over every stored value.
    ///
    /// Takes an owned value or a reference to it. Owned values move into storage; borrowed values
    /// are cloned. An [`AnyFlag`] takes owned or borrowed JSON instead.
    ///
    /// # Errors
    ///
    /// Fails when the value doesn't serialize or the store fails, or for an [`AnyFlag`] that doesn't fit.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn activate_with<F: __ActivateWith<T>, T>(&self, feature: F, value: T) -> Result<()> {
        feature.__write_everyone(Some(feature.__with(value)?)).await
    }

    /// Store the inactive value, `false` or `None`, over every stored value.
    ///
    /// # Errors
    ///
    /// Fails when the store fails, or for an [`AnyFlag`] that doesn't fit.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn deactivate<F: __Flag>(&self, feature: F) -> Result<()> {
        feature.__write_everyone(Some(F::__inactive())).await
    }

    /// Delete every stored value of the feature, so every scope resolves it again.
    ///
    /// # Errors
    ///
    /// Fails when the store fails, or for an [`AnyFlag`] that doesn't fit.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    pub async fn forget<F: __Flag>(&self, feature: F) -> Result<()> {
        feature.__write_everyone(None).await
    }
}

/// A scope whose type a [`__Registration`] knows, or `None` for a guest.
type Erased<'a> = Option<&'a (dyn Any + Send + Sync)>;

/// One `#[flag]`, for [`AnyFlag`], [`Features::all`], [`ShareFeatures`], and
/// `feature:purge --except-defined`.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    name: &'static str,
    type_name: fn() -> &'static str,
    scope: fn() -> TypeId,
    scope_name: fn() -> &'static str,
    rich: bool,
    lookup: fn(&Context, Erased<'_>) -> Result<check::Lookup<serde_json::Value>>,
    settle: Settle,
    value: for<'a> fn(Erased<'a>) -> BoxFuture<'a, Result<serde_json::Value>>,
    write: for<'a> fn(Erased<'a>, Option<serde_json::Value>) -> BoxFuture<'a, Result<()>>,
    write_everyone: fn(Option<serde_json::Value>) -> BoxFuture<'static, Result<()>>,
}

/// [`check::settle`] for one feature, with its value as JSON.
type Settle = for<'a> fn(
    &'a Context,
    &'a Store,
    Erased<'a>,
    ScopeKey,
    Option<String>,
) -> BoxFuture<'a, Result<serde_json::Value>>;

impl __Registration {
    #[must_use]
    pub const fn new<F: Feature>() -> Self {
        Self {
            name: F::NAME,
            type_name: std::any::type_name::<F>,
            scope: TypeId::of::<F::Scope>,
            scope_name: std::any::type_name::<F::Scope>,
            rich: <F::Value as sealed::Sealed>::RICH,
            lookup: lookup_json::<F>,
            settle: settle_json::<F>,
            value: value_json::<F>,
            write: write_json::<F>,
            write_everyone: write_everyone_json::<F>,
        }
    }
}

inventory::collect!(__Registration);

fn lookup_json<F: Feature>(context: &Context, scope: Erased<'_>) -> Result<check::Lookup<serde_json::Value>> {
    Ok(match check::lookup::<F>(context, downcast::<F>(scope)) {
        check::Lookup::Decided(value) => check::Lookup::Decided(sealed::Sealed::to_json(&value)?),
        check::Lookup::Missing(key) => check::Lookup::Missing(key),
    })
}

fn settle_json<'a, F: Feature>(
    context: &'a Context,
    store: &'a Store,
    scope: Erased<'a>,
    key: ScopeKey,
    stored: Option<String>,
) -> BoxFuture<'a, Result<serde_json::Value>> {
    Box::pin(async move {
        let value = check::settle::<F>(context, store, downcast::<F>(scope), key, stored).await?;

        sealed::Sealed::to_json(&value)
    })
}

fn value_json<F: Feature>(scope: Erased<'_>) -> BoxFuture<'_, Result<serde_json::Value>> {
    Box::pin(async move { sealed::Sealed::to_json(&check::value::<F>(downcast::<F>(scope)).await?) })
}

fn write_json<F: Feature>(scope: Erased<'_>, value: Option<serde_json::Value>) -> BoxFuture<'_, Result<()>> {
    Box::pin(async move { check::write::<F>(downcast::<F>(scope), decode::<F>(value)?).await })
}

fn write_everyone_json<F: Feature>(value: Option<serde_json::Value>) -> BoxFuture<'static, Result<()>> {
    Box::pin(async move { check::write_everyone::<F>(decode::<F>(value)?).await })
}

/// The flag's value from an [`AnyFlag`]'s JSON, or a `422` naming the flag when it doesn't fit.
fn decode<F: Feature>(value: Option<serde_json::Value>) -> Result<Option<F::Value>> {
    value
        .map(sealed::Sealed::decode)
        .transpose()
        .map_err(|error| crate::abort_with(422, format!("The value doesn't fit the `{}` flag: {error}", F::NAME)))
}

fn erase<S: HasFeatures>(scope: Option<&S>) -> Erased<'_> {
    scope.map(|scope| scope as &(dyn Any + Send + Sync))
}

fn downcast<F: Feature>(scope: Erased<'_>) -> Option<&F::Scope> {
    scope.and_then(|scope| scope.downcast_ref::<F::Scope>())
}

/// Every registered feature of the scope type `S`, paired with the scope to check it for.
fn registered<S: HasFeatures>(scope: Option<&S>) -> impl Iterator<Item = (&'static __Registration, Erased<'_>)> {
    let scope = erase(scope);

    inventory::iter::<__Registration>
        .into_iter()
        .filter(|feature| (feature.scope)() == TypeId::of::<S>())
        .map(move |feature| (feature, scope))
}

async fn all_for<S: HasFeatures>(scope: Option<&S>) -> Result<serde_json::Map<String, serde_json::Value>> {
    let externals = check::externals(&[check::key_of(scope)]).await?;

    check::values(registered(scope), externals).await
}
