//! [Turbopuffer](https://turbopuffer.com/docs), as Scout's `TurbopufferEngine` writes and queries
//! its namespaces.
//!
//! Each row's `id` holds the model's key. A search ranks rows by the BM25 score of the text
//! fields, each multiplied by its weight, and the first write to a missing namespace creates it.

use serde_json::{Map, Value as Json, json};

use super::{
    FUSED, KEY_FIELD, found, fuse, key_text, meaning, merge, missing, needs_embeddings, searched_key,
    searched_key_value, segment, successful, text_fields, window,
};
use crate::Result;
use crate::http::client::{self, Error as HttpError, PendingRequest, Response};
use crate::search::config::TurbopufferEngine as Settings;
use crate::search::engine::{Engine, Hits, Ranking, Search, SyncedIndex};
use crate::search::filter::{Filter, Operator};
use crate::search::index::{Document, Field, Index, Kind};
use crate::search::semantic::by_similarity;

/// The most results Turbopuffer returns from one query, counting the ones it skips.
const MAX_WINDOW: u64 = 10_000;

/// The attribute that holds the text Turbopuffer embeds with `TURBOPUFFER_EMBEDDING_MODEL`.
const NATIVE_INPUT: &str = "embedding_input";

pub(crate) struct Turbopuffer {
    settings: Settings,
    api_key: String,
}

impl Turbopuffer {
    pub(crate) fn new(settings: Settings) -> Result<Self> {
        let api_key = settings.api_key.clone().ok_or_else(|| {
            crate::error::fail("the `turbopuffer` search engine needs an API key; set `TURBOPUFFER_API_KEY`")
        })?;

        Ok(Self { settings, api_key })
    }

    fn request(&self, request: PendingRequest) -> PendingRequest {
        request.token(&self.api_key)
    }

    fn namespace(&self, name: &str, path: &str) -> String {
        format!(
            "{}/v2/namespaces/{}{path}",
            self.settings.url().trim_end_matches('/'),
            segment(name)
        )
    }

    async fn query(&self, index: &Index, body: Json) -> Result<Option<Json>> {
        let request = client::post(self.namespace(&index.name, "/query")).json(body);
        let Some(response) = found(self.request(request).send().await)? else {
            return Ok(None);
        };
        if response.status() == 202 {
            return Err(crate::error::fail(format!(
                "Turbopuffer answered a query of namespace `{}` with HTTP 202, because the index the query needs is \
                 still building; try again shortly",
                index.name
            )));
        }

        Ok(Some(response.json()?))
    }

    /// Write to the namespace, creating it with the marks' schema when it's missing. A namespace
    /// with vectors compares them by cosine distance.
    async fn write(&self, index: &Index, body: Map<String, Json>) -> Result<()> {
        successful(self.send(index, body).await?)?;

        Ok(())
    }

    async fn send(&self, index: &Index, mut body: Map<String, Json>) -> Result<Result<Response, HttpError>> {
        check_name(&index.name)?;
        body.insert("schema".into(), self.schema(index));
        if index.embedding().is_some() || self.native(index).is_some() {
            body.insert("distance_metric".into(), json!("cosine_distance"));
        }
        let request = client::post(self.namespace(&index.name, "")).json(body);

        Ok(self.request(request).send().await)
    }
}

impl Engine for Turbopuffer {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        let embedding = index.embedding().map(|(field, _)| field.name);
        let mut rows = Vec::new();
        let mut unembedded = Vec::new();
        for document in documents {
            // Every row of a namespace with a vector attribute has a vector, so a row without an
            // embedding leaves the namespace...
            if let Some(embedding) = embedding
                && document.fields.get(embedding).is_none_or(Json::is_null)
            {
                unembedded.push(document.key.clone());
                continue;
            }
            let mut row = document.fields.clone();
            row.insert("id".to_owned(), document.key.clone());
            if searched_key(index).is_some() {
                row.insert(KEY_FIELD.to_owned(), json!([key_text(&document.key)]));
            }
            if self.native(index).is_some() {
                row.insert(NATIVE_INPUT.to_owned(), json!(joined(index, document)));
            }
            rows.push(Json::Object(row));
        }
        let mut body = Map::new();
        if !rows.is_empty() {
            body.insert("upsert_rows".into(), json!(rows));
        }
        if !unembedded.is_empty() {
            body.insert("deletes".into(), json!(unembedded));
        }
        self.write(index, body).await
    }

    async fn delete(&self, index: &Index, keys: &[Json]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let request = client::post(self.namespace(&index.name, "")).json(json!({ "deletes": keys }));
        found(self.request(request).send().await)?;

        Ok(())
    }

    async fn search(&self, index: &Index, search: &Search) -> Result<Hits> {
        if !search.sort.is_empty() {
            return Err(crate::error::fail(format!(
                "Turbopuffer can't order a search of `{}`: it ranks a search by its text's BM25 score or by one \
                 attribute, not both, and every search has text; remove `order_by`, or search with another engine",
                index.name
            )));
        }
        let fields = text_fields(index);
        if fields.is_empty() && searched_key(index).is_none() {
            return Err(super::no_text_fields("Turbopuffer", index));
        }
        let filters = search
            .filter
            .as_ref()
            .map(|filter| self::filter(index, &filter.clone().without_not()));
        if meaning(search).is_some() {
            return self.semantic(index, search, &fields, filters).await;
        }
        let (offset, limit) = window(search);

        // A page past the first 10,000 matches, such as one a reader typed into the URL, is
        // empty, and still counts them...
        let mut raw = json!({ "rows": [] });
        let mut keys: Vec<Json> = Vec::new();
        if offset < MAX_WINDOW {
            let mut body = Map::new();
            body.insert("rank_by".into(), rank_by(index, &fields, &search.terms));
            if let Some(filters) = &filters {
                body.insert("filters".into(), filters.clone());
            }
            body.insert("offset".into(), json!(offset));
            body.insert("limit".into(), json!(limit.min(MAX_WINDOW - offset)));
            merge(&mut body, search, "filters", |laravel, option| {
                json!(["And", [laravel, option]])
            });
            let Some(found) = self.query(index, Json::Object(body)).await? else {
                return Ok(missing(&["rows"]));
            };
            keys = ids(&found["rows"]);
            raw = found;
        }
        if !search.count {
            let total = keys.len() as u64;
            return Ok(Hits::new(keys, total).raw(raw));
        }

        // BM25 ranks only the rows with one of the terms' tokens or a word that starts with the
        // last one, so the count matches those rows.
        let mut matches: Vec<Json> = fields
            .iter()
            .map(|field| json!([field.name, "ContainsAnyToken", search.terms, { "last_as_prefix": true }]))
            .collect();
        if searched_key(index).is_some() {
            matches.push(json!([KEY_FIELD, "ContainsAnyToken", key_token(index, &search.terms)]));
        }
        let mut count = vec![if matches.len() == 1 {
            matches.remove(0)
        } else {
            json!(["Or", matches])
        }];
        count.extend(filters);
        let counted = self
            .query(
                index,
                json!({ "aggregate_by": { "count": ["Count"] }, "filters": ["And", count] }),
            )
            .await?;
        let total = counted
            .and_then(|counted| counted["aggregations"]["count"].as_u64())
            .unwrap_or_default()
            .min(MAX_WINDOW);

        Ok(Hits::new(keys, total).raw(raw))
    }

    async fn flush(&self, index: &Index) -> Result<bool> {
        // Scout flushes a namespace by deleting it, and the next write creates it again.
        self.delete_index(&index.name).await
    }

    async fn sync_index(&self, index: &Index) -> Result<SyncedIndex> {
        let metadata = format!(
            "{}/v1/namespaces/{}/metadata",
            self.settings.url().trim_end_matches('/'),
            segment(&index.name)
        );
        let synced = match found(self.request(client::get(metadata)).send().await)? {
            Some(metadata) => {
                let current: Json = metadata.json()?;
                let wanted = self.schema(index);
                // A namespace can't drop an attribute, so the key's text copy outlives its mark...
                if wanted.get(KEY_FIELD).is_none() && current["schema"].get(KEY_FIELD).is_some() {
                    return Err(super::rebuild(
                        "Turbopuffer",
                        index,
                        &format!(
                            "`{}` isn't marked `#[search]` any more, and a namespace can't drop the `{KEY_FIELD}` \
                             attribute that matched it",
                            index.key
                        ),
                    ));
                }
                let same = wanted
                    .as_object()
                    .into_iter()
                    .flatten()
                    .all(|(name, attribute)| same_attribute(attribute, &current["schema"][name]));
                if same {
                    return Ok(SyncedIndex::UpToDate);
                }
                SyncedIndex::Updated
            }
            None => SyncedIndex::Created,
        };
        let mut body = Map::new();
        body.insert("create_namespace".into(), json!(true));
        // Turbopuffer adds attributes and changes their indexes in place, and refuses another
        // type or embedding model...
        super::changed("Turbopuffer", index, self.send(index, body).await?, None)?;

        Ok(synced)
    }

    async fn delete_index(&self, name: &str) -> Result<bool> {
        let request = client::delete(self.namespace(name, ""));

        Ok(found(self.request(request).send().await)?.is_some())
    }
}

impl Turbopuffer {
    /// The model that Turbopuffer embeds the namespace's text with: `TURBOPUFFER_EMBEDDING_MODEL`,
    /// when the model has no embedding field.
    fn native(&self, index: &Index) -> Option<&str> {
        match index.embedding() {
            Some(_) => None,
            None => self.settings.embedding_model.as_deref(),
        }
    }

    /// Run a semantic or hybrid search. A semantic search reads the first 1,000 nearest
    /// neighbors, keeps those whose cosine distance is at most 1 minus the least similarity,
    /// because a query has no distance threshold, and orders and pages them in Laravel, so equally
    /// close rows come newest first, as on the `database` engine. A hybrid search sends a query of the first 1,000 BM25 matches and one of the first 1,000
    /// nearest neighbors together, keeps the close neighbors, and fuses both rankings as the
    /// `database` engine does.
    async fn semantic(&self, index: &Index, search: &Search, fields: &[&Field], filters: Option<Json>) -> Result<Hits> {
        let Some((vector, min_similarity)) = meaning(search) else {
            return Ok(Hits::new(Vec::new(), 0));
        };
        let nearest = match (index.embedding(), self.native(index)) {
            (Some((field, _)), _) => json!([field.name, "ANN", vector]),
            (None, Some(_)) => json!([NATIVE_INPUT, "ANN", ["Embed", search.terms]]),
            (None, None) => {
                return Err(needs_embeddings(
                    "Turbopuffer",
                    index,
                    "`TURBOPUFFER_EMBEDDING_MODEL` to a model Turbopuffer embeds with",
                ));
            }
        };
        let hybrid = matches!(search.ranking, Ranking::Hybrid { .. });
        let query = |rank_by: Json, limit: u64| -> Result<Map<String, Json>> {
            let mut query = Map::new();
            query.insert("rank_by".into(), rank_by);
            if let Some(filters) = &filters {
                query.insert("filters".into(), filters.clone());
            }
            query.insert("limit".into(), json!(limit));
            merge(&mut query, search, "filters", |laravel, option| {
                json!(["And", [laravel, option]])
            });
            Ok(query)
        };
        let body = if hybrid {
            let mut body = Map::new();
            body.insert(
                "queries".into(),
                json!([
                    query(rank_by(index, fields, &search.terms), FUSED)?,
                    query(nearest, FUSED)?
                ]),
            );
            body
        } else {
            query(nearest, FUSED)?
        };
        let Some(raw) = self.query(index, Json::Object(body)).await? else {
            return Ok(if hybrid {
                missing(&["rows"]).raw(json!({ "results": [{ "rows": [] }, { "rows": [] }] }))
            } else {
                missing(&["rows"])
            });
        };

        // Cosine distance is 1 minus the similarity...
        let similar = |rows: &Json| -> Vec<(Json, f64)> {
            rows.as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    let distance = row["$dist"].as_f64()?;
                    (distance <= 1.0 - min_similarity).then(|| (row["id"].clone(), 1.0 - distance))
                })
                .collect()
        };
        if hybrid {
            let [text, semantic] = [&raw["results"][0]["rows"], &raw["results"][1]["rows"]];
            if !text.is_array() || !semantic.is_array() {
                return Err(crate::error::fail(format!(
                    "Turbopuffer's answer to a query of namespace `{}` isn't two query results: {raw}",
                    index.name
                )));
            }
            let semantic = by_similarity(similar(semantic));
            return Ok(fuse(index, search, &ids(text), &semantic).raw(raw));
        }

        Ok(super::nearest(search, similar(&raw["rows"])).raw(raw))
    }

    /// The namespace's schema, from the marks: `id` typed by the key, each other marked field
    /// typed by its Rust type, full-text search on each text field, which a filter mark makes
    /// filterable, and an ANN index on the embedding. With `TURBOPUFFER_EMBEDDING_MODEL`, a model
    /// without an embedding field gets an attribute of its text that Turbopuffer embeds.
    fn schema(&self, index: &Index) -> Json {
        let mut schema = schema(index);
        if let Some(model) = self.native(index) {
            schema[NATIVE_INPUT] = json!({ "type": "string", "embed": model, "filterable": false });
        }
        schema
    }
}

/// The BM25 ranking of `terms` in the text fields, each multiplied by its weight, and in the
/// key's text copy, whose one token the whole terms must equal, when the key is marked `#[search]`.
///
/// Turbopuffer scores every prefix match 1.0, even a whole word, so each field adds a prefix
/// match of the last word to the BM25 score of the whole terms rather than matching the terms
/// with `last_as_prefix`: "carb" finds "carbonara", and whole words keep their BM25 order.
fn rank_by(index: &Index, fields: &[&Field], terms: &str) -> Json {
    let last = terms.split_whitespace().last().unwrap_or(terms);
    let weighted = |weight: u32, bm25: Json| {
        if weight == 1 {
            bm25
        } else {
            json!(["Product", weight, bm25])
        }
    };
    let mut ranks: Vec<Json> = fields
        .iter()
        .map(|field| {
            let bm25 = json!([
                "Sum",
                [
                    [field.name, "BM25", terms],
                    [field.name, "BM25", last, { "last_as_prefix": true }]
                ]
            ]);
            weighted(field.weight, bm25)
        })
        .collect();
    if let Some(key) = searched_key(index) {
        ranks.push(weighted(
            key.weight,
            json!([KEY_FIELD, "BM25", key_token(index, terms)]),
        ));
    }
    if let [rank] = ranks.as_slice() {
        rank.clone()
    } else {
        json!(["Sum", ranks])
    }
}

/// The tokens of `terms` that the key's pre-tokenized attribute matches. An integer, UUID, or ULID
/// key matches only when the whole terms are the key, as on the `database` engine, so the terms
/// are one token, the key as the index stores it, such as a UUID in lower case; terms of several
/// words are one token no key equals. A text key matches each word, as text does.
fn key_token(index: &Index, terms: &str) -> Vec<String> {
    let terms = terms.trim();
    if searched_key(index).is_some_and(|key| key.kind == Kind::Text) {
        return terms.split_whitespace().map(str::to_owned).collect();
    }
    vec![searched_key_value(index, terms).map_or_else(|| terms.to_owned(), |key| key_text(&key))]
}

/// The `id`s of a query's rows.
fn ids(rows: &Json) -> Vec<Json> {
    rows.as_array()
        .into_iter()
        .flatten()
        .map(|row| row["id"].clone())
        .collect()
}

/// The text fields of `document`, joined with blank lines, which Turbopuffer embeds.
fn joined(index: &Index, document: &Document) -> String {
    text_fields(index)
        .iter()
        .filter_map(|field| match document.fields.get(field.name) {
            Some(Json::String(text)) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The namespace's schema, from the marks: `id` typed by the key, each other marked field typed by
/// its Rust type, full-text search on each text field, which a filter mark makes filterable, and
/// an ANN index on the embedding.
fn schema(index: &Index) -> Json {
    let mut schema = Map::new();
    schema.insert(
        "id".into(),
        json!(if index.key_kind == Kind::Integer {
            "uint"
        } else {
            "string"
        }),
    );
    for field in index
        .fields
        .iter()
        .filter(|field| field.name != index.key && field.name != "id")
    {
        let kind = match field.kind {
            Kind::Text | Kind::Id => "string",
            Kind::Integer | Kind::Timestamp | Kind::Date => "int",
            Kind::Float => "float",
            Kind::Bool => "bool",
            Kind::Vector { dimensions } => {
                schema.insert(
                    field.name.to_owned(),
                    json!({ "type": format!("[{dimensions}]f32"), "ann": true }),
                );
                continue;
            }
        };
        let value = if field.text.is_some() && field.kind == Kind::Text {
            json!({ "type": "string", "full_text_search": true, "filterable": field.filter })
        } else {
            json!(kind)
        };
        schema.insert(field.name.to_owned(), value);
    }
    if searched_key(index).is_some() {
        schema.insert(
            KEY_FIELD.into(),
            json!({
                "type": "[]string",
                "full_text_search": { "tokenizer": "pre_tokenized_array" },
                "filterable": false,
            }),
        );
    }

    Json::Object(schema)
}

/// Whether the namespace's `current` attribute, as its metadata describes it, already is
/// `wanted`, as the schema sends it: `"int"`, or an object such as
/// `{ "type": "string", "full_text_search": true }`. The metadata spells out each index's
/// settings, so only whether it has one is compared.
fn same_attribute(wanted: &Json, current: &Json) -> bool {
    let Json::Object(wanted) = wanted else {
        return current["type"] == *wanted;
    };
    wanted.iter().all(|(setting, value)| match setting.as_str() {
        "full_text_search" | "ann" => match value {
            Json::Object(settings) => settings.iter().all(|(name, value)| current[setting][name] == *value),
            value => current[setting].is_object() == (*value == Json::Bool(true)),
        },
        "embed" => current["embed"]["model"] == *value,
        _ => current[setting] == *value,
    })
}

/// Turbopuffer names a namespace with up to 128 letters, digits, `_`, `.`, and `-`.
fn check_name(name: &str) -> Result<()> {
    let valid = (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));
    if valid {
        return Ok(());
    }

    Err(crate::error::fail(format!(
        "Turbopuffer can't name a namespace `{name}`: use up to 128 letters, digits, `_`, `.`, and `-`, such as in \
         `SEARCH_PREFIX` or `#[model(searchable(index = \"..\"))]`"
    )))
}

/// The filter as Turbopuffer filters, such as `["published", "Eq", true]`. The key is `id`.
/// Turbopuffer matches a row without a value with `NotEq` and `NotIn`, and orders a missing value
/// below every other, so `Lt` and `Lte` match it too. The caller pushes each `Not` down, and an
/// optional field's `NotEq`, `NotIn`, `Lt`, and `Lte` also require a value, as SQL does.
fn filter(index: &Index, filter: &Filter) -> Json {
    let name = |field: &str| if field == index.key { "id" } else { field }.to_owned();
    let guarded = |field: &str, filter: Json| {
        if index.optional(field) {
            json!(["And", [filter, [field, "NotEq", null]]])
        } else {
            filter
        }
    };
    match filter {
        Filter::All(filters) => json!([
            "And",
            filters
                .iter()
                .map(|inner| self::filter(index, inner))
                .collect::<Vec<_>>()
        ]),
        Filter::Any(filters) => json!([
            "Or",
            filters
                .iter()
                .map(|inner| self::filter(index, inner))
                .collect::<Vec<_>>()
        ]),
        Filter::Not(inner) => match inner.as_ref() {
            Filter::In(field, values) => guarded(field, json!([name(field), "NotIn", values])),
            Filter::Null(field) => json!([name(field), "NotEq", null]),
            _ => unreachable!("`without_not` leaves `Not` only on `In` and `Null`"),
        },
        Filter::Compare(field, operator, value) => {
            let operator = match operator {
                Operator::Eq => "Eq",
                Operator::Ne => "NotEq",
                Operator::Lt => "Lt",
                Operator::Le => "Lte",
                Operator::Gt => "Gt",
                Operator::Ge => "Gte",
            };
            let compared = json!([name(field), operator, value]);
            if matches!(operator, "NotEq" | "Lt" | "Lte") {
                guarded(field, compared)
            } else {
                compared
            }
        }
        Filter::In(field, values) => json!([name(field), "In", values]),
        Filter::Null(field) => json!([name(field), "Eq", null]),
        Filter::Between(field, low, high) => json!(["And", [[name(field), "Gte", low], [name(field), "Lte", high]]]),
    }
}
