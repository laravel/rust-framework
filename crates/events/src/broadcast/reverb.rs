use std::sync::LazyLock;

use md5::{Digest, Md5};
use serde::Serialize;

use crate::config::broadcasting::Reverb;
use crate::crypt::hmac;
use crate::http::client::{self, Client};

static CLIENT: LazyLock<Client> = LazyLock::new(Client::for_provider);

#[derive(Serialize)]
pub struct Event<'a> {
    #[doc(hidden)]
    pub name: &'a str,
    #[doc(hidden)]
    pub channels: &'a [String],
    #[doc(hidden)]
    pub data: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[doc(hidden)]
    pub socket_id: Option<&'a str>,
}

impl<'a> std::fmt::Debug for Event<'a> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Event").finish_non_exhaustive()
    }
}

/// A request that publishes a message: its path, signed query, and body.
struct Request {
    path: String,
    query: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

/// The requests that publish `message`, one per 100 channels.
fn requests<'a>(
    settings: &'a Reverb,
    message: &'a super::Message,
) -> impl Iterator<Item = crate::Result<Request>> + 'a {
    let path = format!("/apps/{}/events", settings.app_id);
    let timestamp = crate::now().timestamp().as_second();

    message.channels.chunks(100).map(move |channels| {
        let body = serde_json::to_vec(&Event {
            name: &message.name,
            channels,
            data: &message.data,
            socket_id: message.socket.as_deref(),
        })?;
        let query = signed_query(settings, &path, &body, timestamp);

        Ok(Request {
            path: path.clone(),
            query,
            body,
        })
    })
}

/// The headers the client sends besides `host`: `content-type`, `content-length`, `user-agent`,
/// `accept`, and a `traceparent` when tracing propagates, with room to spare.
const HEADERS: usize = 256;

/// Checks that every request publishing `message` fits within the server's `max_request_size`,
/// which Reverb counts with the request line and headers.
///
/// # Errors
///
/// Fails, naming the connection and its limit, for a request over the limit.
pub fn check(connection: &str, settings: &Reverb, message: &super::Message) -> crate::Result<()> {
    let authority = settings
        .endpoint
        .split_once("://")
        .map_or("", |(_, authority)| authority);
    for request in requests(settings, message) {
        let Request { path, query, body } = request?;
        let target = path.len()
            + query
                .iter()
                .map(|(key, value)| key.len() + value.len() + 2)
                .sum::<usize>();
        let size = "POST  HTTP/1.1\r\nhost: \r\n\r\n".len() + target + authority.len() + HEADERS + body.len();
        if size > settings.max_request_size {
            return Err(crate::error::fail(format!(
                "the broadcast `{}` is a {size}-byte request, over the `{connection}` broadcast connection's {}-byte request limit; broadcast less data, such as an ID the page loads the rest by, or raise the limit to match the server's `max_request_size`",
                message.name.escape_debug(),
                settings.max_request_size,
            )));
        }
    }

    Ok(())
}

pub async fn publish(settings: &Reverb, message: &super::Message) -> crate::Result<()> {
    let origin = settings.endpoint.trim_end_matches('/');
    for request in requests(settings, message) {
        let Request { path, query, body } = request?;
        let response = CLIENT
            .post(format!("{origin}{path}"))
            .query(query)
            .body(body, "application/json")
            .timeout(*settings.timeout)
            .send()
            .await
            .map_err(|error| failed(error, "couldn't send the broadcast to Reverb"))?;
        if !response.successful() {
            let reason = match response.status().as_u16() {
                413 => "Reverb refused the broadcast as too large (HTTP 413); raise the server's `max_request_size` or broadcast less data".to_owned(),
                status => format!("Reverb refused the broadcast with HTTP {status}"),
            };
            return Err(failed(client::Error::Status(Box::new(response)), reason));
        }
    }

    Ok(())
}

/// The error, with the HTTP client's error as its source, which says why without the signed
/// query string and lets a queued broadcast tell a refusal from an outage...
fn failed(error: client::Error, reason: impl std::fmt::Display + Send + Sync + 'static) -> crate::Error {
    use crate::error::ErrorInternals as _;

    crate::Error::wrap(error, reason)
}

pub fn signed_query(settings: &Reverb, path: &str, body: &[u8], timestamp: i64) -> Vec<(&'static str, String)> {
    let mut query = vec![
        ("auth_key", settings.key.clone()),
        ("auth_timestamp", timestamp.to_string()),
        ("auth_version", "1.0".into()),
        ("body_md5", hex::encode(Md5::digest(body))),
    ];
    let canonical = query
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    query.push((
        "auth_signature",
        hmac::sign(settings.secret.as_bytes(), [format!("POST\n{path}\n{canonical}")]),
    ));

    query
}
