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

    async fn flush(&self, _index: &Index) -> Result<()> {
        Ok(())
    }

    async fn sync_index(&self, _index: &Index) -> Result<SyncedIndex> {
        Ok(SyncedIndex::Existing)
    }

    async fn delete_index(&self, _name: &str) -> Result<()> {
        Ok(())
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
fn fuse(search: &Search, text: &[Json], semantic: &[Json]) -> Hits {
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

/// Paging parameters that an engine takes one way or the other, each with the parameters it
/// can't take beside: an option and what Laravel sets for the search's page.
type Conflicts = [(&'static str, &'static [&'static str])];

/// Merge the search's options into `body`, so an option replaces Laravel's value of the same
/// name. An option that `engine` can't take beside another parameter in `body` fails, as
/// [`check_options`] describes.
fn merge(engine: &str, body: &mut serde_json::Map<String, Json>, search: &Search, conflicts: &Conflicts) -> Result<()> {
    check_options(engine, search, conflicts, |name| body.contains_key(name))?;
    body.extend(search.options.clone());

    Ok(())
}

/// Fail when an option is one of `engine`'s paging parameters, `names`, in a semantic or hybrid
/// search that Laravel pages itself, because it reads the first 1,000 matches to order them.
fn check_paged(engine: &str, search: &Search, names: &[&str]) -> Result<()> {
    let mut options: Vec<&String> = search.options.keys().collect();
    options.sort();
    match options.into_iter().find(|option| names.contains(&option.as_str())) {
        Some(name) => Err(crate::error::fail(format!(
            "a search's `options` sets `{name}`, but Laravel pages a semantic or hybrid search on {engine} itself; \
             size the page with the search's `limit` or `paginate` instead"
        ))),
        None => Ok(()),
    }
}

/// Fail when an option is a paging parameter that `engine` can't take beside one that Laravel
/// sets, as `sent` says, such as Turbopuffer's `top_k` beside `limit`. Laravel sets the page from
/// the search's `limit` and `paginate`, so the error points there.
fn check_options(engine: &str, search: &Search, conflicts: &Conflicts, sent: impl Fn(&str) -> bool) -> Result<()> {
    let mut names: Vec<&String> = search.options.keys().collect();
    names.sort();
    for name in names {
        let Some((_, others)) = conflicts.iter().find(|(option, _)| option == name) else {
            continue;
        };
        if let Some(other) = others.iter().find(|other| sent(other)) {
            return Err(crate::error::fail(format!(
                "a search's `options` sets `{name}`, which {engine} can't take beside `{other}`, which Laravel sets \
                 for the search's page; size the page with the search's `limit` or `paginate` instead"
            )));
        }
    }

    Ok(())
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
