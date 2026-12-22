//! Reranking: ordering documents by how well they answer a query, with failover and events.

use std::collections::BTreeMap;
use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use futures_util::future::BoxFuture;
use jiff::ZonedDateTimeArithmetic;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tracing::Instrument as _;

use super::error::ProviderError;
use super::events;
use super::message::Usage;
use super::provider::{IntoProvider, ProviderTarget, Registry, ResolvedRerankingTarget};
use super::reranking_fake::RecordedReranking;
use super::step::ProviderOptions;
use crate::clock::exact_duration;
use crate::context::Context;
use crate::{Error, Result};

/// Default HTTP timeout applied to reranking requests when `.timeout(..)` is omitted.
const DEFAULT_RERANKING_TIMEOUT: Duration = Duration::from_secs(30);

/// One document of a [`RerankingResponse`], with its score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedDocument {
    /// The document's zero-based position in the documents passed to [`rerank`].
    pub index: usize,
    /// The document's text.
    pub document: String,
    /// How relevant the document is to the query. Higher is more relevant. Scores from different
    /// models aren't comparable.
    pub score: f64,
}

/// Response returned by awaiting [`rerank`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RerankingResponse {
    /// The ranked documents, most relevant first.
    pub results: Vec<RankedDocument>,
    /// Token usage reported by the provider.
    pub usage: Usage,
    /// Provider name that fulfilled the request.
    pub provider: String,
    /// Model ID that ranked the documents.
    pub model: String,
}

/// Internal request passed to a built-in [`RerankingProvider`](super::provider::RerankingProvider).
#[derive(Debug)]
pub(crate) struct RerankingRequest<'a> {
    pub(crate) model: &'a str,
    pub(crate) documents: &'a [String],
    pub(crate) query: &'a str,
    pub(crate) limit: Option<usize>,
    pub(crate) timeout: Duration,
    pub(crate) headers: &'a BTreeMap<String, String>,
    pub(crate) provider_options: Map<String, Value>,
}

/// The index of a document in the request, and its score.
pub(crate) type Ranking = (usize, f64);

/// Internal response returned by a built-in [`RerankingProvider`](super::provider::RerankingProvider).
#[derive(Debug)]
pub(crate) struct RerankingProviderResponse {
    pub(crate) rankings: Vec<Ranking>,
    pub(crate) usage: Usage,
    pub(crate) model: String,
}

/// Order `documents` by how well they answer `query`, most relevant first.
///
/// Reranking no documents returns no results without calling the provider.
///
/// ```no_run
/// use laravel::ai;
///
/// # async fn example() -> laravel::Result<()> {
/// let documents = [
///     "Invoices are emailed on the first of the month.",
///     "Choose \"Forgot password\" on the login page to reset your password.",
/// ];
///
/// let ranked = ai::rerank(documents, "How do I reset my password?")
///     .limit(1)
///     .await?;
///
/// for result in ranked.results {
///     println!("{} {}", result.index, result.score);
/// }
/// # Ok(()) }
/// ```
pub fn rerank<I, D>(documents: I, query: impl Into<String>) -> PendingReranking
where
    I: IntoIterator<Item = D>,
    D: Into<String>,
{
    PendingReranking {
        documents: documents.into_iter().map(Into::into).collect(),
        query: query.into(),
        limit: None,
        provider: None,
        model: None,
        timeout: None,
        headers: BTreeMap::new(),
        provider_options: ProviderOptions::default(),
    }
}

/// Fluent builder for a reranking request, returned by [`rerank`]. Await to run it.
#[must_use = "reranking requests are lazy; await to execute"]
pub struct PendingReranking {
    documents: Vec<String>,
    query: String,
    limit: Option<usize>,
    provider: Option<ProviderTarget>,
    model: Option<String>,
    timeout: Option<Duration>,
    headers: BTreeMap<String, String>,
    provider_options: ProviderOptions,
}

impl fmt::Debug for PendingReranking {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingReranking")
            .field("document_count", &self.documents.len())
            .field("limit", &self.limit)
            .field("provider", &self.provider)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl PendingReranking {
    /// Return only the `limit` most relevant documents.
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Choose a provider by name, runtime BYOK config, or failover list.
    pub fn provider(mut self, provider: impl IntoProvider) -> Self {
        self.provider = Some(provider.into_provider());
        self
    }

    /// Override the reranking model ID for this call.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Set an HTTP timeout for the reranking request (defaults to 30 seconds).
    pub fn timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.timeout = Some(exact_duration(timeout));
        self
    }

    /// Add an extra HTTP header sent with the provider request.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Add multiple extra HTTP headers sent with the provider request.
    pub fn headers<I, K, V>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (name, value) in headers {
            self.headers.insert(name.into(), value.into());
        }
        self
    }

    /// Merge provider-specific request options for this call.
    pub fn provider_options(mut self, options: ProviderOptions) -> Self {
        self.provider_options.merge(options);
        self
    }

    /// Set a single provider-specific request option key under `provider`.
    pub fn provider_option(mut self, provider: impl Into<String>, key: impl Into<String>, value: Value) -> Self {
        self.provider_options = self.provider_options.set(provider, key, value);
        self
    }

    fn request_for<'a>(&'a self, target: &'a ResolvedRerankingTarget) -> RerankingRequest<'a> {
        RerankingRequest {
            model: &target.model,
            documents: &self.documents,
            query: &self.query,
            limit: self.limit,
            timeout: self.timeout.unwrap_or(DEFAULT_RERANKING_TIMEOUT),
            headers: &self.headers,
            provider_options: self
                .provider_options
                .for_provider(&target.provider_name)
                .or_else(|| self.provider_options.for_provider(&target.options_key))
                .cloned()
                .unwrap_or_default(),
        }
    }
}

impl IntoFuture for PendingReranking {
    type Output = Result<RerankingResponse>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(execute_reranking(self))
    }
}

async fn execute_reranking(pending: PendingReranking) -> Result<RerankingResponse> {
    let registry = Registry::expect("laravel::ai::rerank");
    let targets = registry.resolve_reranking_targets(pending.provider.as_ref(), pending.model.as_deref())?;
    let primary = &targets[0];

    if pending.documents.is_empty() {
        return Ok(RerankingResponse {
            results: Vec::new(),
            usage: Usage::default(),
            provider: primary.provider_name.clone(),
            model: primary.model.clone(),
        });
    }

    let invocation_id = ulid::Ulid::generate().to_string().to_ascii_lowercase();

    dispatch_event(events::Reranking {
        invocation_id: invocation_id.clone(),
        provider: primary.provider_name.clone(),
        model: primary.model.clone(),
        document_count: pending.documents.len(),
    })
    .await;

    let span = tracing::info_span!(
        "ai.rerank",
        "gen_ai.operation.name" = "rerank",
        "gen_ai.system" = %primary.provider_name,
        "gen_ai.request.model" = %primary.model,
        "ai.rerank.document_count" = pending.documents.len() as u64,
    );

    let result = async {
        match registry.reranking_fakes().active() {
            Some(recording) => {
                let rankings = recording.respond(&RecordedReranking {
                    documents: pending.documents.clone(),
                    query: pending.query.clone(),
                    limit: pending.limit,
                    provider: primary.provider_name.clone(),
                    model: primary.model.clone(),
                    headers: pending.headers.clone(),
                })?;
                let response = RerankingProviderResponse {
                    rankings,
                    usage: Usage::default(),
                    model: primary.model.clone(),
                };
                finish_response(&pending.documents, primary, response)
            }
            None => rerank_with_failover(&pending, &targets).await,
        }
    }
    .instrument(span)
    .await;

    match result {
        Ok(response) => {
            dispatch_event(events::Reranked {
                invocation_id,
                provider: response.provider.clone(),
                model: response.model.clone(),
                result_count: response.results.len(),
                usage: response.usage.clone(),
            })
            .await;
            Ok(response)
        }
        Err(error) => {
            dispatch_event(events::RerankingFailed {
                invocation_id,
                provider: primary.provider_name.clone(),
                model: primary.model.clone(),
                error: error.to_string(),
            })
            .await;
            Err(error)
        }
    }
}

async fn rerank_with_failover(
    pending: &PendingReranking,
    targets: &[ResolvedRerankingTarget],
) -> Result<RerankingResponse> {
    let mut last_error = None;

    for target in targets {
        match target.provider.rerank(&pending.request_for(target)).await {
            Ok(response) => return finish_response(&pending.documents, target, response),
            Err(error) if super::error::is_failoverable(&error) => last_error = Some(error),
            Err(error) => return Err(error),
        }
    }

    Err(last_error.unwrap_or_else(|| Error::msg("no reranking provider available")))
}

fn finish_response(
    documents: &[String],
    target: &ResolvedRerankingTarget,
    response: RerankingProviderResponse,
) -> Result<RerankingResponse> {
    let results = response
        .rankings
        .into_iter()
        .map(|(index, score)| {
            let document = documents.get(index).cloned().ok_or_else(|| {
                Error::from(ProviderError::new(
                    &target.provider_name,
                    None,
                    format!("reranking response ranked document {index} of {}", documents.len()),
                    false,
                ))
            })?;
            Ok(RankedDocument { index, document, score })
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(RerankingResponse {
        results,
        usage: response.usage,
        provider: target.provider_name.clone(),
        model: response.model,
    })
}

async fn dispatch_event<E: Send + Sync + 'static>(event: E) {
    if Context::current().is_some() {
        let _ = crate::event::dispatch(event).await;
    }
}
