use std::any::TypeId;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use serde_json::Value as Json;

use super::{__Activate, __ActivateWith, __Flag, __For, __Global, __Registration, HasFeatures, Input, check, erase};
use crate::error::Result;

/// A flag found by its stored name when the application runs, for admin pages and APIs that
/// receive a name. Every method that takes a `#[flag]` takes an `AnyFlag` too:
///
/// ```no_run
/// # #[derive(Clone, laravel::auth::Authenticatable)]
/// # pub struct User { id: i64, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
/// use laravel::OrAbort;
/// use laravel::feature::{self, HasFeatures};
///
/// # async fn example(user: User, name: &str, value: Option<serde_json::Value>) -> laravel::Result<()> {
/// let flag = feature::find(name).or_abort(404)?;
///
/// match value {
///     Some(value) => user.features().activate_with(flag, value).await?,
///     None => user.features().deactivate(flag).await?,
/// }
/// # Ok(()) }
/// ```
///
/// With an `AnyFlag`, `value` returns the flag's JSON, which is `false` when inactive, and
/// `activate_with` takes owned or borrowed JSON, which must fit the flag's value type. Borrowed
/// JSON is cloned before storage. The checks a `#[flag]` gets when it compiles happen when the
/// method runs, and fail it:
///
/// - JSON that doesn't fit the value type is a `422` naming the flag, and nothing is stored.
/// - A flag of another scope type, such as a team flag on `user.features()`, is a `500`.
/// - `activate` on a rich flag, and `activate_with` on a `bool` flag, are a `500`.
///
/// An external flag, which a [store](super::FeatureStore::defined_for) defines and
/// [`Features::find`](super::Features::find) returns, has no function or value type. Its value is
/// whatever JSON the store holds, `false` when it holds none, and both `activate` and
/// `activate_with` store one.
#[derive(Clone, Copy)]
pub struct AnyFlag(Kind);

#[derive(Clone, Copy)]
enum Kind {
    Defined(&'static __Registration),
    External(&'static str),
}

impl AnyFlag {
    /// The stored name, such as `purchase-button`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self.0 {
            Kind::Defined(flag) => flag.name,
            Kind::External(name) => name,
        }
    }

    pub(super) const fn external(name: &'static str) -> Self {
        Self(Kind::External(name))
    }

    /// Whether a store defines the flag, rather than a `#[flag]` in the application's code.
    #[must_use]
    pub fn is_external(self) -> bool {
        matches!(self.0, Kind::External(_))
    }

    /// Whether the flag has a rich value, `Option<T>`, which `activate_with` stores. A flag
    /// that isn't rich is a `bool`, which `activate` stores. An external flag isn't rich, and
    /// takes either.
    #[must_use]
    pub fn is_rich(self) -> bool {
        match self.0 {
            Kind::Defined(flag) => flag.rich,
            Kind::External(_) => false,
        }
    }

    /// Whether the flag is checked for the scope type `S`, such as `User`. Application-wide flags
    /// are for `()`. An external flag is for every scope type, since its store found it for a
    /// scope.
    ///
    /// ```no_run
    /// # #[derive(Clone, laravel::auth::Authenticatable)]
    /// # pub struct User { id: i64, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
    /// use laravel::feature;
    ///
    /// let user_flags: Vec<&str> = feature::defined()
    ///     .filter(|flag| flag.is_for::<User>())
    ///     .map(|flag| flag.name())
    ///     .collect();
    /// ```
    #[must_use]
    pub fn is_for<S: HasFeatures>(self) -> bool {
        match self.0 {
            Kind::Defined(flag) => (flag.scope)() == TypeId::of::<S>(),
            Kind::External(_) => true,
        }
    }

    fn expect_scope<S: HasFeatures>(flag: &'static __Registration) -> Result<()> {
        if (flag.scope)() == TypeId::of::<S>() {
            return Ok(());
        }

        Err(crate::abort_with(
            500,
            format!(
                "the `{}` flag is checked for `{}`, not `{}`",
                flag.name,
                (flag.scope_name)(),
                std::any::type_name::<S>()
            ),
        ))
    }
}

impl fmt::Debug for AnyFlag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AnyFlag").field(&self.name()).finish()
    }
}

/// The flag with this stored name, or `None` when the application doesn't define one.
///
/// ```no_run
/// use laravel::feature;
///
/// # async fn example() -> laravel::Result<()> {
/// if let Some(flag) = feature::find("maintenance_banner") {
///     feature::deactivate(flag).await?;
/// }
/// # Ok(()) }
/// ```
#[must_use]
pub fn find(name: &str) -> Option<AnyFlag> {
    inventory::iter::<__Registration>
        .into_iter()
        .find(|flag| flag.name == name)
        .map(|flag| AnyFlag(Kind::Defined(flag)))
}

/// The name as a `&'static str`, leaked once for each distinct name. External names come from
/// the store, which defines a bounded set of flags.
pub(super) fn intern(name: String) -> &'static str {
    static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(interned) = names.get(name.as_str()) {
        return interned;
    }
    let interned: &'static str = Box::leak(name.into_boxed_str());
    names.insert(interned);

    interned
}

/// The defined name that differs from `name` only by `-` and `_`, such as `holiday_banner` for
/// `holiday-banner`, for errors about an unknown name.
pub(super) fn similar(name: &str) -> Option<&'static str> {
    let unify = |name: &str| name.replace('-', "_");
    let wanted = unify(name);

    defined()
        .map(AnyFlag::name)
        .find(|defined| *defined != name && unify(defined) == wanted)
}

/// Every flag the application defines, sorted by stored name.
pub fn defined() -> impl Iterator<Item = AnyFlag> {
    let mut flags: Vec<AnyFlag> = inventory::iter::<__Registration>
        .into_iter()
        .map(|flag| AnyFlag(Kind::Defined(flag)))
        .collect();
    flags.sort_unstable_by_key(|flag| flag.name());

    flags.into_iter()
}

impl __Flag for AnyFlag {
    type Value = Json;

    fn __is_active(value: &Json) -> bool {
        *value != Json::Bool(false)
    }

    fn __inactive() -> Json {
        Json::Bool(false)
    }

    async fn __write_everyone(self, value: Option<Json>) -> Result<()> {
        match self.0 {
            Kind::Defined(flag) => (flag.write_everyone)(value).await,
            Kind::External(name) => check::external_write_everyone(name, value).await,
        }
    }
}

impl<S: HasFeatures> __For<S> for AnyFlag {
    async fn __value(self, scope: Option<&S>) -> Result<Json> {
        match self.0 {
            Kind::Defined(flag) => {
                Self::expect_scope::<S>(flag)?;
                (flag.value)(erase(scope)).await
            }
            Kind::External(name) => check::external_value(name, check::key_of(scope)).await,
        }
    }

    async fn __write(self, scope: Option<&S>, value: Option<Json>) -> Result<()> {
        match self.0 {
            Kind::Defined(flag) => {
                Self::expect_scope::<S>(flag)?;
                (flag.write)(erase(scope), value).await
            }
            Kind::External(name) => check::external_write(name, check::key_of(scope), value).await,
        }
    }
}

impl __Activate for AnyFlag {
    fn __active(self) -> Result<Json> {
        if self.is_rich() {
            return Err(crate::abort_with(
                500,
                format!(
                    "the `{}` flag has a rich value, so it activates with `activate_with`",
                    self.name()
                ),
            ));
        }

        Ok(Json::Bool(true))
    }
}

impl<I: Into<Input<Json>>> __ActivateWith<I> for AnyFlag {
    fn __with(self, value: I) -> Result<Json> {
        let value = value.into().0;

        if !self.is_rich() && !self.is_external() {
            return Err(crate::abort_with(
                500,
                format!(
                    "the `{}` flag is a `bool`, so it activates with `activate`",
                    self.name()
                ),
            ));
        }
        if value == Json::Bool(false) {
            return Err(crate::abort_with(
                422,
                format!(
                    "The `{}` flag's value can't be `false`. Deactivate it instead.",
                    self.name()
                ),
            ));
        }

        Ok(value)
    }
}

impl __Global for AnyFlag {
    type Scope = ();
}
