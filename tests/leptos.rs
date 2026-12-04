use laravel::Application;
use laravel::auth::{Auth, Authenticatable, RememberToken, UserProvider};
use laravel::config::{Env, session::Driver};
use laravel::crypt::{Cipher, Encrypter};
use laravel::hash::PasswordHash;
use laravel::session::Session;
use laravel::testing::MakesHttpRequests;
use leptos::prelude::*;
use leptos::server_fn::ServerFn;

#[derive(Clone, Debug, Authenticatable)]
struct User {
    id: u64,
    password: Option<PasswordHash>,
    remember_token: Option<RememberToken>,
}

struct Users;

impl UserProvider for Users {
    type User = User;
    async fn find(&self, id: &u64) -> laravel::Result<Option<User>> {
        Ok(Some(User {
            id: *id,
            password: None,
            remember_token: None,
        }))
    }
    async fn find_for_login(&self, _: &str) -> laravel::Result<Option<User>> {
        Ok(None)
    }
    async fn update_password(&self, _: &User, _: &PasswordHash) -> laravel::Result<()> {
        Ok(())
    }
    async fn update_remember_token(&self, _: &User, _: &str) -> laravel::Result<()> {
        Ok(())
    }
}

struct EditProfile;

#[laravel::auth::policy]
impl EditProfile {
    fn edit(user: &User) -> bool {
        user.id == 1
    }
}

#[server(prefix = "/leptos-test")]
async fn current_identity() -> Result<u64, ServerFnError> {
    let auth: Auth<User> = laravel::leptos::extract().await?;
    Ok(auth.user().await.map_err(ServerFnError::new)?.map_or(0, |user| user.id))
}

struct AuthorizeIdentity;

impl laravel::http::Middleware for AuthorizeIdentity {
    async fn handle(
        &self,
        request: laravel::http::Request,
        next: laravel::http::Next,
    ) -> laravel::Result<laravel::http::Response> {
        if request.path() == CurrentIdentity::PATH {
            request.authorize(EditProfile::edit, ()).await?;
        }
        let mut response = next.run(request).await;
        response
            .headers_mut()
            .insert("x-laravel-middleware", "executed".parse().unwrap());
        Ok(response)
    }
}

#[server(prefix = "/leptos-test")]
async fn remember_name(name: String) -> Result<String, ServerFnError> {
    let session: Session = laravel::leptos::extract().await?;
    session.put("name", name.clone());
    Ok(name)
}

fn application() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_services(|services| {
            services.instance(Users);
        })
        .with_auth(|auth, _| {
            auth.session::<Users>();
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(AuthorizeIdentity);
            });
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                let options = LeptosOptions::builder().output_name("test").build();
                route.leptos_routes(
                    &options,
                    laravel::leptos::generate_route_list(|| view! { <p>"Hello Leptos"</p> }),
                    || {
                        view! {
                            <html><head>
                                <HydrationScripts options={expect_context::<LeptosOptions>()} root="/leptos"/>
                            </head><body><p>"Hello Leptos"</p></body></html>
                        }
                    },
                );
                route.leptos_server_functions();
                route.post("/login", |auth: Auth<User>| async move {
                    auth.login(&User {
                        id: 1,
                        password: None,
                        remember_token: None,
                    })
                    .await?;
                    Ok::<_, laravel::Error>("Logged in")
                });
                route.get("/session-name", |session: Session| async move {
                    session.get::<String>("name").unwrap_or_default()
                });
                route.get("/token", |session: Session| async move { session.token() });
            });
        })
        .create()
}

#[tokio::test]
async fn pages_render_html_through_the_web_middleware() {
    let response = application().get("/").await;
    response.assert_ok().assert_see("Hello Leptos");
    response.assert_see("/leptos/pkg/test.js");
    assert!(response.cookie("XSRF-TOKEN").is_some());
    assert_eq!(response.headers()["x-laravel-middleware"], "executed");
}

#[tokio::test]
async fn server_functions_observe_session_authentication_and_laravel_authorization() {
    let app = application();
    app.post(CurrentIdentity::PATH)
        .header("sec-fetch-site", "same-origin")
        .await
        .assert_status(403);
    let login = app.post("/login").header("sec-fetch-site", "same-origin").await;
    login.assert_ok();
    let response = app
        .post(CurrentIdentity::PATH)
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/x-www-form-urlencoded")
        .with_cookies_from(&login)
        .await;
    response.assert_ok().assert_exact_json(1);
    assert_eq!(response.headers()["x-laravel-middleware"], "executed");
}

#[tokio::test]
async fn server_functions_preserve_encoded_bodies_and_persist_the_laravel_session() {
    let app = application();
    let page = app.get("/token").await;
    let response = app
        .post(RememberName::PATH)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("sec-fetch-site", "cross-site")
        .header("x-csrf-token", page.text())
        .with_cookies_from(&page)
        .body("name=Taylor%20%26%20Abigail")
        .await;
    response.assert_ok().assert_exact_json("Taylor & Abigail");
    app.get("/session-name")
        .with_cookies_from(&response)
        .await
        .assert_ok()
        .assert_see("Taylor & Abigail");
}

#[tokio::test]
async fn forgery_is_rejected_before_a_server_function_can_mutate_the_session() {
    let app = application();
    let page = app.get("/token").await;
    app.post(RememberName::PATH)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("sec-fetch-site", "cross-site")
        .with_cookies_from(&page)
        .body("name=Forged")
        .await
        .assert_status(419);
    app.get("/session-name")
        .with_cookies_from(&page)
        .await
        .assert_ok()
        .assert_dont_see("Forged");
}

#[tokio::test]
async fn suspense_streams_before_resources_finish_and_resources_keep_the_request_context() {
    use http_body_util::BodyExt;
    use laravel::axum::body::Body;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;
    use tower::ServiceExt;

    let ready = Arc::new(Notify::new());
    let release = ready.clone();
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.name = "Resource context preserved".into();
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(move |routing, _| {
            routing.web(move |route| {
                route.leptos_routes(
                    &LeptosOptions::builder().output_name("stream-test").build(),
                    laravel::leptos::generate_route_list(|| ()),
                    move || {
                        let ready = ready.clone();
                        let resource = Resource::new(
                            || (),
                            move |_| {
                                let ready = ready.clone();
                                async move {
                                    ready.notified().await;
                                    laravel::leptos::scope(async { laravel::config().app.name.clone() }).await
                                }
                            },
                        );
                        view! {
                            <html><head></head><body>
                                <p>"Streaming shell"</p>
                                <Suspense fallback=|| "Loading">{move || resource.get()}</Suspense>
                            </body></html>
                        }
                    },
                );
            });
        })
        .create();
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        app.into_router()
            .oneshot(http::Request::builder().uri("/").body(Body::empty()).unwrap()),
    )
    .await
    .expect("headers must not wait for the resource")
    .unwrap();
    assert_eq!(response.status(), 200);
    let mut body = response.into_body();
    let first = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("the shell must stream before releasing the resource")
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert!(String::from_utf8_lossy(&first).contains("Streaming shell"));
    release.notify_one();
    let rest = tokio::time::timeout(Duration::from_secs(5), body.collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    assert!(String::from_utf8_lossy(&rest).contains("Resource context preserved"));
}
