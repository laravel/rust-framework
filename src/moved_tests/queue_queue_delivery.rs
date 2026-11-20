//! Tests of `queue::delivery` that need an application.

use crate::http::client;
use crate::queue::delivery::refused;

#[tokio::test]
async fn only_permanent_provider_rejections_skip_retries() {
    crate::Application::configure()
        .replace_env(crate::config::Env::default())
        .create()
        .scope(async || {
            for (status, permanent) in [
                (400, true),
                (404, true),
                (422, true),
                (409, false),
                (429, false),
                (503, false),
            ] {
                let _http = client::fake().with("hooks.example.com/*", client::response().status(status));

                let error = client::post("https://hooks.example.com/1")
                    .ensure_successful()
                    .await
                    .unwrap_err();

                assert_eq!(refused(&error.into()), permanent, "HTTP {status}");
            }
        })
        .await;
}
