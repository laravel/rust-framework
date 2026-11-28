//! What semantic and hybrid searches share on every engine: the application's embedder, and the
//! fusion of a text ranking with a semantic one.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value as Json;

use super::engine::Hits;
use super::index::Index;
use crate::Result;
use crate::context::{Context, Internals as _};
use crate::db::Vector;
use crate::error::ErrorContext as _;

/// How many texts Laravel passes the embedder at once.
pub(crate) const BATCH: usize = 100;

/// A semantic search's least similarity without `min_similarity`.
pub(crate) const DEFAULT_MIN_SIMILARITY: f64 = 0.6;

/// How many text matches and semantic matches a hybrid search fuses, and so how many matches it
/// has at most.
pub(crate) const FUSED: usize = 1000;

/// Damps reciprocal rank fusion, so the first few ranks don't outweigh the rest.
const RANK_CONSTANT: f64 = 60.0;

type Embed = dyn Fn(Vec<String>) -> BoxFuture<'static, Result<Vec<Vector>>> + Send + Sync;

/// The application's embedder, which `app.search().embed_with(..)` registers.
#[derive(Clone)]
pub(crate) struct Embedder(Arc<Embed>);

impl fmt::Debug for Embedder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Embedder").finish_non_exhaustive()
    }
}

impl Embedder {
    pub(crate) fn new<F, Fut>(embed: F) -> Self
    where
        F: Fn(Vec<String>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Vec<Vector>>> + Send + 'static,
    {
        Self(Arc::new(move |texts| Box::pin(embed(texts))))
    }

    /// The current application's embedder.
    pub(crate) fn current() -> Option<Self> {
        Context::current()?.part::<super::Engines>().embedder()
    }
}

/// The error of a search or a sync of `model`, as `what` describes, that needs embeddings when
/// the application has no embedder.
pub(crate) fn no_embedder(what: &str, model: &str) -> crate::Error {
    crate::error::fail(format!(
        "a {what} of `{model}` needs embeddings, and the application has no embedder; register one with \
         `app.search().embed_with(..)` that calls your embedding provider"
    ))
}

/// The embeddings of `texts` from the application's embedder, at most [`BATCH`] at a time, after
/// checking that there's one for each text with the dimensions of `index`'s embedding field.
pub(crate) async fn embed(index: &Index, model: &str, what: &str, texts: Vec<String>) -> Result<Vec<Vector>> {
    let Some(embedder) = Embedder::current() else {
        return Err(no_embedder(what, model));
    };
    let Some((field, dimensions)) = index.embedding() else {
        return Err(no_embedding_field(what, model));
    };
    let mut all = Vec::with_capacity(texts.len());
    for batch in texts.chunks(BATCH) {
        let count = batch.len();
        let vectors = (embedder.0)(batch.to_vec())
            .await
            .with_context(|| format!("embedding {count} texts for `{model}`"))?;
        if vectors.len() != count {
            return Err(crate::error::fail(format!(
                "the embedder returned {} embeddings for {count} texts of `{model}`; return one embedding for each \
                 text, in order",
                vectors.len()
            )));
        }
        if let Some(vector) = vectors.iter().find(|vector| vector.len() != dimensions as usize) {
            return Err(crate::error::fail(format!(
                "the embedder returned an embedding of {} dimensions for `{model}`, whose `{}` field is marked \
                 `dimensions = {dimensions}`; mark the dimensions your embedding model returns",
                vector.len(),
                field.name
            )));
        }
        all.extend(vectors);
    }

    Ok(all)
}

/// The error of a search of `model`, as `what` describes, that compares embeddings when the model
/// has no embedding field.
pub(crate) fn no_embedding_field(what: &str, model: &str) -> crate::Error {
    crate::error::fail(format!(
        "a {what} of `{model}` compares embeddings, but `{model}` has no embedding field; mark an \
         `Option<db::Vector>` field `#[search(embedding, dimensions = N)]`, such as `#[search(embedding, \
         dimensions = 1536)] pub embedding: Option<db::Vector>`, and register an embedder with \
         `app.search().embed_with(..)`, or search with Meilisearch, Typesense, or Turbopuffer and set its \
         embedding variable, so the engine embeds the documents itself"
    ))
}

/// The cosine similarity of `a` and `b`: their dot product over the product of their lengths, or
/// -1 when they have different dimensions or either is all zeros.
pub(crate) fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() {
        return -1.0;
    }
    let (mut dot, mut a_norm, mut b_norm) = (0.0, 0.0, 0.0);
    for (a, b) in a.iter().zip(b) {
        let (a, b) = (f64::from(*a), f64::from(*b));
        dot += a * b;
        a_norm += a * a;
        b_norm += b * b;
    }
    if a_norm == 0.0 || b_norm == 0.0 {
        return -1.0;
    }

    dot / (a_norm.sqrt() * b_norm.sqrt())
}

/// The window of `limit` keys after `offset` among `rankings`, each a list of keys best first with
/// how much it counts, fused by weighted reciprocal rank, and how many fused keys there are.
///
/// Each ranking gives the key at rank `r`, counting from 1, `weight / (60 + r)`, and the keys with
/// the highest sums come first, with ties newest key first. Each ranking counts its first
/// [`FUSED`] keys, and a key that repeats within one ranking counts once. The fused list holds at
/// most [`FUSED`] keys, so a window past them is empty and still reports the total. Every engine
/// that fuses a hybrid search's rankings itself calls this.
///
/// `first` is the key that the terms are, when the key is marked `#[search]`. Its row comes first
/// when the first ranking, the text matches, holds it, as a text search puts it first.
pub(crate) fn fuse(rankings: &[(&[Json], f64)], first: Option<&Json>, offset: u64, limit: Option<u64>) -> Hits {
    let mut scores: HashMap<String, f64> = HashMap::new();
    let mut keys: Vec<(String, Json)> = Vec::new();
    for (ranking, weight) in rankings {
        let mut seen = std::collections::HashSet::new();
        let mut rank = 0.0;
        for key in ranking.iter().take(FUSED) {
            let text = key.to_string();
            if !seen.insert(text.clone()) {
                continue;
            }
            rank += 1.0;
            if !scores.contains_key(&text) {
                keys.push((text.clone(), key.clone()));
            }
            *scores.entry(text).or_default() += weight / (RANK_CONSTANT + rank);
        }
    }
    keys.sort_by(|(a_text, a), (b_text, b)| {
        scores[b_text]
            .partial_cmp(&scores[a_text])
            .unwrap_or(Ordering::Equal)
            .then_with(|| compare_keys(b, a))
    });
    // Engines return a key as a number or as its text, so the key compares as text...
    let text = |key: &Json| match key {
        Json::String(key) => key.clone(),
        other => other.to_string(),
    };
    if let Some(first) = first.map(text)
        && let Some((ranking, _)) = rankings.first()
        && ranking.iter().take(FUSED).any(|key| text(key) == first)
        && let Some(at) = keys.iter().position(|(_, key)| text(key) == first)
    {
        let key = keys.remove(at);
        keys.insert(0, key);
    }
    keys.truncate(FUSED);
    let total = keys.len() as u64;
    let offset = usize::try_from(offset).unwrap_or(usize::MAX);
    let limit = limit.map_or(usize::MAX, |limit| usize::try_from(limit).unwrap_or(usize::MAX));

    Hits::new(
        keys.into_iter().skip(offset).take(limit).map(|(_, key)| key).collect(),
        total,
    )
}

/// Order `matches`, each a key and its similarity, most similar first, and the newest key first
/// among equally similar ones, as the `database` engine does. An engine that orders ties
/// another way then returns the same order.
pub(crate) fn by_similarity(mut matches: Vec<(Json, f64)>) -> Vec<Json> {
    matches.sort_by(|(a, a_similarity), (b, b_similarity)| {
        b_similarity
            .partial_cmp(a_similarity)
            .unwrap_or(Ordering::Equal)
            .then_with(|| compare_keys(b, a))
    });
    matches.into_iter().map(|(key, _)| key).collect()
}

/// Order two keys of one model: numbers by value, the text of integers, as some engines return
/// integer keys, by value too, and other keys by their text.
pub(crate) fn compare_keys(a: &Json, b: &Json) -> Ordering {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    match (a, b) {
        // Integer keys have no leading zeros, so the longer one is larger...
        (Json::String(a), Json::String(b)) if digits(a) && digits(b) => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
        (Json::Number(a), Json::Number(b)) => match (a.as_i64(), b.as_i64(), a.as_u64(), b.as_u64()) {
            (Some(a), Some(b), ..) => a.cmp(&b),
            (.., Some(a), Some(b)) => a.cmp(&b),
            _ => a.as_f64().partial_cmp(&b.as_f64()).unwrap_or(Ordering::Equal),
        },
        (Json::String(a), Json::String(b)) => a.cmp(b),
        (a, b) => a.to_string().cmp(&b.to_string()),
    }
}
