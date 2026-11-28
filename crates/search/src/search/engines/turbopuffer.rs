//! [Turbopuffer](https://turbopuffer.com/docs), as Scout's `TurbopufferEngine` writes and queries
//! its namespaces.
//!
//! Each row's `id` holds the model's key. A search ranks rows by the BM25 score of the text
//! fields, each multiplied by its weight, and the first write to a missing namespace creates it.

use serde_json::{Map, Value as Json, json};

use super::{found, merge, segment, stored_fields, successful, text_fields, text_only, window};
use crate::Result;
use crate::http::client::{self, PendingRequest};
use crate::search::config::TurbopufferEngine as Settings;
use crate::search::engine::{Engine, Hits, Search};
use crate::search::filter::{Filter, Operator};
use crate::search::index::{Document, Index, Kind};

/// The most results Turbopuffer returns from one query, counting the ones it skips.
const MAX_WINDOW: u64 = 10_000;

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

    /// Write to the namespace, creating it with the marks' schema when it's missing.
    async fn write(&self, index: &Index, mut body: Map<String, Json>) -> Result<()> {
        check_name(&index.name)?;
        body.insert("schema".into(), schema(index));
        let request = client::post(self.namespace(&index.name, "")).json(body);
        successful(self.request(request).send().await)?;

        Ok(())
    }
}

impl Engine for Turbopuffer {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        let rows: Vec<Json> = documents
            .iter()
            .map(|document| {
                let mut row = stored_fields(index, document);
                row.insert("id".to_owned(), document.key.clone());
                Json::Object(row)
            })
            .collect();
        let mut body = Map::new();
        body.insert("upsert_rows".into(), json!(rows));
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
        text_only("Turbopuffer", index, search)?;
        if !search.sort.is_empty() {
            return Err(crate::error::fail(format!(
                "Turbopuffer can't order a search of `{}`: it ranks a search by its text's BM25 score or by one \
                 attribute, not both, and every search has text; remove `order_by`, or search with another engine",
                index.name
            )));
        }
        let fields = text_fields(index);
        if fields.is_empty() {
            return Err(super::no_text_fields("Turbopuffer", index));
        }
        let (offset, limit) = window(search);
        if offset + limit > MAX_WINDOW {
            return Err(crate::error::fail(format!(
                "Turbopuffer returns at most the first {MAX_WINDOW} results of a search, and this one asks for \
                 results {} to {}",
                offset + 1,
                offset + limit
            )));
        }

        let terms: Vec<Json> = fields
            .iter()
            .map(|field| {
                let bm25 = json!([field.name, "BM25", search.terms]);
                if field.weight == 1 {
                    bm25
                } else {
                    json!(["Product", field.weight, bm25])
                }
            })
            .collect();
        let rank_by = if let [term] = terms.as_slice() {
            term.clone()
        } else {
            json!(["Sum", terms])
        };
        let filters = search.filter.as_ref().map(|filter| self::filter(index, filter));

        let mut body = Map::new();
        body.insert("rank_by".into(), rank_by);
        if let Some(filters) = &filters {
            body.insert("filters".into(), filters.clone());
        }
        body.insert("offset".into(), json!(offset));
        body.insert("limit".into(), json!(limit));
        merge(&mut body, search);
        let Some(raw) = self.query(index, Json::Object(body)).await? else {
            return Ok(Hits::new(Vec::new(), 0));
        };
        let keys: Vec<Json> = raw["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| row["id"].clone())
            .collect();
        if !search.count {
            let total = keys.len() as u64;
            return Ok(Hits::new(keys, total).raw(raw));
        }

        // BM25 ranks only the rows with one of the terms' tokens, so the count matches those rows.
        let matches: Vec<Json> = fields
            .iter()
            .map(|field| json!([field.name, "ContainsAnyToken", search.terms]))
            .collect();
        let mut count = vec![json!(["Or", matches])];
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

    async fn flush(&self, index: &Index) -> Result<()> {
        // Scout flushes a namespace by deleting it, and the next write creates it again.
        self.delete_index(&index.name).await
    }

    async fn sync_index(&self, index: &Index) -> Result<()> {
        let mut body = Map::new();
        body.insert("create_namespace".into(), json!(true));
        self.write(index, body).await
    }

    async fn delete_index(&self, name: &str) -> Result<()> {
        let request = client::delete(self.namespace(name, ""));
        found(self.request(request).send().await)?;

        Ok(())
    }
}

/// The namespace's schema, from the marks: `id` typed by the key, each other marked field typed by
/// its Rust type, and full-text search on each text field, which a filter mark makes filterable.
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
            // The engine doesn't store embeddings yet.
            Kind::Vector { .. } => continue,
        };
        let value = if field.text.is_some() && field.kind == Kind::Text {
            let mut text = json!({ "type": "string", "full_text_search": true });
            if field.filter {
                text["filterable"] = json!(true);
            }
            text
        } else {
            json!(kind)
        };
        schema.insert(field.name.to_owned(), value);
    }

    Json::Object(schema)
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
fn filter(index: &Index, filter: &Filter) -> Json {
    let name = |field: &str| if field == index.key { "id" } else { field }.to_owned();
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
            Filter::In(field, values) => json!([name(field), "NotIn", values]),
            Filter::Null(field) => json!([name(field), "NotEq", null]),
            inner => json!(["Not", self::filter(index, inner)]),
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
            json!([name(field), operator, value])
        }
        Filter::In(field, values) => json!([name(field), "In", values]),
        Filter::Null(field) => json!([name(field), "Eq", null]),
        Filter::Between(field, low, high) => json!(["And", [[name(field), "Gte", low], [name(field), "Lte", high]]]),
    }
}
