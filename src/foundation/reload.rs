//! Reloading the browser after the server restarts, while developing: the
//! page watches a stream that tells it which server process it's talking to,
//! and reloads when a new one answers.

use std::convert::Infallible;
use std::sync::LazyLock;
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;

use crate::context::Context;

/// Where the page listens for the server, in debug mode.
pub(crate) const PATH: &str = "/_laravel/reload";

/// This server process's ID: a new one after every restart.
static BOOT: LazyLock<String> = LazyLock::new(|| {
    let mut bytes = [0_u8; 8];

    // The process ID still tells restarts apart if the operating system can't provide random bytes...
    if getrandom::fill(&mut bytes).is_err() {
        bytes = u64::from(std::process::id()).to_be_bytes();
    }

    hex::encode(bytes)
});

/// The stream: this process's ID, then nothing until the server stops, so
/// the page notices and reconnects to the next one.
pub(super) fn stream(context: &Context) -> Response {
    let boot = Event::default().event("boot").data(BOOT.as_str());
    let events = futures_util::stream::once(async { Ok::<_, Infallible>(boot) })
        .chain(futures_util::stream::pending())
        .take_until(context.shutdown());

    Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

/// The page's side, sent with Vite's tags while its dev server runs: when
/// the stream answers with another process's ID, it dispatches a cancelable
/// `laravel:restarted` event on the document, then reloads the page unless a
/// listener prevented it.
pub(crate) fn script() -> String {
    format!(
        r#"<script type="module">
if (!window.__laravelReload) {{
    window.__laravelReload = true;
    let boot = "{boot}";
    const connect = () => {{
        const source = new EventSource("{PATH}");
        source.addEventListener("boot", (event) => {{
            if (event.data === boot) return;
            boot = event.data;
            if (document.dispatchEvent(new Event("laravel:restarted", {{ cancelable: true }}))) location.reload();
        }});
        source.onerror = () => {{
            source.close();
            setTimeout(connect, 500);
        }};
    }};
    connect();
}}
</script>"#,
        boot = BOOT.as_str(),
    )
}
