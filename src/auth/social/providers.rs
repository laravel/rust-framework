use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::Value;

use super::{CLIENT, Email, Error, Provider, TokenResponse, User};
use crate::config::social::{Credentials, Social};
use crate::http::client::PendingRequest;

/// The tenant of personal Microsoft accounts, whose email addresses Microsoft verifies.
const MICROSOFT_CONSUMERS: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

impl Provider {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Google => "Google",
            Self::GitHub => "GitHub",
            Self::Microsoft => "Microsoft",
        }
    }

    pub(super) fn env_prefix(self) -> &'static str {
        match self {
            Self::Google => "GOOGLE",
            Self::GitHub => "GITHUB",
            Self::Microsoft => "MICROSOFT",
        }
    }

    pub(super) fn default_scopes(self) -> &'static [&'static str] {
        match self {
            Self::Google | Self::Microsoft => &["openid", "email", "profile"],
            Self::GitHub => &["read:user", "user:email"],
        }
    }

    pub(super) fn authorize_url(self, social: &Social) -> String {
        match self {
            Self::Google => "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
            Self::GitHub => "https://github.com/login/oauth/authorize".to_owned(),
            Self::Microsoft => format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/authorize",
                social.microsoft_tenant
            ),
        }
    }

    pub(super) fn token_url(self, social: &Social) -> String {
        match self {
            Self::Google => "https://oauth2.googleapis.com/token".to_owned(),
            Self::GitHub => "https://github.com/login/oauth/access_token".to_owned(),
            Self::Microsoft => format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
                social.microsoft_tenant
            ),
        }
    }
}

/// The user's profile, from the ID token's claims or the provider's API.
pub(super) async fn profile(
    provider: Provider,
    credentials: &Credentials,
    response: &TokenResponse,
    app_name: &str,
) -> Result<User, Error> {
    match provider {
        Provider::Google => google(credentials, response),
        Provider::Microsoft => microsoft(credentials, response),
        Provider::GitHub => github(response, app_name).await,
    }
}

fn google(credentials: &Credentials, response: &TokenResponse) -> Result<User, Error> {
    let claims = id_token_claims(Provider::Google, response)?;
    let issuer = string(&claims, "iss");
    if !matches!(
        issuer.as_deref(),
        Some("https://accounts.google.com" | "accounts.google.com")
    ) {
        return Err(untrusted(Provider::Google, "iss", issuer.as_deref()));
    }
    check_audience(Provider::Google, &claims, &credentials.client_id)?;

    Ok(User {
        provider: Provider::Google,
        id: required(Provider::Google, &claims, "sub")?,
        name: string(&claims, "name"),
        nickname: None,
        email: string(&claims, "email").map(|address| Email {
            address,
            verified: claims.get("email_verified").and_then(Value::as_bool) == Some(true),
        }),
        avatar: string(&claims, "picture"),
        token: response.token(),
        raw: claims,
    })
}

fn microsoft(credentials: &Credentials, response: &TokenResponse) -> Result<User, Error> {
    let claims = id_token_claims(Provider::Microsoft, response)?;
    check_audience(Provider::Microsoft, &claims, &credentials.client_id)?;
    let tenant = required(Provider::Microsoft, &claims, "tid")?;
    let issuer = string(&claims, "iss");
    if issuer.as_deref() != Some(&format!("https://login.microsoftonline.com/{tenant}/v2.0")) {
        return Err(untrusted(Provider::Microsoft, "iss", issuer.as_deref()));
    }

    let verified = tenant == MICROSOFT_CONSUMERS
        || match claims.get("xms_edov") {
            Some(Value::Bool(verified)) => *verified,
            Some(Value::String(verified)) => verified == "1" || verified == "true",
            _ => false,
        };

    Ok(User {
        provider: Provider::Microsoft,
        id: required(Provider::Microsoft, &claims, "oid")?,
        name: string(&claims, "name"),
        nickname: None,
        email: string(&claims, "email").map(|address| Email { address, verified }),
        avatar: None,
        token: response.token(),
        raw: claims,
    })
}

async fn github(response: &TokenResponse, app_name: &str) -> Result<User, Error> {
    let user_agent = if app_name.is_empty() {
        "Laravel for Rust"
    } else {
        app_name
    };
    let get = |url: &str| -> PendingRequest {
        CLIENT
            .get(url)
            .token(&response.access_token)
            .accept("application/vnd.github+json")
            .user_agent(user_agent)
            .ensure_successful()
    };

    let profile: Value = get("https://api.github.com/user")
        .send()
        .await
        .and_then(|profile| profile.json())
        .map_err(|error| Error::Provider(format!("couldn't fetch the GitHub profile: {error}")))?;
    let id = match profile.get("id") {
        Some(Value::Number(id)) => id.to_string(),
        Some(Value::String(id)) => id.clone(),
        _ => return Err(Error::Provider("GitHub's profile has no `id`".to_owned())),
    };

    #[derive(Deserialize)]
    struct GitHubEmail {
        email: String,
        primary: bool,
        verified: bool,
    }
    let emails: Option<Vec<GitHubEmail>> = match get("https://api.github.com/user/emails").send().await {
        Ok(emails) => emails.json().ok(),
        Err(_) => None,
    };
    let email = emails
        .and_then(|emails| emails.into_iter().find(|email| email.primary))
        .map(|email| Email {
            address: email.email,
            verified: email.verified,
        })
        .or_else(|| {
            string(&profile, "email").map(|address| Email {
                address,
                verified: false,
            })
        });

    Ok(User {
        provider: Provider::GitHub,
        id,
        name: string(&profile, "name"),
        nickname: string(&profile, "login"),
        email,
        avatar: string(&profile, "avatar_url"),
        token: response.token(),
        raw: profile,
    })
}

fn id_token_claims(provider: Provider, response: &TokenResponse) -> Result<Value, Error> {
    let invalid = || Error::Provider(format!("{}'s token response has no valid ID token", provider.label()));
    let payload = response
        .id_token
        .as_deref()
        .and_then(|token| token.split('.').nth(1))
        .ok_or_else(invalid)?;

    // The token came straight from the token endpoint over TLS, so OIDC Core 3.1.3.7 waives its signature check.
    let claims: Value = URL_SAFE_NO_PAD
        .decode(payload)
        .ok()
        .and_then(|json| serde_json::from_slice(&json).ok())
        .ok_or_else(invalid)?;

    if claims.is_object() { Ok(claims) } else { Err(invalid()) }
}

fn check_audience(provider: Provider, claims: &Value, client_id: &str) -> Result<(), Error> {
    let audience = claims.get("aud");
    let matches = match audience {
        Some(Value::String(audience)) => audience == client_id,
        Some(Value::Array(audiences)) => audiences.iter().any(|audience| audience == client_id),
        _ => false,
    };

    if matches {
        Ok(())
    } else {
        Err(untrusted(provider, "aud", audience.map(Value::to_string).as_deref()))
    }
}

fn untrusted(provider: Provider, claim: &str, value: Option<&str>) -> Error {
    Error::Provider(format!(
        "{}'s ID token has an unexpected `{claim}`: {}",
        provider.label(),
        value.unwrap_or("none")
    ))
}

fn required(provider: Provider, claims: &Value, name: &str) -> Result<String, Error> {
    string(claims, name).ok_or_else(|| Error::Provider(format!("{}'s ID token has no `{name}`", provider.label())))
}

fn string(value: &Value, name: &str) -> Option<String> {
    value.get(name)?.as_str().map(str::to_owned)
}
