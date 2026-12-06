//! WebAuthn passkey registration, authentication, confirmation, and credential management.

pub mod browser;
mod config;
mod service;
mod store;

use std::any::Any;
use std::sync::Arc;

use futures_util::future::BoxFuture;

pub use self::config::PasskeyConfig;
pub use self::service::{Passkeys, VerifiedPasskey};
pub use self::store::{PasskeyStore, PasskeyUser, StoredPasskey};
pub use webauthn_rs::prelude::{
    AuthenticationResult, CreationChallengeResponse, CredentialID, Passkey, PublicKeyCredential,
    RegisterPublicKeyCredential, RequestChallengeResponse,
};

use self::store::{ErasedStore, resolve_store};
use super::{AuthConfig, Authenticatable};
use crate::container::Services;
use crate::error::Result;

type ResolveStore<U> = fn(Services) -> BoxFuture<'static, Result<Arc<dyn ErasedStore<U>>>>;

pub(super) trait ErasedDefinition: Any + Send + Sync {
    fn user_type(&self) -> &'static str;

    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

pub(crate) struct Definition<U: PasskeyUser> {
    pub(super) config: PasskeyConfig,
    pub(super) store: ResolveStore<U>,
}

impl<U: PasskeyUser> std::fmt::Debug for Definition<U> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Definition")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl<U: PasskeyUser> ErasedDefinition for Definition<U> {
    fn user_type(&self) -> &'static str {
        std::any::type_name::<U>()
    }

    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

impl AuthConfig {
    /// Enables passkeys for the session guard's users, persisted by `S`.
    ///
    /// The application remains responsible for its credential schema and routes. Laravel handles
    /// WebAuthn verification, expiring single-use ceremonies, rate limiting, and ownership checks.
    ///
    /// # Panics
    ///
    /// Panics when passkeys were already registered.
    #[track_caller]
    pub fn passkeys<S: PasskeyStore>(&mut self, config: PasskeyConfig) -> &mut Self {
        assert!(self.passkeys.is_none(), "passkeys are already registered");
        self.passkeys = Some(Arc::new(Definition::<S::User> {
            config,
            store: resolve_store::<S>,
        }));
        self
    }
}

pub(crate) fn mark_recent(session: &crate::session::Session) {
    session.put(service::RECENT_AUTHENTICATION, service::unix_timestamp());
}

pub(super) fn user_types_match<U: Authenticatable>(definition: &Arc<dyn ErasedDefinition>) -> bool {
    definition.user_type() == std::any::type_name::<U>()
}
