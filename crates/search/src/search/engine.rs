//! What answers searches and holds documents.
//!
//! The `database` engine has no index of its own: a search is a model query, and there's nothing
//! to sync. The fake keeps documents in memory. An engine that stores documents, such as
//! Meilisearch, becomes another [`Target`] and another way to answer a [`Request`].

use std::sync::Arc;

use serde_json::Value as Json;

use super::fake::Recording;
use super::index::{Document, Index};
use crate::db::{Condition, Order};

/// What a search asks an engine: the terms, the filters, the orders, and a window of results.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub(crate) terms: String,
    pub(crate) filters: Vec<Condition>,
    pub(crate) orders: Vec<Order>,
    pub(crate) offset: u64,
    pub(crate) limit: Option<u64>,
}

impl Request {
    pub(crate) fn window(&self, offset: u64, limit: u64) -> Self {
        Self {
            offset,
            limit: Some(limit),
            ..self.clone()
        }
    }
}

/// The keys an engine found, in its order, and how many documents match in all.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Hits {
    pub(crate) keys: Vec<Json>,
    pub(crate) total: u64,
}

/// Where syncing writes documents, or nothing when the engine searches the table itself.
pub(crate) enum Target {
    Fake(Arc<Recording>),
}

impl Target {
    /// The current application's target, or `None` on the `database` engine without a fake.
    pub(crate) fn current() -> Option<Self> {
        super::fake::active().map(Self::Fake)
    }

    pub(crate) fn upsert(&self, index: &Index, documents: Vec<Document>) {
        match self {
            Self::Fake(recording) => recording.upsert(index, documents),
        }
    }

    pub(crate) fn delete(&self, index: &Index, keys: &[Json]) {
        match self {
            Self::Fake(recording) => recording.delete(index, keys),
        }
    }

    pub(crate) fn flush(&self, index: &Index) {
        match self {
            Self::Fake(recording) => recording.flush(index),
        }
    }
}

/// The `database` engine, which runs a search as a query of the model's table.
pub(crate) mod database {
    use crate::Result;
    use crate::db::{self, Builder, BuilderInternals as _, Condition, Driver, ExprInternals as _, col};

    use super::super::Searchable;
    use super::super::index::{Index, Kind, Text};
    use super::Request;

    /// The query that answers `request`: `base` with the text conditions, the filters, and the
    /// orders. Without an order, the rows whose full-text fields match best come first on
    /// PostgreSQL, MySQL, and MariaDB, then the newest keys.
    pub(crate) fn query<M: Searchable>(base: Builder<M>, index: &Index, request: &Request) -> Result<Builder<M>> {
        let driver = base.driver()?;
        let column = |name: &str| col(format!("{}.{name}", M::META.table));
        let terms = request.terms.trim();
        let mut matches: Vec<Condition> = Vec::new();
        let mut full_text = Vec::new();
        for field in index.fields {
            let Some(text) = field.text else {
                continue;
            };
            if field.name == index.key && field.kind != Kind::Text {
                if let Some(key) = parse_key::<M>(terms, field.kind) {
                    matches.push(column(field.name).eq(key));
                }
                continue;
            }
            match text {
                Text::FullText if driver != Driver::Sqlite => full_text.push(column(field.name)),
                Text::Contains | Text::FullText => matches.push(column(field.name).like_text("%", terms, "%")),
                Text::Prefix => matches.push(column(field.name).like_text("", terms, "%")),
            }
        }
        let relevance = (!full_text.is_empty()).then(|| db::search(full_text, terms));
        matches.extend(relevance.clone().map(Condition::from));
        if matches.is_empty() {
            return Err(crate::error::fail(format!(
                "`{}` has no field that a search matches as text; mark one with `#[search]`, \
                 `#[search(prefix)]`, or `#[search(full_text)]`",
                M::META.name
            )));
        }

        let mut query = base.filter(db::any(matches));
        for filter in &request.filters {
            query = query.filter(filter.clone());
        }
        for order in &request.orders {
            query = query.order_by(order.clone());
        }
        // SQLite has no full-text fields here, so `relevance` is `None` there.
        if request.orders.is_empty()
            && let Some(relevance) = relevance
        {
            query = query.order_by(relevance);
        }
        query = query.order_by(M::META.key.expr().desc());
        if let Some(limit) = request.limit {
            query = query.offset(request.offset).limit(limit);
        }

        Ok(query)
    }

    /// The key that `terms` names, when they're the digits of an integer key or the text of a
    /// UUID or ULID key.
    fn parse_key<M: Searchable>(terms: &str, kind: Kind) -> Option<M::Key> {
        let value = match kind {
            Kind::Integer if !terms.is_empty() && terms.bytes().all(|byte| byte.is_ascii_digit()) => {
                serde_json::Value::Number(terms.parse::<u64>().ok()?.into())
            }
            Kind::Id => serde_json::Value::String(terms.to_owned()),
            _ => return None,
        };

        serde_json::from_value(value).ok()
    }
}
