//! JSON handlers and request types for the `@laravel/passkeys` browser client.
//!
//! Mount these handlers in the `web` middleware group for sessions and CSRF protection.
//! Keep login completion in your application so it can apply its own authentication policy.

use axum::Json;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::header::{CACHE_CONTROL, HeaderName};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{PasskeyUser, Passkeys, PublicKeyCredential, RegisterPublicKeyCredential};
use crate::error::Result;

/// The passkey name and browser credential submitted at registration completion.
#[derive(Debug, Deserialize)]
pub struct RegistrationRequest {
    pub name: String,
    pub credential: RegisterPublicKeyCredential,
}

/// The assertion and remember-me preference submitted by the browser client.
#[derive(Debug, Deserialize)]
pub struct AuthenticationRequest {
    pub credential: PublicKeyCredential,
    #[serde(default)]
    pub remember: bool,
}

/// Starts passkey registration and returns the browser client's options response.
///
/// # Errors
///
/// Returns errors from [`Passkeys::start_registration`] or JSON serialization.
pub async fn registration_options<U: PasskeyUser>(
    passkeys: Passkeys<U>,
) -> Result<([(HeaderName, &'static str); 1], Json<Value>)> {
    let options = passkeys.start_registration().await?;
    let mut options = serde_json::to_value(options.public_key)?;
    // The client signs in without a username, so the authenticator must create a discoverable credential.
    options["authenticatorSelection"]["residentKey"] = json!("required");
    options["authenticatorSelection"]["requireResidentKey"] = json!(true);
    Ok(([(CACHE_CONTROL, "no-store")], Json(json!({ "options": options }))))
}

/// Verifies and stores the submitted passkey, returning its ID and name.
///
/// # Errors
///
/// Returns errors from [`Passkeys::finish_registration`].
pub async fn register<U: PasskeyUser>(
    passkeys: Passkeys<U>,
    Json(request): Json<RegistrationRequest>,
) -> Result<Json<Value>> {
    let stored = passkeys.finish_registration(&request.name, &request.credential).await?;
    Ok(Json(json!({
        "id": URL_SAFE_NO_PAD.encode(stored.credential_id()),
        "name": stored.name,
    })))
}

/// Starts discoverable authentication and returns the browser client's options response.
///
/// # Errors
///
/// Returns errors from [`Passkeys::start_authentication`].
pub async fn authentication_options<U: PasskeyUser>(
    passkeys: Passkeys<U>,
) -> Result<([(HeaderName, &'static str); 1], Json<Value>)> {
    let options = passkeys.start_authentication().await?;
    Ok((
        [(CACHE_CONTROL, "no-store")],
        Json(json!({ "options": options.public_key })),
    ))
}
