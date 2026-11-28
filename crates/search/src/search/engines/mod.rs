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
use super::engine::{Engine, Hits, Ranking, Search};
use super::index::{Document, Field, Index, Kind};
use crate::Result;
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

    async fn flush(&self, _index: &Index) -> Result<()> {
        Ok(())
    }

    async fn sync_index(&self, _index: &Index) -> Result<()> {
        Ok(())
    }

    async fn delete_index(&self, _name: &str) -> Result<()> {
        Ok(())
    }
}

/// The document's fields without the embedding, which the remote engines don't store yet.
fn stored_fields(index: &Index, document: &Document) -> serde_json::Map<String, Json> {
    let mut fields = document.fields.clone();
    if let Some((embedding, _)) = index.embedding() {
        fields.remove(embedding.name);
    }
    fields
}

/// Fail unless `search` matches text, because `engine` doesn't run semantic or hybrid searches
/// yet.
fn text_only(engine: &str, index: &Index, search: &Search) -> Result<()> {
    if matches!(search.ranking, Ranking::Text) {
        return Ok(());
    }

    Err(crate::error::fail(format!(
        "the {engine} engine doesn't run semantic or hybrid searches yet; search `{}` with text, or set \
         `SEARCH_ENGINE=database`",
        index.name
    )))
}

/// The index's text fields that an engine with typed fields can match, highest weight first. A
/// key that isn't text matches by equality on the `database` engine only.
fn text_fields(index: &Index) -> Vec<&Field> {
    let mut fields: Vec<&Field> = index
        .fields
        .iter()
        .filter(|field| field.text.is_some() && field.kind == Kind::Text)
        .collect();
    fields.sort_by_key(|field| std::cmp::Reverse(field.weight));
    fields
}

fn no_text_fields(engine: &str, index: &Index) -> crate::Error {
    crate::error::fail(format!(
        "{engine} matches only text fields, and index `{}` has none; mark a `String` field with `#[search]`",
        index.name
    ))
}

/// The response, or `None` for a `404`, which means the index doesn't exist.
fn found(response: Result<Response, HttpError>) -> Result<Option<Response>> {
    match response {
        Ok(response) if response.status() == 404 => Ok(None),
        Ok(response) => Ok(Some(response.ensure_successful()?)),
        Err(error) => Err(error.into()),
    }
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

/// Merge the search's options into `body`, so an option replaces Laravel's value of the same
/// name.
fn merge(body: &mut serde_json::Map<String, Json>, search: &Search) {
    body.extend(search.options.clone());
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
