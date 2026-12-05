use std::fmt;
use std::marker::PhantomData;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::FromRequestParts;
use hmac::{Hmac, KeyInit, Mac};
use http::request::Parts;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use webauthn_rs::prelude::{
    CreationChallengeResponse, DiscoverableAuthentication, DiscoverableKey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential, RequestChallengeResponse, Uuid, Webauthn,
};

use super::store::ErasedStore;
use super::{CredentialID, PasskeyUser, StoredPasskey};
use crate::auth::{Access, Auth, Provider, Registry, services};
use crate::cache::{self, Repository};
use crate::error::{Error, Result, fail};
use crate::http::request::client_ip;
use crate::rate_limit;
use crate::session::Session;
use crate::str::try_random;
use crate::validation::InvalidInput;

const REGISTRATION_SESSION: &str = "_passkeys.registration";
const AUTHENTICATION_SESSION: &str = "_passkeys.authentication";
const CONFIRMATION_SESSION: &str = "_passkeys.confirmation";
pub(super) const RECENT_AUTHENTICATION: &str = "_auth.confirmed_at";
const INVALID: &str = "The passkey could not be verified.";
const MAX_NAME_LENGTH: usize = 100;

type HmacSha256 = Hmac<Sha256>;

#[derive(Serialize, Deserialize)]
struct RegistrationState<Id> {
    session_id: String,
    user_id: Id,
    name: String,
    state: PasskeyRegistration,
}

#[derive(Serialize, Deserialize)]
struct AuthenticationState {
    session_id: String,
    state: DiscoverableAuthentication,
}

#[derive(Serialize, Deserialize)]
struct ConfirmationState<Id> {
    session_id: String,
    user_id: Id,
    state: PasskeyAuthentication,
}

/// A passkey authentication that has cryptographically verified a user but has not logged them in.
#[derive(Debug, Clone)]
pub struct VerifiedPasskey<U> {
    user: U,
    credential_id: CredentialID,
}

impl<U> VerifiedPasskey<U> {
    /// The verified user. Pass this to [`Auth::login`] after any application-defined MFA step.
    pub fn user(&self) -> &U {
        &self.user
    }

    /// The credential that verified the user.
    pub fn credential_id(&self) -> &CredentialID {
        &self.credential_id
    }

    /// Consumes the result and returns its user.
    pub fn into_user(self) -> U {
        self.user
    }
}

/// The current request's passkey ceremonies and credential management for `U`.
pub struct Passkeys<U: PasskeyUser> {
    auth: Auth<U>,
    provider: Arc<dyn Provider<U>>,
    store: Arc<dyn ErasedStore<U>>,
    cache: Repository,
    webauthn: Webauthn,
    config: super::PasskeyConfig,
    session: Session,
    ip: IpAddr,
    marker: PhantomData<fn() -> U>,
}

impl<U: PasskeyUser> fmt::Debug for Passkeys<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Passkeys").finish_non_exhaustive()
    }
}

impl<U: PasskeyUser, S: Send + Sync> FromRequestParts<S> for Passkeys<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        let application = services(&parts.extensions)?.clone();
        let registry = application.resolve::<Registry>().await?;
        let definition = registry.passkeys::<U>()?;
        let guard = registry.definition::<U>()?;
        let session = parts
            .extensions
            .get::<Session>()
            .cloned()
            .ok_or_else(|| fail("passkeys need a session: put their routes in the `web` middleware group"))?;
        let cache = match &definition.config.cache_store {
            Some(store) => cache::store(store)?,
            None => cache::manager().default_store()?,
        };

        Ok(Self {
            auth: Auth::of(parts).await?,
            provider: (guard.provider)(application.clone()).await?,
            store: (definition.store)(application).await?,
            cache,
            webauthn: definition.config.webauthn()?,
            config: definition.config.clone(),
            session,
            ip: client_ip(parts),
            marker: PhantomData,
        })
    }
}

impl<U: PasskeyUser> Passkeys<U> {
    /// Starts registration for the logged-in, recently authenticated user.
    ///
    /// # Errors
    ///
    /// Fails for a guest, stale authentication, invalid name, exceeded rate limit, persistence
    /// failure, or invalid WebAuthn configuration.
    pub async fn start_registration(&self, name: &str) -> Result<CreationChallengeResponse> {
        let user = self.current_user().await?;
        self.user_rate_limit("registration", "start", &user.auth_id(), self.config.registration_limit)
            .await?;
        self.require_recent()?;
        validate_name(name)?;
        let credentials = self.store.for_user(&user.auth_id()).await?;
        let excluded = (!credentials.is_empty()).then(|| {
            credentials
                .iter()
                .map(|stored| stored.credential_id().clone())
                .collect()
        });
        let (options, state) = self
            .webauthn
            .start_passkey_registration(
                self.user_handle(&user.auth_id())?,
                user.passkey_username(),
                user.passkey_display_name(),
                excluded,
            )
            .map_err(|_| invalid())?;
        self.store_state(
            REGISTRATION_SESSION,
            &RegistrationState {
                session_id: self.session.id(),
                user_id: user.auth_id(),
                name: name.to_owned(),
                state,
            },
        )
        .await?;

        Ok(options)
    }

    /// Finishes registration and persists the new globally unique credential.
    ///
    /// # Errors
    ///
    /// Fails when the ceremony is missing, expired, replayed, invalid, or belongs to another
    /// session or user; when the credential already exists; or when cache or persistence fails.
    pub async fn finish_registration(&self, response: &RegisterPublicKeyCredential) -> Result<StoredPasskey<U::Id>> {
        let user = self.current_user().await?;
        self.user_rate_limit(
            "registration",
            "finish",
            &user.auth_id(),
            self.config.registration_limit,
        )
        .await?;
        let state: RegistrationState<U::Id> = self.take_state(REGISTRATION_SESSION).await?;
        self.assert_session(&state.session_id)?;
        if user.auth_id() != state.user_id {
            return Err(invalid());
        }
        self.require_recent()?;
        let credential = self
            .webauthn
            .finish_passkey_registration(response, &state.state)
            .map_err(|_| invalid())?;
        if self.store.find(credential.cred_id()).await?.is_some() {
            return Err(invalid());
        }

        self.store
            .create(&state.user_id, &state.name, credential)
            .await?
            .ok_or_else(invalid)
    }

    /// Starts discoverable, username-free authentication.
    ///
    /// # Errors
    ///
    /// Fails when the rate limit is exceeded or ceremony state cannot be generated or cached.
    pub async fn start_authentication(&self) -> Result<RequestChallengeResponse> {
        self.session_rate_limit("authentication", "start", self.config.authentication_limit)
            .await?;
        let (options, state) = self
            .webauthn
            .start_discoverable_authentication()
            .map_err(|_| invalid())?;
        self.store_state(
            AUTHENTICATION_SESSION,
            &AuthenticationState {
                session_id: self.session.id(),
                state,
            },
        )
        .await?;
        Ok(options)
    }

    /// Verifies discoverable authentication without logging the user in.
    ///
    /// This separation ensures applications can preserve an existing MFA pipeline before calling
    /// [`Auth::login`].
    ///
    /// # Errors
    ///
    /// Fails generically when the ceremony or assertion is missing, expired, replayed, unknown, or
    /// invalid. Cache, user-provider, and credential-store failures are also returned.
    pub async fn finish_authentication(&self, response: &PublicKeyCredential) -> Result<VerifiedPasskey<U>> {
        self.credential_rate_limit(
            "authentication",
            "finish",
            response.get_credential_id(),
            self.config.authentication_limit,
        )
        .await?;
        let state: AuthenticationState = self.take_state(AUTHENTICATION_SESSION).await?;
        self.assert_session(&state.session_id)?;
        let (claimed_handle, credential_id) = self
            .webauthn
            .identify_discoverable_authentication(response)
            .map_err(|_| invalid())?;
        let stored = self.store.find(&credential_id.to_vec()).await?.ok_or_else(invalid)?;
        if self.user_handle(&stored.user_id)? != claimed_handle {
            return Err(invalid());
        }
        let result = self
            .webauthn
            .finish_discoverable_authentication_v2(response, state.state, DiscoverableKey::from(&stored.credential))
            .map_err(|_| invalid())?;
        let user = self.provider.find(&stored.user_id).await?.ok_or_else(invalid)?;
        if !self
            .store
            .update_after_authentication(stored.credential_id(), &result)
            .await?
        {
            return Err(invalid());
        }

        Ok(VerifiedPasskey {
            user,
            credential_id: stored.credential_id().clone(),
        })
    }

    /// Starts passkey confirmation for the logged-in user.
    ///
    /// # Errors
    ///
    /// Fails for a guest, a user without passkeys, an exceeded rate limit, or a cache or store
    /// failure.
    pub async fn start_confirmation(&self) -> Result<RequestChallengeResponse> {
        let user = self.current_user().await?;
        self.user_rate_limit(
            "authentication",
            "confirm-start",
            &user.auth_id(),
            self.config.authentication_limit,
        )
        .await?;
        let credentials = self.store.for_user(&user.auth_id()).await?;
        if credentials.is_empty() {
            return Err(invalid());
        }
        let passkeys: Vec<_> = credentials.into_iter().map(|stored| stored.credential).collect();
        let (options, state) = self
            .webauthn
            .start_passkey_authentication(&passkeys)
            .map_err(|_| invalid())?;
        self.store_state(
            CONFIRMATION_SESSION,
            &ConfirmationState {
                session_id: self.session.id(),
                user_id: user.auth_id(),
                state,
            },
        )
        .await?;
        Ok(options)
    }

    /// Finishes confirmation and starts a new recent-authentication window.
    ///
    /// # Errors
    ///
    /// Fails generically when the ceremony or assertion is missing, expired, replayed, invalid, or
    /// does not belong to the current user. Cache and credential-store failures are also returned.
    pub async fn finish_confirmation(&self, response: &PublicKeyCredential) -> Result<()> {
        let user = self.current_user().await?;
        self.user_rate_limit(
            "authentication",
            "confirm-finish",
            &user.auth_id(),
            self.config.authentication_limit,
        )
        .await?;
        let state: ConfirmationState<U::Id> = self.take_state(CONFIRMATION_SESSION).await?;
        self.assert_session(&state.session_id)?;
        if user.auth_id() != state.user_id {
            return Err(invalid());
        }
        let credential_id = response.get_credential_id().to_vec();
        let stored = self.store.find(&credential_id).await?.ok_or_else(invalid)?;
        if stored.user_id != state.user_id {
            return Err(invalid());
        }
        let result = self
            .webauthn
            .finish_passkey_authentication(response, &state.state)
            .map_err(|_| invalid())?;
        if !self
            .store
            .update_after_authentication(stored.credential_id(), &result)
            .await?
        {
            return Err(invalid());
        }
        super::mark_recent(&self.session);
        Ok(())
    }

    /// Records a recent authentication after application code verifies another trusted factor.
    ///
    /// # Errors
    ///
    /// Fails when the request has no authenticated user.
    pub async fn record_recent_authentication(&self) -> Result<()> {
        self.current_user().await?;
        super::mark_recent(&self.session);
        Ok(())
    }

    /// Lists the logged-in user's credentials.
    ///
    /// # Errors
    ///
    /// Fails when the request has no authenticated user or the credential store fails.
    pub async fn credentials(&self) -> Result<Vec<StoredPasskey<U::Id>>> {
        let user = self.current_user().await?;
        self.store.for_user(&user.auth_id()).await
    }

    /// Renames an owned credential.
    ///
    /// # Errors
    ///
    /// Fails for a guest, invalid name, exceeded rate limit, unknown or unowned credential, or
    /// credential-store failure.
    pub async fn rename(&self, credential_id: &CredentialID, name: &str) -> Result<()> {
        let user = self.current_user().await?;
        self.user_rate_limit(
            "registration",
            "rename",
            &user.auth_id(),
            self.config.registration_limit,
        )
        .await?;
        validate_name(name)?;
        if !self.store.rename(&user.auth_id(), credential_id, name).await? {
            return Err(invalid());
        }
        Ok(())
    }

    /// Revokes an owned credential after recent authentication.
    ///
    /// # Errors
    ///
    /// Fails for a guest, stale authentication, exceeded rate limit, unknown or unowned
    /// credential, or credential-store failure.
    pub async fn revoke(&self, credential_id: &CredentialID) -> Result<()> {
        let user = self.current_user().await?;
        self.user_rate_limit(
            "registration",
            "revoke",
            &user.auth_id(),
            self.config.registration_limit,
        )
        .await?;
        self.require_recent()?;
        if !self.store.revoke(&user.auth_id(), credential_id).await? {
            return Err(invalid());
        }
        Ok(())
    }

    async fn current_user(&self) -> Result<U> {
        self.auth.user().await?.ok_or_else(super::super::unauthenticated)
    }

    fn require_recent(&self) -> Result<()> {
        let Some(confirmed_at) = self.session.get::<u64>(RECENT_AUTHENTICATION) else {
            return Access::deny("Recent authentication is required.").authorize();
        };
        let elapsed = unix_timestamp().checked_sub(confirmed_at);
        if elapsed.is_none_or(|seconds| Duration::from_secs(seconds) > self.config.recent_authentication) {
            return Access::deny("Recent authentication is required.").authorize();
        }
        Ok(())
    }

    fn assert_session(&self, expected: &str) -> Result<()> {
        if expected == self.session.id() {
            Ok(())
        } else {
            Err(invalid())
        }
    }

    fn user_handle(&self, id: &U::Id) -> Result<Uuid> {
        let mut mac = HmacSha256::new_from_slice(self.config.secret())
            .map_err(|_| fail("the passkey user-handle secret is invalid"))?;
        mac.update(&serde_json::to_vec(id)?);
        let digest = mac.finalize().into_bytes();
        Uuid::from_slice(&digest[..16]).map_err(|_| fail("the passkey user handle could not be created"))
    }

    async fn store_state<T: Serialize>(&self, session_key: &str, state: &T) -> Result<()> {
        let token = try_random(64)?;
        self.cache.put(&state_key(&token), state, self.config.timeout).await?;
        self.session.put(session_key, token);
        Ok(())
    }

    async fn take_state<T: DeserializeOwned>(&self, session_key: &str) -> Result<T> {
        let token = self.session.pull::<String>(session_key).ok_or_else(invalid)?;
        let claimed = self.cache.add(&claim_key(&token), true, self.config.timeout).await?;
        if !claimed {
            return Err(invalid());
        }
        let key = state_key(&token);
        let state = self.cache.get(&key).await?.ok_or_else(invalid)?;
        self.cache.forget(&key).await?;
        Ok(state)
    }

    async fn session_rate_limit(&self, kind: &str, operation: &str, limit: rate_limit::Limit) -> Result<()> {
        self.rate_limit(kind, operation, self.session.id().as_bytes(), limit)
            .await
    }

    async fn credential_rate_limit(
        &self,
        kind: &str,
        operation: &str,
        credential_id: &[u8],
        limit: rate_limit::Limit,
    ) -> Result<()> {
        self.rate_limit(kind, operation, credential_id, limit).await
    }

    async fn user_rate_limit(
        &self,
        kind: &str,
        operation: &str,
        user_id: &U::Id,
        limit: rate_limit::Limit,
    ) -> Result<()> {
        self.rate_limit(kind, operation, &serde_json::to_vec(user_id)?, limit)
            .await
    }

    async fn rate_limit(&self, kind: &str, operation: &str, subject: &[u8], limit: rate_limit::Limit) -> Result<()> {
        let mut digest = Sha256::new();
        digest.update(self.ip.to_string());
        digest.update([0]);
        digest.update(subject);
        let key = format!("passkeys:{kind}:{operation}:{}", hex::encode(digest.finalize()));
        rate_limit::attempt(&key, limit).await??;
        Ok(())
    }
}

fn validate_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.chars().count() > MAX_NAME_LENGTH {
        return Err(InvalidInput::new()
            .with("name", "The name must contain between 1 and 100 characters.")
            .into());
    }
    Ok(())
}

fn invalid() -> Error {
    InvalidInput::new().with("passkey", INVALID).into()
}

fn state_key(token: &str) -> String {
    format!("passkeys:ceremony:{token}")
}

fn claim_key(token: &str) -> String {
    format!("passkeys:ceremony:{token}:consumed")
}

pub(super) fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
