use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use laravel::Application;
use laravel::broadcast::{self, Channels, Member};
use laravel::config::Env;
use laravel::config::broadcasting::Mercure;
use laravel::crypt::{Cipher, Encrypter};
use laravel::event::Event;
use laravel::foundation::ApplicationBuilder;
use laravel::http::client;
use laravel::routing::Params;
use laravel::testing::{MakesHttpRequests, TestResponse};
use serde_json::{Value, json};
use sha2::Sha256;

const SECRET: &str = "a-mercure-secret-of-at-least-32-bytes";
const PREFIX: &str = "https://laravel.alt/echo/";

#[derive(Event)]
#[event(broadcast(
    private = "orders.{order_id}",
    public = "shipping.{region}",
    presence = "rooms.{room_id}",
    name = "order.shipped"
))]
struct Shipped {
    pub order_id: u64,
    region: &'static str,
    room_id: u64,
}

#[derive(Event)]
#[event(broadcast(public = "news", public = "sports", name = "story", immediately))]
struct Story {
    pub id: u64,
}

fn configure(settings: Mercure) -> ApplicationBuilder {
    configure_at(settings, "http://localhost:8000")
}

fn configure_at(settings: Mercure, url: &'static str) -> ApplicationBuilder {
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.url = url.into();
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = laravel::config::session::Driver::Memory;
            config.broadcasting.default = "mercure".into();
            config.broadcasting.queue_connection = Some("sync".into());
            config.broadcasting.add_connection("mercure", settings);
        })
}

fn channels() -> Channels {
    let mut channels = Channels::default();
    channels.private("orders.{id}", |Params(id): Params<u64>| async move { id == 42 });
    channels.private("failing", || async { Err::<bool, _>(laravel::abort(500)) });
    channels.presence("rooms.{id}", |Params(id): Params<u64>| async move {
        Member::new(format!("member-{id}"), json!({ "name": "Taylor" })).ok()
    });
    channels
}

fn application(settings: Mercure) -> Application {
    application_at(settings, "http://localhost:8000")
}

fn application_at(settings: Mercure, url: &'static str) -> Application {
    configure_at(settings, url)
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.post("/broadcasting/auth", channels());
            });
        })
        .create()
}

/// The claims of a token, after checking its header and signature.
fn claims(token: &str) -> Value {
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3, "{token}");
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header, json!({ "alg": "HS256", "typ": "at+jwt" }));
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(format!("{}.{}", parts[0], parts[1]).as_bytes());
    assert_eq!(
        URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
        mac.finalize().into_bytes().to_vec()
    );

    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap()
}

fn detail(actions: &[&str], topics: &Value) -> Value {
    json!({ "type": "https://mercure.rocks/authorization-detail", "actions": actions, "topics": topics })
}

fn set_cookie(response: &TestResponse, name: &str) -> cookie::Cookie<'static> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| cookie::Cookie::parse(value.to_str().ok()?.to_owned()).ok())
        .find(|cookie| cookie.name() == name)
        .unwrap_or_else(|| panic!("the response sets no `{name}` cookie"))
}

fn form(body: &[u8]) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

#[tokio::test]
async fn publishes_one_public_update_and_one_private_update_per_guarded_channel() {
    let settings = Mercure::new(SECRET)
        .url("http://mercure/.well-known/mercure")
        .public_url("https://example.com/.well-known/mercure");
    let app = configure(settings).create();
    app.scope(async || {
        let http = client::fake().with("*", 200).prevent_stray_requests();
        broadcast::event(Shipped {
            order_id: 42,
            region: "west",
            room_id: 9,
        })
        .except_socket("2d1c4f0e-8a3b-4b1e-9f3a-5c6d7e8f9a0b")
        .await
        .unwrap();

        let requests = http.sent();
        assert_eq!(requests.len(), 3);
        let mut updates = Vec::new();
        for request in &requests {
            assert_eq!(request.method().as_str(), "POST");
            assert_eq!(request.url(), "http://mercure/.well-known/mercure");
            let token = request
                .header("authorization")
                .unwrap()
                .strip_prefix("Bearer ")
                .unwrap();
            let claims = claims(token);
            assert_eq!(claims["iss"], "http://localhost:8000");
            assert_eq!(claims["sub"], "http://localhost:8000");
            assert_eq!(claims["client_id"], "http://localhost:8000");
            assert_eq!(claims["aud"], "http://mercure/.well-known/mercure");
            assert_eq!(
                claims["authorization_details"],
                json!([detail(&["publish"], &json!([{ "match": "*" }]))])
            );
            updates.push(form(request.body()));
        }

        let envelope = |channel: &str| {
            json!({
                "channels": [channel],
                "event": "order.shipped",
                "payload": { "order_id": 42 },
                "socket": "2d1c4f0e-8a3b-4b1e-9f3a-5c6d7e8f9a0b",
            })
        };
        let expected = [
            ("shipping.west", false),
            ("private-orders.42", true),
            ("presence-rooms.9", true),
        ];
        for (update, (channel, private)) in updates.iter().zip(expected) {
            let topics: Vec<&str> = update
                .iter()
                .filter(|(key, _)| key == "topic")
                .map(|(_, value)| value.as_str())
                .collect();
            assert_eq!(topics, [format!("{PREFIX}channel/{channel}")]);
            let data = &update.iter().find(|(key, _)| key == "data").unwrap().1;
            assert_eq!(serde_json::from_str::<Value>(data).unwrap(), envelope(channel));
            assert_eq!(
                update.iter().any(|(key, value)| key == "private" && value == "on"),
                private
            );
        }
    })
    .await;
}

#[tokio::test]
async fn shares_one_update_between_public_channels_and_omits_a_missing_socket() {
    let app = configure(Mercure::new(SECRET)).create();
    app.scope(async || {
        let http = client::fake().with("*", 200).prevent_stray_requests();
        broadcast::event(Story { id: 1 }).await.unwrap();

        http.assert_sent_count(1);
        let update = form(http.sent()[0].body());
        let topics: Vec<&str> = update
            .iter()
            .filter(|(key, _)| key == "topic")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(
            topics,
            [format!("{PREFIX}channel/news"), format!("{PREFIX}channel/sports")]
        );
        let data: Value = serde_json::from_str(&update.iter().find(|(key, _)| key == "data").unwrap().1).unwrap();
        assert_eq!(
            data,
            json!({ "channels": ["news", "sports"], "event": "story", "payload": { "id": 1 } })
        );
        assert!(!update.iter().any(|(key, _)| key == "private"));
    })
    .await;
}

#[tokio::test]
async fn a_refusing_hub_fails_the_broadcast_without_exposing_the_token() {
    let app = configure(Mercure::new(SECRET)).create();
    app.scope(async || {
        let _http = client::fake().with("*", 401).prevent_stray_requests();
        let error = broadcast::public("news")
            .send_now("story", json!({}))
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("refused the broadcast with HTTP 401"), "{error}");
        assert!(!error.contains("Bearer"), "{error}");
    })
    .await;
}

#[tokio::test]
async fn refuses_encrypted_channels_before_publishing_anything() {
    let app = configure(Mercure::new(SECRET)).create();
    app.scope(async || {
        let http = client::fake().with("*", 200).prevent_stray_requests();
        let error = broadcast::private("encrypted-orders.42")
            .send_now("story", json!({}))
            .await
            .unwrap_err()
            .to_string();

        assert!(
            error.contains("encrypted channel `private-encrypted-orders.42`"),
            "{error}"
        );
        http.assert_sent_count(0);
    })
    .await;
}

async fn publish_to_others() -> laravel::Result<&'static str> {
    broadcast::public("news")
        .send_now("story", json!({}))
        .to_others()
        .await?;
    Ok("published")
}

#[tokio::test]
async fn to_others_accepts_the_socket_ids_that_echo_generates_for_mercure() {
    let app = configure(Mercure::new(SECRET))
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.post("/publish", publish_to_others);
            });
        })
        .create();
    app.scope(async || {
        let http = client::fake().with("*", 200).prevent_stray_requests();
        for socket in ["2d1c4f0e-8a3b-4b1e-9f3a-5c6d7e8f9a0b", "k3j5h2lmn0p"] {
            app.post("/publish").header("X-Socket-ID", socket).await.assert_ok();
        }
        app.post("/publish")
            .header("X-Socket-ID", "a b")
            .await
            .assert_status(400);

        http.assert_sent_count(2);
        let data: Value = serde_json::from_str(
            &form(http.sent()[1].body())
                .into_iter()
                .find(|(key, _)| key == "data")
                .unwrap()
                .1,
        )
        .unwrap();
        assert_eq!(data["socket"], "k3j5h2lmn0p");
    })
    .await;
}

#[tokio::test]
async fn authorizes_each_channel_and_grants_them_in_one_cookie() {
    let app = application(Mercure::new(SECRET));
    let response = app
        .post("/broadcasting/auth")
        .json(json!({
            "channel_names": [
                "news",
                "private-orders.42",
                "private-orders.7",
                "private-unregistered",
                "private-encrypted-orders.42",
                "presence-rooms.9",
                "private-orders.42",
            ],
        }))
        .await;

    response.assert_ok().assert_exact_json(json!({
        "channel_names": [
            { "name": "news" },
            { "name": "private-orders.42" },
            { "name": "private-orders.7", "denied": true },
            { "name": "private-unregistered", "denied": true },
            { "name": "private-encrypted-orders.42", "denied": true },
            { "name": "presence-rooms.9" },
        ],
        "expires_in": 300,
        "topic_prefix": PREFIX,
        "client_events": true,
    }));
    assert_eq!(response.header("cache-control"), Some("no-store, private"));

    let cookie = set_cookie(&response, "mercure_access_token");
    let claims = claims(cookie.value());
    assert_eq!(claims["sub"], "anonymous");
    assert_eq!(claims["aud"], "http://localhost:3000/.well-known/mercure");
    assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 300);
    assert_eq!(
        claims["authorization_details"],
        json!([
            detail(&["subscribe"], &json!([{ "match": format!("{PREFIX}channel/private-orders.42") }])),
            {
                "type": "https://mercure.rocks/authorization-detail",
                "actions": ["subscribe"],
                "topics": [
                    { "match": format!("{PREFIX}channel/presence-rooms.9") },
                    {
                        "match": "/.well-known/mercure/subscriptions/:match_type/https%3A%2F%2Flaravel.alt%2Fecho%2Fchannel%2Fpresence-rooms.9{/:subscriber}?",
                        "match_type": "urlpattern",
                    },
                ],
                "payload": { "user_id": "member-9", "user_info": { "name": "Taylor" } },
            },
            detail(
                &["subscribe", "publish"],
                &json!([
                    { "match": format!("{PREFIX}whisper/private-orders.42") },
                    { "match": format!("{PREFIX}whisper/presence-rooms.9") },
                ]),
            ),
        ])
    );
}

#[tokio::test]
async fn public_channels_alone_still_get_an_anonymous_token() {
    let response = application(Mercure::new(SECRET))
        .post("/broadcasting/auth")
        .json(json!({ "channel_names": ["news"] }))
        .await;

    response.assert_ok();
    let claims = claims(set_cookie(&response, "mercure_access_token").value());
    assert_eq!(claims["sub"], "anonymous");
    assert!(claims.get("authorization_details").is_none());
}

#[tokio::test]
async fn malformed_batches_are_forbidden() {
    let app = application(Mercure::new(SECRET));
    let oversized: Vec<String> = (0..101).map(|index| format!("news-{index}")).collect();
    for body in [
        json!({}),
        json!({ "channel_names": [] }),
        json!({ "channel_names": "news" }),
        json!({ "channel_names": ["news", 7] }),
        json!({ "channel_names": oversized }),
    ] {
        app.post("/broadcasting/auth").json(body).await.assert_forbidden();
    }
}

#[tokio::test]
async fn handler_failures_other_than_a_denial_fail_the_whole_request() {
    application(Mercure::new(SECRET))
        .post("/broadcasting/auth")
        .json(json!({ "channel_names": ["private-orders.42", "private-failing"] }))
        .await
        .assert_status(500);
}

#[tokio::test]
async fn whispers_are_not_granted_when_client_events_are_disabled() {
    let mut settings = Mercure::new(SECRET);
    settings.client_events = false;
    let response = application(settings)
        .post("/broadcasting/auth")
        .json(json!({ "channel_names": ["private-orders.42"] }))
        .await;

    assert_eq!(response.json()["client_events"], false);
    let claims = claims(set_cookie(&response, "mercure_access_token").value());
    assert_eq!(
        claims["authorization_details"],
        json!([detail(
            &["subscribe"],
            &json!([{ "match": format!("{PREFIX}channel/private-orders.42") }])
        )])
    );
}

#[tokio::test]
async fn the_cookie_reaches_a_hub_on_a_sibling_subdomain() {
    let mut settings = Mercure::new(SECRET).public_url("https://mercure.example.com/hub");
    settings.topic_prefix = "https://example.com/topics/".into();
    let response = application_at(settings, "https://app.example.com")
        .post("/broadcasting/auth")
        .json(json!({ "channel_names": ["private-orders.42"] }))
        .await;

    assert_eq!(response.json()["topic_prefix"], "https://example.com/topics/");
    let cookie = set_cookie(&response, "__Secure-mercure_access_token");
    assert_eq!(cookie.domain(), Some("example.com"));
    assert_eq!(cookie.path(), Some("/hub"));
    assert_eq!(cookie.secure(), Some(true));
    assert_eq!(cookie.http_only(), Some(true));
    assert_eq!(cookie.same_site(), Some(cookie::SameSite::Strict));
    assert_eq!(cookie.max_age().map(|age| age.whole_seconds()), Some(300));
    assert_eq!(
        claims(cookie.value())["aud"],
        "https://mercure.example.com/.well-known/mercure"
    );
}

#[tokio::test]
async fn a_hub_on_the_application_host_gets_a_host_only_cookie_despite_the_session_domain() {
    let response = configure_at(
        Mercure::new(SECRET).public_url("https://app.example.com/.well-known/mercure"),
        "https://app.example.com",
    )
    .with_config(|config, _| config.session.domain = Some("example.com".into()))
    .with_routing(|routing, _| {
        routing.routes(|routes| {
            routes.post("/broadcasting/auth", channels());
        });
    })
    .create()
    .post("/broadcasting/auth")
    .json(json!({ "channel_names": ["private-orders.42"] }))
    .await;

    let cookie = set_cookie(&response, "__Secure-mercure_access_token");
    assert_eq!(cookie.domain(), None);
    assert_eq!(cookie.path(), Some("/.well-known/mercure"));
}

#[tokio::test]
async fn a_token_too_large_for_a_cookie_fails_instead_of_being_dropped() {
    let names: Vec<String> = (0..100).map(|id| format!("presence-rooms.{id}")).collect();

    application(Mercure::new(SECRET))
        .post("/broadcasting/auth")
        .json(json!({ "channel_names": names }))
        .await
        .assert_status(500);
}

#[tokio::test]
async fn a_hub_on_another_registrable_domain_is_a_configuration_error() {
    application_at(
        Mercure::new(SECRET).public_url("https://mercure.example.org/.well-known/mercure"),
        "https://app.example.com",
    )
    .post("/broadcasting/auth")
    .json(json!({ "channel_names": ["news"] }))
    .await
    .assert_status(500);
}

#[tokio::test]
async fn the_web_group_leaves_the_hub_cookie_unencrypted() {
    let app = configure(Mercure::new(SECRET))
        .with_routing(|routing, _| {
            routing.channels(|channels| {
                channels.private("orders.{id}", |Params(id): Params<u64>| async move { id == 42 });
            });
            routing.web(|routes| {
                routes.get("/token", |request: laravel::http::Request| async move {
                    Ok::<_, laravel::Error>(request.session()?.token())
                });
            });
        })
        .create();
    let page = app.get("/token").await;
    let response = app
        .post("/broadcasting/auth")
        .with_cookies_from(&page)
        .header("sec-fetch-site", "same-origin")
        .header("x-csrf-token", page.text())
        .json(json!({ "channel_names": ["private-orders.42"] }))
        .await;

    response.assert_ok();
    claims(set_cookie(&response, "mercure_access_token").value());
}
