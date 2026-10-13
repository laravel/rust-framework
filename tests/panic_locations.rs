//! Mistakes in the code panic at the caller's line, not Laravel Omega's: every
//! panicking helper is `#[track_caller]`, and panics outside closures, which
//! `#[track_caller]` doesn't reach.
//!
//! The panic hook is global, so this file is its own test binary, with one
//! test.

use std::panic::{self, AssertUnwindSafe};
use std::sync::Mutex;

use laravel::config::cors::Allowed;
use laravel::config::logging::LogChannel;
use laravel::config::{Config, Env};
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::header::HeaderName;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::{Application, abort};

static LOCATION: Mutex<Option<String>> = Mutex::new(None);

/// Where the function panicked, as `file:line`.
fn panics_at(function: impl FnOnce()) -> String {
    let panicked = panic::catch_unwind(AssertUnwindSafe(function)).is_err();
    let location = LOCATION.lock().unwrap().take();
    match location {
        Some(location) if panicked => location,
        _ => "nowhere: it didn't panic".to_owned(),
    }
}

struct Missing;

#[derive(Clone)]
struct MissingClone;

#[tokio::test]
async fn helpers_panic_at_the_callers_line() {
    let app = Application::configure()
        .with_env(Env::from_iter([("APP_KEY", "")]))
        .with_config(|config, _| config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc)))
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/text", || async { "not JSON" });
            });
        })
        .create();
    let response = app.get("/text").await;

    // Record where each panic happens, quietly, then put the default hook
    // back before asserting, so a failure is reported as usual.
    let default = panic::take_hook();
    panic::set_hook(Box::new(|info| {
        let location = info.location().expect("a location");
        *LOCATION.lock().unwrap() = Some(format!("{}:{}", location.file(), location.line()));
    }));
    let locations = [
        ("laravel::resolve", panics_at(|| drop(laravel::resolve::<Missing>()))),
        (
            "Config::section",
            panics_at(|| _ = Config::default().section::<Missing>()),
        ),
        (
            "Config::section_mut",
            panics_at(|| _ = Config::default().section_mut::<MissingClone>()),
        ),
        ("abort", panics_at(|| _ = abort(42))),
        (
            "LogChannel::level",
            panics_at(|| _ = LogChannel::stderr().level("loud")),
        ),
        (
            "Allowed::only",
            panics_at(|| _ = Allowed::<HeaderName>::only(["not a header"])),
        ),
        ("TestResponse::json", panics_at(|| _ = response.json())),
    ];
    panic::set_hook(default);

    for (helper, location) in locations {
        assert!(
            location.starts_with(file!()),
            "`{helper}` should panic at its caller's line, in {}, but panicked at {location}",
            file!()
        );
    }
}
