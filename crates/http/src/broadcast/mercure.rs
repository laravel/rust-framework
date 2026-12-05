//! Mercure topics and access tokens, shared by publishing and subscription authorization.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value, json};
use sha2::{Sha256, Sha384, Sha512};

use crate::Result;
use crate::config::broadcasting::{Mercure, MercureAlgorithm};
use crate::context::{Context, Internals as _};

const AUTHORIZATION_DETAIL: &str = "https://mercure.rocks/authorization-detail";

// PHP's `rawurlencode`, so a channel name stays one path segment and matches Echo's topics.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

/// The topic that a channel's events are published to.
pub fn channel_topic(settings: &Mercure, channel: &str) -> String {
    format!("{}channel/{}", settings.topic_prefix, encode(channel))
}

/// The only topic that a channel's subscribers may publish to, so they can't forge server events.
pub fn whisper_topic(settings: &Mercure, channel: &str) -> String {
    format!("{}whisper/{}", settings.topic_prefix, encode(channel))
}

/// The URL Pattern that matches a presence channel's subscription list and its subscribers'
/// `active` events in the hub's subscriptions API.
pub fn subscription_pattern(settings: &Mercure, channel: &str) -> String {
    let path = url::Url::parse(settings.subscribe_url())
        .ok()
        .map(|url| url.path().trim_end_matches('/').to_owned())
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "/.well-known/mercure".into());

    format!(
        "{path}/subscriptions/:match_type/{}{{/:subscriber}}?",
        encode(&channel_topic(settings, channel))
    )
}

fn encode(value: &str) -> String {
    utf8_percent_encode(value, SEGMENT).to_string()
}

/// An `authorization_details` entry granting `actions` on the exact topics and URL Patterns.
pub fn grant(actions: &[&str], exact: &[String], url_patterns: &[String], payload: Option<Value>) -> Value {
    let topics: Vec<Value> = exact
        .iter()
        .map(|topic| json!({ "match": topic }))
        .chain(
            url_patterns
                .iter()
                .map(|pattern| json!({ "match": pattern, "match_type": "urlpattern" })),
        )
        .collect();
    let mut grant = json!({
        "type": AUTHORIZATION_DETAIL,
        "actions": actions,
        "topics": topics,
    });
    if let Some(payload) = payload {
        grant["payload"] = payload;
    }

    grant
}

/// The `iss` claim of the connection's tokens, which the hub must list as a trusted issuer.
pub fn issuer(settings: &Mercure) -> String {
    settings
        .issuer
        .clone()
        .or_else(|| {
            Context::current()
                .map(|context| context.config().app.url.clone())
                .filter(|url| !url.is_empty())
        })
        .unwrap_or_else(|| settings.url.clone())
}

/// A signed [RFC 9068](https://www.rfc-editor.org/rfc/rfc9068.html) access token for the hub URL
/// it's sent to, carrying the grants. Unless the connection sets an audience, `aud` is the origin
/// of that URL followed by `/.well-known/mercure`, which the hub expects whatever path it's served
/// on. A `None` subject uses the token's `client_id`, the application itself.
///
/// # Errors
///
/// Fails when the system's random number generator is unavailable.
pub fn token(
    settings: &Mercure,
    key: &str,
    hub: &str,
    subject: Option<&str>,
    lifetime: Duration,
    grants: Vec<Value>,
) -> Result<String> {
    let issuer = issuer(settings);
    let now = crate::now().timestamp().as_second();
    let mut jti = [0; 16];
    getrandom::fill(&mut jti)
        .map_err(|error| crate::error::fail(format!("couldn't generate a Mercure token ID: {error}")))?;

    let mut claims = Map::new();
    claims.insert("iss".into(), issuer.clone().into());
    let audience = match &settings.audience {
        Some(audience) => audience.clone(),
        None => resource_identifier(hub),
    };
    claims.insert("aud".into(), audience.into());
    claims.insert("sub".into(), subject.unwrap_or(&issuer).into());
    claims.insert("client_id".into(), issuer.into());
    claims.insert("iat".into(), now.into());
    claims.insert(
        "exp".into(),
        now.saturating_add(i64::try_from(lifetime.as_secs()).unwrap_or(i64::MAX))
            .into(),
    );
    claims.insert("jti".into(), hex::encode(jti).into());
    if !grants.is_empty() {
        claims.insert("authorization_details".into(), grants.into());
    }

    let header = json!({ "alg": settings.algorithm.name(), "typ": "at+jwt" });
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(Value::Object(claims).to_string())
    );
    let signature = match settings.algorithm {
        MercureAlgorithm::Hs384 => sign::<Hmac<Sha384>>(key, &signing_input),
        MercureAlgorithm::Hs512 => sign::<Hmac<Sha512>>(key, &signing_input),
        _ => sign::<Hmac<Sha256>>(key, &signing_input),
    };

    Ok(format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

fn sign<M: Mac + KeyInit>(key: &str, input: &str) -> Vec<u8> {
    let mut mac = <M as KeyInit>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(input.as_bytes());

    mac.finalize().into_bytes().to_vec()
}

/// The identifier the hub derives from each request when no `resource_identifier` is pinned.
fn resource_identifier(hub: &str) -> String {
    match url::Url::parse(hub) {
        Ok(url) => format!("{}/.well-known/mercure", url.origin().ascii_serialization()),
        Err(_) => hub.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_encode_channel_names_into_a_single_path_segment() {
        let settings = Mercure::new("secret");

        assert_eq!(
            channel_topic(&settings, "private-orders.1=a@b,c;d/e"),
            "https://laravel.alt/echo/channel/private-orders.1%3Da%40b%2Cc%3Bd%2Fe"
        );
        assert_eq!(
            whisper_topic(&settings, "presence-room.7"),
            "https://laravel.alt/echo/whisper/presence-room.7"
        );
        assert_eq!(
            subscription_pattern(&settings.public_url("https://example.com/hub/"), "presence-room.7"),
            "/hub/subscriptions/:match_type/https%3A%2F%2Flaravel.alt%2Fecho%2Fchannel%2Fpresence-room.7{/:subscriber}?"
        );
    }

    #[test]
    fn the_audience_is_the_hub_origin_with_the_well_known_path() {
        for (hub, audience) in [
            (
                "http://localhost:3000/.well-known/mercure",
                "http://localhost:3000/.well-known/mercure",
            ),
            (
                "https://Example.com:443/hub/",
                "https://example.com/.well-known/mercure",
            ),
            (
                "http://mercure:80/.well-known/mercure",
                "http://mercure/.well-known/mercure",
            ),
        ] {
            assert_eq!(resource_identifier(hub), audience);
        }
    }
}
