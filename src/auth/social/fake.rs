use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{Email, Error, Provider, Token, User};
use crate::context::{Context, Internals};
use crate::testing::{FakeGuard, FakeStack};

/// Skip the providers in tests: [`redirect`](super::redirect) records the provider and sends the
/// user to `https://social.fake/{provider}/authorize`, and [`user`](super::user) returns the
/// user given to [`with`](SocialFake::with), without a session or credentials.
///
/// ```no_run
/// use laravel::auth::social::{self, Provider, User};
///
/// let social = social::fake()
///     .with(Provider::GitHub, User::fake("1234").name("Taylor").verified_email("taylor@example.com"))
///     .denied(Provider::Google);
///
/// // Visit the redirect and callback routes...
///
/// social.assert_redirected(Provider::GitHub);
/// ```
///
/// The fake lasts while the handle is held, and every request and scope in the application
/// shares it. Other applications don't.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn fake() -> SocialFake {
    let fakes = Fakes::of(&Context::expect("laravel::auth::social::fake()"));

    SocialFake {
        recording: fakes.push(),
    }
}

/// An active social login fake, with assertions. [`fake()`] returns one.
#[must_use = "bind the social fake to a name, as in `let social = social::fake();`, because dropping it restores real logins, and `let _ = ..` drops it straight away"]
pub struct SocialFake {
    recording: FakeGuard<Recording>,
}

impl SocialFake {
    /// Log in as this user with the provider. The user's `provider` becomes `provider`.
    pub fn with(self, provider: Provider, user: impl Into<User>) -> Self {
        let mut user = user.into();
        user.provider = provider;
        self.recording
            .outcomes()
            .insert(provider, Outcome::User(Box::new(user)));
        self
    }

    /// Make [`user`](super::user) fail with [`Error::Denied`] for the provider, as when the user
    /// cancels the login.
    pub fn denied(self, provider: Provider) -> Self {
        self.recording.outcomes().insert(provider, Outcome::Denied);
        self
    }

    /// Assert that [`redirect`](super::redirect) sent the user to the provider.
    ///
    /// # Panics
    ///
    /// Panics when no redirect went to the provider.
    #[track_caller]
    pub fn assert_redirected(&self, provider: Provider) {
        let redirects = self
            .recording
            .redirects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();

        assert!(
            redirects.contains(&provider),
            "expected a redirect to `{provider}`, but the redirects went to {redirects:?}"
        );
    }
}

impl fmt::Debug for SocialFake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocialFake")
            .field("recording", &*self.recording)
            .finish()
    }
}

/// A user for [`SocialFake::with`]: [`User::fake`] starts one.
#[derive(Debug, Clone)]
#[must_use]
pub struct FakeUser(User);

impl User {
    /// A test user with this ID, for [`SocialFake::with`]. Its access token is `fake-token`, and
    /// it has no name or email until [`FakeUser::name`], [`FakeUser::verified_email`], or
    /// [`FakeUser::unverified_email`] adds them. Its `raw` profile is `null` until
    /// [`FakeUser::raw`] sets it.
    pub fn fake(id: impl Into<String>) -> FakeUser {
        FakeUser(Self {
            provider: Provider::Google,
            id: id.into(),
            name: None,
            nickname: None,
            email: None,
            avatar: None,
            token: Token {
                access: "fake-token".to_owned(),
                refresh: None,
                expires_at: None,
                scopes: Vec::new(),
            },
            raw: serde_json::Value::Null,
        })
    }
}

impl FakeUser {
    /// Give the test user a name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.0.name = Some(name.into());
        self
    }

    /// Give the test user the provider's raw profile, such as a Google ID token's claims, for
    /// code that reads [`User::raw`].
    pub fn raw(mut self, raw: serde_json::Value) -> Self {
        self.0.raw = raw;
        self
    }

    /// Give the test user an email address the provider verified.
    pub fn verified_email(mut self, address: impl Into<String>) -> Self {
        self.0.email = Some(Email {
            address: address.into(),
            verified: true,
        });
        self
    }

    /// Give the test user an email address the provider didn't verify.
    pub fn unverified_email(mut self, address: impl Into<String>) -> Self {
        self.0.email = Some(Email {
            address: address.into(),
            verified: false,
        });
        self
    }
}

impl From<FakeUser> for User {
    fn from(user: FakeUser) -> Self {
        user.0
    }
}

/// The application's active fakes.
#[derive(Debug, Default)]
pub(crate) struct Fakes(FakeStack<Recording>);

impl std::ops::Deref for Fakes {
    type Target = FakeStack<Recording>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Fakes {
    pub(super) fn of(context: &Context) -> Arc<Self> {
        context
            .services()
            .built()
            .expect("the application registers its social login fakes as an instance")
    }
}

#[derive(Debug, Default)]
pub(crate) struct Recording {
    outcomes: Mutex<HashMap<Provider, Outcome>>,
    redirects: Mutex<Vec<Provider>>,
}

#[derive(Debug, Clone)]
enum Outcome {
    User(Box<User>),
    Denied,
}

impl Recording {
    pub(super) fn record_redirect(&self, provider: Provider) {
        self.redirects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(provider);
    }

    pub(super) fn user(&self, provider: Provider) -> Result<User, Error> {
        let outcome = self.outcomes().get(&provider).cloned();

        match outcome {
            Some(Outcome::User(user)) => Ok(*user),
            Some(Outcome::Denied) => Err(Error::Denied),
            None => panic!(
                "`social::fake()` has no user for `{provider}`; add one with `.with(Provider::{provider:?}, User::fake(\"1\"))`"
            ),
        }
    }

    fn outcomes(&self) -> MutexGuard<'_, HashMap<Provider, Outcome>> {
        self.outcomes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
