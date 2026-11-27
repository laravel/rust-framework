//! An index in memory, which `search::fake()` installs for tests.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value as Json;

use super::Searchable;
use super::config::Search as Settings;
use super::engine::{Hits, Request};
use super::index::{Document, Index, Kind, json, key_json};
use crate::context::{Context, Internals as _};
use crate::db::{
    Condition, ConditionInternals as _, ConditionView, Direction, ExprInternals as _, ExprView, ListView, Operator,
    OrderInternals as _,
};
use crate::testing::fake_stack::{FakeGuard, FakeStack};

/// The application's active search fakes, most recent last.
#[derive(Debug, Default)]
pub struct Fakes(FakeStack<Recording>);

/// The documents of one fake, by index name and then by key.
#[derive(Default)]
pub struct Recording {
    indexes: Mutex<HashMap<String, BTreeMap<String, Document>>>,
}

impl fmt::Debug for Recording {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Recording").finish_non_exhaustive()
    }
}

/// The current application's most recent fake, if any.
pub(crate) fn active() -> Option<Arc<Recording>> {
    Context::current()?.part::<Fakes>().0.active()
}

/// Keep search documents in memory instead of in the engine, and answer searches from them.
///
/// Keep the returned handle alive while you exercise the application. Dropping it removes the
/// fake. Syncing writes to the fake on every engine, including `database`, so a test can check
/// what a write sent to the index. A search answers from the fake, matching the terms against the
/// text fields without case, and applying the filters and orders.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn fake() -> SearchFake {
    let context = Context::expect("laravel::search::fake()");

    SearchFake {
        recording: context.part::<Fakes>().0.push(),
        prefix: context
            .config()
            .get::<Settings>()
            .map(|settings| settings.prefix.clone())
            .unwrap_or_default(),
    }
}

/// An active search fake, with assertions about the documents it holds.
#[must_use = "bind the search fake to a name, as in `let index = search::fake();`, because dropping it removes the fake"]
pub struct SearchFake {
    recording: FakeGuard<Recording>,
    /// The application's `SEARCH_PREFIX`, so the assertions find the index outside its context.
    prefix: String,
}

impl fmt::Debug for SearchFake {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("SearchFake").finish_non_exhaustive()
    }
}

impl SearchFake {
    /// Assert that the index holds `model`'s document, by its key.
    ///
    /// # Panics
    ///
    /// Panics when the index doesn't hold the document.
    #[track_caller]
    pub fn assert_indexed<M: Searchable>(&self, model: &M) {
        let (index, key) = self.locate(model);
        assert!(
            self.recording
                .lock()
                .get(&index)
                .is_some_and(|documents| documents.contains_key(&key)),
            "expected `{}` {key} in the `{index}` index, but it isn't there",
            M::META.name,
        );
    }

    /// Assert that the index doesn't hold `model`'s document.
    ///
    /// # Panics
    ///
    /// Panics when the index holds the document.
    #[track_caller]
    pub fn assert_not_indexed<M: Searchable>(&self, model: &M) {
        let (index, key) = self.locate(model);
        assert!(
            !self
                .recording
                .lock()
                .get(&index)
                .is_some_and(|documents| documents.contains_key(&key)),
            "expected `{}` {key} not to be in the `{index}` index, but it is",
            M::META.name,
        );
    }

    /// Assert that the index of `M` holds no documents.
    ///
    /// # Panics
    ///
    /// Panics when the index holds a document.
    #[track_caller]
    pub fn assert_nothing_indexed<M: Searchable>(&self) {
        let documents = self.documents::<M>();
        assert!(
            documents.is_empty(),
            "expected the `{}` index to be empty, but it holds {} documents: {documents:?}",
            self.index::<M>(),
            documents.len()
        );
    }

    /// The documents that the index of `M` holds, in key order, each as the key and the marked
    /// fields under their column names. Times are Unix seconds.
    #[must_use]
    pub fn documents<M: Searchable>(&self) -> Vec<Json> {
        self.recording
            .lock()
            .get(&self.index::<M>())
            .into_iter()
            .flat_map(BTreeMap::values)
            .map(|document| {
                let mut object = serde_json::Map::new();
                object.insert(M::META.key.name().to_owned(), document.key.clone());
                object.extend(document.fields.clone());
                Json::Object(object)
            })
            .collect()
    }

    #[track_caller]
    fn locate<M: Searchable>(&self, model: &M) -> (String, String) {
        let key = key_json::<M>(M::META.key.get(model)).expect("a model key serializes as JSON");
        (self.index::<M>(), key.to_string())
    }

    /// The name of `M`'s index, with the prefix of the application that installed the fake.
    fn index<M: Searchable>(&self) -> String {
        format!("{}{}", self.prefix, M::__INDEX)
    }
}

impl Recording {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, BTreeMap<String, Document>>> {
        self.indexes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn upsert(&self, index: &Index, documents: Vec<Document>) {
        let mut indexes = self.lock();
        let stored = indexes.entry(index.name.clone()).or_default();
        for document in documents {
            stored.insert(document.key.to_string(), document);
        }
    }

    pub(crate) fn delete(&self, index: &Index, keys: &[Json]) {
        if let Some(stored) = self.lock().get_mut(&index.name) {
            for key in keys {
                stored.remove(&key.to_string());
            }
        }
    }

    pub(crate) fn flush(&self, index: &Index) {
        self.lock().remove(&index.name);
    }

    /// The documents that match `request`, in its order, with the newest keys first otherwise.
    pub(crate) fn search(&self, index: &Index, request: &Request) -> Hits {
        let terms = request.terms.trim().to_lowercase();
        let indexes = self.lock();
        let mut found: Vec<&Document> = indexes
            .get(&index.name)
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|document| matches_terms(index, document, &terms))
            .filter(|document| request.filters.iter().all(|filter| holds(index, document, filter)))
            .collect();
        found.sort_by(|a, b| {
            request
                .orders
                .iter()
                .map(|order| {
                    let (expr, direction) = order.view();
                    let ordering = compare(&value(index, a, &expr), &value(index, b, &expr));
                    if direction == Direction::Desc {
                        ordering.reverse()
                    } else {
                        ordering
                    }
                })
                .chain([compare(&b.key, &a.key)])
                .find(|ordering| ordering.is_ne())
                .unwrap_or(Ordering::Equal)
        });

        let total = found.len() as u64;
        let offset = usize::try_from(request.offset).unwrap_or(usize::MAX);
        let limit = request
            .limit
            .map_or(usize::MAX, |limit| usize::try_from(limit).unwrap_or(usize::MAX));
        let keys = found
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|document| document.key.clone())
            .collect();

        Hits { keys, total }
    }
}

/// Whether one of the document's text fields contains the terms, ignoring case. A `prefix` field
/// must start with them, and a key that isn't text must equal them.
fn matches_terms(index: &Index, document: &Document, terms: &str) -> bool {
    index.fields.iter().any(|field| {
        let Some(text) = field.text else {
            return false;
        };
        let Some(value) = document.get(index.key, field.name) else {
            return false;
        };
        if field.name == index.key && field.kind != Kind::Text {
            return match value {
                Json::String(key) => key.eq_ignore_ascii_case(terms),
                Json::Number(key) => terms.parse::<serde_json::Number>().is_ok_and(|terms| &terms == key),
                _ => false,
            };
        }
        let Json::String(value) = value else {
            return false;
        };
        let value = value.to_lowercase();
        match text {
            super::index::Text::Prefix => value.starts_with(terms),
            super::index::Text::Contains | super::index::Text::FullText => value.contains(terms),
        }
    })
}

/// Whether the document meets `condition`, which the search's rules already checked. A comparison
/// with NULL doesn't hold, as in SQL.
fn holds(index: &Index, document: &Document, condition: &Condition) -> bool {
    match condition.view() {
        ConditionView::All(conditions) => conditions.iter().all(|inner| holds(index, document, inner)),
        ConditionView::Any(conditions) => conditions.iter().any(|inner| holds(index, document, inner)),
        ConditionView::Not(inner) => !holds(index, document, inner),
        ConditionView::Compare(left, operator, right) => {
            let (left, right) = (value(index, document, &left), value(index, document, &right));
            if left.is_null() || right.is_null() {
                return false;
            }
            let ordering = compare(&left, &right);
            match operator {
                Operator::Eq => ordering.is_eq(),
                Operator::Ne => ordering.is_ne(),
                Operator::Lt => ordering.is_lt(),
                Operator::Le => ordering.is_le(),
                Operator::Gt => ordering.is_gt(),
                Operator::Ge => ordering.is_ge(),
            }
        }
        ConditionView::In(expr, ListView::Items(items)) => {
            let value = value(index, document, &expr);
            !value.is_null()
                && items
                    .iter()
                    .any(|item| compare(&value, &self::value(index, document, &item.view())).is_eq())
        }
        ConditionView::Null(expr) => value(index, document, &expr).is_null(),
        ConditionView::Between(expr, low, high) => {
            let value = value(index, document, &expr);
            !value.is_null()
                && compare(&value, &self::value(index, document, &low)).is_ge()
                && compare(&value, &self::value(index, document, &high)).is_le()
        }
        ConditionView::In(_, ListView::Subquery) | ConditionView::Sql(_) => false,
    }
}

fn value(index: &Index, document: &Document, expr: &ExprView<'_>) -> Json {
    match expr {
        ExprView::Column(column) => document.get(index.key, column.name).cloned().unwrap_or(Json::Null),
        ExprView::Value(value) => json(value),
        ExprView::Sql(_) => Json::Null,
    }
}

/// Order JSON values as an index does: NULL first, then booleans, numbers, and text.
fn compare(a: &Json, b: &Json) -> Ordering {
    fn rank(value: &Json) -> u8 {
        match value {
            Json::Null => 0,
            Json::Bool(_) => 1,
            Json::Number(_) => 2,
            Json::String(_) => 3,
            Json::Array(_) | Json::Object(_) => 4,
        }
    }

    match (a, b) {
        (Json::Bool(a), Json::Bool(b)) => a.cmp(b),
        (Json::Number(a), Json::Number(b)) => match (a.as_i64(), b.as_i64()) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => a.as_f64().partial_cmp(&b.as_f64()).unwrap_or(Ordering::Equal),
        },
        (Json::String(a), Json::String(b)) => a.cmp(b),
        (a, b) => rank(a).cmp(&rank(b)),
    }
}
