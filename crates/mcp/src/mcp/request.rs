//! MCP request metadata, progress notifications, and completions.

use axum::extract::FromRequestParts;
use http::HeaderMap;
use http::request::Parts;
use rmcp::model::{
    ClientCapabilities, CompletionInfo, CustomNotification, ProgressNotificationParam, ProgressToken,
    RequestMetaObject,
};
use rmcp::{Peer, RoleServer};
use serde::Serialize;
use serde_json::Value;

use crate::{Error, Result};

/// Per-call MCP context stored in HTTP `Parts` extensions so extractors can read it.
#[derive(Clone)]
pub(crate) struct Call {
    pub(crate) meta: RequestMetaObject,
    pub(crate) capabilities: Option<ClientCapabilities>,
    pub(crate) uri: Option<String>,
    pub(crate) peer: Peer<RoleServer>,
}

/// The MCP request a tool, prompt, or resource is serving.
#[derive(Debug, Clone)]
pub struct Request {
    meta: Value,
    capabilities: Value,
    uri: Option<String>,
    headers: HeaderMap,
}

impl Request {
    /// The request's `_meta`, or an empty object when it has none.
    #[must_use]
    pub fn meta(&self) -> &Value {
        &self.meta
    }

    /// The URI being read, for a resource.
    #[must_use]
    pub fn uri(&self) -> Option<&str> {
        self.uri.as_deref()
    }

    /// The HTTP headers of the request that carried the message. A stdio server has none.
    #[must_use]
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Whether the client declared a capability, by dot-separated path (such as `sampling.tools`),
    /// reading either per-request `_meta` capabilities or the `initialize` handshake.
    #[must_use]
    pub fn client_supports(&self, capability: &str) -> bool {
        let found = capability
            .split('.')
            .try_fold(&self.capabilities, |value, key| value.get(key));
        match found {
            Some(Value::Bool(supported)) => *supported,
            Some(Value::Null) | None => false,
            Some(_) => true,
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Request {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        let call = parts
            .extensions
            .get::<Call>()
            .ok_or_else(|| crate::error::fail("`mcp::Request` only works in an MCP handler"))?;
        let capabilities = call
            .capabilities
            .as_ref()
            .and_then(|caps| serde_json::to_value(caps).ok())
            .unwrap_or(Value::Null);
        Ok(Self {
            meta: serde_json::to_value(&call.meta).unwrap_or(Value::Null),
            capabilities,
            uri: call.uri.clone(),
            headers: parts.headers.clone(),
        })
    }
}

/// Reports a tool's progress to the client via `rmcp`'s `Peer`.
#[derive(Clone)]
pub struct Progress {
    token: Option<ProgressToken>,
    peer: Peer<RoleServer>,
}

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Progress")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl Progress {
    /// Sends a progress notification: `progress` of `total`, with a message.
    /// Does nothing when the client sent no `progressToken`.
    ///
    /// # Errors
    ///
    /// Fails if the underlying transport rejects the notification.
    pub async fn report(&self, progress: usize, total: usize, message: impl Into<String>) -> Result<()> {
        let Some(token) = self.token.clone() else {
            return Ok(());
        };
        #[expect(clippy::cast_precision_loss, reason = "MCP progress counters are f64")]
        let mut param = ProgressNotificationParam::new(token, progress as f64).with_total(total as f64);
        let message = message.into();
        if !message.is_empty() {
            param = param.with_message(message);
        }
        if let Err(error) = self.peer.notify_progress(param).await {
            crate::foundation::telemetry::logging(&error, || {
                tracing::debug!(%error, "an MCP progress notification wasn't sent");
            });
        }
        Ok(())
    }

    /// Sends a custom JSON-RPC notification to the client.
    ///
    /// # Errors
    ///
    /// Fails when `params` cannot be serialized to JSON.
    pub async fn notify(&self, method: &str, params: impl Serialize) -> Result<()> {
        let params = Some(serde_json::to_value(params)?);
        if let Err(error) = self
            .peer
            .send_notification(CustomNotification::new(method, params).into())
            .await
        {
            crate::foundation::telemetry::logging(&error, || {
                tracing::debug!(%error, "an MCP notification wasn't sent");
            });
        }
        Ok(())
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Progress {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        let call = parts
            .extensions
            .get::<Call>()
            .ok_or_else(|| crate::error::fail("`mcp::Progress` only works in an MCP handler"))?;
        Ok(Self {
            token: call.meta.get_progress_token(),
            peer: call.peer.clone(),
        })
    }
}

/// Suggestions returned by a completion handler.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    values: Vec<String>,
    total: usize,
}

impl Completion {
    /// The maximum number of suggestions sent in a single completion response.
    pub const LIMIT: usize = CompletionInfo::MAX_VALUES;

    /// Filters `values` to those starting with `value`, case-insensitively.
    pub fn matching<I: IntoIterator<Item = S>, S: Into<String>>(values: I, value: &str) -> Self {
        let prefix = value.to_lowercase();
        Self::values(
            values
                .into_iter()
                .map(Into::into)
                .filter(|candidate: &String| candidate.to_lowercase().starts_with(&prefix)),
        )
    }

    /// Returns `values` unfiltered.
    pub fn values<I: IntoIterator<Item = S>, S: Into<String>>(values: I) -> Self {
        let values: Vec<String> = values.into_iter().map(Into::into).collect();
        Self {
            total: values.len(),
            values,
        }
    }

    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    pub(crate) fn into_info(self) -> CompletionInfo {
        let total = u32::try_from(self.total).ok();
        let has_more = self.total > Self::LIMIT;
        let values: Vec<String> = self.values.into_iter().take(Self::LIMIT).collect();
        CompletionInfo::with_pagination(values, total, has_more).expect("truncated to MAX_VALUES")
    }
}
