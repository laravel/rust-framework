use std::sync::LazyLock;

use md5::{Digest, Md5};
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::broadcasting::Reverb;
use crate::crypt::hmac;
use crate::http::client::{self, Client};

static CLIENT: LazyLock<Client> = LazyLock::new(Client::for_provider);

#[derive(Serialize)]
struct Event<'a> {
    name: &'a str,
    channels: &'a [String],
    data: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    socket_id: Option<&'a str>,
}

pub(super) async fn publish(settings: &Reverb, message: &super::Message) -> crate::Result<()> {
    let path = format!("/apps/{}/events", settings.app_id);
    let endpoint = format!("{}{path}", settings.endpoint.trim_end_matches('/'));

    for channels in message.channels.chunks(100) {
        let body = serde_json::to_vec(&Event {
            name: &message.name,
            channels,
            data: &message.data,
            socket_id: message.socket.as_deref(),
        })?;
        let query = signed_query(settings, &path, &body, crate::now().timestamp().as_second());
        let response = CLIENT
            .post(&endpoint)
            .query(query)
            .body(body, "application/json")
            .timeout(*settings.timeout)
            .send()
            .await
            .map_err(|error| failed(error, "couldn't send the broadcast to Reverb"))?;
        if !response.successful() {
            let reason = format!("Reverb refused the broadcast with HTTP {}", response.status().as_u16());
            return Err(failed(client::Error::Status(Box::new(response)), reason));
        }
    }

    Ok(())
}

/// The error, with the HTTP client's error as its source, which says why without the signed
/// query string and lets a queued broadcast tell a refusal from an outage...
fn failed(error: client::Error, reason: impl std::fmt::Display + Send + Sync + 'static) -> crate::Error {
    crate::Error::new(500, anyhow::Error::new(error).context(reason))
}

fn signed_query(settings: &Reverb, path: &str, body: &[u8], timestamp: i64) -> Vec<(&'static str, String)> {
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

/// The channel authorization response that lets `socket` subscribe to `channel`, with a
/// presence member's `channel_data`.
pub(super) fn grant(settings: &Reverb, socket: &str, channel: &str, channel_data: Option<String>) -> Value {
    let signed = match &channel_data {
        Some(data) => format!("{socket}:{channel}:{data}"),
        None => format!("{socket}:{channel}"),
    };
    let signature = hmac::sign(settings.secret.as_bytes(), [&signed]);
    let mut response = json!({"auth": format!("{}:{signature}", settings.key)});
    if let Some(data) = channel_data {
        response["channel_data"] = Value::String(data);
    }

    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_the_official_rest_api_example() {
        let settings = Reverb::new("3", "278d425bdf160c739803", "7ad3773142a6692b25b8");
        let channels = vec!["project-3".into()];
        let body = serde_json::to_vec(&Event {
            name: "foo",
            channels: &channels,
            data: r#"{"some":"data"}"#,
            socket_id: None,
        })
        .unwrap();

        assert_eq!(
            body,
            br#"{"name":"foo","channels":["project-3"],"data":"{\"some\":\"data\"}"}"#
        );
        let query = signed_query(&settings, "/apps/3/events", &body, 1_353_088_179);
        assert_eq!(query[3], ("body_md5", "ec365a775a4cd0599faeb73354201b6f".into()));
        assert_eq!(
            query[4],
            (
                "auth_signature",
                "da454824c97ba181a32ccc17a72625ba02771f50b50e1e7430e47a1f3f457e6c".into()
            )
        );
    }

    #[test]
    fn grants_the_official_channel_authorization_examples() {
        let settings = Reverb::new("3", "278d425bdf160c739803", "7ad3773142a6692b25b8");

        assert_eq!(
            grant(&settings, "1234.1234", "private-foobar", None),
            json!({"auth": "278d425bdf160c739803:58df8b0c36d6982b82c3ecf6b4662e34fe8c25bba48f5369f135bf843651c3a4"})
        );
        let data = r#"{"user_id":10,"user_info":{"name":"Mr. Channel"}}"#;
        assert_eq!(
            grant(&settings, "1234.1234", "presence-foobar", Some(data.into())),
            json!({
                "auth": "278d425bdf160c739803:fc92c2263fd5b72721e20dd1a06a900e6b3c4fbfac6cb9b098d68eb7911498a2",
                "channel_data": data,
            })
        );
    }

    #[test]
    fn preserves_data_bytes_and_socket_exclusion() {
        let channels = vec!["private-orders.1".into()];
        let data = "{ \"order\": 1 }";
        let body = serde_json::to_value(Event {
            name: "OrderUpdated",
            channels: &channels,
            data,
            socket_id: Some("123.456"),
        })
        .unwrap();

        assert_eq!(body["data"], data);
        assert_eq!(body["socket_id"], "123.456");
    }

    #[tokio::test]
    async fn failures_name_reverb_and_its_reason_and_only_refusals_skip_retries() {
        crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .create()
            .scope(async || {
                let settings = Reverb::new("app", "key", "secret");
                let message = super::super::Message::new("Updated".into(), vec!["orders".into()], json!({})).unwrap();
                for (response, permanent, reason) in [
                    (
                        client::response().status(401).body("Authentication signature invalid."),
                        true,
                        "Authentication signature invalid.",
                    ),
                    (
                        client::response().status(404).body("No matching application for ID [app]."),
                        true,
                        "No matching application for ID [app].",
                    ),
                    (client::response().status(503), false, "503 Service Unavailable"),
                    (client::response().status(429), false, "429 Too Many Requests"),
                ] {
                    let _http = client::fake().with("localhost:8080/*", response);

                    let error = publish(&settings, &message).await.unwrap_err();

                    let report = format!("{error:#}");
                    assert!(report.starts_with("Reverb refused the broadcast"), "{report}");
                    assert!(report.contains(reason), "{report}");
                    assert_eq!(crate::queue::delivery::refused(&error), permanent, "{report}");
                }

                let _http = client::fake().with("localhost:8080/*", client::failed_connection());
                let error = publish(&settings, &message).await.unwrap_err();
                let report = format!("{error:#}");
                assert!(
                    report.starts_with("couldn't send the broadcast to Reverb: the HTTP request to http://localhost:8080/apps/app/events failed"),
                    "{report}"
                );
                assert!(!crate::queue::delivery::refused(&error));
            })
            .await;
    }
}
