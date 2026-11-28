//! [Typesense](https://typesense.org/docs/latest/api/), as Scout's `TypesenseEngine` writes and
//! searches its collections.
//!
//! Every Typesense document has a text `id`, which holds the model's key. The collection's schema
//! comes from the marks, and the first write to a missing collection creates it.

use serde_json::{Map, Value as Json, json};

use super::{
    FUSED, KEY_FIELD, found, fuse, key_text, meaning, merge, missing, needs_embeddings, searched_key, segment,
    successful, text_fields, window,
};
use crate::Result;
use crate::http::client::{self, PendingRequest};
use crate::search::config::TypesenseEngine as Settings;
use crate::search::engine::{Engine, Hits, Ranking, Search, SyncedIndex};
use crate::search::filter::{Filter, Operator};
use crate::search::index::{Document, Field, Index, Kind};
use crate::search::semantic::by_similarity;

/// The parameters that give one value for each field of `query_by`.
const PER_FIELD: [&str; 3] = ["query_by_weights", "prefix", "num_typos"];

/// The most results Typesense returns from one request.
const MAX_PER_PAGE: u64 = 250;

/// How many nearest neighbors a semantic or hybrid search asks for at least, so it counts up to
/// that many matches.
const NEIGHBORS: u64 = 1000;

/// The field that holds the embedding Typesense computes with `TYPESENSE_EMBEDDING_MODEL`.
const NATIVE_FIELD: &str = "embedding";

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
            .request(client::post(self.url("/collections")).json(self.schema(index)))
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
        match search.ranking {
            Ranking::Hybrid { .. } => return self.hybrid(index, search).await,
            Ranking::Semantic { .. } => return self.nearest(index, search).await,
            Ranking::Text => {}
        }
        let mut parameters = text_parameters(index, search)?;
        let vector = self.semantic(index, search, &mut parameters)?;

        // Typesense returns at most 250 results a request, so a longer window takes several. A
        // request that starts at a multiple of its size pages by `page` and `per_page`, and any
        // other by `offset` and `limit`.
        let (offset, limit) = window(search);
        let mut keys = Vec::new();
        let mut first: Option<Json> = None;
        let mut total = 0;
        let mut start = offset;
        while start < offset + limit {
            let wanted = (offset + limit - start).min(MAX_PER_PAGE);
            let mut page = parameters.clone();
            if start % wanted == 0 {
                page.insert("page".into(), json!(start / wanted + 1));
                page.insert("per_page".into(), json!(wanted));
            } else {
                page.insert("offset".into(), json!(start));
                page.insert("limit".into(), json!(wanted));
            }
            options(&mut page, search);
            start += wanted;
            let Some(raw) = self.page(index, page, vector).await? else {
                return Ok(missing(&["hits"]));
            };
            let hits = ids(&raw);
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

    async fn flush(&self, index: &Index) -> Result<bool> {
        // Scout flushes a collection by deleting it, and the next write creates it again.
        self.delete_index(&index.name).await
    }

    /// Alter the collection's fields in place: a field whose settings differ is dropped and
    /// added again, which Typesense reindexes, and a field the marks no longer name is dropped.
    /// Typesense refuses a change its documents can't take, such as text into a number.
    async fn sync_index(&self, index: &Index) -> Result<SyncedIndex> {
        let request = client::get(self.collection(&index.name, ""));
        let Some(response) = found(self.request(request).send().await)? else {
            self.create(index).await?;
            return Ok(SyncedIndex::Created);
        };
        let existing: Json = response.json()?;
        let existing = existing["fields"].as_array().cloned().unwrap_or_default();
        let schema = self.schema(index);
        let wanted = schema["fields"].as_array().cloned().unwrap_or_default();
        let mut changes = Vec::new();
        let mut retyped = Vec::new();
        for field in &wanted {
            let current = existing.iter().find(|current| current["name"] == field["name"]);
            if let Some(current) = current.filter(|current| current["type"] != field["type"]) {
                retyped.push(format!(
                    "the type of `{}` changes from `{}` to `{}`",
                    field["name"].as_str().unwrap_or_default(),
                    current["type"].as_str().unwrap_or_default(),
                    field["type"].as_str().unwrap_or_default()
                ));
            }
            let same = current.is_some_and(|current| {
                ["type", "facet", "sort", "optional", "num_dim", "embed"]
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
        for current in &existing {
            if !wanted.iter().any(|field| field["name"] == current["name"]) {
                changes.push(json!({ "name": current["name"], "drop": true }));
            }
        }
        if changes.is_empty() {
            return Ok(SyncedIndex::UpToDate);
        }
        let request = client::patch(self.collection(&index.name, "")).json(json!({ "fields": changes }));
        // A new type is the change that Typesense refuses for the documents it holds, so the
        // error names those fields rather than Typesense's whole answer...
        let reason = (!retyped.is_empty()).then(|| retyped.join(", and "));
        super::changed("Typesense", index, self.request(request).send().await, reason)?;

        Ok(SyncedIndex::Updated)
    }

    async fn delete_index(&self, name: &str) -> Result<bool> {
        let request = client::delete(self.collection(name, ""));

        Ok(found(self.request(request).send().await)?.is_some())
    }
}

impl Typesense {
    /// The collection's schema, from the marks: each field's type from its Rust type, `facet`
    /// for a filter, `sort` for a sort, and an optional `float[]` with the embedding's
    /// dimensions. Typesense's `id` is the key, so it isn't a field. With
    /// `TYPESENSE_EMBEDDING_MODEL`, a model without an embedding field gets an `embedding` field
    /// that Typesense embeds from the text fields.
    fn schema(&self, index: &Index) -> Json {
        let mut fields: Vec<Json> = index
            .fields
            .iter()
            .filter(|field| field.name != "id")
            .map(|field| {
                // `sort` is explicit, because Typesense sorts numbers by default, so dropping
                // the mark changes the field...
                let mut schema = json!({
                    "name": field.name,
                    "type": kind(field.kind),
                    "facet": field.filter,
                    "optional": field.optional,
                    "sort": field.sort,
                });
                if let Kind::Vector { dimensions } = field.kind {
                    schema["num_dim"] = json!(dimensions);
                }
                schema
            })
            .collect();
        if searched_key(index).is_some() {
            fields
                .push(json!({ "name": KEY_FIELD, "type": "string", "facet": false, "optional": false, "sort": false }));
        }
        if let (None, Some(model)) = (index.embedding(), &self.settings.embedding_model) {
            let from: Vec<&str> = queried(index).iter().map(|field| field.name).collect();
            fields.push(json!({
                "name": NATIVE_FIELD,
                "type": "float[]",
                "embed": { "from": from, "model_config": { "model_name": model } },
            }));
        }

        json!({ "name": index.name, "fields": fields })
    }

    /// Set the parameters of a semantic search: a `vector_query` of the embedding field, with the
    /// terms' embedding when the application embeds, and the least similarity as a distance
    /// threshold. Returns whether the search has a vector query.
    fn semantic(&self, index: &Index, search: &Search, parameters: &mut Map<String, Json>) -> Result<bool> {
        let Some((vector, min_similarity)) = meaning(search) else {
            return Ok(false);
        };
        let (column, components) = match (index.embedding(), &self.settings.embedding_model) {
            (Some((field, _)), _) => {
                // A semantic search matches every document by its vector...
                parameters.insert("q".into(), json!("*"));
                let components: Vec<String> = vector
                    .iter()
                    .flat_map(|vector| vector.iter())
                    .map(ToString::to_string)
                    .collect();
                (field.name, components.join(","))
            }
            (None, Some(_)) => {
                parameters.insert("query_by".into(), json!(NATIVE_FIELD));
                for name in PER_FIELD {
                    parameters.remove(name);
                }
                parameters.insert("prefix".into(), json!("false"));
                (NATIVE_FIELD, String::new())
            }
            (None, None) => {
                return Err(needs_embeddings(
                    "Typesense",
                    index,
                    "`TYPESENSE_EMBEDDING_MODEL` to a model Typesense embeds with, such as `ts/all-MiniLM-L12-v2`",
                ));
            }
        };
        let (offset, limit) = window(search);
        parameters.insert(
            "vector_query".into(),
            json!(format!(
                "{column}:([{components}], k: {}, distance_threshold: {})",
                (offset + limit).max(NEIGHBORS),
                1.0 - min_similarity
            )),
        );
        parameters.insert("exclude_fields".into(), json!(column));

        Ok(true)
    }

    /// Run a semantic search as one multi-search of the first 1,000 nearest neighbors, in four
    /// pages of 250, and order and page them in Laravel, newest key first among equally similar
    /// documents, as on Meilisearch and Turbopuffer. Typesense puts the oldest first. `raw` is
    /// the first page's answer.
    async fn nearest(&self, index: &Index, search: &Search) -> Result<Hits> {
        let nearest = Search {
            offset: 0,
            limit: Some(FUSED),
            ..search.clone()
        };
        let mut parameters = text_parameters(index, &nearest)?;
        self.semantic(index, &nearest, &mut parameters)?;
        let searches: Vec<Json> = (1..=FUSED / MAX_PER_PAGE)
            .map(|page| {
                let mut one = parameters.clone();
                one.insert("page".into(), json!(page));
                one.insert("per_page".into(), json!(MAX_PER_PAGE));
                options(&mut one, search);
                searched(index, one)
            })
            .collect();
        let request = client::post(self.url("/multi_search")).json(json!({ "searches": searches }));
        let mut raw: Json = successful(self.request(request).send().await)?.json()?;
        let results = raw["results"].as_array_mut().map(std::mem::take).unwrap_or_default();
        if results.len() != searches.len() {
            return Err(crate::error::fail(format!(
                "Typesense's answer to a multi-search of collection `{}` isn't {} search results: {raw}",
                index.name,
                searches.len()
            )));
        }
        let mut first = None;
        let mut similar = Vec::new();
        for result in results {
            let Some(result) = self::result(index, result)? else {
                return Ok(missing(&["hits"]));
            };
            similar.extend(similarities(&result));
            first.get_or_insert(result);
        }

        Ok(super::nearest(search, similar).raw(first.unwrap_or_default()))
    }

    /// Run a hybrid search as one multi-search of the text query's first 1,000 matches and the
    /// semantic query's, each in four pages of 250, and fuse them as the `database` engine does.
    /// Typesense fuses a hybrid query itself, but its pages of one repeat rows, so Laravel pages
    /// the fused matches.
    async fn hybrid(&self, index: &Index, search: &Search) -> Result<Hits> {
        let Some((vector, min_similarity)) = meaning(search) else {
            return Ok(Hits::new(Vec::new(), 0));
        };
        let text = text_parameters(index, search)?;
        let mut semantic = text.clone();
        let nearest = Search {
            ranking: Ranking::Semantic {
                vector: vector.cloned(),
                min_similarity,
            },
            offset: 0,
            limit: Some(FUSED),
            ..search.clone()
        };
        self.semantic(index, &nearest, &mut semantic)?;
        let mut searches = Vec::new();
        for parameters in [&text, &semantic] {
            for page in 1..=FUSED / MAX_PER_PAGE {
                let mut one = parameters.clone();
                one.insert("page".into(), json!(page));
                one.insert("per_page".into(), json!(MAX_PER_PAGE));
                options(&mut one, search);
                searches.push(searched(index, one));
            }
        }
        let request = client::post(self.url("/multi_search")).json(json!({ "searches": searches }));
        let mut raw: Json = successful(self.request(request).send().await)?.json()?;
        let (mut text, mut similar) = (Vec::new(), Vec::new());
        let results = raw["results"].as_array_mut().map(std::mem::take).unwrap_or_default();
        if results.len() != searches.len() {
            return Err(crate::error::fail(format!(
                "Typesense's answer to a multi-search of collection `{}` isn't {} search results: {raw}",
                index.name,
                searches.len()
            )));
        }
        for (position, result) in results.iter().enumerate() {
            let Some(result) = self::result(index, result.clone())? else {
                let empty = vec![json!({ "hits": [], "found": 0 }); searches.len()];
                return Ok(Hits::new(Vec::new(), 0).raw(json!({ "results": empty })));
            };
            if position < searches.len() / 2 {
                text.extend(ids(&result));
            } else {
                similar.extend(similarities(&result));
            }
        }

        Ok(fuse(index, search, &text, &by_similarity(similar)).raw(json!({ "results": results })))
    }

    /// One page of the search with `parameters`, or `None` when the collection is missing. A
    /// search with a vector query goes through `multi_search` in a JSON body, because an embedding
    /// overflows a query string.
    async fn page(&self, index: &Index, parameters: Map<String, Json>, vector: bool) -> Result<Option<Json>> {
        if !vector {
            let query: Vec<(String, String)> = parameters
                .into_iter()
                .map(|(name, value)| match value {
                    Json::String(value) => (name, value),
                    value => (name, value.to_string()),
                })
                .collect();
            let request = client::get(self.collection(&index.name, "/documents/search")).query(query);
            return match found(self.request(request).send().await)? {
                Some(response) => Ok(Some(response.json()?)),
                None => Ok(None),
            };
        }
        let request =
            client::post(self.url("/multi_search")).json(json!({ "searches": [searched(index, parameters)] }));
        let mut answer: Json = successful(self.request(request).send().await)?.json()?;
        result(index, answer["results"][0].take())
    }
}

/// Each hit of a semantic search's `result`, as its key and its similarity to the terms: 1 minus
/// its cosine distance.
fn similarities(result: &Json) -> Vec<(Json, f64)> {
    result["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hit| {
            (
                hit["document"]["id"].clone(),
                1.0 - hit["vector_distance"].as_f64().unwrap_or(1.0),
            )
        })
        .collect()
}

/// One search of a `multi_search` of the collection, with each parameter as text, as a query
/// string sends it.
fn searched(index: &Index, parameters: Map<String, Json>) -> Json {
    let mut one: Map<String, Json> = parameters
        .into_iter()
        .map(|(name, value)| match value {
            Json::String(value) => (name, Json::String(value)),
            value => (name, Json::String(value.to_string())),
        })
        .collect();
    one.insert("collection".into(), json!(index.name));
    Json::Object(one)
}

/// One result of a `multi_search`, or `None` when the collection is missing.
fn result(index: &Index, result: Json) -> Result<Option<Json>> {
    match (&result["error"], result["code"].as_u64()) {
        (Json::Null, _) if result.is_object() => Ok(Some(result)),
        (_, Some(404)) => Ok(None),
        (error, code) => Err(crate::error::fail(format!(
            "Typesense answered a search of collection `{}` with HTTP {}: {}",
            index.name,
            code.unwrap_or_default(),
            error.as_str().unwrap_or("no search result")
        ))),
    }
}

/// The `id`s of a search result's hits.
fn ids(result: &Json) -> Vec<Json> {
    result["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hit| hit["document"]["id"].clone())
        .collect()
}

/// The parameters of a text search: the terms, the text fields with their weights, the filters,
/// and the orders. A key marked `#[search]` matches through its text copy, whole and without
/// typos, so `4` doesn't find `42`, and only when the whole terms are the key, as on the
/// `database` engine, so `3 compiler` doesn't find row 3 by its key.
fn text_parameters(index: &Index, search: &Search) -> Result<Map<String, Json>> {
    let fields = queried(index);
    if fields.is_empty() && searched_key(index).is_none() {
        return Err(super::no_text_fields("Typesense", index));
    }
    // A text key matches as text does. An index whose only text is the key still queries the key,
    // as `query_by` can't be empty...
    let key = searched_key(index).filter(|key| {
        key.kind == Kind::Text || fields.is_empty() || super::searched_key_value(index, search.terms.trim()).is_some()
    });
    let mut parameters = Map::new();
    parameters.insert("q".into(), json!(search.terms));
    let mut names: Vec<&str> = fields.iter().map(|field| field.name).collect();
    let mut weights: Vec<u32> = fields.iter().map(|field| field.weight).collect();
    if let Some(key) = key {
        names.push(KEY_FIELD);
        weights.push(key.weight);
        let each = |text: &str, key: &str| {
            let mut values = vec![text; fields.len()];
            values.push(key);
            values.join(",")
        };
        parameters.insert("prefix".into(), json!(each("true", "false")));
        parameters.insert("num_typos".into(), json!(each("2", "0")));
    }
    parameters.insert("query_by".into(), json!(names.join(",")));
    if weights.iter().any(|weight| *weight != 1) {
        let weights: Vec<String> = weights.iter().map(ToString::to_string).collect();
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
                "Typesense can't order a search of `{}` by its key, because it keeps the key as each document's \
                 text `id`, which it can't sort by; mark another field `#[search(sort)]`, such as a timestamp, and \
                 order by it",
                index.model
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

    Ok(parameters)
}

/// Merge the search's options into a request's parameters, joining a `filter_by` option with
/// Laravel's. A `query_by` option chooses other fields, so Laravel's parameters for each of its
/// own fields go, unless the options set them too.
fn options(parameters: &mut Map<String, Json>, search: &Search) {
    if search.options.contains_key("query_by") {
        for name in PER_FIELD {
            if !search.options.contains_key(name) {
                parameters.remove(name);
            }
        }
    }
    let text = |value: Json| match value {
        Json::String(text) => text,
        other => other.to_string(),
    };
    merge(parameters, search, "filter_by", |laravel, option| {
        json!(format!("({}) && ({})", text(laravel), text(option)))
    });
}

/// The text fields that a search queries: the text fields other than the key and `id`, highest
/// weight first.
fn queried(index: &Index) -> Vec<&Field> {
    text_fields(index)
        .into_iter()
        .filter(|field| field.name != "id" && field.name != index.key)
        .collect()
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

/// A document with the key as its text `id`. The embedding field is optional, and Typesense
/// rejects a `null` vector, so a row without an embedding leaves it out.
fn document(index: &Index, document: &Document) -> Json {
    let mut object = document.fields.clone();
    if let Some((field, _)) = index.embedding()
        && object.get(field.name).is_some_and(Json::is_null)
    {
        object.remove(field.name);
    }
    object.remove("id");
    object.insert("id".to_owned(), Json::String(key_text(&document.key)));
    if searched_key(index).is_some() {
        object.insert(KEY_FIELD.to_owned(), Json::String(key_text(&document.key)));
    }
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
            let symbol = match operator {
                Operator::Eq => ":=",
                Operator::Ne => ":!=",
                _ if field == index.key => return Err(key_compared()),
                _ if is_text(index, field) => return Err(text_range(field)),
                Operator::Lt => ":<",
                Operator::Le => ":<=",
                Operator::Gt => ":>",
                Operator::Ge => ":>=",
            };
            let expression = format!("{}{symbol}{}", name(field), value(field, compared)?);
            if *operator == Operator::Ne {
                guarded(index, field, expression)?
            } else {
                expression
            }
        }
        Filter::In(field, values) => format!("{}:=[{}]", name(field), list(field, values)?),
        Filter::Not(inner) => match inner.as_ref() {
            Filter::In(field, values) => {
                guarded(index, field, format!("{}:!=[{}]", name(field), list(field, values)?))?
            }
            Filter::Null(field) => return Err(no_null(field)),
            _ => unreachable!("`without_not` leaves `Not` only on `In` and `Null`"),
        },
        Filter::Null(field) => return Err(no_null(field)),
        Filter::Between(field, _, _) if field == index.key => return Err(key_compared()),
        Filter::Between(field, _, _) if is_text(index, field) => return Err(text_range(field)),
        Filter::Between(field, low, high) => {
            format!("{}:[{}..{}]", name(field), value(field, low)?, value(field, high)?)
        }
    })
}

/// `expression`, a `!=` of `field`, which Typesense also matches when the field has no value,
/// with a range that only a value meets, as SQL compares. Typesense has no range of text, so a
/// `!=` of optional text fails.
fn guarded(index: &Index, field: &str, expression: String) -> Result<String> {
    let Some(kind) = index
        .field(field)
        .filter(|field| field.optional)
        .map(|field| field.kind)
    else {
        return Ok(expression);
    };
    let range = match kind {
        Kind::Integer | Kind::Timestamp | Kind::Date => format!("{field}:>={}", i64::MIN),
        // The least `float`, which Typesense stores in 32 bits...
        Kind::Float => format!("{field}:>=-3.4028234e38"),
        Kind::Bool => format!("{field}:=[true,false]"),
        Kind::Text | Kind::Id | Kind::Vector { .. } => {
            return Err(crate::error::fail(format!(
                "Typesense matches `!=` and `is_not_in` of `{field}` on documents without a value, and can't tell \
                 them apart for text, but a search follows SQL and leaves them out; filter `{field}` with `eq` or \
                 `is_in`, or make `{field}` a required field"
            )));
        }
    };

    Ok(format!("({expression} && {range})"))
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

/// Whether `field` holds text, which Typesense can't compare with a range.
fn is_text(index: &Index, field: &str) -> bool {
    index
        .field(field)
        .is_some_and(|field| matches!(field.kind, Kind::Text | Kind::Id))
}

/// The error of a range of text, which Typesense answers with no documents rather than an error.
fn text_range(field: &str) -> crate::Error {
    crate::error::fail(format!(
        "Typesense can't compare the text of `{field}` with `lt`, `le`, `gt`, `ge`, or `between`; filter `{field}` \
         with `eq` or `is_in`, or search with another engine"
    ))
}

fn no_null(field: &str) -> crate::Error {
    crate::error::fail(format!(
        "Typesense can't filter on whether `{field}` has a value; filter on a field that holds `true` or `false` \
         instead"
    ))
}
