//! The user provider for a model that derives `Authenticatable`.

use std::any::type_name;
use std::fmt;
use std::marker::PhantomData;
use std::panic::Location;
use std::sync::Arc;

use super::Model;
use super::lifecycle::Changes;
use super::query::{__query, key_is, query_of};
use super::update::save;
use super::write::key_of;
use crate::Result;
use crate::auth::__private::DerivedAuthenticatable;
use crate::auth::{Authenticatable, TwoFactorCredentials, UserProvider};
use crate::container::Container;
use crate::db::{Builder, Source, col};
use crate::hash::PasswordHash;

/// The [`UserProvider`] for a model that derives [`Authenticatable`](trait@Authenticatable), so the
/// session guard finds users with the model's queries:
///
/// ```no_run
/// use laravel::auth::{Authenticatable, RememberToken};
/// use laravel::hash::PasswordHash;
/// use laravel::model::{self, model};
///
/// #[model]
/// #[derive(Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     #[serde(skip)]
///     pub password: PasswordHash,
///     #[serde(skip)]
///     pub remember_token: Option<RememberToken>,
/// }
///
/// laravel::Application::configure().with_auth(|auth, _| {
///     auth.session::<model::Users<User>>();
/// });
/// ```
///
/// It finds a logged-in user by key, and a user logging in by the `email` field, or the field
/// marked `#[auth(username)]`. A model without either doesn't compile:
///
/// ```compile_fail,E0080
/// # use laravel::auth::{Authenticatable, RememberToken};
/// # use laravel::hash::PasswordHash;
/// # use laravel::model::{self, model};
/// #[model]
/// #[derive(Authenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub username: String,
///     #[serde(skip)]
///     pub password: PasswordHash,
///     #[serde(skip)]
///     pub remember_token: Option<RememberToken>,
/// }
///
/// laravel::Application::configure().with_auth(|auth, _| {
///     auth.session::<model::Users<User>>();
/// });
/// ```
///
/// A new password, an email verification, and new two-factor credentials update the model as
/// `update!` does: they run the
/// `updating` hook, set `updated_at`, and dispatch [`Updated`](super::Updated). A new remember
/// token is bookkeeping for the session guard, so it writes only its column, without a hook, an
/// event, or a new `updated_at`.
///
/// The provider has no conditions of its own. To keep some users from logging in, such as
/// suspended accounts, implement [`UserProvider`] for a service of your own with the model's
/// queries.
pub struct Users<M>(PhantomData<fn() -> M>);

impl<M> fmt::Debug for Users<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Users<{}>", type_name::<M>())
    }
}

impl<M> UserProvider for Users<M>
where
    M: Model + Authenticatable<Id = <M as Model>::Key> + DerivedAuthenticatable,
{
    type User = M;

    async fn find(&self, id: &M::Key) -> Result<Option<M>> {
        __query::<M>().find(id.clone()).await
    }

    fn __id_column() -> &'static str {
        M::META.key.name()
    }

    async fn find_for_login(&self, login: &str) -> Result<Option<M>> {
        let field = const {
            match M::USERNAME {
                Some(field) => field,
                None => panic!(
                    "`model::Users` finds users by their username: add an `email` field, or mark the username field \
                     with `#[auth(username)]`"
                ),
            }
        };
        let Some(column) = M::META.columns.iter().find(|column| column.field == field) else {
            return Err(crate::error::fail(format!(
                "`{}`'s username field, `{field}`, isn't a column",
                M::META.name
            )));
        };

        __query::<M>()
            .filter(col(format!("{}.{}", M::META.table, column.name)).eq(login.to_owned()))
            .first()
            .await
    }

    async fn update_password(&self, user: &M, password: &PasswordHash) -> Result<()> {
        let mut updated = user.clone();
        updated.set_password(password.clone());

        save(&mut updated, key_of(user), user.clone(), Vec::new(), Location::caller()).await
    }

    async fn update_remember_token(&self, user: &M, token: &str) -> Result<()> {
        let mut updated = user.clone();
        updated.set_remember_token(token.to_owned());
        let values = Changes::between(user.clone(), updated).values();

        Builder::<()>::new(query_of(user).on, Source::from(M::META.table))
            .filter(key_is::<M>(key_of(user)))
            .update(values)
            .await?;
        Ok(())
    }

    async fn mark_email_as_verified(&self, user: &M) -> Result<()> {
        let Some(verify) = crate::auth::verify_of::<M>() else {
            return Err(crate::error::fail(format!(
                "`{}` doesn't derive `MustVerifyEmail`",
                type_name::<M>()
            )));
        };
        let mut updated = user.clone();
        verify(&mut updated);

        save(&mut updated, key_of(user), user.clone(), Vec::new(), Location::caller()).await
    }

    async fn update_two_factor(&self, user: &M, two_factor: Option<&TwoFactorCredentials>) -> Result<()> {
        let Some(set) = crate::auth::set_credentials_of::<M>() else {
            return Err(crate::error::fail(format!(
                "`{}` doesn't derive `TwoFactorAuthenticatable`",
                type_name::<M>()
            )));
        };
        let mut updated = user.clone();
        set(&mut updated, two_factor.cloned())?;

        save(&mut updated, key_of(user), user.clone(), Vec::new(), Location::caller()).await
    }

    fn __resolve(_: Container) -> impl Future<Output = Result<Arc<Self>>> + Send {
        std::future::ready(Ok(Arc::new(Self(PhantomData))))
    }
}
