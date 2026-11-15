use std::any::{Any, TypeId};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::FromRequestParts;
use http::request::Parts;
use sha1::{Digest, Sha1};
use subtle::ConstantTimeEq;

use super::{Auth, Authenticatable, Pages, Provider, Registry};
use crate::error::{Error, Result};
use crate::http::Request;
use crate::mail::{self, Address, Mailable, Message};
use crate::routing::signed::temporary_signed_route_to;
use crate::view::{data, view};

/// How long a verification link works.
const LIFETIME: Duration = Duration::from_secs(60 * 60);

/// A verification link that was sent to another user, or to an address the logged-in user no
/// longer has. [`EmailVerification::verify`] fails with it, with a `403`.
///
/// Render it to offer a new link, as for an [`InvalidSignature`](crate::url::InvalidSignature):
///
/// ```no_run
/// use laravel::auth::InvalidVerificationLink;
///
/// laravel::Application::configure().with_exceptions(|exceptions, _| {
///     exceptions.render(|_: &InvalidVerificationLink, _request, status| {
///         Some((status, "This link isn't for your current email address. Please request a new one."))
///     });
/// });
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("This verification link is invalid.")]
pub struct InvalidVerificationLink;

/// A user who verifies their email address before using parts of the application.
///
/// Derive it. The derive reads the `email` and `email_verified_at` fields:
///
/// ```
/// use laravel::auth::{Authenticatable, MustVerifyEmail, RememberToken};
/// use laravel::hash::PasswordHash;
/// use laravel::time::Timestamp;
///
/// #[derive(Clone, Authenticatable, MustVerifyEmail)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub email_verified_at: Option<Timestamp>,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<RememberToken>,
/// }
/// ```
///
/// Deriving it turns on email verification for the session guard's users: [`EmailVerification`]
/// sends and checks links, and [`EnsureEmailIsVerified`](super::EnsureEmailIsVerified) keeps users
/// who haven't verified their email out of routes. The provider stores verifications with
/// [`UserProvider::mark_email_as_verified`](super::UserProvider::mark_email_as_verified).
///
/// The email field is a `String`. The verification field is an `Option` of a
/// [`Timestamp`](crate::time::Timestamp), a [`civil::DateTime`](crate::time::civil::DateTime), or a
/// [`Zoned`](crate::time::Zoned), or a `bool`. Mark fields with other names with `#[auth(email)]`
/// or `#[auth(email_verified_at)]`. The derive is the only way to implement the trait, because it
/// registers the user type with the session guard, and it doesn't work on generic structs.
///
/// A struct without one of the two fields doesn't compile:
///
/// ```compile_fail
/// #[derive(Clone, laravel::auth::MustVerifyEmail)]
/// pub struct User {
///     pub email: String,
/// }
/// ```
///
/// Neither does an implementation written by hand, which the session guard wouldn't know about:
///
/// ```compile_fail
/// # use laravel::auth::{Authenticatable, MustVerifyEmail};
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone, Authenticatable)]
/// # pub struct User { pub id: i64, pub email: String, pub password: Option<PasswordHash>, pub remember_token: Option<laravel::auth::RememberToken> }
/// impl MustVerifyEmail for User {
///     fn email_for_verification(&self) -> &str { &self.email }
///     fn has_verified_email(&self) -> bool { true }
/// }
/// ```
pub trait MustVerifyEmail: Authenticatable + super::__private::DerivedMustVerifyEmail {
    /// The address that verification emails go to. A verification link works only while the user
    /// still has this address.
    fn email_for_verification(&self) -> &str;

    /// Whether the user has verified their email address.
    fn has_verified_email(&self) -> bool;
}

/// A user type that derives [`MustVerifyEmail`], which `#[derive(MustVerifyEmail)]` registers, so
/// the session guard verifies the emails of users of that type.
#[doc(hidden)]
#[derive(Debug)]
pub struct __VerifiedUser {
    pub user: fn() -> TypeId,
    pub verified: fn(&dyn Any) -> bool,
    pub verify: fn(&mut dyn Any),
}

inventory::collect!(__VerifiedUser);

/// The registration of `U`, when `U` derives [`MustVerifyEmail`].
fn registered<U: 'static>() -> Option<&'static __VerifiedUser> {
    inventory::iter::<__VerifiedUser>
        .into_iter()
        .find(|registered| (registered.user)() == TypeId::of::<U>())
}

/// Whether a user of type `U` has verified their email, when `U` derives [`MustVerifyEmail`].
pub(crate) fn verified_of<U: 'static>() -> Option<fn(&dyn Any) -> bool> {
    registered::<U>().map(|registered| registered.verified)
}

/// Record on a user of type `U` that they verified their email now, when `U` derives
/// [`MustVerifyEmail`].
#[cfg(feature = "database")]
pub(crate) fn verify_of<U: 'static>() -> Option<fn(&mut dyn Any)> {
    registered::<U>().map(|registered| registered.verify)
}

/// Email verification for users of type `U`: sending verification links, and verifying emails
/// with them.
///
/// Take it as a handler argument, on routes in the `web` group, where the session guard logs in
/// users of type `U`:
///
/// ```no_run
/// # mod app {
/// # use laravel::auth::{Authenticatable, MustVerifyEmail};
/// # use laravel::hash::PasswordHash;
/// # use laravel::mail::Address;
/// # #[derive(Clone, Authenticatable, MustVerifyEmail)]
/// # pub struct User {
/// #     pub id: u64,
/// #     pub email: String,
/// #     pub email_verified_at: Option<laravel::time::Timestamp>,
/// #     pub password: Option<PasswordHash>,
/// #     pub remember_token: Option<laravel::auth::RememberToken>,
/// # }
/// # impl From<&User> for Address { fn from(user: &User) -> Self { Address::new(&user.email) } }
/// # }
/// # mod dashboard { pub async fn show() {} }
/// # use app::*;
/// use laravel::auth::{Authenticated, EmailVerification};
/// use laravel::prelude::*;
///
/// async fn resend(user: Authenticated<User>, verification: EmailVerification<User>) -> laravel::Result<Redirect> {
///     verification.send_link(&user).await?;
///
///     Ok(Redirect::back().with("status", "We've sent you a new verification link."))
/// }
///
/// #[laravel::auth::page(verify_email)]
/// async fn verify(verification: EmailVerification<User>) -> laravel::Result<Redirect> {
///     verification.verify().await?;
///
///     Ok(Redirect::intended(dashboard::show, ()))
/// }
/// ```
///
/// A link is a temporary signed URL that works for 60 minutes, and only while the user has the
/// email address it was sent to. Links need no storage, so sending a new one leaves earlier ones
/// working.
pub struct EmailVerification<U: MustVerifyEmail> {
    auth: Auth<U>,
    provider: Arc<dyn Provider<U>>,
    request: Request,
    pages: Pages,
}

impl<U: MustVerifyEmail> fmt::Debug for EmailVerification<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmailVerification").finish_non_exhaustive()
    }
}

impl<U: MustVerifyEmail, S: Send + Sync> FromRequestParts<S> for EmailVerification<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        let services = super::services(&parts.extensions)?.clone();
        let registry = services.resolve::<Registry>().await?;
        let definition = registry.definition::<U>()?;

        Ok(Self {
            auth: Auth::of(parts).await?,
            provider: (definition.provider)(services).await?,
            request: Request::from_http(http::Request::from_parts(parts.clone(), Body::empty())),
            pages: registry.pages,
        })
    }
}

impl<U: MustVerifyEmail> EmailVerification<U> {
    /// Emails the user a link that verifies their email address. Does nothing for a user who has
    /// already verified it.
    ///
    /// It queues a [`VerificationEmail`] with the user's [`url`](Self::url) to `mail::to(&user)`,
    /// so `&U` must convert into an [`Address`].
    ///
    /// # Errors
    ///
    /// Fails as [`url`](Self::url) does, or when the email can't be rendered or queued.
    pub async fn send_link(&self, user: &U) -> Result<()>
    where
        for<'a> &'a U: Into<Address>,
    {
        if user.has_verified_email() {
            return Ok(());
        }

        mail::to(user).queue(VerificationEmail { url: self.url(user)? }).await
    }

    /// Returns the link that verifies the user's email address, for an email of your own. It opens the
    /// handler marked [`#[laravel::auth::page(verify_email)]`](macro@super::page), with the user's ID and a
    /// hash of their email address as the route's `{id}` and `{hash}` parameters, and works for 60
    /// minutes.
    ///
    /// # Errors
    ///
    /// Fails when no handler is marked `#[laravel::auth::page(verify_email)]`, when there's no `APP_KEY` to
    /// sign the link with, or when the user's ID can't be serialized.
    pub fn url(&self, user: &U) -> Result<String> {
        let page = self.pages.verify_email.ok_or_else(|| {
            crate::error::fail(
                "verification links need a page to open: mark the handler that verifies emails \
                 `#[laravel::auth::page(verify_email)]`",
            )
        })?;

        temporary_signed_route_to(
            page.handler,
            LIFETIME,
            [
                ("id", super::id_string(&user.auth_id())?),
                ("hash", hash(user.email_for_verification())),
            ],
        )
    }

    /// Verify the logged-in user's email address with the link the request opened, and return the
    /// user. A user who already verified their email gets the same result, so opening a link
    /// twice works.
    ///
    /// It checks that the link is signed and hasn't expired, and that it was sent to the logged-in
    /// user at their current address. Then it stores the verification with the provider's
    /// [`mark_email_as_verified`](super::UserProvider::mark_email_as_verified), and dispatches
    /// [`Verified`](super::events::Verified).
    ///
    /// # Errors
    ///
    /// A guest gets what [`Authenticate`](super::Authenticate) gives them, so they come back to the
    /// link once they log in. A link that was changed, never signed, or has expired fails with a
    /// `403` [`InvalidSignature`](crate::url::InvalidSignature). A link for another user, or for
    /// an address the user no longer has, fails with a `403` [`InvalidVerificationLink`]. Fails
    /// when the provider or a listener fails.
    pub async fn verify(&self) -> Result<U> {
        let Some(user) = self.auth.user().await? else {
            return Err(super::unauthenticated());
        };
        self.request
            .validate_signature(&[])
            .map_err(|invalid| Error::new(403, invalid))?;

        let id = super::id_string(&user.auth_id())?;
        let hash = hash(user.email_for_verification());
        let matches = |name, expected: &str| {
            let given = self.request.route(name).unwrap_or_default();
            bool::from(given.as_bytes().ct_eq(expected.as_bytes()))
        };
        if !(matches("id", &id) & matches("hash", &hash)) {
            return Err(Error::new(403, InvalidVerificationLink));
        }
        if user.has_verified_email() {
            return Ok(user);
        }

        self.provider.mark_email_as_verified(&user).await?;
        let Some(user) = self.provider.find(&user.auth_id()).await? else {
            return Err(super::unauthenticated());
        };
        crate::event::dispatch(super::events::Verified { user: user.clone() }).await?;

        Ok(user)
    }
}

/// The email that [`EmailVerification::send_link`] queues. It shows a button that opens `url`,
/// and how long the link works.
///
/// Its view is `laravel::auth.verify-email`. To change it, copy the framework's
/// `resources/views/auth/verify-email.html` to
/// `resources/views/vendor/laravel/auth/verify-email.html` and edit the copy.
#[derive(Debug, Clone)]
pub struct VerificationEmail {
    /// The link that verifies the address, from [`EmailVerification::url`].
    pub url: String,
}

impl Mailable for VerificationEmail {
    fn build(&self) -> Result<Message> {
        let minutes = LIFETIME.as_secs() / 60;

        Ok(Message::new()
            .subject("Verify your email address")
            .view(view("laravel::auth.verify-email", data! { url => self.url, minutes })))
    }
}

/// The `{hash}` in a verification link: the SHA-1 of the email address, in hex, as Laravel Classic
/// makes it. The link's signature makes it unforgeable, so it only ties the link to the address.
fn hash(email: &str) -> String {
    hex::encode(Sha1::digest(email.as_bytes()))
}
