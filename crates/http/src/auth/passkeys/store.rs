use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use webauthn_rs::prelude::{AuthenticationResult, CredentialID, Passkey};

use super::Authenticatable;
use crate::container::{Container, Services};
use crate::error::Result;

/// A session user that may own passkeys.
pub trait PasskeyUser: Authenticatable {
    /// The account name shown by authenticators, commonly an email address.
    fn passkey_username(&self) -> &str;

    /// The human-friendly name shown by authenticators.
    fn passkey_display_name(&self) -> &str;
}

/// A persisted passkey and its owner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPasskey<Id> {
    /// The owning user's authentication ID.
    pub user_id: Id,
    /// The user-assigned credential name.
    pub name: String,
    /// The credential verified and updated by `webauthn-rs`.
    pub credential: Passkey,
}

impl<Id> StoredPasskey<Id> {
    /// The WebAuthn credential ID.
    pub fn credential_id(&self) -> &CredentialID {
        self.credential.cred_id()
    }
}

/// Persists passkeys independently of an application's user model and database library.
pub trait PasskeyStore: Send + Sync + 'static {
    /// The users who own these credentials.
    type User: PasskeyUser;

    /// Lists a user's credentials.
    fn for_user(
        &self,
        user_id: &<Self::User as Authenticatable>::Id,
    ) -> impl Future<Output = Result<Vec<StoredPasskey<<Self::User as Authenticatable>::Id>>>> + Send;

    /// Finds a credential globally by its WebAuthn credential ID.
    fn find(
        &self,
        credential_id: &CredentialID,
    ) -> impl Future<Output = Result<Option<StoredPasskey<<Self::User as Authenticatable>::Id>>>> + Send;

    /// Creates a globally unique credential for a user.
    fn create(
        &self,
        user_id: &<Self::User as Authenticatable>::Id,
        name: &str,
        credential: Passkey,
    ) -> impl Future<Output = Result<Option<StoredPasskey<<Self::User as Authenticatable>::Id>>>> + Send;

    /// Atomically applies a successful authentication result to the persisted credential.
    ///
    /// Implementations should lock or conditionally update the row, reload its current `Passkey`,
    /// call [`Passkey::update_credential`], and persist any changed counter or backup state before
    /// returning. Return `false` when the credential disappeared rather than recreating it.
    fn update_after_authentication(
        &self,
        credential_id: &CredentialID,
        result: &AuthenticationResult,
    ) -> impl Future<Output = Result<bool>> + Send;

    /// Renames a credential only when `user_id` owns it.
    fn rename(
        &self,
        user_id: &<Self::User as Authenticatable>::Id,
        credential_id: &CredentialID,
        name: &str,
    ) -> impl Future<Output = Result<bool>> + Send;

    /// Revokes a credential only when `user_id` owns it.
    fn revoke(
        &self,
        user_id: &<Self::User as Authenticatable>::Id,
        credential_id: &CredentialID,
    ) -> impl Future<Output = Result<bool>> + Send;

    /// Resolves this store from Laravel's service container.
    #[doc(hidden)]
    fn __resolve(container: Container) -> impl Future<Output = Result<Arc<Self>>> + Send
    where
        Self: Sized,
    {
        async move { container.resolve::<Self>().await }
    }
}

pub(crate) trait ErasedStore<U: PasskeyUser>: Send + Sync {
    fn for_user<'a>(&'a self, user_id: &'a U::Id) -> BoxFuture<'a, Result<Vec<StoredPasskey<U::Id>>>>;
    fn find<'a>(&'a self, credential_id: &'a CredentialID) -> BoxFuture<'a, Result<Option<StoredPasskey<U::Id>>>>;
    fn create<'a>(
        &'a self,
        user_id: &'a U::Id,
        name: &'a str,
        credential: Passkey,
    ) -> BoxFuture<'a, Result<Option<StoredPasskey<U::Id>>>>;
    fn update_after_authentication<'a>(
        &'a self,
        credential_id: &'a CredentialID,
        result: &'a AuthenticationResult,
    ) -> BoxFuture<'a, Result<bool>>;
    fn rename<'a>(
        &'a self,
        user_id: &'a U::Id,
        credential_id: &'a CredentialID,
        name: &'a str,
    ) -> BoxFuture<'a, Result<bool>>;
    fn revoke<'a>(&'a self, user_id: &'a U::Id, credential_id: &'a CredentialID) -> BoxFuture<'a, Result<bool>>;
}

impl<S: PasskeyStore> ErasedStore<S::User> for S {
    fn for_user<'a>(
        &'a self,
        user_id: &'a <S::User as Authenticatable>::Id,
    ) -> BoxFuture<'a, Result<Vec<StoredPasskey<<S::User as Authenticatable>::Id>>>> {
        Box::pin(PasskeyStore::for_user(self, user_id))
    }

    fn find<'a>(
        &'a self,
        credential_id: &'a CredentialID,
    ) -> BoxFuture<'a, Result<Option<StoredPasskey<<S::User as Authenticatable>::Id>>>> {
        Box::pin(PasskeyStore::find(self, credential_id))
    }

    fn create<'a>(
        &'a self,
        user_id: &'a <S::User as Authenticatable>::Id,
        name: &'a str,
        credential: Passkey,
    ) -> BoxFuture<'a, Result<Option<StoredPasskey<<S::User as Authenticatable>::Id>>>> {
        Box::pin(PasskeyStore::create(self, user_id, name, credential))
    }

    fn update_after_authentication<'a>(
        &'a self,
        credential_id: &'a CredentialID,
        result: &'a AuthenticationResult,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(PasskeyStore::update_after_authentication(self, credential_id, result))
    }

    fn rename<'a>(
        &'a self,
        user_id: &'a <S::User as Authenticatable>::Id,
        credential_id: &'a CredentialID,
        name: &'a str,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(PasskeyStore::rename(self, user_id, credential_id, name))
    }

    fn revoke<'a>(
        &'a self,
        user_id: &'a <S::User as Authenticatable>::Id,
        credential_id: &'a CredentialID,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(PasskeyStore::revoke(self, user_id, credential_id))
    }
}

pub(super) fn resolve_store<S: PasskeyStore>(
    services: Services,
) -> BoxFuture<'static, Result<Arc<dyn ErasedStore<S::User>>>> {
    Box::pin(async move {
        let store = S::__resolve(services.container()).await?;
        Ok(store as Arc<dyn ErasedStore<S::User>>)
    })
}
