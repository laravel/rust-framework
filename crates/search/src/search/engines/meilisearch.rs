//! [Meilisearch](https://www.meilisearch.com/docs/reference/api/overview), as Scout's
//! `MeilisearchEngine` writes and searches its indexes.

use serde_json::{Map, Value as Json, json};

use super::{
    FUSED, found, fuse, meaning, merge, missing, needs_embeddings, searched_key_value, segment as encode, successful,
    window,
};
use crate::Result;
use crate::http::client::{self, PendingRequest};
use crate::search::config::{MeilisearchEmbedder, MeilisearchEngine as Settings};
use crate::search::engine::{Engine, Hits, Ranking, Search, SyncedIndex};
use crate::search::filter::{Filter, Operator};
use crate::search::index::{Document, Field, Index};
use crate::search::semantic::by_similarity;

pub(crate) struct Meilisearch {
    settings: Settings,
}

impl Meilisearch {
    pub(crate) const fn new(settings: Settings) -> Self {
        Self { settings }
    }

    fn request(&self, request: PendingRequest) -> PendingRequest {
        match &self.settings.key {
            Some(key) => request.token(key),
            None => request,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.settings.host.trim_end_matches('/'))
    }

    fn index_url(&self, name: &str, path: &str) -> String {
        self.url(&format!("/indexes/{}{path}", encode(name)))
    }
}

impl Engine for Meilisearch {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        let documents: Vec<Json> = documents
            .iter()
            .map(|document| {
                let mut object = document.fields.clone();
                object.insert(index.key.to_owned(), document.key.clone());
                // Meilisearch reads a userProvided embedder's vectors from `_vectors`, and `null`
                // for a row without one...
                if let Some((field, _)) = index.embedding() {
                    let vector = object.remove(field.name).unwrap_or(Json::Null);
                    object.insert("_vectors".into(), json!({ field.name: vector }));
                }
                Json::Object(object)
            })
            .collect();
        let request = client::post(self.index_url(&index.name, "/documents"))
            .query([("primaryKey", index.key)])
            .json(documents);
        successful(self.request(request).send().await)?;

        Ok(())
    }

    async fn delete(&self, index: &Index, keys: &[Json]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let request = client::post(self.index_url(&index.name, "/documents/delete-batch")).json(keys);
        found(self.request(request).send().await)?;

        Ok(())
    }

    async fn search(&self, index: &Index, search: &Search) -> Result<Hits> {
        match search.ranking {
            Ranking::Hybrid { .. } => return self.hybrid(index, search).await,
            Ranking::Semantic { .. } => return self.nearest(index, search).await,
            Ranking::Text => {}
        }
        let (offset, limit) = window(search);
        let mut body = Map::new();
        body.insert("q".into(), json!(search.terms));
        if let Some(filter) = &search.filter {
            body.insert("filter".into(), json!(expression(index, filter)?));
        }
        if !search.sort.is_empty() {
            let sort: Vec<String> = search
                .sort
                .iter()
                .map(|sort| format!("{}:{}", sort.field, if sort.descending { "desc" } else { "asc" }))
                .collect();
            body.insert("sort".into(), json!(sort));
        }
        // `page` and `hitsPerPage` make Meilisearch count every match, so `totalHits` is exact.
        if limit > 0 && offset % limit == 0 {
            body.insert("hitsPerPage".into(), json!(limit));
            body.insert("page".into(), json!(offset / limit + 1));
        } else {
            body.insert("offset".into(), json!(offset));
            body.insert("limit".into(), json!(limit));
        }
        body.insert("attributesToRetrieve".into(), json!([index.key]));
        merge(&mut body, search, "filter", and);

        let request = match key_query(index, search, &mut body)? {
            Some(federated) => client::post(self.url("/multi-search")).json(federated),
            None => client::post(self.index_url(&index.name, "/search")).json(body),
        };
        let Some(response) = found(self.request(request).send().await)? else {
            return Ok(missing(&["hits"]));
        };
        let raw: Json = response.json()?;
        let keys = raw["hits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|hit| hit[index.key].clone())
            .collect();
        // Meilisearch counts every match but returns only the first `maxTotalHits`, so the total
        // stops there and a paginator's last page has results...
        let total = raw["totalHits"]
            .as_u64()
            .or_else(|| raw["estimatedTotalHits"].as_u64())
            .unwrap_or_default()
            .min(MAX_TOTAL_HITS);

        Ok(Hits::new(keys, total).raw(raw))
    }

    async fn flush(&self, index: &Index) -> Result<bool> {
        // Meilisearch accepts the deletion of a missing index's documents as a task that fails...
        let existing = client::get(self.index_url(&index.name, ""));
        if found(self.request(existing).send().await)?.is_none() {
            return Ok(false);
        }
        let request = client::delete(self.index_url(&index.name, "/documents"));
        Ok(found(self.request(request).send().await)?.is_some())
    }

    async fn sync_index(&self, index: &Index) -> Result<SyncedIndex> {
        let existing = client::get(self.index_url(&index.name, ""));
        let synced = if found(self.request(existing).send().await)?.is_none() {
            let create = client::post(self.url("/indexes")).json(json!({ "uid": index.name, "primaryKey": index.key }));
            let task: Json = successful(self.request(create).send().await)?.json()?;
            // The index exists once Meilisearch runs the task that creates it, and the settings
            // below are the new index's...
            self.finished(&task["taskUid"], &format!("create index `{}`", index.name))
                .await?;
            Some(SyncedIndex::Created)
        } else {
            None
        };
        let current = client::get(self.index_url(&index.name, "/settings"));
        let current: Json = match found(self.request(current).send().await)? {
            Some(response) => response.json()?,
            None => Json::Null,
        };

        // `sort` comes first, so `order_by` decides the order and relevance only breaks ties. The
        // other rules stay as the server has them, including custom ones.
        let rules: Vec<Json> = match current["rankingRules"].as_array() {
            Some(rules) => rules.clone(),
            None => DEFAULT_RULES.iter().map(|rule| json!(rule)).collect(),
        };
        let mut ranking = vec![json!("sort")];
        ranking.extend(rules.into_iter().filter(|rule| rule != "sort"));
        let mut wanted = settings(index, self.settings.embedder.as_ref());
        wanted.insert("rankingRules".into(), json!(ranking));
        // Laravel owns the `laravel` embedder, so it goes once the configuration drops it...
        if current["embedders"].get(LARAVEL_EMBEDDER).is_some() {
            let embedders = wanted.entry("embedders").or_insert_with(|| json!({}));
            if embedders.get(LARAVEL_EMBEDDER).is_none() {
                embedders[LARAVEL_EMBEDDER] = Json::Null;
            }
        }

        // Each settings update is a task that reindexes, so only the settings that differ go. The
        // command waits for it, so searches after a deploy see the new settings, and a setting
        // Meilisearch rejects fails the command.
        wanted.retain(|name, value| !same(name, value, &current[name]));
        if wanted.is_empty() {
            return Ok(synced.unwrap_or(SyncedIndex::UpToDate));
        }
        let request = client::patch(self.index_url(&index.name, "/settings")).json(wanted);
        let task: Json = super::changed("Meilisearch", index, self.request(request).send().await, None)?.json()?;
        let what = format!("update the settings of index `{}`", index.name);
        self.finished(&task["taskUid"], &what).await?;

        Ok(synced.unwrap_or(SyncedIndex::Updated))
    }

    /// Meilisearch accepts the deletion of a missing index and fails its task, so whether the
    /// index exists comes from asking first.
    async fn delete_index(&self, name: &str) -> Result<bool> {
        let existing = client::get(self.index_url(name, ""));
        if found(self.request(existing).send().await)?.is_none() {
            return Ok(false);
        }
        let request = client::delete(self.index_url(name, ""));
        found(self.request(request).send().await)?;

        Ok(true)
    }
}

impl Meilisearch {
    /// Run a semantic search for its first 1,000 matches with their ranking scores, and order
    /// and page them in Laravel, so equally similar documents come newest first, as on the
    /// `database` engine.
    async fn nearest(&self, index: &Index, search: &Search) -> Result<Hits> {
        let mut body = Map::new();
        body.insert("q".into(), json!(search.terms));
        if let Some(filter) = &search.filter {
            body.insert("filter".into(), json!(expression(index, filter)?));
        }
        body.insert("limit".into(), json!(FUSED));
        body.insert("attributesToRetrieve".into(), json!([index.key]));
        self.semantic(index, search, &mut body)?;
        merge(&mut body, search, "filter", and);

        let request = client::post(self.index_url(&index.name, "/search")).json(body);
        let Some(response) = found(self.request(request).send().await)? else {
            return Ok(missing(&["hits"]));
        };
        let raw: Json = response.json()?;

        Ok(super::nearest(search, scored(index, &raw)).raw(raw))
    }

    /// Run a hybrid search as one multi-search: a plain search of the terms for the first 1,000
    /// text matches, the semantic search for the first 1,000 matches at least the least
    /// similarity similar, and the [`keyed`] search, whose row leads the text matches. Laravel
    /// fuses them as the `database` engine does, so the text query doesn't embed the terms.
    async fn hybrid(&self, index: &Index, search: &Search) -> Result<Hits> {
        let mut text = Map::new();
        text.insert("indexUid".into(), json!(index.name));
        text.insert("q".into(), json!(search.terms));
        if let Some(filter) = &search.filter {
            text.insert("filter".into(), json!(expression(index, filter)?));
        }
        text.insert("limit".into(), json!(FUSED));
        text.insert("attributesToRetrieve".into(), json!([index.key]));
        merge(&mut text, search, "filter", and);
        let mut semantic = text.clone();
        self.semantic(index, search, &mut semantic)?;
        let keyed = keyed(index, search, text.get("filter"))?.map(|mut query| {
            query.insert("limit".into(), json!(1));
            query.insert("attributesToRetrieve".into(), json!([index.key]));
            Json::Object(query)
        });
        let queries: Vec<Json> = [Json::Object(text), Json::Object(semantic)]
            .into_iter()
            .chain(keyed)
            .collect();

        let request = client::post(self.url("/multi-search")).json(json!({ "queries": queries }));
        let Some(response) = found(self.request(request).send().await)? else {
            return Ok(missing(&["hits"]).raw(json!({ "results": [{ "hits": [] }, { "hits": [] }] })));
        };
        let raw: Json = response.json()?;
        let keys = |result: &Json| -> Vec<Json> {
            result["hits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|hit| hit[index.key].clone())
                .collect()
        };
        let [text, semantic] = [&raw["results"][0], &raw["results"][1]];
        if !text.is_object() || !semantic.is_object() {
            return Err(crate::error::fail(format!(
                "Meilisearch's answer to a multi-search of index `{}` isn't two search results: {raw}",
                index.name
            )));
        }

        let semantic = by_similarity(scored(index, semantic));
        // The row with the key the terms are joins the text matches, which leave it out...
        let mut text = keys(text);
        text.splice(0..0, keys(&raw["results"][2]));

        Ok(fuse(index, search, &text, &semantic).raw(raw))
    }

    /// Add the parameters of a semantic search to `body`: the embedder, the terms' embedding
    /// when the application embeds, and the least similarity, which Meilisearch takes as a
    /// ranking score. A semantic hit scores `(1 + cosine similarity) / 2`.
    fn semantic(&self, index: &Index, search: &Search, body: &mut Map<String, Json>) -> Result<()> {
        let Some((vector, min_similarity)) = meaning(search) else {
            return Ok(());
        };
        let embedder = match (index.embedding(), &self.settings.embedder) {
            (Some((field, _)), _) => {
                body.insert("vector".into(), json!(vector));
                field.name.to_owned()
            }
            (None, Some(MeilisearchEmbedder::Named(name))) => name.clone(),
            (None, Some(MeilisearchEmbedder::HuggingFace { .. } | MeilisearchEmbedder::OpenAi { .. })) => {
                LARAVEL_EMBEDDER.to_owned()
            }
            (None, None) => {
                return Err(needs_embeddings(
                    "Meilisearch",
                    index,
                    "`MEILISEARCH_EMBEDDING_SOURCE` to `huggingFace` or `openAi` so `search:index` sets up an \
                     embedder, or `MEILISEARCH_EMBEDDER` to an embedder in the index's settings",
                ));
            }
        };
        body.insert("hybrid".into(), json!({ "embedder": embedder, "semanticRatio": 1 }));
        body.insert(
            "rankingScoreThreshold".into(),
            json!(f64::midpoint(1.0, min_similarity)),
        );
        body.insert("showRankingScore".into(), json!(true));

        Ok(())
    }

    /// Wait for the task `uid`, which does `what`, to finish. Another process creating the index
    /// first counts as created.
    async fn finished(&self, uid: &Json, what: &str) -> Result<()> {
        loop {
            let request = client::get(self.url(&format!("/tasks/{uid}")));
            let task: Json = successful(self.request(request).send().await)?.json()?;
            match task["status"].as_str() {
                Some("succeeded") => return Ok(()),
                Some("failed" | "canceled") if task["error"]["code"] == "index_already_exists" => return Ok(()),
                Some(status @ ("failed" | "canceled")) => {
                    return Err(crate::error::fail(format!(
                        "Meilisearch didn't {what}: {}",
                        task["error"]["message"].as_str().unwrap_or(status)
                    )));
                }
                Some("enqueued" | "processing") => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
                _ => {
                    return Err(crate::error::fail(format!(
                        "Meilisearch's answer to `GET /tasks/{uid}` isn't a task: {task}"
                    )));
                }
            }
        }
    }
}

/// The keys of a search result's hits with their ranking scores.
fn scored(index: &Index, result: &Json) -> Vec<(Json, f64)> {
    result["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hit| {
            (
                hit[index.key].clone(),
                hit["_rankingScore"].as_f64().unwrap_or_default(),
            )
        })
        .collect()
}

/// Meilisearch's ranking rules before an index's settings change them.
const DEFAULT_RULES: [&str; 6] = ["words", "typo", "proximity", "attribute", "sort", "exactness"];

/// How many matches a search's pages reach.
const MAX_TOTAL_HITS: u64 = 10_000;

/// The name of the embedder that `search:index` sets up from `MEILISEARCH_EMBEDDING_SOURCE`.
const LARAVEL_EMBEDDER: &str = "laravel";

/// The settings that the marks derive: the text fields to search, highest weight first, then the
/// key and the fields to filter on, the key and the fields to sort by, and a `userProvided`
/// embedder named after the embedding field. A model without one gets the configured Hugging Face
/// or OpenAI embedder, named `laravel`, which embeds the text fields in field order, joined with
/// blank lines.
fn settings(index: &Index, embedder: Option<&MeilisearchEmbedder>) -> Map<String, Json> {
    // The key matches by equality, not as a searchable attribute...
    let mut text: Vec<&Field> = index
        .fields
        .iter()
        .filter(|field| field.text.is_some() && field.name != index.key)
        .collect();
    text.sort_by_key(|field| std::cmp::Reverse(field.weight));
    let searchable: Vec<&str> = text.iter().map(|field| field.name).collect();
    let marked = |role: fn(&Field) -> bool| {
        let mut names = vec![index.key];
        names.extend(
            index
                .fields
                .iter()
                .filter(|field| role(field) && field.name != index.key)
                .map(|field| field.name),
        );
        names
    };

    let mut settings = Map::new();
    settings.insert("searchableAttributes".into(), json!(searchable));
    settings.insert("filterableAttributes".into(), json!(marked(|field| field.filter)));
    settings.insert("sortableAttributes".into(), json!(marked(|field| field.sort)));
    // Pages reach the first 10,000 matches, as on Turbopuffer, rather than Meilisearch's 1,000.
    settings.insert("pagination".into(), json!({ "maxTotalHits": MAX_TOTAL_HITS }));
    if let Some((field, dimensions)) = index.embedding() {
        settings.insert(
            "embedders".into(),
            json!({ field.name: { "source": "userProvided", "dimensions": dimensions } }),
        );
    } else if let Some(embedder) = embedder {
        let template = index
            .fields
            .iter()
            .filter(|field| field.text.is_some() && field.name != index.key)
            .map(|field| format!("{{{{doc.{}}}}}", field.name))
            .collect::<Vec<_>>()
            .join("\n\n");
        let native = match embedder {
            MeilisearchEmbedder::HuggingFace { model } => {
                json!({ "source": "huggingFace", "model": model, "documentTemplate": template })
            }
            MeilisearchEmbedder::OpenAi { model, api_key } => {
                json!({ "source": "openAi", "model": model, "apiKey": api_key, "documentTemplate": template })
            }
            MeilisearchEmbedder::Named(_) => return settings,
        };
        settings.insert("embedders".into(), json!({ LARAVEL_EMBEDDER: native }));
    }

    settings
}

/// Whether the index's `current` setting `name` already is `wanted`. Meilisearch returns the
/// attributes to filter and sort by as sets in its own order, and an embedder with the defaults
/// of the fields Laravel leaves out and its `apiKey` masked, so the key isn't compared: changing
/// only the key doesn't re-embed the index.
fn same(name: &str, wanted: &Json, current: &Json) -> bool {
    match name {
        "filterableAttributes" | "sortableAttributes" => {
            let set = |value: &Json| {
                value.as_array().map(|names| {
                    names
                        .iter()
                        .map(Json::to_string)
                        .collect::<std::collections::BTreeSet<_>>()
                })
            };
            set(current).is_some() && set(wanted) == set(current)
        }
        "embedders" => wanted.as_object().is_some_and(|embedders| {
            embedders.iter().all(|(embedder, fields)| {
                // A removed embedder is `null`, which differs from any embedder...
                fields.as_object().is_some_and(|fields| {
                    fields
                        .iter()
                        .all(|(field, value)| field == "apiKey" || current[embedder][field] == *value)
                })
            })
        }),
        _ => wanted == current,
    }
}

/// The filter as a Meilisearch filter expression, such as `published = true AND rank > 2`.
///
/// Meilisearch matches a document without a value with `!=` and `NOT`, so each `Not` is pushed
/// down, and an optional field's `!=` and `NOT IN` also require `IS NOT NULL`, as SQL does.
fn expression(index: &Index, filter: &Filter) -> Result<String> {
    self::filter(index, &filter.clone().without_not())
}

fn filter(index: &Index, filter: &Filter) -> Result<String> {
    let guarded = |field: &str, expression: String| {
        if index.optional(field) {
            format!("({expression} AND {field} IS NOT NULL)")
        } else {
            expression
        }
    };
    let list = |field: &str, values: &[Json]| {
        Ok::<_, crate::Error>(
            values
                .iter()
                .map(|value| self::value(field, value))
                .collect::<Result<Vec<_>>>()?
                .join(", "),
        )
    };
    Ok(match filter {
        Filter::All(filters) => join(index, filters, " AND ")?,
        Filter::Any(filters) => join(index, filters, " OR ")?,
        Filter::Not(inner) => match inner.as_ref() {
            Filter::In(field, values) => guarded(field, format!("{field} NOT IN [{}]", list(field, values)?)),
            Filter::Null(field) => format!("{field} IS NOT NULL"),
            _ => unreachable!("`without_not` leaves `Not` only on `In` and `Null`"),
        },
        Filter::Compare(field, operator, value) => {
            let symbol = match operator {
                Operator::Eq => "=",
                Operator::Ne => "!=",
                Operator::Lt => "<",
                Operator::Le => "<=",
                Operator::Gt => ">",
                Operator::Ge => ">=",
            };
            let expression = format!("{field} {symbol} {}", self::value(field, value)?);
            if *operator == Operator::Ne {
                guarded(field, expression)
            } else {
                expression
            }
        }
        Filter::In(field, values) => format!("{field} IN [{}]", list(field, values)?),
        Filter::Null(field) => format!("{field} IS NULL"),
        Filter::Between(field, low, high) => {
            format!("{field} {} TO {}", value(field, low)?, value(field, high)?)
        }
    })
}

fn join(index: &Index, filters: &[Filter], separator: &str) -> Result<String> {
    let filters = filters
        .iter()
        .map(|inner| {
            let expression = filter(index, inner)?;
            Ok(match inner {
                Filter::All(_) | Filter::Any(_) => format!("({expression})"),
                _ => expression,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(filters.join(separator))
}

/// Laravel's filter and the `filter` option, which is an expression or an array of them, both of
/// which must hold.
fn and(laravel: Json, option: Json) -> Json {
    match (laravel, option) {
        (Json::String(laravel), Json::String(option)) => json!(format!("({laravel}) AND ({option})")),
        (laravel, Json::Array(option)) => Json::Array([laravel].into_iter().chain(option).collect()),
        // Meilisearch rejects another type of filter...
        (laravel, option) => json!([laravel, option]),
    }
}

/// A federated `/multi-search` of `body`'s text search and the [`keyed`] search, when the terms
/// are a key. Meilisearch merges the two answers, listing the row once, and pages them as one.
fn key_query(index: &Index, search: &Search, body: &mut Map<String, Json>) -> Result<Option<Json>> {
    let Some(mut keyed) = keyed(index, search, body.get("filter"))? else {
        return Ok(None);
    };
    let mut federation = Map::new();
    for paging in ["page", "hitsPerPage", "offset", "limit"] {
        if let Some(value) = body.remove(paging) {
            federation.insert(paging.into(), value);
        }
    }
    for shared in ["sort", "attributesToRetrieve"] {
        if let Some(value) = body.get(shared) {
            keyed.insert(shared.into(), value.clone());
        }
    }
    // Without an order, the row with the key comes first...
    keyed.insert("federationOptions".into(), json!({ "weight": 2 }));
    body.insert("indexUid".into(), json!(index.name));

    Ok(Some(json!({ "federation": federation, "queries": [body, keyed] })))
}

/// A search of the row whose key the terms are, under `filter`, when the key is marked
/// `#[search]` and the whole terms are one key, as on the `database` engine. Meilisearch splits a
/// UUID into words at its hyphens, so the key isn't a searchable attribute, and the row matches
/// by key equality instead.
fn keyed(index: &Index, search: &Search, filter: Option<&Json>) -> Result<Option<Map<String, Json>>> {
    let Some(key) = searched_key_value(index, search.terms.trim()) else {
        return Ok(None);
    };
    let equal = Json::String(expression(
        index,
        &Filter::Compare(index.key.to_owned(), Operator::Eq, key),
    )?);
    let mut query = Map::new();
    query.insert("indexUid".into(), json!(index.name));
    query.insert("q".into(), json!(""));
    query.insert(
        "filter".into(),
        match filter {
            Some(filter) => and(filter.clone(), equal),
            None => equal,
        },
    );

    Ok(Some(query))
}

/// A value in a filter expression. Text is quoted, with `"` and `\` escaped.
fn value(field: &str, value: &Json) -> Result<String> {
    match value {
        Json::String(text) => Ok(format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))),
        Json::Number(number) => Ok(number.to_string()),
        Json::Bool(value) => Ok(value.to_string()),
        _ => Err(crate::error::fail(format!(
            "Meilisearch can't compare `{field}` with {value}; filter on whether it has a value with `is_null` instead"
        ))),
    }
}
