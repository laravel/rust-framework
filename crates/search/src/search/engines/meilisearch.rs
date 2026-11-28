//! [Meilisearch](https://www.meilisearch.com/docs/reference/api/overview), as Scout's
//! `MeilisearchEngine` writes and searches its indexes.

use serde_json::{Map, Value as Json, json};

use super::{found, merge, segment as encode, stored_fields, successful, text_only, window};
use crate::Result;
use crate::http::client::{self, PendingRequest};
use crate::search::config::MeilisearchEngine as Settings;
use crate::search::engine::{Engine, Hits, Search};
use crate::search::filter::{Filter, Operator};
use crate::search::index::{Document, Field, Index};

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
                let mut object = stored_fields(index, document);
                object.insert(index.key.to_owned(), document.key.clone());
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
        text_only("Meilisearch", index, search)?;
        let (offset, limit) = window(search);
        let mut body = Map::new();
        body.insert("q".into(), json!(search.terms));
        if let Some(filter) = &search.filter {
            body.insert("filter".into(), json!(self::filter(filter)?));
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
        merge(&mut body, search);

        let request = client::post(self.index_url(&index.name, "/search")).json(body);
        let Some(response) = found(self.request(request).send().await)? else {
            return Ok(Hits::new(Vec::new(), 0));
        };
        let raw: Json = response.json()?;
        let keys = raw["hits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|hit| hit[index.key].clone())
            .collect();
        let total = raw["totalHits"]
            .as_u64()
            .or_else(|| raw["estimatedTotalHits"].as_u64())
            .unwrap_or_default();

        Ok(Hits::new(keys, total).raw(raw))
    }

    async fn flush(&self, index: &Index) -> Result<()> {
        let request = client::delete(self.index_url(&index.name, "/documents"));
        found(self.request(request).send().await)?;

        Ok(())
    }

    async fn sync_index(&self, index: &Index) -> Result<()> {
        let existing = client::get(self.index_url(&index.name, ""));
        if found(self.request(existing).send().await)?.is_none() {
            let create = client::post(self.url("/indexes")).json(json!({ "uid": index.name, "primaryKey": index.key }));
            successful(self.request(create).send().await)?;
        }
        // `sort` comes first, so `order_by` decides the order and relevance only breaks ties. The
        // other rules stay as the server has them, including custom ones.
        let rules = client::get(self.index_url(&index.name, "/settings/ranking-rules"));
        let rules: Vec<Json> = match found(self.request(rules).send().await)? {
            Some(response) => response.json()?,
            None => DEFAULT_RULES.iter().map(|rule| json!(rule)).collect(),
        };
        let mut ranking = vec![json!("sort")];
        ranking.extend(rules.into_iter().filter(|rule| rule != "sort"));

        let mut settings = settings(index);
        settings["rankingRules"] = json!(ranking);
        let request = client::patch(self.index_url(&index.name, "/settings")).json(settings);
        successful(self.request(request).send().await)?;

        Ok(())
    }

    async fn delete_index(&self, name: &str) -> Result<()> {
        let request = client::delete(self.index_url(name, ""));
        found(self.request(request).send().await)?;

        Ok(())
    }
}

/// Meilisearch's ranking rules before an index's settings change them.
const DEFAULT_RULES: [&str; 6] = ["words", "typo", "proximity", "attribute", "sort", "exactness"];

/// The settings that the marks derive: the text fields to search, highest weight first, then the
/// key and the fields to filter on, and the key and the fields to sort by.
fn settings(index: &Index) -> Json {
    let mut text: Vec<&Field> = index.fields.iter().filter(|field| field.text.is_some()).collect();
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

    json!({
        "searchableAttributes": searchable,
        "filterableAttributes": marked(|field| field.filter),
        "sortableAttributes": marked(|field| field.sort),
    })
}

/// The filter as a Meilisearch filter expression, such as `published = true AND rank > 2`.
fn filter(filter: &Filter) -> Result<String> {
    Ok(match filter {
        Filter::All(filters) => join(filters, " AND ")?,
        Filter::Any(filters) => join(filters, " OR ")?,
        Filter::Not(filter) => format!("NOT ({})", self::filter(filter)?),
        Filter::Compare(field, operator, value) => {
            let operator = match operator {
                Operator::Eq => "=",
                Operator::Ne => "!=",
                Operator::Lt => "<",
                Operator::Le => "<=",
                Operator::Gt => ">",
                Operator::Ge => ">=",
            };
            format!("{field} {operator} {}", self::value(field, value)?)
        }
        Filter::In(field, values) => {
            let values = values
                .iter()
                .map(|value| self::value(field, value))
                .collect::<Result<Vec<_>>>()?;
            format!("{field} IN [{}]", values.join(", "))
        }
        Filter::Null(field) => format!("{field} IS NULL"),
        Filter::Between(field, low, high) => {
            format!("{field} {} TO {}", value(field, low)?, value(field, high)?)
        }
    })
}

fn join(filters: &[Filter], separator: &str) -> Result<String> {
    let filters = filters
        .iter()
        .map(|inner| {
            let expression = filter(inner)?;
            Ok(match inner {
                Filter::All(_) | Filter::Any(_) => format!("({expression})"),
                _ => expression,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(filters.join(separator))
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
