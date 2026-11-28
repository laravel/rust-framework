//! The built-in engines with an index: Meilisearch, Typesense, Turbopuffer, and `discard`.
//!
//! Each one talks to its service through the framework's HTTP client, so `http::client::fake()`
//! records and answers their requests in tests.

mod meilisearch;
mod turbopuffer;
mod typesense;

use serde_json::Value as Json;

pub(crate) use self::meilisearch::Meilisearch;
pub(crate) use self::turbopuffer::Turbopuffer;
pub(crate) use self::typesense::Typesense;
use super::engine::{Engine, Hits, Ranking, Search, SyncedIndex};
use super::index::{Document, Field, Index, Kind};
use crate::Result;
use crate::db::Vector;
use crate::http::client::{Error as HttpError, Response};

/// How many results a search returns without `limit`.
const DEFAULT_LIMIT: u64 = 1000;

/// Keeps nothing and finds nothing, for environments that shouldn't reach a search service.
pub(crate) struct Discard;

impl Engine for Discard {
    async fn upsert(&self, _index: &Index, _documents: &[Document]) -> Result<()> {
        Ok(())
    }

    async fn delete(&self, _index: &Index, _keys: &[Json]) -> Result<()> {
        Ok(())
    }

    async fn search(&self, _index: &Index, _search: &Search) -> Result<Hits> {
        Ok(Hits::new(Vec::new(), 0))
    }

    async fn flush(&self, _index: &Index) -> Result<bool> {
        Ok(false)
    }

    async fn sync_index(&self, _index: &Index) -> Result<SyncedIndex> {
        Ok(SyncedIndex::UpToDate)
    }

    async fn delete_index(&self, _name: &str) -> Result<bool> {
        Ok(false)
    }
}

/// How many text matches and semantic matches a hybrid search reads, and so how many results it
/// has at most.
const FUSED: u64 = super::semantic::FUSED as u64;

/// What a semantic or hybrid search compares: the terms' embedding, or `None` when the engine
/// embeds the terms, and the least similarity of a match. `None` for a text search.
const fn meaning(search: &Search) -> Option<(Option<&Vector>, f64)> {
    match &search.ranking {
        Ranking::Semantic { vector, min_similarity }
        | Ranking::Hybrid {
            vector, min_similarity, ..
        } => Some((vector.as_ref(), *min_similarity)),
        _ => None,
    }
}

/// Fuse a hybrid search's `text` and `semantic` keys, best first, and return its window of them.
/// The row whose key the terms are comes first when the text matches hold it.
fn fuse(index: &Index, search: &Search, text: &[Json], semantic: &[Json]) -> Hits {
    let (text_weight, semantic_weight) = match &search.ranking {
        Ranking::Hybrid {
            text_weight,
            semantic_weight,
            ..
        } => (*text_weight, *semantic_weight),
        _ => (1.0, 1.0),
    };

    super::semantic::fuse(
        &[(text, text_weight), (semantic, semantic_weight)],
        searched_key_value(index, search.terms.trim()).as_ref(),
        search.offset,
        search.limit,
    )
}

/// The window of a semantic search's `matches`, each a key and its similarity, ordered by
/// [`by_similarity`](super::semantic::by_similarity). The total counts every match.
fn nearest(search: &Search, matches: Vec<(Json, f64)>) -> Hits {
    let keys = super::semantic::by_similarity(matches);
    let total = keys.len() as u64;
    let (offset, limit) = window(search);
    let page = keys
        .into_iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .collect();

    Hits::new(page, total)
}

/// The error of a semantic or hybrid search on `engine` of a model without an embedding field,
/// when the engine doesn't embed either. `native` says how the engine would.
fn needs_embeddings(engine: &str, index: &Index, native: &str) -> crate::Error {
    let model = index.model;
    crate::error::fail(format!(
        "a semantic or hybrid search of `{model}` on {engine} needs embeddings; mark an `Option<db::Vector>` field \
         of `{model}` `#[search(embedding, dimensions = N)]` and register an embedder with \
         `app.search().embed_with(..)`, or set {native}"
    ))
}

/// The index's text fields other than the key, highest weight first. A key marked `#[search]`
/// matches through [`KEY_FIELD`] instead.
fn text_fields(index: &Index) -> Vec<&Field> {
    let mut fields: Vec<&Field> = index
        .fields
        .iter()
        .filter(|field| field.text.is_some() && field.kind == Kind::Text && field.name != index.key)
        .collect();
    fields.sort_by_key(|field| std::cmp::Reverse(field.weight));
    fields
}

/// The field that holds the key's text, as one whole token, in an engine that can't match the key
/// itself as text: Typesense refuses `id` in `query_by`, and Turbopuffer keeps an integer `id`
/// as a number. A search for `42` or a UUID then finds that row and no other.
const KEY_FIELD: &str = "_laravel_key";

/// The key's field when the key is marked `#[search]`, so a search matches it as text.
fn searched_key(index: &Index) -> Option<&Field> {
    index.field(index.key).filter(|field| field.text.is_some())
}

/// The key that `word` names as the index stores it, when the key is marked `#[search]` and the
/// word is the digits of an integer key or the text of a UUID or ULID key, in any case. A search
/// matches that key whole, as the `database` engine does, so part of a key or a close key never
/// matches it.
pub(super) fn searched_key_value(index: &Index, word: &str) -> Option<Json> {
    let field = searched_key(index)?;
    match field.kind {
        Kind::Integer if !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(Json::Number(word.parse::<u64>().ok()?.into()))
        }
        Kind::Id => uuid::Uuid::parse_str(word)
            .map(|id| id.to_string())
            .or_else(|_| ulid::Ulid::from_string(word).map(|id| id.to_string()))
            .ok()
            .map(Json::String),
        _ => None,
    }
}

fn no_text_fields(engine: &str, index: &Index) -> crate::Error {
    crate::error::fail(format!(
        "{engine} matches only text fields, and index `{}` has none; mark a `String` field with `#[search]`",
        index.name
    ))
}

/// No hits from an index that doesn't exist, such as one just flushed, with an empty response of
/// the engine's usual shape: each of `lists`, such as `hits`, empty, so `raw` reads like any search
/// that found nothing.
fn missing(lists: &[&str]) -> Hits {
    let raw: serde_json::Map<String, Json> = lists
        .iter()
        .map(|list| ((*list).to_owned(), Json::Array(Vec::new())))
        .collect();
    Hits::new(Vec::new(), 0).raw(Json::Object(raw))
}

/// The response, or `None` for a `404`, which means the index doesn't exist.
fn found(response: Result<Response, HttpError>) -> Result<Option<Response>> {
    match response {
        Ok(response) if response.status() == 404 => Ok(None),
        Ok(response) => Ok(Some(response.ensure_successful()?)),
        Err(error) => Err(error.into()),
    }
}

/// The response to a change of `index`'s settings, failing for a status outside `2xx`. When the
/// engine refuses the change with a `4xx`, the error gives `reason`, or the engine's own reason
/// without one, and the commands that build the index again.
fn changed(
    engine: &str,
    index: &Index,
    response: Result<Response, HttpError>,
    reason: Option<String>,
) -> Result<Response> {
    let response = response?;
    if !response.status().is_client_error() {
        return Ok(response.ensure_successful()?);
    }
    let body: Json = response.json().unwrap_or_default();
    let reason = reason.unwrap_or_else(|| match [&body["message"], &body["error"]] {
        [Json::String(reason), _] | [_, Json::String(reason)] => reason.clone(),
        _ => response.text().into_owned(),
    });

    // The reason ends the clause, so its own final period goes...
    Err(rebuild(engine, index, reason.trim_end().trim_end_matches('.')))
}

/// The error of a change to `index`'s settings that `engine` can't make in place, for `reason`.
fn rebuild(engine: &str, index: &Index, reason: &str) -> crate::Error {
    crate::error::fail(format!(
        "{engine} can't change index `{name}` in place: {reason}; run `search:delete-index {name}`, then \
         `search:index` and `search:import {model}`",
        name = index.name,
        model = index.model,
    ))
}

/// The response, failing for a status outside `2xx`.
fn successful(response: Result<Response, HttpError>) -> Result<Response> {
    Ok(response?.ensure_successful()?)
}

/// The key as text, as Typesense and some filters need it.
fn key_text(key: &Json) -> String {
    match key {
        Json::String(key) => key.clone(),
        other => other.to_string(),
    }
}

/// `search`'s window: how many results to skip and how many to return.
const fn window(search: &Search) -> (u64, u64) {
    (
        search.offset,
        match search.limit {
            Some(limit) => limit,
            None => DEFAULT_LIMIT,
        },
    )
}

/// Merge the search's options into `body`: an option replaces Laravel's value of the same name,
/// except Laravel's filter, named `filter`, which `and` joins with the option's, so an option
/// narrows a search and never widens it, such as past a tenant's filter.
fn merge(body: &mut serde_json::Map<String, Json>, search: &Search, filter: &str, and: impl Fn(Json, Json) -> Json) {
    for (name, option) in &search.options {
        let value = match body.remove(name) {
            Some(laravel) if name == filter => and(laravel, option.clone()),
            _ => option.clone(),
        };
        body.insert(name.clone(), value);
    }
}

/// An index name as a URL path segment.
fn segment(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => char::from(byte).to_string(),
            byte => format!("%{byte:02X}"),
        })
        .collect()
}
