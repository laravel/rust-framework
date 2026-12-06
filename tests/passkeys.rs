use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use laravel::auth::passkeys::browser::{self, AuthenticationRequest};
use laravel::auth::passkeys::{
    AuthenticationResult, CredentialID, Passkey, PasskeyConfig, PasskeyStore, PasskeyUser, Passkeys,
    PublicKeyCredential, RegisterPublicKeyCredential, StoredPasskey,
};
use laravel::auth::{Auth, Authenticatable, RedirectIfAuthenticated, UserProvider};
use laravel::axum::Json;
use laravel::container::Inject;
use laravel::foundation::Application;
use laravel::hash::PasswordHash;
use laravel::http::NoContent;
use laravel::rate_limit::Limit;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::Uuid;
use webauthn_authenticator_rs::prelude::{Url, WebauthnAuthenticator};
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

const ORIGIN: &str = "http://localhost";
const SECRET: &[u8] = b"a stable test-only user handle secret";

#[derive(Debug, Clone)]
struct User {
    id: u64,
    email: String,
    name: String,
}

impl Authenticatable for User {
    type Id = u64;

    fn auth_id(&self) -> Self::Id {
        self.id
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

impl PasskeyUser for User {
    fn passkey_username(&self) -> &str {
        &self.email
    }

    fn passkey_display_name(&self) -> &str {
        &self.name
    }
}

struct Users(Vec<User>);

impl UserProvider for Users {
    type User = User;

    async fn find(&self, id: &u64) -> laravel::Result<Option<User>> {
        Ok(self.0.iter().find(|user| user.id == *id).cloned())
    }

    async fn find_for_login(&self, email: &str) -> laravel::Result<Option<User>> {
        Ok(self.0.iter().find(|user| user.email == email).cloned())
    }

    async fn update_password(&self, _: &User, _: &PasswordHash) -> laravel::Result<()> {
        Ok(())
    }

    async fn update_remember_token(&self, _: &User, _: &str) -> laravel::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Credentials(Mutex<Vec<StoredPasskey<u64>>>);

impl PasskeyStore for Credentials {
    type User = User;

    async fn for_user(&self, user_id: &u64) -> laravel::Result<Vec<StoredPasskey<u64>>> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|credential| credential.user_id == *user_id)
            .cloned()
            .collect())
    }

    async fn find(&self, credential_id: &CredentialID) -> laravel::Result<Option<StoredPasskey<u64>>> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|credential| credential.credential_id() == credential_id)
            .cloned())
    }

    async fn create(
        &self,
        user_id: &u64,
        name: &str,
        credential: Passkey,
    ) -> laravel::Result<Option<StoredPasskey<u64>>> {
        let mut credentials = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if credentials
            .iter()
            .any(|stored| stored.credential_id() == credential.cred_id())
        {
            return Ok(None);
        }
        let stored = StoredPasskey {
            user_id: *user_id,
            name: name.to_owned(),
            credential,
        };
        credentials.push(stored.clone());
        Ok(Some(stored))
    }

    async fn update_after_authentication(
        &self,
        credential_id: &CredentialID,
        result: &AuthenticationResult,
    ) -> laravel::Result<bool> {
        let mut credentials = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(stored) = credentials
            .iter_mut()
            .find(|stored| stored.credential_id() == credential_id)
        else {
            return Ok(false);
        };
        stored
            .credential
            .update_credential(result)
            .ok_or_else(|| io::Error::other("mismatched credential"))?;
        Ok(true)
    }

    async fn rename(&self, user_id: &u64, credential_id: &CredentialID, name: &str) -> laravel::Result<bool> {
        let mut credentials = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(stored) = credentials
            .iter_mut()
            .find(|stored| stored.user_id == *user_id && stored.credential_id() == credential_id)
        else {
            return Ok(false);
        };
        stored.name = name.to_owned();
        Ok(true)
    }

    async fn revoke(&self, user_id: &u64, credential_id: &CredentialID) -> laravel::Result<bool> {
        let mut credentials = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let before = credentials.len();
        credentials.retain(|stored| stored.user_id != *user_id || stored.credential_id() != credential_id);
        Ok(credentials.len() != before)
    }
}

async fn login(auth: Auth<User>, users: Inject<Users>) -> laravel::Result<NoContent> {
    let user = users.find(&1).await?.expect("the test user exists");
    auth.login(&user).await?;
    Ok(NoContent)
}

async fn login_as_second_user(auth: Auth<User>, users: Inject<Users>) -> laravel::Result<NoContent> {
    let user = users.find(&2).await?.expect("the second test user exists");
    auth.login(&user).await?;
    Ok(NoContent)
}

async fn registration_options(passkeys: Passkeys<User>) -> laravel::Result<Json<Value>> {
    Ok(Json(serde_json::to_value(passkeys.start_registration().await?)?))
}

async fn register(
    passkeys: Passkeys<User>,
    Json(response): Json<RegisterPublicKeyCredential>,
) -> laravel::Result<NoContent> {
    passkeys.finish_registration("Laptop", &response).await?;
    Ok(NoContent)
}

async fn authentication_options(passkeys: Passkeys<User>) -> laravel::Result<Json<Value>> {
    Ok(Json(serde_json::to_value(passkeys.start_authentication().await?)?))
}

async fn authenticate(
    auth: Auth<User>,
    passkeys: Passkeys<User>,
    Json(response): Json<PublicKeyCredential>,
) -> laravel::Result<NoContent> {
    let verified = passkeys.finish_authentication(&response).await?;
    auth.login(verified.user()).await?;
    Ok(NoContent)
}

async fn browser_login(
    auth: Auth<User>,
    passkeys: Passkeys<User>,
    Json(request): Json<AuthenticationRequest>,
) -> laravel::Result<Json<Value>> {
    let verified = passkeys.finish_authentication(&request.credential).await?;
    auth.login(verified.user()).remember(request.remember).await?;
    Ok(Json(json!({ "redirect": "/dashboard" })))
}

async fn list_credentials(passkeys: Passkeys<User>) -> laravel::Result<Json<Vec<String>>> {
    Ok(Json(
        passkeys
            .credentials()
            .await?
            .into_iter()
            .map(|credential| credential.name)
            .collect(),
    ))
}

async fn rename_credential(
    passkeys: Passkeys<User>,
    Json((credential_id, name)): Json<(CredentialID, String)>,
) -> laravel::Result<NoContent> {
    passkeys.rename(&credential_id, &name).await?;
    Ok(NoContent)
}

async fn revoke_credential(
    passkeys: Passkeys<User>,
    Json(credential_id): Json<CredentialID>,
) -> laravel::Result<NoContent> {
    passkeys.revoke(&credential_id).await?;
    Ok(NoContent)
}

async fn confirmation_options(passkeys: Passkeys<User>) -> laravel::Result<Json<Value>> {
    Ok(Json(serde_json::to_value(passkeys.start_confirmation().await?)?))
}

async fn confirm(passkeys: Passkeys<User>, Json(response): Json<PublicKeyCredential>) -> laravel::Result<NoContent> {
    passkeys.finish_confirmation(&response).await?;
    Ok(NoContent)
}

fn config(timeout: Duration) -> PasskeyConfig {
    PasskeyConfig::new("localhost", "Laravel", ORIGIN, SECRET)
        .expect("valid passkey config")
        .timeout(timeout)
}

fn app(timeout: Duration) -> (Application, Arc<Credentials>) {
    app_with_config(config(timeout))
}

fn app_with_config(config: PasskeyConfig) -> (Application, Arc<Credentials>) {
    let users = Arc::new(Users(vec![
        User {
            id: 1,
            email: "ada@example.com".into(),
            name: "Ada Lovelace".into(),
        },
        User {
            id: 2,
            email: "grace@example.com".into(),
            name: "Grace Hopper".into(),
        },
    ]));
    let credentials = Arc::new(Credentials::default());
    let services_users = Arc::clone(&users);
    let services_credentials = Arc::clone(&credentials);
    let application = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(move |services| {
            services.instance_as(services_users);
            services.instance_as(services_credentials);
        })
        .with_auth(move |auth, _| {
            auth.session::<Users>().passkeys::<Credentials>(config);
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post("/login", login);
                route.post("/login/second", login_as_second_user);
                route.get("/passkeys/register", registration_options);
                route.post("/passkeys/register", register);
                route.get("/passkeys/authenticate", authentication_options);
                route.post("/passkeys/authenticate", authenticate);
                route.get("/user/passkeys/options", browser::registration_options::<User>);
                route.post("/user/passkeys", browser::register::<User>);
                route.middleware(RedirectIfAuthenticated).group(|route| {
                    route.get("/passkeys/login/options", browser::authentication_options::<User>);
                    route.post("/passkeys/login", browser_login);
                });
                route.get("/passkeys/confirm", confirmation_options);
                route.post("/passkeys/confirm", confirm);
                route.patch("/passkeys", rename_credential);
                route.delete("/passkeys", revoke_credential);
                route.get("/passkeys", list_credentials);
            });
        })
        .create();

    (application, credentials)
}

#[tokio::test]
async fn a_virtual_authenticator_registers_and_logs_in_using_the_laravel_browser_contract() {
    let (app, stored) = app(Duration::from_secs(60));
    let mut authenticator = SoftPasskey::new(true);
    let login = app.post("/login").await;
    login.assert_no_content();
    let options_response = app.get("/user/passkeys/options").with_cookies_from(&login).await;
    options_response.assert_ok().assert_header("cache-control", "no-store");
    let mut options = options_response.json()["options"].clone();
    assert_eq!(options["authenticatorSelection"]["residentKey"], "required");
    assert_eq!(options["authenticatorSelection"]["requireResidentKey"], true);
    // SoftPasskey signs genuine WebAuthn credentials but cannot store discoverable credentials.
    options["authenticatorSelection"]["residentKey"] = json!("discouraged");
    options["authenticatorSelection"]["requireResidentKey"] = json!(false);
    let options = serde_json::from_value(json!({ "publicKey": options })).expect("registration options deserialize");
    let registration = authenticator
        .do_registration(Url::parse(ORIGIN).expect("valid origin"), options)
        .expect("the virtual authenticator registers");
    app.post("/user/passkeys")
        .with_cookies_from(&options_response)
        .json(json!({ "name": "", "credential": registration }))
        .await
        .assert_unprocessable()
        .assert_json_path("errors.name.0", "The name must contain between 1 and 100 characters.");
    let registered = app
        .post("/user/passkeys")
        .with_cookies_from(&options_response)
        .json(json!({ "name": "Laptop", "credential": registration }))
        .await;
    let credential_id = {
        let credentials = stored.0.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(credentials.len(), 1);
        credentials[0].credential_id().clone()
    };
    registered
        .assert_ok()
        .assert_exact_json(json!({ "id": URL_SAFE_NO_PAD.encode(&credential_id), "name": "Laptop" }));

    let options_response = app.get("/passkeys/login/options").await;
    options_response.assert_ok().assert_header("cache-control", "no-store");
    assert_eq!(options_response.json()["options"]["allowCredentials"], json!([]));
    let options = discoverable_options(
        json!({ "publicKey": options_response.json()["options"] }),
        &credential_id,
    );
    let mut assertion = authenticator
        .do_authentication(Url::parse(ORIGIN).expect("valid origin"), options)
        .expect("the virtual authenticator authenticates");
    assertion.response.user_handle = Some(user_handle(1).as_bytes().to_vec());
    let authenticated = app
        .post("/passkeys/login")
        .with_cookies_from(&options_response)
        .json(json!({ "credential": assertion, "remember": true }))
        .await;
    authenticated
        .assert_ok()
        .assert_exact_json(json!({ "redirect": "/dashboard" }))
        .assert_authenticated()
        .assert_cookie_present("remember_web");
    assert_ne!(
        options_response.cookie("laravel_session"),
        authenticated.cookie("laravel_session"),
        "passkey login must rotate the session ID"
    );
    assert_ne!(
        options_response.cookie("XSRF-TOKEN"),
        authenticated.cookie("XSRF-TOKEN"),
        "passkey login must rotate the CSRF token"
    );
    app.get("/passkeys")
        .with_cookies_from(&authenticated)
        .await
        .assert_ok()
        .assert_exact_json(["Laptop"]);
}

#[tokio::test]
async fn a_ceremony_is_single_use_even_when_the_original_session_cookie_is_replayed() {
    let (app, _) = app(Duration::from_secs(60));
    let mut authenticator = SoftPasskey::new(true);
    let login = app.post("/login").await;
    let options_response = app.get("/passkeys/register").with_cookies_from(&login).await;
    let options = serde_json::from_value(options_response.json()).unwrap();
    let registration = authenticator
        .do_registration(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();

    app.post("/passkeys/register")
        .with_cookies_from(&options_response)
        .json(&registration)
        .await
        .assert_no_content();
    app.post("/passkeys/register")
        .with_cookies_from(&options_response)
        .json(&registration)
        .await
        .assert_unprocessable();
}

#[tokio::test]
async fn expired_ceremony_state_is_rejected() {
    let (app, _) = app(Duration::ZERO);
    let mut authenticator = SoftPasskey::new(true);
    let login = app.post("/login").await;
    let options_response = app.get("/passkeys/register").with_cookies_from(&login).await;
    let options = serde_json::from_value(options_response.json()).unwrap();
    let registration = authenticator
        .do_registration(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();

    app.post("/passkeys/register")
        .with_cookies_from(&options_response)
        .json(&registration)
        .await
        .assert_unprocessable();
}

#[tokio::test]
async fn concurrent_completion_has_exactly_one_winner() {
    let (app, stored) = app(Duration::from_secs(60));
    let mut authenticator = SoftPasskey::new(true);
    let login = app.post("/login").await;
    let options_response = app.get("/passkeys/register").with_cookies_from(&login).await;
    let options = serde_json::from_value(options_response.json()).unwrap();
    let registration = authenticator
        .do_registration(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    let first = app
        .post("/passkeys/register")
        .with_cookies_from(&options_response)
        .json(&registration);
    let second = app
        .post("/passkeys/register")
        .with_cookies_from(&options_response)
        .json(&registration);

    let (first, second) = tokio::join!(first, second);
    let statuses = [first.status(), second.status()];
    assert!(
        statuses.contains(&laravel::http::StatusCode::NO_CONTENT),
        "{statuses:?}"
    );
    assert!(
        statuses.contains(&laravel::http::StatusCode::UNPROCESSABLE_ENTITY),
        "{statuses:?}"
    );
    assert_eq!(stored.0.lock().unwrap_or_else(PoisonError::into_inner).len(), 1);
}

#[tokio::test]
async fn enrollment_requires_authentication_and_management_enforces_ownership() {
    let (app, stored) = app(Duration::from_secs(60));
    app.get("/passkeys/register").await.assert_unauthorized();

    let mut authenticator = SoftPasskey::new(true);
    let login = app.post("/login").await;
    let options_response = app.get("/passkeys/register").with_cookies_from(&login).await;
    let options = serde_json::from_value(options_response.json()).unwrap();
    let registration = authenticator
        .do_registration(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    app.post("/passkeys/register")
        .with_cookies_from(&options_response)
        .json(&registration)
        .await
        .assert_no_content();
    let credential_id = stored.0.lock().unwrap_or_else(PoisonError::into_inner)[0]
        .credential_id()
        .clone();

    let other = app.post("/login/second").await;
    app.delete("/passkeys")
        .with_cookies_from(&other)
        .json(&credential_id)
        .await
        .assert_unprocessable();
    assert_eq!(stored.0.lock().unwrap_or_else(PoisonError::into_inner).len(), 1);

    let owner = app.post("/login").await;
    app.patch("/passkeys")
        .with_cookies_from(&owner)
        .json(&(credential_id.clone(), "Phone"))
        .await
        .assert_no_content();
    app.delete("/passkeys")
        .with_cookies_from(&owner)
        .json(&credential_id)
        .await
        .assert_no_content();
    assert!(stored.0.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
}

#[tokio::test]
async fn a_signed_assertion_from_an_unconfigured_origin_is_rejected_generically() {
    let (app, stored) = app(Duration::from_secs(60));
    let mut authenticator = SoftPasskey::new(true);
    let login = app.post("/login").await;
    let registration_options = app.get("/passkeys/register").with_cookies_from(&login).await;
    let options = serde_json::from_value(registration_options.json()).unwrap();
    let registration = authenticator
        .do_registration(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    app.post("/passkeys/register")
        .with_cookies_from(&registration_options)
        .json(&registration)
        .await
        .assert_no_content();

    let credential_id = stored.0.lock().unwrap_or_else(PoisonError::into_inner)[0]
        .credential_id()
        .clone();
    let authentication_options = app.get("/passkeys/authenticate").await;
    let options = discoverable_options(authentication_options.json(), &credential_id);
    let mut assertion = authenticator
        .do_authentication(Url::parse("http://localhost:4000").unwrap(), options)
        .unwrap();
    assertion.response.user_handle = Some(user_handle(1).as_bytes().to_vec());

    app.post("/passkeys/authenticate")
        .with_cookies_from(&authentication_options)
        .json(&assertion)
        .await
        .assert_unprocessable()
        .assert_json_path("errors.passkey.0", "The passkey could not be verified.");
}

#[tokio::test]
async fn registration_operations_are_rate_limited() {
    let (app, _) = app_with_config(config(Duration::from_secs(60)).registration_limit(Limit::per_minute(1)));
    let login = app.post("/login").await;
    let first = app.get("/passkeys/register").with_cookies_from(&login).await;
    first.assert_ok();
    app.get("/passkeys/register")
        .with_cookies_from(&first)
        .await
        .assert_too_many_requests();
}

#[tokio::test]
async fn authentication_operations_are_rate_limited_per_session_and_ip() {
    let (app, _) = app_with_config(config(Duration::from_secs(60)).authentication_limit(Limit::per_minute(1)));
    let first = app.get("/passkeys/authenticate").await;
    first.assert_ok();
    app.get("/passkeys/authenticate")
        .with_cookies_from(&first)
        .await
        .assert_too_many_requests();
}

#[test]
fn relying_party_configuration_rejects_insecure_and_non_origin_urls() {
    for origin in [
        "http://example.com",
        "https://example.com/passkeys",
        "https://user@example.com",
    ] {
        assert!(
            PasskeyConfig::new("example.com", "Laravel", origin, SECRET).is_err(),
            "{origin} must not be accepted as a WebAuthn origin"
        );
    }
    assert!(PasskeyConfig::new("other.example", "Laravel", "https://example.com", SECRET).is_err());
    assert!(PasskeyConfig::new("localhost", "Laravel", ORIGIN, SECRET).is_ok());
}

#[tokio::test]
async fn passkey_confirmation_restores_recent_authentication_for_revocation() {
    let (app, stored) = app_with_config(config(Duration::from_secs(60)).recent_authentication(Duration::ZERO));
    let mut authenticator = SoftPasskey::new(true);
    let login = app.post("/login").await;
    let registration_options = app.get("/passkeys/register").with_cookies_from(&login).await;
    let options = serde_json::from_value(registration_options.json()).unwrap();
    let registration = authenticator
        .do_registration(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    let registered = app
        .post("/passkeys/register")
        .with_cookies_from(&registration_options)
        .json(&registration)
        .await;
    registered.assert_no_content();
    let credential_id = stored.0.lock().unwrap_or_else(PoisonError::into_inner)[0]
        .credential_id()
        .clone();

    tokio::time::sleep(Duration::from_secs(1)).await;
    app.delete("/passkeys")
        .with_cookies_from(&registered)
        .json(&credential_id)
        .await
        .assert_forbidden();

    let confirmation_options = app.get("/passkeys/confirm").with_cookies_from(&registered).await;
    let options = serde_json::from_value(confirmation_options.json()).unwrap();
    let assertion = authenticator
        .do_authentication(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    let confirmed = app
        .post("/passkeys/confirm")
        .with_cookies_from(&confirmation_options)
        .json(&assertion)
        .await;
    confirmed.assert_no_content();
    app.post("/passkeys/confirm")
        .with_cookies_from(&confirmation_options)
        .json(&assertion)
        .await
        .assert_unprocessable();
    app.delete("/passkeys")
        .with_cookies_from(&confirmed)
        .json(&credential_id)
        .await
        .assert_no_content();
}

#[tokio::test]
async fn a_user_can_register_multiple_credentials() {
    let (app, stored) = app(Duration::from_secs(60));
    let login = app.post("/login").await;
    for _ in 0..2 {
        let mut authenticator = SoftPasskey::new(true);
        let options_response = app.get("/passkeys/register").with_cookies_from(&login).await;
        let options = serde_json::from_value(options_response.json()).unwrap();
        let registration = authenticator
            .do_registration(Url::parse(ORIGIN).unwrap(), options)
            .unwrap();
        app.post("/passkeys/register")
            .with_cookies_from(&options_response)
            .json(&registration)
            .await
            .assert_no_content();
    }
    assert_eq!(stored.0.lock().unwrap_or_else(PoisonError::into_inner).len(), 2);
}

fn discoverable_options(
    mut options: Value,
    credential_id: &CredentialID,
) -> laravel::auth::passkeys::RequestChallengeResponse {
    options["publicKey"]["allowCredentials"] = serde_json::json!([{
        "type": "public-key",
        "id": URL_SAFE_NO_PAD.encode(credential_id),
    }]);
    serde_json::from_value(options).expect("authentication options deserialize")
}

fn user_handle(id: u64) -> Uuid {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET).expect("valid HMAC secret");
    mac.update(&serde_json::to_vec(&id).expect("user ID serializes"));
    let digest = mac.finalize().into_bytes();
    Uuid::from_slice(&digest[..16]).expect("SHA-256 supplies 16 bytes")
}
