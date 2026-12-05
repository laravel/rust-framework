use std::sync::LazyLock;
use std::time::Duration;

use laravel_http::broadcast::mercure as hub;
use serde_json::{Value, json};

use crate::config::broadcasting::Mercure;
use crate::http::client::{self, Client};

static CLIENT: LazyLock<Client> = LazyLock::new(Client::for_provider);

/// Each publish signs its own token, so it only has to outlive the request.
const TOKEN_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// Publishes one update for the public channels, and one private update per guarded channel: the
/// hub hands a private update to anyone allowed one of its topics, so a shared update would tell
/// each subscriber the other channels' names.
pub async fn publish(settings: &Mercure, message: &super::Message) -> crate::Result<()> {
    // Echo expects end-to-end encrypted data on these channels, which this driver doesn't produce.
    if let Some(channel) = message
        .channels
        .iter()
        .find(|channel| channel.starts_with("private-encrypted-"))
    {
        return Err(crate::error::fail(format!(
            "the Mercure connection can't broadcast to the encrypted channel `{channel}`"
        )));
    }
    let payload: Value = serde_json::from_str(&message.data)?;
    let (guarded, public): (Vec<&String>, Vec<&String>) = message
        .channels
        .iter()
        .partition(|channel| channel.starts_with("private-") || channel.starts_with("presence-"));
    let token = hub::token(
        settings,
        settings.publish_key(),
        &settings.url,
        None,
        TOKEN_LIFETIME,
        vec![hub::grant(&["publish"], &["*".into()], &[], None)],
    )?;

    if !public.is_empty() {
        send(settings, &token, &public, &payload, message, false).await?;
    }
    for channel in guarded {
        send(settings, &token, &[channel], &payload, message, true).await?;
    }

    Ok(())
}

async fn send(
    settings: &Mercure,
    token: &str,
    channels: &[&String],
    payload: &Value,
    message: &super::Message,
    private: bool,
) -> crate::Result<()> {
    let mut data = json!({
        "channels": channels,
        "event": message.name,
        "payload": payload,
    });
    if let Some(socket) = &message.socket {
        data["socket"] = socket.as_str().into();
    }
    let data = data.to_string();

    let mut form: Vec<(&str, String)> = channels
        .iter()
        .map(|channel| ("topic", hub::channel_topic(settings, channel)))
        .collect();
    form.push(("data", data));
    if private {
        form.push(("private", "on".into()));
    }

    let response = CLIENT
        .post(&settings.url)
        .header("Authorization", format!("Bearer {token}"))
        .form(form)
        .timeout(*settings.timeout)
        .send()
        .await
        .map_err(|error| failed(error, "couldn't send the broadcast to the Mercure hub"))?;
    if !response.successful() {
        let reason = format!(
            "the Mercure hub refused the broadcast with HTTP {}",
            response.status().as_u16()
        );
        return Err(failed(client::Error::Status(Box::new(response)), reason));
    }

    Ok(())
}

/// The error, with the HTTP client's error as its source, so a queued broadcast can tell a
/// refusal from an outage without exposing the token.
fn failed(error: client::Error, reason: impl std::fmt::Display + Send + Sync + 'static) -> crate::Error {
    use crate::error::ErrorInternals as _;

    crate::Error::wrap(error, reason)
}
