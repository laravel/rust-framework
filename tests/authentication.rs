use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use laravel::auth::{
    Auth, Authenticatable, Authenticate, Authenticated, RedirectIfAuthenticated, RequestGuard, UserProvider,
};
use laravel::hash::{self, Password, PasswordHash};
use laravel::prelude::*;
use laravel::testing::{MakesHttpRequests, TestResponse};
use laravel::validation::{Valid, Validate, invalid};
use serde::Deserialize;
use serde_json::json;

#[derive(Clone, Debug)]
struct User {
    id: u64,
    email: String,
    password: Option<PasswordHash>,
    remember_token: Option<String>,
}

impl Authenticatable for User {
    type Id = u64;

    fn auth_id(&self) -> u64 {
        self.id
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        self.password.as_ref()
    }

    fn remember_token(&self) -> Option<&str> {
        self.remember_token.as_deref()
    }
}

#[derive(Default)]
struct Users {
    users: Mutex<Vec<User>>,
    finds: AtomicUsize,
}

impl Users {
    fn add(&self, email: &str, password: Option<PasswordHash>) {
        let mut users = self.users.lock().unwrap_or_else(PoisonError::into_inner);
        let id = users.len() as u64 + 1;
        users.push(User {
            id,
            email: email.to_owned(),
            password,
            remember_token: None,
        });
    }

    fn get(&self, email: &str) -> User {
        self.users
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|user| user.email == email)
            .cloned()
            .expect("the user exists")
    }

    fn update(&self, id: u64, update: impl FnOnce(&mut User)) {
        let mut users = self.users.lock().unwrap_or_else(PoisonError::into_inner);
        update(users.iter_mut().find(|user| user.id == id).expect("the user exists"));
    }
}

impl UserProvider for Users {
    type User = User;

    async fn find(&self, id: &u64) -> laravel::Result<Option<User>> {
        self.finds.fetch_add(1, Ordering::SeqCst);
        let users = self.users.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(users.iter().find(|user| user.id == *id).cloned())
    }

    async fn find_for_login(&self, email: &str) -> laravel::Result<Option<User>> {
        let users = self.users.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(users.iter().find(|user| user.email == email).cloned())
    }

    async fn update_password(&self, user: &User, password: &PasswordHash) -> laravel::Result<()> {
        self.update(user.id, |user| user.password = Some(password.clone()));
        Ok(())
    }

    async fn update_remember_token(&self, user: &User, token: &str) -> laravel::Result<()> {
        self.update(user.id, |user| user.remember_token = Some(token.to_owned()));
        Ok(())
    }
}

#[derive(Deserialize, Validate)]
struct Login {
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
    #[serde(default)]
    remember: bool,
}

#[derive(Deserialize, Validate)]
struct UpdatePassword {
    #[validate(required)]
    current_password: Password,
    #[validate(required, min_length = 8)]
    password: Password,
}

async fn show_login() -> &'static str {
    "Log in"
}

async fn login(auth: Auth<User>, Valid(form): Valid<Login>) -> laravel::Result<Redirect> {
    auth.attempt(&form.email, &form.password)
        .remember(form.remember)
        .await?;

    Ok(Redirect::intended(dashboard, ()))
}

async fn dashboard(user: Authenticated<User>) -> String {
    format!("Hello, {}", user.email)
}

async fn billing(user: Authenticated<User>) -> String {
    format!("Billing for {}", user.email)
}

async fn me(user: Authenticated<User>) -> String {
    format!("Hello, {}", user.email)
}

/// Asks for the user three ways, which share one lookup.
async fn whoami(
    auth: Auth<User>,
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<String> {
    let from_request = request.user::<User>().await?.or_abort(401)?;
    let from_auth = auth.user().await?.or_abort(401)?;

    Ok(format!("{} {} {}", from_request.email, from_auth.email, user.email))
}

/// Logs out, then asks for the user again.
async fn logout_and_ask(auth: Auth<User>, request: Request) -> laravel::Result<String> {
    let before = request.user::<User>().await?.map(|user| user.email);
    auth.logout().await?;
    let after = request.user::<User>().await?.map(|user| user.email);

    Ok(format!(
        "{before:?} {after:?} {:?}",
        auth.user().await?.map(|user| user.email)
    ))
}

async fn api_logout(auth: Auth<User>) -> laravel::Result<NoContent> {
    auth.logout().await?;

    Ok(NoContent)
}

async fn logout(auth: Auth<User>) -> laravel::Result<Redirect> {
    auth.logout().await?;

    Ok(Redirect::to("/"))
}

async fn update_password(auth: Auth<User>, Valid(form): Valid<UpdatePassword>) -> laravel::Result<Redirect> {
    if !auth.check_password(&form.current_password).await? {
        invalid!(current_password => "The password is incorrect.");
    }

    auth.update_password(&form.password).await?;

    Ok(Redirect::back())
}

/// Asks for the user before a later middleware authenticates the request.
struct AskForTheUser;

impl laravel::http::Middleware for AskForTheUser {
    async fn handle(&self, request: Request, next: laravel::http::Next) -> laravel::Result<laravel::http::Response> {
        assert!(request.user::<User>().await?.is_none(), "the session has no user");

        Ok(next.run(request).await)
    }
}

/// Shares the logged-in user's email with every page.
#[cfg(feature = "inertia")]
struct ShareUser;

#[cfg(feature = "inertia")]
impl laravel::inertia::Middleware for ShareUser {
    async fn share(&self, request: &Request) -> laravel::Result<laravel::inertia::Props> {
        let user: Option<User> = request.user().await?;

        Ok(laravel::inertia::props! { "email" => user.map(|user| user.email) })
    }
}

/// Authenticates a request whose bearer token is a user's email address.
struct EmailTokens {
    users: Arc<Users>,
}

impl RequestGuard for EmailTokens {
    type User = User;

    async fn user(&self, request: &Request) -> laravel::Result<Option<User>> {
        let Some(token) = request.bearer_token() else {
            return Ok(None);
        };

        self.users.find_for_login(token).await
    }
}

fn app(users: &Arc<Users>) -> Application {
    let users = Arc::clone(users);

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(move |app| {
            app.instance_as(users);
            app.singleton(|app| async move {
                Ok(EmailTokens {
                    users: app.resolve::<Users>().await?,
                })
            });
        })
        .with_auth(|guards, _| {
            guards
                .session::<Users>("web")
                .redirect_guests_to(show_login)
                .redirect_users_to(dashboard);
        })
        .with_middleware(|middleware, _| {
            #[cfg(feature = "inertia")]
            middleware.web(|web| {
                web.append(laravel::inertia::middleware(ShareUser));
            });
            let _ = middleware;
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                #[cfg(feature = "inertia")]
                route.inertia("/home", "Home");
                route.get("/login", show_login).middleware(RedirectIfAuthenticated);
                route.post("/login", login);
                route.get("/dashboard", dashboard).middleware(Authenticate);
                route.get("/billing", billing);
                route.get("/whoami", whoami);
                route.post("/logout-and-ask", logout_and_ask);
                route
                    .middleware(AskForTheUser)
                    .middleware(Authenticate::via::<EmailTokens>())
                    .group(|route| {
                        route.get("/keyed", me);
                    });
                route.post("/logout", logout);
                route.post("/password", update_password).middleware(Authenticate);
            });
            routing.api(|route| {
                route.middleware(Authenticate::via::<EmailTokens>()).group(|route| {
                    route.get("/me", me);
                    route.post("/logout", api_logout);
                });
            });
        })
        .create()
}

/// An application with Taylor's account, whose password is `secret-password`.
async fn with_taylor() -> (Application, Arc<Users>) {
    let users = Arc::new(Users::default());
    let app = app(&users);
    let password = app.scope(hash::make("secret-password")).await.unwrap();
    users.add("taylor@example.com", Some(password));

    (app, users)
}

async fn log_in(app: &Application, password: &str, remember: bool) -> TestResponse {
    app.post("/login")
        .form(json!({ "email": "taylor@example.com", "password": password, "remember": remember }))
        .await
}

#[tokio::test]
async fn attempts_log_users_in_and_the_session_keeps_them_logged_in() {
    let (app, _) = with_taylor().await;

    let response = log_in(&app, "secret-password", false).await;
    response.assert_redirect_to("http://localhost/dashboard");

    app.get("/dashboard")
        .with_cookies_from(&response)
        .await
        .assert_ok()
        .assert_see("Hello, taylor@example.com");
    app.get("/dashboard").await.assert_redirect_to("http://localhost/login");
}

#[tokio::test]
async fn failed_attempts_go_back_with_an_error_on_the_email_field() {
    let (app, _) = with_taylor().await;

    for (email, password) in [
        ("taylor@example.com", "wrong-password"),
        ("nobody@example.com", "secret-password"),
    ] {
        let response = app
            .post("/login")
            .header("referer", "http://localhost/login")
            .form(json!({ "email": email, "password": password }))
            .await;

        response
            .assert_redirect_to("http://localhost/login")
            .assert_session_has_errors(&["email"]);
        app.get("/dashboard")
            .with_cookies_from(&response)
            .await
            .assert_redirect_to("http://localhost/login");
    }

    app.post("/login")
        .json(json!({ "email": "nobody@example.com", "password": "secret-password" }))
        .await
        .assert_invalid_messages(&[("email", "These credentials do not match our records.")]);
}

#[tokio::test]
async fn guests_log_in_and_arrive_at_the_page_they_wanted() {
    let (app, _) = with_taylor().await;

    let guest = app.get("/dashboard?tab=billing").await;
    guest.assert_redirect_to("http://localhost/login");

    let response = app
        .post("/login")
        .with_cookies_from(&guest)
        .form(json!({ "email": "taylor@example.com", "password": "secret-password" }))
        .await;
    response.assert_redirect_to("http://localhost/dashboard?tab=billing");

    app.get("/dashboard")
        .header("accept", "application/json")
        .await
        .assert_unauthorized();
}

#[tokio::test]
async fn handlers_that_need_a_user_send_guests_to_log_in() {
    let (app, _) = with_taylor().await;

    let guest = app.get("/billing?plan=pro").await;
    guest.assert_redirect_to("http://localhost/login");
    app.get("/billing")
        .header("accept", "application/json")
        .await
        .assert_unauthorized();

    let response = app
        .post("/login")
        .with_cookies_from(&guest)
        .form(json!({ "email": "taylor@example.com", "password": "secret-password" }))
        .await;
    response.assert_redirect_to("http://localhost/billing?plan=pro");
    app.get("/billing")
        .with_cookies_from(&response)
        .await
        .assert_ok()
        .assert_see("Billing for taylor@example.com");
}

#[tokio::test]
async fn the_request_auth_and_authenticated_share_one_user_lookup() {
    let (app, users) = with_taylor().await;
    let response = log_in(&app, "secret-password", true).await;
    let finds = users.finds.load(Ordering::SeqCst);

    app.get("/whoami")
        .with_cookies_from(&response)
        .await
        .assert_ok()
        .assert_see("taylor@example.com taylor@example.com taylor@example.com");
    assert_eq!(users.finds.load(Ordering::SeqCst), finds + 1);
}

#[cfg(feature = "inertia")]
#[tokio::test]
async fn inertia_shares_the_user_from_the_request() {
    let (app, _) = with_taylor().await;
    let response = log_in(&app, "secret-password", false).await;

    for (cookies, email) in [(Some(&response), json!("taylor@example.com")), (None, json!(null))] {
        let mut request = app.get("/home").header("x-inertia", "true");
        if let Some(cookies) = cookies {
            request = request.with_cookies_from(cookies);
        }
        request.await.assert_inertia().component("Home").equals("email", email);
    }
}

#[tokio::test]
async fn the_request_has_no_user_after_logging_out() {
    let (app, _) = with_taylor().await;
    let response = log_in(&app, "secret-password", true).await;

    app.post("/logout-and-ask")
        .with_cookies_from(&response)
        .await
        .assert_ok()
        .assert_see(r#"Some("taylor@example.com") None None"#);
}

#[tokio::test]
async fn logged_in_users_skip_pages_for_guests() {
    let (app, _) = with_taylor().await;
    let response = log_in(&app, "secret-password", false).await;

    app.get("/login")
        .with_cookies_from(&response)
        .await
        .assert_redirect_to("http://localhost/dashboard");
    app.get("/login").await.assert_ok().assert_see("Log in");
}

#[tokio::test]
async fn remember_cookies_log_users_in_until_they_log_out() {
    let (app, users) = with_taylor().await;
    let response = log_in(&app, "secret-password", true).await;
    let remember = response.cookie("remember_web").expect("a remember cookie");
    assert!(users.get("taylor@example.com").remember_token.is_some());

    let remembered = app.get("/dashboard").cookie("remember_web", &remember).await;
    remembered.assert_ok().assert_see("Hello, taylor@example.com");

    // The session alone keeps the user logged in, so a malformed remember cookie is ignored...
    app.get("/dashboard")
        .with_cookies_from(&remembered)
        .cookie("remember_web", "{}")
        .await
        .assert_ok();

    let logged_out = app.post("/logout").cookie("remember_web", &remember).await;
    logged_out.assert_redirect_to("/").assert_cookie_expired("remember_web");

    app.get("/dashboard")
        .cookie("remember_web", &remember)
        .await
        .assert_redirect_to("http://localhost/login");
}

#[tokio::test]
async fn users_are_guests_once_their_session_and_remember_cookies_expire() {
    let (app, _) = with_taylor().await;
    app.freeze_time();
    let forgotten = log_in(&app, "secret-password", false).await;
    let remembered = log_in(&app, "secret-password", true).await;

    app.travel(3.hours());
    app.get("/dashboard")
        .with_cookies_from(&forgotten)
        .await
        .assert_redirect_to("http://localhost/login");
    app.get("/dashboard").with_cookies_from(&remembered).await.assert_ok();

    app.travel(400.days());
    app.get("/dashboard")
        .with_cookies_from(&remembered)
        .await
        .assert_redirect_to("http://localhost/login");
}

#[tokio::test]
async fn logging_out_forgets_the_user_and_their_other_remember_cookies() {
    let (app, _) = with_taylor().await;
    let laptop = log_in(&app, "secret-password", true).await;
    let phone = log_in(&app, "secret-password", false).await;

    let response = app.post("/logout").with_cookies_from(&phone).await;
    response.assert_redirect_to("/");

    app.get("/dashboard")
        .with_cookies_from(&response)
        .await
        .assert_redirect_to("http://localhost/login");
    app.get("/dashboard")
        .cookie("remember_web", &laptop.cookie("remember_web").unwrap())
        .await
        .assert_redirect_to("http://localhost/login");
}

#[tokio::test]
async fn changing_a_password_logs_out_every_other_session_and_remember_cookie() {
    let (app, _) = with_taylor().await;
    let laptop = log_in(&app, "secret-password", true).await;
    let phone = log_in(&app, "secret-password", false).await;

    let changed = app
        .post("/password")
        .with_cookies_from(&laptop)
        .form(json!({ "current_password": "secret-password", "password": "new-password" }))
        .await;
    changed.assert_redirect().assert_session_missing("errors");

    app.get("/dashboard").with_cookies_from(&changed).await.assert_ok();
    app.get("/dashboard")
        .cookie(
            "remember_web",
            &changed.cookie("remember_web").expect("a new remember cookie"),
        )
        .await
        .assert_ok();
    app.get("/dashboard")
        .with_cookies_from(&phone)
        .await
        .assert_redirect_to("http://localhost/login");
    app.get("/dashboard")
        .cookie("remember_web", &laptop.cookie("remember_web").unwrap())
        .await
        .assert_redirect_to("http://localhost/login");

    log_in(&app, "secret-password", false)
        .await
        .assert_session_has_errors(&["email"]);
    log_in(&app, "new-password", false)
        .await
        .assert_redirect_to("http://localhost/dashboard");
}

#[tokio::test]
async fn a_password_changed_elsewhere_logs_the_session_out() {
    let (app, users) = with_taylor().await;
    let response = log_in(&app, "secret-password", false).await;

    let taylor = users.get("taylor@example.com");
    let rehashed = app.scope(hash::make("secret-password")).await.unwrap();
    users.update(taylor.id, |user| user.password = Some(rehashed));

    app.get("/dashboard")
        .with_cookies_from(&response)
        .await
        .assert_redirect_to("http://localhost/login");
}

#[tokio::test]
async fn the_current_password_must_match_to_change_it() {
    let (app, users) = with_taylor().await;
    let response = log_in(&app, "secret-password", false).await;
    let before = users.get("taylor@example.com").password;

    app.post("/password")
        .with_cookies_from(&response)
        .form(json!({ "current_password": "wrong-password", "password": "new-password" }))
        .await
        .assert_session_has_errors(&["current_password"]);

    assert_eq!(users.get("taylor@example.com").password, before);
}

#[tokio::test]
async fn hashes_with_other_rounds_are_upgraded_when_users_log_in() {
    let users = Arc::new(Users::default());
    let app = app(&users);
    let older = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("BCRYPT_ROUNDS", "5")
        .create();
    let password = older.scope(hash::make("secret-password")).await.unwrap();
    users.add("taylor@example.com", Some(password));

    let response = log_in(&app, "secret-password", false).await;
    response.assert_redirect_to("http://localhost/dashboard");

    let upgraded = users.get("taylor@example.com").password.unwrap();
    assert!(
        upgraded.as_str().starts_with("$2y$04$"),
        "the hash was upgraded to 4 rounds"
    );
    app.get("/dashboard").with_cookies_from(&response).await.assert_ok();
}

#[tokio::test]
async fn users_without_a_password_cant_log_in_with_one() {
    let users = Arc::new(Users::default());
    let app = app(&users);
    users.add("taylor@example.com", None);

    log_in(&app, "", false).await.assert_session_has_errors(&["password"]);
    log_in(&app, "secret-password", false)
        .await
        .assert_session_has_errors(&["email"]);
}

#[tokio::test]
async fn passwords_too_long_to_hash_fail_validation_on_their_field() {
    let (app, _) = with_taylor().await;

    app.post("/login")
        .json(json!({ "email": "taylor@example.com", "password": "é".repeat(37) }))
        .await
        .assert_invalid_messages(&[("password", "The password field must not be greater than 72 bytes.")]);
    app.post("/login")
        .json(json!({ "email": "taylor@example.com", "password": 12345678 }))
        .await
        .assert_invalid_messages(&[("password", "The password field must be a string.")]);
}

#[tokio::test]
async fn tests_can_act_as_a_user_without_logging_in() {
    let (app, users) = with_taylor().await;

    app.get("/dashboard")
        .acting_as(&users.get("taylor@example.com"))
        .await
        .assert_ok()
        .assert_see("Hello, taylor@example.com");
}

#[tokio::test]
async fn request_guards_authenticate_routes_without_a_session() {
    let (app, _) = with_taylor().await;

    app.get("/api/me")
        .header("authorization", "Bearer taylor@example.com")
        .await
        .assert_ok()
        .assert_see("Hello, taylor@example.com");
    app.get("/api/me")
        .header("authorization", "Bearer nobody@example.com")
        .await
        .assert_unauthorized();
    app.get("/api/me").await.assert_unauthorized();
}

#[tokio::test]
async fn request_guards_replace_a_guest_found_earlier_in_the_request() {
    let (app, _) = with_taylor().await;

    app.get("/keyed")
        .header("authorization", "Bearer taylor@example.com")
        .await
        .assert_ok()
        .assert_see("Hello, taylor@example.com");
}

#[tokio::test]
async fn request_guards_let_tests_act_as_a_user() {
    let (app, users) = with_taylor().await;

    app.get("/api/me")
        .acting_as(&users.get("taylor@example.com"))
        .await
        .assert_ok()
        .assert_see("Hello, taylor@example.com");
}

#[tokio::test]
async fn session_methods_fail_for_users_from_a_request_guard() {
    let (app, _) = with_taylor().await;

    app.post("/api/logout")
        .header("authorization", "Bearer taylor@example.com")
        .await
        .assert_server_error()
        .assert_see("needs a session guard");
}
