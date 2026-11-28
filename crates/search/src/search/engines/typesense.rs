//! [Typesense](https://typesense.org/docs/latest/api/), as Scout's `TypesenseEngine` writes and
//! searches its collections.
//!
//! Every Typesense document has a text `id`, which holds the model's key. The collection's schema
//! comes from the marks, and the first write to a missing collection creates it.

use serde_json::{Map, Value as Json, json};

use super::{found, key_text, merge, segment, stored_fields, successful, text_fields, text_only, window};
use crate::Result;
use crate::http::client::{self, PendingRequest};
use crate::search::config::TypesenseEngine as Settings;
use crate::search::engine::{Engine, Hits, Search};
use crate::search::filter::{Filter, Operator};
use crate::search::index::{Document, Field, Index, Kind};

/// The most results Typesense returns from one request.
const MAX_PER_PAGE: u64 = 250;

pub(crate) struct Typesense {
    settings: Settings,
    api_key: String,
}

impl Typesense {
    pub(crate) fn new(settings: Settings) -> Result<Self> {
        let api_key = settings.api_key.clone().ok_or_else(|| {
            crate::error::fail("the `typesense` search engine needs an API key; set `TYPESENSE_API_KEY`")
        })?;

        Ok(Self { settings, api_key })
    }

    fn request(&self, request: PendingRequest) -> PendingRequest {
        request.header("X-TYPESENSE-API-KEY", &self.api_key)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.settings.url())
    }

    fn collection(&self, name: &str, path: &str) -> String {
        self.url(&format!("/collections/{}{path}", segment(name)))
    }

    async fn create(&self, index: &Index) -> Result<()> {
        let response = self
            .request(client::post(self.url("/collections")).json(schema(index)))
            .send()
            .await?;
        // `409` means the collection exists, perhaps from another worker's first write.
        if response.status() != 409 {
            response.ensure_successful()?;
        }

        Ok(())
    }

    async fn import(&self, index: &Index, body: &str) -> Result<Option<String>> {
        let request = client::post(self.collection(&index.name, "/documents/import"))
            .query([("action", "upsert")])
            .body(body.to_owned(), "text/plain");
        let Some(response) = found(self.request(request).send().await)? else {
            return Ok(None);
        };

        Ok(Some(response.text().into_owned()))
    }
}

impl Engine for Typesense {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        let mut body = String::new();
        for document in documents {
            body.push_str(&serde_json::to_string(&self::document(index, document))?);
            body.push('\n');
        }
        let results = match self.import(index, &body).await? {
            Some(results) => results,
            None => {
                self.create(index).await?;
                self.import(index, &body).await?.unwrap_or_default()
            }
        };
        for line in results.lines().filter(|line| !line.trim().is_empty()) {
            let result: Json = serde_json::from_str(line)?;
            if result["success"] != Json::Bool(true) {
                return Err(crate::error::fail(format!(
                    "Typesense didn't import a document into `{}`: {}",
                    index.name,
                    result["error"].as_str().unwrap_or(line)
                )));
            }
        }

        Ok(())
    }

    async fn delete(&self, index: &Index, keys: &[Json]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = keys.iter().map(|key| quote(&key_text(key))).collect::<Result<_>>()?;
        let request = client::delete(self.collection(&index.name, "/documents"))
            .query([("filter_by", format!("id:=[{}]", ids.join(",")))]);
        found(self.request(request).send().await)?;

        Ok(())
    }

    async fn search(&self, index: &Index, search: &Search) -> Result<Hits> {
        text_only("Typesense", index, search)?;
        let fields = text_fields(index);
        let fields: Vec<&&Field> = fields
            .iter()
            .filter(|field| field.name != "id" && field.name != index.key)
            .collect();
        if fields.is_empty() {
            return Err(super::no_text_fields("Typesense", index));
        }
        let mut parameters = Map::new();
        parameters.insert("q".into(), json!(search.terms));
        let names: Vec<&str> = fields.iter().map(|field| field.name).collect();
        parameters.insert("query_by".into(), json!(names.join(",")));
        if fields.iter().any(|field| field.weight != 1) {
            let weights: Vec<String> = fields.iter().map(|field| field.weight.to_string()).collect();
            parameters.insert("query_by_weights".into(), json!(weights.join(",")));
        }
        if let Some(filter) = &search.filter {
            parameters.insert(
                "filter_by".into(),
                json!(self::filter(index, &filter.clone().without_not())?),
            );
        }
        if !search.sort.is_empty() {
            if search.sort.iter().any(|sort| sort.field == index.key) {
                return Err(crate::error::fail(format!(
                    "Typesense keeps the key of collection `{}` as each document's `id`, which it can't sort by; \
                     sort by a field marked `#[search(sort)]`",
                    index.name
                )));
            }
            let sort: Vec<String> = search
                .sort
                .iter()
                .map(|sort| format!("{}:{}", sort.field, if sort.descending { "desc" } else { "asc" }))
                .collect();
            parameters.insert("sort_by".into(), json!(sort.join(",")));
        }
        parameters.insert("include_fields".into(), json!("id"));
        merge(&mut parameters, search);

        // Typesense returns at most 250 results a request, so a longer window takes several.
        let (offset, limit) = window(search);
        let mut keys = Vec::new();
        let mut first: Option<Json> = None;
        let mut total = 0;
        while (keys.len() as u64) < limit {
            let wanted = (limit - keys.len() as u64).min(MAX_PER_PAGE);
            let mut page = parameters.clone();
            page.insert("offset".into(), json!(offset + keys.len() as u64));
            page.insert("limit".into(), json!(wanted));
            let query: Vec<(String, String)> = page
                .into_iter()
                .map(|(name, value)| match value {
                    Json::String(value) => (name, value),
                    value => (name, value.to_string()),
                })
                .collect();
            let request = client::get(self.collection(&index.name, "/documents/search")).query(query);
            let Some(response) = found(self.request(request).send().await)? else {
                return Ok(Hits::new(Vec::new(), 0));
            };
            let raw: Json = response.json()?;
            let hits: Vec<Json> = raw["hits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|hit| hit["document"]["id"].clone())
                .collect();
            total = raw["found"].as_u64().unwrap_or_default();
            let short = (hits.len() as u64) < wanted;
            keys.extend(hits);
            first.get_or_insert(raw);
            if short {
                break;
            }
        }

        Ok(Hits::new(keys, total).raw(first.unwrap_or_default()))
    }

    async fn flush(&self, index: &Index) -> Result<()> {
        // Scout flushes a collection by deleting it, and the next write creates it again.
        self.delete_index(&index.name).await
    }

    async fn sync_index(&self, index: &Index) -> Result<()> {
        let request = client::get(self.collection(&index.name, ""));
        let Some(response) = found(self.request(request).send().await)? else {
            return self.create(index).await;
        };
        let existing: Json = response.json()?;
        let existing = existing["fields"].as_array().cloned().unwrap_or_default();
        let mut changes = Vec::new();
        for field in schema(index)["fields"].as_array().into_iter().flatten() {
            let current = existing.iter().find(|current| current["name"] == field["name"]);
            let same = current.is_some_and(|current| {
                ["type", "facet", "sort", "optional"]
                    .iter()
                    .all(|attribute| current[attribute] == field[attribute] || field[attribute].is_null())
            });
            if same {
                continue;
            }
            if current.is_some() {
                changes.push(json!({ "name": field["name"], "drop": true }));
            }
            changes.push(field.clone());
        }
        if changes.is_empty() {
            return Ok(());
        }
        let request = client::patch(self.collection(&index.name, "")).json(json!({ "fields": changes }));
        successful(self.request(request).send().await)?;

        Ok(())
    }

    async fn delete_index(&self, name: &str) -> Result<()> {
        let request = client::delete(self.collection(name, ""));
        found(self.request(request).send().await)?;

        Ok(())
    }
}

/// The collection's schema, from the marks: each field's type from its Rust type, `facet` for a
/// filter, and `sort` for a sort. Typesense's `id` is the key, so it isn't a field.
fn schema(index: &Index) -> Json {
    let fields: Vec<Json> = index
        .fields
        .iter()
        .filter(|field| field.name != "id" && !matches!(field.kind, Kind::Vector { .. }))
        .map(|field| {
            let mut schema = json!({
                "name": field.name,
                "type": kind(field.kind),
                "facet": field.filter,
                "optional": field.optional,
            });
            if field.sort {
                schema["sort"] = json!(true);
            }
            schema
        })
        .collect();

    json!({ "name": index.name, "fields": fields })
}

const fn kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Text | Kind::Id => "string",
        Kind::Integer | Kind::Timestamp | Kind::Date => "int64",
        Kind::Float => "float",
        Kind::Bool => "bool",
        Kind::Vector { .. } => "float[]",
    }
}

/// A document with the key as its text `id`.
fn document(index: &Index, document: &Document) -> Json {
    let mut object = stored_fields(index, document);
    object.remove("id");
    object.insert("id".to_owned(), Json::String(key_text(&document.key)));
    Json::Object(object)
}

/// The filter as a Typesense `filter_by`, such as `published:=true && rank:>2`. A `Not` is only
/// on `In` here, because the caller pushed the others down.
fn filter(index: &Index, filter: &Filter) -> Result<String> {
    let name = |field: &str| {
        if field == index.key {
            "id".to_owned()
        } else {
            field.to_owned()
        }
    };
    // The key is each document's text `id`, which Typesense compares only for equality.
    let value = |field: &str, value: &Json| {
        if field == index.key {
            quote(&key_text(value))
        } else {
            self::value(field, value)
        }
    };
    let list = |field: &str, values: &[Json]| {
        Ok::<_, crate::Error>(
            values
                .iter()
                .map(|item| value(field, item))
                .collect::<Result<Vec<_>>>()?
                .join(","),
        )
    };
    let key_compared = || {
        crate::error::fail(format!(
            "Typesense keeps the key of collection `{}` as each document's `id`, which it compares only as text; \
             filter the key with `eq`, `ne`, `is_in`, or `is_not_in`",
            index.name
        ))
    };
    Ok(match filter {
        Filter::All(filters) => join(index, filters, " && ")?,
        Filter::Any(filters) => join(index, filters, " || ")?,
        Filter::Compare(field, operator, compared) => {
            let operator = match operator {
                Operator::Eq => ":=",
                Operator::Ne => ":!=",
                _ if field == index.key => return Err(key_compared()),
                Operator::Lt => ":<",
                Operator::Le => ":<=",
                Operator::Gt => ":>",
                Operator::Ge => ":>=",
            };
            format!("{}{operator}{}", name(field), value(field, compared)?)
        }
        Filter::In(field, values) => format!("{}:=[{}]", name(field), list(field, values)?),
        Filter::Not(inner) => match inner.as_ref() {
            Filter::In(field, values) => format!("{}:!=[{}]", name(field), list(field, values)?),
            Filter::Null(field) => return Err(no_null(field)),
            _ => unreachable!("`without_not` leaves `Not` only on `In` and `Null`"),
        },
        Filter::Null(field) => return Err(no_null(field)),
        Filter::Between(field, _, _) if field == index.key => return Err(key_compared()),
        Filter::Between(field, low, high) => {
            format!("{}:[{}..{}]", name(field), value(field, low)?, value(field, high)?)
        }
    })
}

fn join(index: &Index, filters: &[Filter], separator: &str) -> Result<String> {
    let filters = filters
        .iter()
        .map(|inner| Ok(format!("({})", filter(index, inner)?)))
        .collect::<Result<Vec<_>>>()?;

    Ok(filters.join(separator))
}

/// A value in `filter_by`. Text is wrapped in backticks, so commas and operators in it stay text.
fn value(field: &str, value: &Json) -> Result<String> {
    match value {
        Json::String(text) => quote(text),
        Json::Number(number) => Ok(number.to_string()),
        Json::Bool(value) => Ok(value.to_string()),
        _ => Err(no_null(field)),
    }
}

fn quote(text: &str) -> Result<String> {
    if text.contains('`') {
        return Err(crate::error::fail(format!(
            "Typesense can't filter by {text:?}, because it has no way to escape its backtick"
        )));
    }

    Ok(format!("`{text}`"))
}

fn no_null(field: &str) -> crate::Error {
    crate::error::fail(format!(
        "Typesense can't filter on whether `{field}` has a value; filter on a field that holds `true` or `false` \
         instead"
    ))
}
