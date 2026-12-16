//! Vector embeddings: single and batch generation, multimodal inputs, caching, concurrent
//! batching, failover, and pure-Rust vector math.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::IntoFuture;
use std::ops::Deref;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use jiff::ZonedDateTimeArithmetic;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tracing::Instrument as _;

use super::config::EmbeddingsCache;
use super::embedding_fake::{EmbeddingRecording, RecordedEmbedding};
use super::error::is_failoverable;
use super::events;
use super::message::{Attachment, AttachmentSource, Usage};
use super::provider::{IntoProvider, ProviderTarget, Registry, ResolvedEmbeddingTarget};
use super::step::ProviderOptions;
use crate::clock::exact_duration;
use crate::context::Context;
use crate::{Error, Result};

const CACHE_KEY_PREFIX: &str = "ai:embeddings:v1:";

/// A dense floating-point embedding vector produced by an AI embedding model.
///
/// Derefs to `&[f32]`, converts to and from `Vec<f32>` (and `laravel::db::Vector` when the
/// `database` feature is enabled), and includes cosine similarity, distance, normalization, and
/// Matryoshka truncation helpers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Embedding(Vec<f32>);

impl Embedding {
    /// Wrap a vector of `f32` components as an [`Embedding`].
    #[must_use]
    pub fn new(values: Vec<f32>) -> Self {
        Self(values)
    }

    /// The vector's components as a slice.
    #[must_use]
    pub fn as_slice(&self) -> &[f32] {
        &self.0
    }

    /// Consume the embedding and return its underlying `Vec<f32>`.
    #[must_use]
    pub fn into_vec(self) -> Vec<f32> {
        self.0
    }

    /// Number of dimensions in this vector.
    #[must_use]
    pub fn dimensions(&self) -> usize {
        self.0.len()
    }

    /// Whether the vector has zero dimensions.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Dot product between `self` and `other` (over the overlapping prefix if lengths differ).
    #[must_use]
    pub fn dot_product(&self, other: &[f32]) -> f32 {
        dot_product(&self.0, other)
    }

    /// Euclidean (L2) norm of this vector.
    #[must_use]
    pub fn l2_norm(&self) -> f32 {
        l2_norm(&self.0)
    }

    /// Cosine similarity between `self` and `other`, in `[-1.0, 1.0]` (`0.0` if either vector is
    /// zero-norm or empty).
    #[must_use]
    pub fn cosine_similarity(&self, other: &[f32]) -> f32 {
        cosine_similarity(&self.0, other)
    }

    /// Cosine distance (`1.0 - cosine_similarity`) between `self` and `other`, in `[0.0, 2.0]`.
    #[must_use]
    pub fn cosine_distance(&self, other: &[f32]) -> f32 {
        1.0 - self.cosine_similarity(other)
    }

    /// Euclidean (L2) distance between `self` and `other`.
    #[must_use]
    pub fn l2_distance(&self, other: &[f32]) -> f32 {
        let sum: f64 = self
            .0
            .iter()
            .zip(other.iter())
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum();
        sum.sqrt() as f32
    }

    /// Return a unit-length (L2-normalized) copy of this embedding. Zero-norm vectors are returned
    /// unchanged.
    #[must_use]
    pub fn normalize(&self) -> Self {
        let norm = self.l2_norm();
        if norm == 0.0 || !norm.is_finite() {
            return self.clone();
        }
        Self(self.0.iter().map(|&v| v / norm).collect())
    }

    /// Truncate this embedding to `dimensions` components and L2-normalize the result (Matryoshka
    /// Representation Learning truncation).
    #[must_use]
    pub fn truncate(&self, dimensions: usize) -> Self {
        let end = dimensions.min(self.0.len());
        Self(self.0[..end].to_vec()).normalize()
    }
}

impl Deref for Embedding {
    type Target = [f32];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<[f32]> for Embedding {
    fn as_ref(&self) -> &[f32] {
        &self.0
    }
}

impl From<Vec<f32>> for Embedding {
    fn from(values: Vec<f32>) -> Self {
        Self(values)
    }
}

impl From<&[f32]> for Embedding {
    fn from(values: &[f32]) -> Self {
        Self(values.to_vec())
    }
}

impl<const N: usize> From<[f32; N]> for Embedding {
    fn from(values: [f32; N]) -> Self {
        Self(values.to_vec())
    }
}

impl From<Embedding> for Vec<f32> {
    fn from(embedding: Embedding) -> Self {
        embedding.0
    }
}

impl IntoIterator for Embedding {
    type Item = f32;
    type IntoIter = std::vec::IntoIter<f32>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

#[cfg(feature = "database")]
impl From<Embedding> for crate::db::Vector {
    fn from(embedding: Embedding) -> Self {
        Self::from(embedding.0)
    }
}

#[cfg(feature = "database")]
impl From<crate::db::Vector> for Embedding {
    fn from(vector: crate::db::Vector) -> Self {
        Self(Vec::from(vector))
    }
}

#[cfg(feature = "database")]
impl From<Embedding> for crate::db::Expr {
    fn from(embedding: Embedding) -> Self {
        crate::db::vector(embedding.as_slice())
    }
}

#[cfg(feature = "database")]
impl crate::db::IntoVector for Embedding {
    fn into_vector(self) -> crate::db::Expr {
        crate::db::vector(self.0)
    }
}

#[cfg(feature = "database")]
impl crate::db::IntoVector for &Embedding {
    fn into_vector(self) -> crate::db::Expr {
        crate::db::vector(self.as_slice())
    }
}

/// Rank `items` by descending cosine similarity against `query`, returning `(index, score)` pairs.
///
/// ```
/// use laravel::ai;
///
/// let docs = [
///     ("rust", vec![1.0_f32, 0.0]),
///     ("wine", vec![0.0_f32, 1.0]),
/// ];
/// let ranked = ai::rank_by_similarity(&[0.9, 0.1], &docs, |(_, v)| v.as_slice());
/// assert_eq!(ranked[0].0, 0);
/// ```
#[must_use]
pub fn rank_by_similarity<T>(query: &[f32], items: &[T], embedding: impl Fn(&T) -> &[f32]) -> Vec<(usize, f32)> {
    let mut scored: Vec<(usize, f32)> = items
        .iter()
        .enumerate()
        .map(|(index, item)| (index, cosine_similarity(query, embedding(item))))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored
}

fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    let sum: f64 = a.iter().zip(b.iter()).map(|(&x, &y)| f64::from(x) * f64::from(y)).sum();
    sum as f32
}

fn l2_norm(v: &[f32]) -> f32 {
    let sum: f64 = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    sum.sqrt() as f32
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let len = a.len().min(b.len());
    if len == 0 {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a[..len].iter().zip(&b[..len]) {
        let x = f64::from(x);
        let y = f64::from(y);
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 || !denom.is_finite() {
        return 0.0;
    }
    (dot / denom) as f32
}

/// One input item sent to an embedding model: plain text, a multimodal [`Attachment`], or a fused
/// text-and-attachment item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EmbeddingInput {
    /// Plain text string.
    Text {
        /// The text to embed.
        text: String,
    },
    /// A single media attachment (image, audio, document, or video).
    Attachment(Attachment),
    /// Fused multimodal input combining optional text and one or more attachments into one vector.
    Multimodal {
        /// Optional accompanying text (such as a caption or query).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Media attachments combined into the same embedding vector.
        attachments: Vec<Attachment>,
    },
}

impl EmbeddingInput {
    /// Create a plain-text embedding input.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// Create an attachment embedding input (image, audio, PDF/document, or video).
    #[must_use]
    pub fn attachment(attachment: Attachment) -> Self {
        Self::Attachment(attachment)
    }

    /// Create a fused multimodal input that embeds `text` together with `attachments` into a
    /// single vector on multimodal providers such as Gemini.
    #[must_use]
    pub fn multimodal(text: impl Into<String>, attachments: impl IntoIterator<Item = Attachment>) -> Self {
        let text = text.into();
        Self::Multimodal {
            text: (!text.is_empty()).then_some(text),
            attachments: attachments.into_iter().collect(),
        }
    }

    /// Return the text payload if this input carries text.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text.as_str()),
            Self::Attachment(_) => None,
            Self::Multimodal { text, .. } => text.as_deref(),
        }
    }

    /// Whether this input contains any non-text media attachment.
    #[must_use]
    pub fn is_multimodal(&self) -> bool {
        match self {
            Self::Text { .. } => false,
            Self::Attachment(_) => true,
            Self::Multimodal { attachments, .. } => !attachments.is_empty(),
        }
    }

    /// Whether this input's text (if any) contains `needle`.
    #[must_use]
    pub fn contains(&self, needle: &str) -> bool {
        self.as_text().is_some_and(|text| text.contains(needle))
    }

    pub(crate) async fn resolve(&mut self) -> Result<()> {
        match self {
            Self::Text { .. } => Ok(()),
            Self::Attachment(attachment) => attachment.resolve().await,
            Self::Multimodal { attachments, .. } => {
                for attachment in attachments {
                    attachment.resolve().await?;
                }
                Ok(())
            }
        }
    }

    /// Canonical SHA-256 fingerprint of this (already resolved) input for deduplication, caching,
    /// and deterministic test fakes.
    pub(crate) fn cache_fingerprint(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        match self {
            Self::Text { text } => {
                hasher.update(b"text:");
                hasher.update((text.len() as u64).to_le_bytes());
                hasher.update(text.as_bytes());
            }
            Self::Attachment(attachment) => {
                hasher.update(b"attachment:");
                hash_attachment(&mut hasher, attachment);
            }
            Self::Multimodal { text, attachments } => {
                hasher.update(b"multimodal:");
                if let Some(text) = text {
                    hasher.update(b"t:");
                    hasher.update((text.len() as u64).to_le_bytes());
                    hasher.update(text.as_bytes());
                } else {
                    hasher.update(b"n:");
                }
                hasher.update((attachments.len() as u64).to_le_bytes());
                for attachment in attachments {
                    hash_attachment(&mut hasher, attachment);
                }
            }
        }
        hasher.finalize().into()
    }
}

fn hash_attachment(hasher: &mut Sha256, attachment: &Attachment) {
    hasher.update((attachment.media_type.len() as u64).to_le_bytes());
    hasher.update(attachment.media_type.as_bytes());
    match &attachment.source {
        AttachmentSource::Base64 { data } => {
            hasher.update(b"b64:");
            hasher.update((data.len() as u64).to_le_bytes());
            hasher.update(data.as_bytes());
        }
        AttachmentSource::Url { url } => {
            hasher.update(b"url:");
            hasher.update((url.len() as u64).to_le_bytes());
            hasher.update(url.as_bytes());
        }
        AttachmentSource::Path { path } => {
            let s = path.to_string_lossy();
            hasher.update(b"path:");
            hasher.update((s.len() as u64).to_le_bytes());
            hasher.update(s.as_bytes());
        }
        AttachmentSource::Storage { disk, path } => {
            hasher.update(b"storage:");
            if let Some(disk) = disk {
                hasher.update((disk.len() as u64).to_le_bytes());
                hasher.update(disk.as_bytes());
            }
            hasher.update((path.len() as u64).to_le_bytes());
            hasher.update(path.as_bytes());
        }
    }
}

impl From<&str> for EmbeddingInput {
    fn from(value: &str) -> Self {
        Self::text(value)
    }
}

impl From<String> for EmbeddingInput {
    fn from(value: String) -> Self {
        Self::text(value)
    }
}

impl From<&String> for EmbeddingInput {
    fn from(value: &String) -> Self {
        Self::text(value.as_str())
    }
}

impl From<Attachment> for EmbeddingInput {
    fn from(attachment: Attachment) -> Self {
        Self::Attachment(attachment)
    }
}

/// Hint describing how the generated embedding will be used.
///
/// Asymmetric retrieval models (such as Gemini) optimize the vector differently for search queries
/// versus indexed documents. Symmetric models (such as OpenAI `text-embedding-3-*`) ignore this
/// hint cleanly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingPurpose {
    /// Leave task type at the provider's default.
    #[default]
    Default,
    /// A search query used to retrieve matching documents.
    Query,
    /// A document or chunk being indexed for later retrieval.
    Document,
    /// General semantic similarity comparison.
    SemanticSimilarity,
    /// Text classification.
    Classification,
    /// Clustering similar items.
    Clustering,
    /// Code retrieval query.
    CodeQuery,
}

impl EmbeddingPurpose {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Query => "query",
            Self::Document => "document",
            Self::SemanticSimilarity => "semantic_similarity",
            Self::Classification => "classification",
            Self::Clustering => "clustering",
            Self::CodeQuery => "code_query",
        }
    }
}

/// Internal request passed to a built-in [`EmbeddingProvider`](super::provider::EmbeddingProvider).
#[derive(Debug, Clone)]
pub(crate) struct EmbeddingRequest {
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) inputs: Vec<EmbeddingInput>,
    pub(crate) dimensions: Option<u32>,
    pub(crate) purpose: EmbeddingPurpose,
    pub(crate) timeout: Option<Duration>,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) provider_options: ProviderOptions,
}

/// Internal response returned by a built-in [`EmbeddingProvider`](super::provider::EmbeddingProvider).
#[derive(Debug, Clone)]
pub(crate) struct EmbeddingProviderResponse {
    pub(crate) embeddings: Vec<Embedding>,
    pub(crate) usage: Usage,
    pub(crate) model: String,
}

/// Response returned by awaiting [`embed`].
///
/// Derefs to `&[f32]`, so `&response` can be passed straight to `similar_to` and `cosine_distance`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbeddingResponse {
    /// The generated embedding vector.
    pub embedding: Embedding,
    /// Token usage reported by the provider (`0` when served from cache).
    pub usage: Usage,
    /// Provider name that fulfilled the request.
    pub provider: String,
    /// Model ID that produced the vector.
    pub model: String,
    /// Whether this vector was served from the application cache.
    pub cached: bool,
}

impl Deref for EmbeddingResponse {
    type Target = [f32];

    fn deref(&self) -> &Self::Target {
        self.embedding.as_slice()
    }
}

impl AsRef<[f32]> for EmbeddingResponse {
    fn as_ref(&self) -> &[f32] {
        self.embedding.as_slice()
    }
}

impl From<EmbeddingResponse> for Embedding {
    fn from(response: EmbeddingResponse) -> Self {
        response.embedding
    }
}

impl From<EmbeddingResponse> for Vec<f32> {
    fn from(response: EmbeddingResponse) -> Self {
        response.embedding.into_vec()
    }
}

#[cfg(feature = "database")]
impl From<EmbeddingResponse> for crate::db::Vector {
    fn from(response: EmbeddingResponse) -> Self {
        Self::from(response.embedding)
    }
}

#[cfg(feature = "database")]
impl crate::db::IntoVector for EmbeddingResponse {
    fn into_vector(self) -> crate::db::Expr {
        crate::db::vector(self.embedding.into_vec())
    }
}

#[cfg(feature = "database")]
impl crate::db::IntoVector for &EmbeddingResponse {
    fn into_vector(self) -> crate::db::Expr {
        crate::db::vector(self.embedding.as_slice())
    }
}

/// Response returned by awaiting [`embeddings`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbeddingsResponse {
    /// Generated embedding vectors in the exact order of the inputs.
    pub embeddings: Vec<Embedding>,
    /// Aggregated token usage across all uncached provider requests.
    pub usage: Usage,
    /// Provider name that fulfilled the request.
    pub provider: String,
    /// Model ID that produced the vectors.
    pub model: String,
    /// Number of inputs served from cache.
    pub cache_hits: usize,
    /// Number of inputs fetched from the provider.
    pub cache_misses: usize,
}

impl EmbeddingsResponse {
    /// The first embedding in the response, if any.
    #[must_use]
    pub fn first(&self) -> Option<&Embedding> {
        self.embeddings.first()
    }

    /// Number of embeddings returned.
    #[must_use]
    pub fn len(&self) -> usize {
        self.embeddings.len()
    }

    /// Whether no embeddings were returned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.embeddings.is_empty()
    }

    /// Consume the response and return plain `Vec<Vec<f32>>` vectors.
    #[must_use]
    pub fn into_vectors(self) -> Vec<Vec<f32>> {
        self.embeddings.into_iter().map(Embedding::into_vec).collect()
    }

    /// Rank the returned embeddings by descending cosine similarity against `query`.
    #[must_use]
    pub fn rank_by_similarity(&self, query: &[f32]) -> Vec<(usize, f32)> {
        rank_by_similarity(query, &self.embeddings, Embedding::as_slice)
    }
}

impl IntoIterator for EmbeddingsResponse {
    type Item = Embedding;
    type IntoIter = std::vec::IntoIter<Embedding>;

    fn into_iter(self) -> Self::IntoIter {
        self.embeddings.into_iter()
    }
}

/// One completed chunk yielded by [`PendingEmbeddings::stream`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbeddingBatch {
    /// Zero-based starting index of this chunk in the original input sequence.
    pub offset: usize,
    /// Embeddings for inputs `offset .. offset + embeddings.len()`.
    pub embeddings: Vec<Embedding>,
    /// Token usage billed for this chunk.
    pub usage: Usage,
    /// Provider name that fulfilled this chunk.
    pub provider: String,
    /// Model ID that produced this chunk.
    pub model: String,
    /// Number of inputs in this chunk served from cache.
    pub cache_hits: usize,
    /// Number of inputs in this chunk fetched from the provider.
    pub cache_misses: usize,
}

#[derive(Debug, Clone, Default)]
enum CacheMode {
    #[default]
    ConfigDefault,
    Enabled {
        ttl: Option<Duration>,
        store: Option<String>,
    },
    Disabled,
}

#[derive(Debug, Clone)]
struct EmbeddingCallOptions {
    provider: Option<ProviderTarget>,
    fallbacks: Vec<ProviderTarget>,
    model: Option<String>,
    dimensions: Option<u32>,
    purpose: EmbeddingPurpose,
    timeout: Option<Duration>,
    headers: BTreeMap<String, String>,
    provider_options: ProviderOptions,
    cache: CacheMode,
    cache_store: Option<String>,
    batch: Option<usize>,
    concurrency: usize,
    deduplicate: bool,
}

impl Default for EmbeddingCallOptions {
    fn default() -> Self {
        Self {
            provider: None,
            fallbacks: Vec::new(),
            model: None,
            dimensions: None,
            purpose: EmbeddingPurpose::Default,
            timeout: None,
            headers: BTreeMap::new(),
            provider_options: ProviderOptions::new(),
            cache: CacheMode::ConfigDefault,
            cache_store: None,
            batch: None,
            concurrency: 1,
            deduplicate: true,
        }
    }
}

/// Generate a vector embedding for a single text string or multimodal [`Attachment`].
///
/// ```no_run
/// use laravel::ai;
///
/// # async fn example() -> laravel::Result<()> {
/// let response = ai::embed("Napa Valley has great wine.").await?;
/// let dims = response.embedding.dimensions();
/// # Ok(()) }
/// ```
pub fn embed(input: impl Into<EmbeddingInput>) -> PendingEmbedding {
    PendingEmbedding {
        inner: PendingEmbeddings {
            inputs: vec![input.into()],
            options: EmbeddingCallOptions::default(),
        },
    }
}

/// Generate vector embeddings for multiple inputs at once.
///
/// ```no_run
/// use laravel::ai;
///
/// # async fn example() -> laravel::Result<()> {
/// let batch = ai::embeddings([
///     "Napa Valley has great wine.",
///     "Laravel is a Rust web framework.",
/// ])
/// .dimensions(1536)
/// .await?;
/// # Ok(()) }
/// ```
pub fn embeddings<I, T>(inputs: I) -> PendingEmbeddings
where
    I: IntoIterator<Item = T>,
    T: Into<EmbeddingInput>,
{
    PendingEmbeddings {
        inputs: inputs.into_iter().map(Into::into).collect(),
        options: EmbeddingCallOptions::default(),
    }
}

/// Builder for generating a single embedding, returned by [`embed`].
#[must_use = "a pending embedding does nothing unless it's awaited"]
pub struct PendingEmbedding {
    inner: PendingEmbeddings,
}

impl fmt::Debug for PendingEmbedding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingEmbedding")
            .field("provider", &self.inner.options.provider)
            .field("model", &self.inner.options.model)
            .field("dimensions", &self.inner.options.dimensions)
            .finish_non_exhaustive()
    }
}

impl PendingEmbedding {
    /// Override the provider for this call with a configured name (e.g. `"openai"`, `"gemini"`,
    /// `"laravel-cloud"`, `"ollama"`), a runtime provider config (e.g. `OpenAi::with_api_key(..)`),
    /// or a runtime [`failover`](super::failover) list.
    pub fn provider(mut self, provider: impl IntoProvider) -> Self {
        self.inner = self.inner.provider(provider);
        self
    }

    /// Append a fallback provider to try if the primary provider fails with a failoverable error.
    pub fn fallback(mut self, provider: impl IntoProvider) -> Self {
        self.inner = self.inner.fallback(provider);
        self
    }

    /// Override the embedding model ID for this call.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.inner = self.inner.model(model);
        self
    }

    /// Request a specific output dimensionality (for models that support configurable dimensions).
    pub fn dimensions(mut self, dimensions: u32) -> Self {
        self.inner = self.inner.dimensions(dimensions);
        self
    }

    /// Set the retrieval purpose hint for asymmetric embedding models.
    pub fn purpose(mut self, purpose: EmbeddingPurpose) -> Self {
        self.inner = self.inner.purpose(purpose);
        self
    }

    /// Shorthand for `.purpose(EmbeddingPurpose::Query)`.
    pub fn for_query(mut self) -> Self {
        self.inner = self.inner.for_query();
        self
    }

    /// Shorthand for `.purpose(EmbeddingPurpose::Document)`.
    pub fn for_document(mut self) -> Self {
        self.inner = self.inner.for_document();
        self
    }

    /// Set a timeout for this call, such as `30.seconds()`.
    pub fn timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.inner = self.inner.timeout(timeout);
        self
    }

    /// Add a per-request HTTP header (excluded from embedding cache keys).
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.inner = self.inner.header(name, value);
        self
    }

    /// Add multiple per-request HTTP headers (excluded from embedding cache keys).
    pub fn headers<I, K, V>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.inner = self.inner.headers(headers);
        self
    }

    /// Merge provider-specific request options for this call.
    pub fn provider_options(mut self, options: ProviderOptions) -> Self {
        self.inner = self.inner.provider_options(options);
        self
    }

    /// Set a single provider-specific request option key under `provider`.
    pub fn provider_option(mut self, provider: impl Into<String>, key: impl Into<String>, value: Value) -> Self {
        self.inner = self.inner.provider_option(provider, key, value);
        self
    }

    /// Cache this embedding using the configured TTL (default 30 days).
    pub fn cache(mut self) -> Self {
        self.inner = self.inner.cache();
        self
    }

    /// Cache this embedding for `ttl`, such as `1.hour()`.
    pub fn cache_for(mut self, ttl: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.inner = self.inner.cache_for(ttl);
        self
    }

    /// Choose a named cache store when caching this embedding.
    pub fn cache_store(mut self, store: impl Into<String>) -> Self {
        self.inner = self.inner.cache_store(store);
        self
    }

    /// Bypass caching for this call even when global embedding caching is enabled.
    pub fn without_cache(mut self) -> Self {
        self.inner = self.inner.without_cache();
        self
    }
}

impl IntoFuture for PendingEmbedding {
    type Output = Result<EmbeddingResponse>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut batch = self.inner.await?;
            let embedding = batch
                .embeddings
                .pop()
                .ok_or_else(|| Error::msg("embedding provider returned no vector"))?;
            Ok(EmbeddingResponse {
                embedding,
                usage: batch.usage,
                provider: batch.provider,
                model: batch.model,
                cached: batch.cache_hits > 0,
            })
        })
    }
}

/// Builder for generating a batch of embeddings, returned by [`embeddings`].
#[must_use = "pending embeddings do nothing unless awaited or turned into a stream"]
pub struct PendingEmbeddings {
    inputs: Vec<EmbeddingInput>,
    options: EmbeddingCallOptions,
}

impl fmt::Debug for PendingEmbeddings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingEmbeddings")
            .field("input_count", &self.inputs.len())
            .field("provider", &self.options.provider)
            .field("model", &self.options.model)
            .field("dimensions", &self.options.dimensions)
            .field("batch", &self.options.batch)
            .field("concurrency", &self.options.concurrency)
            .finish_non_exhaustive()
    }
}

impl PendingEmbeddings {
    /// Append another input (text, [`Attachment`], or [`EmbeddingInput::multimodal`]) to the batch.
    pub fn input(mut self, input: impl Into<EmbeddingInput>) -> Self {
        self.inputs.push(input.into());
        self
    }

    /// Override the provider for this call with a configured name, runtime provider config, or
    /// failover list.
    pub fn provider(mut self, provider: impl IntoProvider) -> Self {
        self.options.provider = Some(provider.into_provider());
        self
    }

    /// Append a fallback provider to try if the primary provider fails with a failoverable error.
    pub fn fallback(mut self, provider: impl IntoProvider) -> Self {
        self.options.fallbacks.push(provider.into_provider());
        self
    }

    /// Override the embedding model ID for this call.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.options.model = Some(model.into());
        self
    }

    /// Request a specific output dimensionality (for models that support configurable dimensions).
    pub fn dimensions(mut self, dimensions: u32) -> Self {
        self.options.dimensions = Some(dimensions);
        self
    }

    /// Set the retrieval purpose hint for asymmetric embedding models.
    pub fn purpose(mut self, purpose: EmbeddingPurpose) -> Self {
        self.options.purpose = purpose;
        self
    }

    /// Shorthand for `.purpose(EmbeddingPurpose::Query)`.
    pub fn for_query(mut self) -> Self {
        self.options.purpose = EmbeddingPurpose::Query;
        self
    }

    /// Shorthand for `.purpose(EmbeddingPurpose::Document)`.
    pub fn for_document(mut self) -> Self {
        self.options.purpose = EmbeddingPurpose::Document;
        self
    }

    /// Set an overall timeout for the embedding run, such as `30.seconds()`.
    pub fn timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.options.timeout = Some(exact_duration(timeout));
        self
    }

    /// Add a per-request HTTP header (excluded from embedding cache keys).
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.options.headers.insert(name.into(), value.into());
        self
    }

    /// Add multiple per-request HTTP headers (excluded from embedding cache keys).
    pub fn headers<I, K, V>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (name, value) in headers {
            self.options.headers.insert(name.into(), value.into());
        }
        self
    }

    /// Merge provider-specific request options for this call.
    pub fn provider_options(mut self, options: ProviderOptions) -> Self {
        self.options.provider_options.merge(options);
        self
    }

    /// Set a single provider-specific request option key under `provider`.
    pub fn provider_option(mut self, provider: impl Into<String>, key: impl Into<String>, value: Value) -> Self {
        self.options.provider_options = self.options.provider_options.set(provider, key, value);
        self
    }

    /// Cache these embeddings using the configured TTL (default 30 days).
    pub fn cache(mut self) -> Self {
        let store = self.options.cache_store.clone();
        self.options.cache = CacheMode::Enabled { ttl: None, store };
        self
    }

    /// Cache these embeddings for `ttl`, such as `1.hour()`.
    pub fn cache_for(mut self, ttl: impl Into<ZonedDateTimeArithmetic>) -> Self {
        let store = self.options.cache_store.clone();
        self.options.cache = CacheMode::Enabled {
            ttl: Some(exact_duration(ttl)),
            store,
        };
        self
    }

    /// Choose a named cache store when caching these embeddings.
    pub fn cache_store(mut self, store: impl Into<String>) -> Self {
        let store = store.into();
        self.options.cache_store = Some(store.clone());
        if let CacheMode::Enabled { store: slot, .. } = &mut self.options.cache {
            *slot = Some(store);
        }
        self
    }

    /// Bypass caching for this call even when global embedding caching is enabled.
    pub fn without_cache(mut self) -> Self {
        self.options.cache = CacheMode::Disabled;
        self
    }

    /// Split large input lists into provider requests of at most `size` inputs each.
    pub fn batch(mut self, size: usize) -> Self {
        self.options.batch = Some(size.max(1));
        self
    }

    /// Maximum number of chunked batch requests to run concurrently (defaults to `1`).
    pub fn concurrency(mut self, concurrency: usize) -> Self {
        self.options.concurrency = concurrency.max(1);
        self
    }

    /// Whether to deduplicate identical inputs within this batch before calling the provider
    /// (defaults to `true`).
    pub fn deduplicate(mut self, deduplicate: bool) -> Self {
        self.options.deduplicate = deduplicate;
        self
    }

    /// Stream completed chunks as they finish so bulk indexing pipelines can persist embeddings
    /// incrementally with bounded memory.
    pub fn stream(self) -> BoxStream<'static, Result<EmbeddingBatch>> {
        let PendingEmbeddings { inputs, options } = self;
        let context = Context::current();
        let batch_size = options.batch.unwrap_or(100).max(1);
        let concurrency = options.concurrency.max(1);

        let chunks: Vec<(usize, Vec<EmbeddingInput>)> = inputs
            .chunks(batch_size)
            .enumerate()
            .map(|(idx, slice)| (idx * batch_size, slice.to_vec()))
            .collect();

        let stream = futures_util::stream::iter(chunks)
            .map(move |(offset, chunk_inputs)| {
                let mut chunk_options = options.clone();
                chunk_options.concurrency = 1;
                let context = context.clone();
                async move {
                    let run = execute_embeddings(chunk_inputs, chunk_options);
                    let response = match context {
                        Some(ctx) => ctx.scope(run).await?,
                        None => run.await?,
                    };
                    Ok(EmbeddingBatch {
                        offset,
                        embeddings: response.embeddings,
                        usage: response.usage,
                        provider: response.provider,
                        model: response.model,
                        cache_hits: response.cache_hits,
                        cache_misses: response.cache_misses,
                    })
                }
            })
            .buffered(concurrency);

        Box::pin(stream)
    }
}

impl IntoFuture for PendingEmbeddings {
    type Output = Result<EmbeddingsResponse>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(execute_embeddings(self.inputs, self.options))
    }
}

struct ResolvedCacheSettings {
    enabled: bool,
    store: Option<String>,
    ttl: Duration,
    individually: bool,
}

fn resolve_cache_settings(config: &EmbeddingsCache, options: &EmbeddingCallOptions) -> ResolvedCacheSettings {
    match &options.cache {
        CacheMode::Disabled => ResolvedCacheSettings {
            enabled: false,
            store: None,
            ttl: *config.ttl,
            individually: config.individually,
        },
        CacheMode::Enabled { ttl, store } => ResolvedCacheSettings {
            enabled: true,
            store: store
                .clone()
                .or_else(|| options.cache_store.clone())
                .or_else(|| config.store.clone()),
            ttl: ttl.unwrap_or(*config.ttl),
            individually: config.individually,
        },
        CacheMode::ConfigDefault => ResolvedCacheSettings {
            enabled: config.enabled,
            store: options.cache_store.clone().or_else(|| config.store.clone()),
            ttl: *config.ttl,
            individually: config.individually,
        },
    }
}

fn combined_target(options: &EmbeddingCallOptions) -> Option<ProviderTarget> {
    if options.fallbacks.is_empty() {
        return options.provider.clone();
    }
    let mut target = options.provider.clone().unwrap_or_else(|| {
        ProviderTarget::from(Registry::current().map_or_else(
            || "openai".to_owned(),
            |reg| reg.default_embeddings_provider_name().to_owned(),
        ))
    });
    for fallback in &options.fallbacks {
        target = target.or(fallback.clone());
    }
    Some(target)
}

async fn execute_embeddings(
    mut inputs: Vec<EmbeddingInput>,
    options: EmbeddingCallOptions,
) -> Result<EmbeddingsResponse> {
    let invocation_id = ulid::Ulid::new().to_string().to_ascii_lowercase();
    let registry = Registry::expect("laravel::ai::embeddings()");
    let target = combined_target(&options);
    let active_fake = registry.embedding_fakes().active();

    // Fast path for empty input batches...
    if inputs.is_empty() {
        let (provider, model, _) = registry.preview_embedding_target(target.as_ref(), options.model.as_deref());
        return Ok(EmbeddingsResponse {
            embeddings: Vec::new(),
            usage: Usage::default(),
            provider,
            model,
            cache_hits: 0,
            cache_misses: 0,
        });
    }

    // Resolve lazy path/storage attachments up front so cache keys and deduplication see bytes...
    for input in &mut inputs {
        input.resolve().await?;
    }

    // Resolve targets (or preview names when faked so tests don't require live provider config)...
    let (primary_provider, primary_model, primary_dims, targets) = if active_fake.is_some() {
        let (provider, model, default_dims) =
            registry.preview_embedding_target(target.as_ref(), options.model.as_deref());
        (provider, model, options.dimensions.or(default_dims), None)
    } else {
        let resolved = registry.resolve_embedding_target(target.as_ref(), options.model.as_deref())?;
        let first = resolved
            .first()
            .ok_or_else(|| Error::msg("no AI embedding providers resolved"))?;
        (
            first.provider_name.clone(),
            first.model.clone(),
            options.dimensions.or(first.default_dimensions),
            Some(Arc::new(resolved)),
        )
    };

    let cache_settings = resolve_cache_settings(registry.embeddings_cache(), &options);
    let span = tracing::info_span!(
        "ai.embed",
        "gen_ai.operation.name" = "embeddings",
        "gen_ai.system" = %primary_provider,
        "gen_ai.request.model" = %primary_model,
        "ai.embeddings.input_count" = inputs.len() as u64,
        "gen_ai.embeddings.dimension.count" = tracing::field::Empty,
        "gen_ai.usage.input_tokens" = tracing::field::Empty,
        "ai.embeddings.cache_hits" = tracing::field::Empty,
    );
    if let Some(dims) = primary_dims {
        span.record("gen_ai.embeddings.dimension.count", u64::from(dims));
    }

    async move {
        dispatch_event(events::GeneratingEmbeddings {
            invocation_id: invocation_id.clone(),
            provider: primary_provider.clone(),
            model: primary_model.clone(),
            input_count: inputs.len(),
            dimensions: primary_dims,
        })
        .await;

        let deadline = options.timeout.map(|d| Instant::now() + d);
        let cache_repo = if cache_settings.enabled {
            Some(resolve_cache_repo(cache_settings.store.as_deref())?)
        } else {
            None
        };

        // Batch-level cache lookup (`individually == false`)...
        let batch_cache_key = if cache_settings.enabled && !cache_settings.individually {
            let key = build_batch_cache_key(
                &primary_provider,
                &primary_model,
                primary_dims,
                options.purpose,
                &options.provider_options,
                &inputs,
            );
            if let Some(repo) = &cache_repo
                && let Some(cached_vectors) = repo.get::<Vec<Embedding>>(&key).await?
                && cached_vectors.len() == inputs.len()
            {
                let count = cached_vectors.len();
                let reported_dims = cached_vectors.first().map(|e| e.dimensions() as u32);
                tracing::Span::current().record("gen_ai.usage.input_tokens", 0_u64);
                tracing::Span::current().record("ai.embeddings.cache_hits", count as u64);
                if let Some(d) = reported_dims {
                    tracing::Span::current().record("gen_ai.embeddings.dimension.count", u64::from(d));
                }
                dispatch_event(events::EmbeddingsGenerated {
                    invocation_id,
                    provider: primary_provider.clone(),
                    model: primary_model.clone(),
                    input_count: count,
                    dimensions: reported_dims,
                    usage: Usage::default(),
                    cache_hits: count,
                    cache_misses: 0,
                })
                .await;
                return Ok(EmbeddingsResponse {
                    embeddings: cached_vectors,
                    usage: Usage::default(),
                    provider: primary_provider,
                    model: primary_model,
                    cache_hits: count,
                    cache_misses: 0,
                });
            }
            Some(key)
        } else {
            None
        };

        // Individual per-input cache lookup (`individually == true`, default)...
        let mut results: Vec<Option<Embedding>> = vec![None; inputs.len()];
        let mut individual_keys: Vec<String> = Vec::new();
        let mut cache_hits = 0usize;

        if cache_settings.enabled && cache_settings.individually {
            individual_keys = inputs
                .iter()
                .map(|input| {
                    build_input_cache_key(
                        &primary_provider,
                        &primary_model,
                        primary_dims,
                        options.purpose,
                        &options.provider_options,
                        input,
                    )
                })
                .collect();

            if let Some(repo) = &cache_repo {
                let cached = repo.many::<Embedding>(&individual_keys).await?;
                for (slot, maybe_vec) in results.iter_mut().zip(cached) {
                    if let Some(vec) = maybe_vec {
                        *slot = Some(vec);
                        cache_hits += 1;
                    }
                }
            }
        }

        let miss_indices: Vec<usize> = results
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| slot.is_none().then_some(i))
            .collect();
        let cache_misses = miss_indices.len();

        // Full cache hit — skip provider call altogether...
        if miss_indices.is_empty() {
            let embeddings: Vec<Embedding> = results.into_iter().flatten().collect();
            let reported_dims = embeddings.first().map(|e| e.dimensions() as u32);
            tracing::Span::current().record("gen_ai.usage.input_tokens", 0_u64);
            tracing::Span::current().record("ai.embeddings.cache_hits", cache_hits as u64);
            if let Some(d) = reported_dims {
                tracing::Span::current().record("gen_ai.embeddings.dimension.count", u64::from(d));
            }
            dispatch_event(events::EmbeddingsGenerated {
                invocation_id,
                provider: primary_provider.clone(),
                model: primary_model.clone(),
                input_count: embeddings.len(),
                dimensions: reported_dims,
                usage: Usage::default(),
                cache_hits,
                cache_misses: 0,
            })
            .await;
            return Ok(EmbeddingsResponse {
                embeddings,
                usage: Usage::default(),
                provider: primary_provider,
                model: primary_model,
                cache_hits,
                cache_misses: 0,
            });
        }

        // Deduplicate identical misses within the batch so we only pay for each unique input once...
        let mut unique_inputs: Vec<EmbeddingInput> = Vec::new();
        let mut miss_to_unique: Vec<(usize, usize)> = Vec::with_capacity(miss_indices.len());
        if options.deduplicate {
            let mut seen: HashMap<[u8; 32], usize> = HashMap::new();
            for index in miss_indices {
                let fingerprint = inputs[index].cache_fingerprint();
                let unique_pos = *seen.entry(fingerprint).or_insert_with(|| {
                    let pos = unique_inputs.len();
                    unique_inputs.push(inputs[index].clone());
                    pos
                });
                miss_to_unique.push((index, unique_pos));
            }
        } else {
            for index in miss_indices {
                let pos = unique_inputs.len();
                unique_inputs.push(inputs[index].clone());
                miss_to_unique.push((index, pos));
            }
        }

        // Dispatch to active fake or live providers (with automatic chunking + concurrency)...
        let (unique_embeddings, total_usage, used_provider, used_model) = if let Some(fake) = active_fake {
            run_with_fake(
                &fake,
                &unique_inputs,
                &primary_provider,
                &primary_model,
                primary_dims,
                &options,
            )?
        } else {
            let targets = targets.expect("targets resolved when no fake active");
            let outcome = run_with_providers(&invocation_id, targets, unique_inputs, &options, deadline).await;
            match outcome {
                Ok(ok) => ok,
                Err((error, failed_provider, failed_model)) => {
                    dispatch_event(events::EmbeddingsFailed {
                        invocation_id,
                        provider: failed_provider,
                        model: failed_model,
                        error: error.to_string(),
                    })
                    .await;
                    return Err(error);
                }
            }
        };

        // Fan vectors back out to all original miss indices...
        let mut to_cache_individually: Vec<(String, Embedding)> = Vec::new();
        let mut cached_key_seen = std::collections::HashSet::new();
        for (orig_index, unique_pos) in miss_to_unique {
            let embedding = unique_embeddings
                .get(unique_pos)
                .ok_or_else(|| Error::msg("embedding provider returned fewer vectors than inputs"))?
                .clone();
            if cache_settings.enabled
                && cache_settings.individually
                && let Some(key) = individual_keys.get(orig_index)
                && cached_key_seen.insert(key.clone())
            {
                to_cache_individually.push((key.clone(), embedding.clone()));
            }
            results[orig_index] = Some(embedding);
        }

        let embeddings: Vec<Embedding> = results
            .into_iter()
            .map(|slot| slot.ok_or_else(|| Error::msg("missing embedding result")))
            .collect::<Result<Vec<_>>>()?;

        // Persist newly generated embeddings into the cache...
        if let Some(repo) = &cache_repo {
            if cache_settings.individually {
                if !to_cache_individually.is_empty() {
                    repo.put_many(to_cache_individually, cache_settings.ttl).await?;
                }
            } else if let Some(key) = batch_cache_key {
                repo.put(&key, &embeddings, cache_settings.ttl).await?;
            }
        }

        let reported_dims = embeddings.first().map(|e| e.dimensions() as u32);
        tracing::Span::current().record("gen_ai.usage.input_tokens", total_usage.input_tokens);
        tracing::Span::current().record("ai.embeddings.cache_hits", cache_hits as u64);
        if let Some(d) = reported_dims {
            tracing::Span::current().record("gen_ai.embeddings.dimension.count", u64::from(d));
        }

        dispatch_event(events::EmbeddingsGenerated {
            invocation_id,
            provider: used_provider.clone(),
            model: used_model.clone(),
            input_count: embeddings.len(),
            dimensions: reported_dims,
            usage: total_usage.clone(),
            cache_hits,
            cache_misses,
        })
        .await;

        Ok(EmbeddingsResponse {
            embeddings,
            usage: total_usage,
            provider: used_provider,
            model: used_model,
            cache_hits,
            cache_misses,
        })
    }
    .instrument(span)
    .await
}

fn run_with_fake(
    fake: &EmbeddingRecording,
    unique_inputs: &[EmbeddingInput],
    provider: &str,
    model: &str,
    dimensions: Option<u32>,
    options: &EmbeddingCallOptions,
) -> Result<(Vec<Embedding>, Usage, String, String)> {
    let chunk_size = options.batch.unwrap_or(unique_inputs.len()).max(1);
    let mut all_embeddings = Vec::with_capacity(unique_inputs.len());
    let mut total_usage = Usage::default();

    for chunk in unique_inputs.chunks(chunk_size) {
        let recorded = RecordedEmbedding {
            inputs: chunk.to_vec(),
            provider: provider.to_owned(),
            model: model.to_owned(),
            dimensions,
            purpose: options.purpose,
            headers: options.headers.clone(),
        };
        let (vecs, usage) = fake.respond(&recorded)?;
        if vecs.len() != chunk.len() {
            return Err(Error::msg(format!(
                "faked embeddings reply returned {} vector(s) for {} input(s)",
                vecs.len(),
                chunk.len()
            )));
        }
        all_embeddings.extend(vecs);
        total_usage = total_usage.merge(&usage);
    }

    Ok((all_embeddings, total_usage, provider.to_owned(), model.to_owned()))
}

async fn run_with_providers(
    invocation_id: &str,
    targets: Arc<Vec<ResolvedEmbeddingTarget>>,
    unique_inputs: Vec<EmbeddingInput>,
    options: &EmbeddingCallOptions,
    deadline: Option<Instant>,
) -> std::result::Result<(Vec<Embedding>, Usage, String, String), (Error, String, String)> {
    let provider_max = targets.first().and_then(|t| t.provider.max_batch_size());
    let chunk_size = match (options.batch, provider_max) {
        (Some(user), Some(max)) => user.min(max).max(1),
        (Some(user), None) => user.max(1),
        (None, Some(max)) => max.max(1),
        (None, None) => unique_inputs.len().max(1),
    };

    let chunks: Vec<Vec<EmbeddingInput>> = unique_inputs
        .chunks(chunk_size)
        .map(<[EmbeddingInput]>::to_vec)
        .collect();
    let concurrency = options.concurrency.max(1);
    let context = Context::current();
    let options = Arc::new(options.clone());
    let invocation_id = invocation_id.to_owned();

    let mut results = futures_util::stream::iter(chunks)
        .map(|chunk| {
            let targets = Arc::clone(&targets);
            let options = Arc::clone(&options);
            let invocation_id = invocation_id.clone();
            let context = context.clone();
            async move {
                let fut = execute_chunk_with_failover(&invocation_id, &targets, chunk, &options, deadline);
                match context {
                    Some(ctx) => ctx.scope(fut).await,
                    None => fut.await,
                }
            }
        })
        .buffered(concurrency);

    let mut all_embeddings = Vec::with_capacity(unique_inputs.len());
    let mut total_usage = Usage::default();
    let mut used_provider = targets[0].provider_name.clone();
    let mut used_model = targets[0].model.clone();

    while let Some(chunk_outcome) = results.next().await {
        let (embeddings, usage, provider, model) = chunk_outcome?;
        all_embeddings.extend(embeddings);
        total_usage = total_usage.merge(&usage);
        used_provider = provider;
        used_model = model;
    }

    Ok((all_embeddings, total_usage, used_provider, used_model))
}

async fn execute_chunk_with_failover(
    invocation_id: &str,
    targets: &[ResolvedEmbeddingTarget],
    inputs: Vec<EmbeddingInput>,
    options: &EmbeddingCallOptions,
    deadline: Option<Instant>,
) -> std::result::Result<(Vec<Embedding>, Usage, String, String), (Error, String, String)> {
    let mut last_error: Option<(Error, String, String)> = None;

    for (index, target) in targets.iter().enumerate() {
        let remaining_timeout = match deadline {
            Some(dl) => match dl.checked_duration_since(Instant::now()) {
                Some(rem) if !rem.is_zero() => Some(rem),
                _ => {
                    return Err((
                        Error::msg("AI embeddings request timed out"),
                        target.provider_name.clone(),
                        target.model.clone(),
                    ));
                }
            },
            None => None,
        };

        let request = EmbeddingRequest {
            provider: target.provider_name.clone(),
            model: target.model.clone(),
            inputs: inputs.clone(),
            dimensions: options.dimensions.or(target.default_dimensions),
            purpose: options.purpose,
            timeout: remaining_timeout,
            headers: options.headers.clone(),
            provider_options: options.provider_options.clone(),
        };

        let call = target.provider.embed(&request);
        let outcome = match remaining_timeout {
            Some(dur) => match tokio::time::timeout(dur, call).await {
                Ok(res) => res,
                Err(_) => Err(Error::msg("AI embeddings request timed out")),
            },
            None => call.await,
        };

        match outcome {
            Ok(response) => {
                if response.embeddings.len() != inputs.len() {
                    return Err((
                        Error::msg(format!(
                            "AI provider `{}` returned {} embedding(s) for {} input(s)",
                            target.provider_name,
                            response.embeddings.len(),
                            inputs.len()
                        )),
                        target.provider_name.clone(),
                        response.model,
                    ));
                }
                return Ok((
                    response.embeddings,
                    response.usage,
                    target.provider_name.clone(),
                    response.model,
                ));
            }
            Err(error) => {
                let next_target = targets.get(index + 1);
                if let Some(next) = next_target
                    && is_failoverable(&error)
                {
                    dispatch_event(events::EmbeddingsFailedOver {
                        invocation_id: invocation_id.to_owned(),
                        from_provider: target.provider_name.clone(),
                        to_provider: next.provider_name.clone(),
                        error: error.to_string(),
                    })
                    .await;
                    last_error = Some((error, target.provider_name.clone(), target.model.clone()));
                    continue;
                }
                return Err((error, target.provider_name.clone(), target.model.clone()));
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        (
            Error::msg("no AI embedding providers available"),
            String::new(),
            String::new(),
        )
    }))
}

fn resolve_cache_repo(store: Option<&str>) -> Result<crate::cache::Repository> {
    match store {
        Some(name) => crate::cache::store(name),
        None => crate::cache::manager().default_store(),
    }
}

fn build_input_cache_key(
    provider: &str,
    model: &str,
    dimensions: Option<u32>,
    purpose: EmbeddingPurpose,
    provider_options: &ProviderOptions,
    input: &EmbeddingInput,
) -> String {
    let mut hasher = Sha256::new();
    hash_cache_header(&mut hasher, provider, model, dimensions, purpose, provider_options);
    hasher.update(b"|input:");
    hasher.update(input.cache_fingerprint());
    format!("{CACHE_KEY_PREFIX}{}", hex::encode(hasher.finalize()))
}

fn build_batch_cache_key(
    provider: &str,
    model: &str,
    dimensions: Option<u32>,
    purpose: EmbeddingPurpose,
    provider_options: &ProviderOptions,
    inputs: &[EmbeddingInput],
) -> String {
    let mut hasher = Sha256::new();
    hash_cache_header(&mut hasher, provider, model, dimensions, purpose, provider_options);
    hasher.update(b"|batch:");
    hasher.update((inputs.len() as u64).to_le_bytes());
    for input in inputs {
        hasher.update(input.cache_fingerprint());
    }
    format!("{CACHE_KEY_PREFIX}batch:{}", hex::encode(hasher.finalize()))
}

fn hash_cache_header(
    hasher: &mut Sha256,
    provider: &str,
    model: &str,
    dimensions: Option<u32>,
    purpose: EmbeddingPurpose,
    provider_options: &ProviderOptions,
) {
    hasher.update(b"p:");
    hasher.update((provider.len() as u64).to_le_bytes());
    hasher.update(provider.as_bytes());
    hasher.update(b"|m:");
    hasher.update((model.len() as u64).to_le_bytes());
    hasher.update(model.as_bytes());
    hasher.update(b"|d:");
    if let Some(dims) = dimensions {
        hasher.update(dims.to_le_bytes());
    } else {
        hasher.update(b"none");
    }
    hasher.update(b"|u:");
    hasher.update(purpose.as_str().as_bytes());
    hasher.update(b"|o:");
    if let Some(opts) = provider_options.for_provider(provider)
        && let Ok(serialized) = serde_json::to_vec(opts)
    {
        hasher.update((serialized.len() as u64).to_le_bytes());
        hasher.update(serialized);
    }
}

async fn dispatch_event<E: Send + Sync + 'static>(event: E) {
    if Context::current().is_some() {
        let _ = crate::event::dispatch(event).await;
    }
}

/// Build the framework-internal [`crate::db::TextEmbedder`] hook registered into `App::parts` so
/// database queries (`similar_to`, `cosine_distance`, `db::vector`) can embed plain strings
/// automatically with caching.
#[cfg(feature = "database")]
pub fn db_text_embedder() -> crate::db::TextEmbedder {
    crate::db::TextEmbedder::new(|texts, for_query| async move {
        let pending = embeddings(texts).cache();
        let pending = if for_query {
            pending.for_query()
        } else {
            pending.for_document()
        };
        let response = pending.await?;
        Ok(response.into_vectors())
    })
}
