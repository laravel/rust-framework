//! An index in memory, which `search::fake()` installs for tests.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value as Json;

use super::Searchable;
use super::config::Search as Settings;
use super::engine::{Engine, Hits, Ranking, Search, SyncedIndex};
use super::filter::{Filter, Operator};
use super::index::{Document, Index, Kind, Text, json_vector, key_json};
use super::semantic::{cosine, fuse, no_embedding_field};
use crate::Result;
use crate::context::{Context, Internals as _};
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
}

impl Engine for Recording {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> Result<()> {
        let mut indexes = self.lock();
        let stored = indexes.entry(index.name.clone()).or_default();
        for document in documents {
            stored.insert(document.key.to_string(), document.clone());
        }
        Ok(())
    }

    async fn delete(&self, index: &Index, keys: &[Json]) -> Result<()> {
        if let Some(stored) = self.lock().get_mut(&index.name) {
            for key in keys {
                stored.remove(&key.to_string());
            }
        }
        Ok(())
    }

    /// The documents that match `search`, in its order, with the newest keys first otherwise. A
    /// semantic search ranks the documents by their embedding's cosine similarity to the terms',
    /// and a hybrid search fuses that ranking with the text ranking.
    async fn search(&self, index: &Index, search: &Search) -> Result<Hits> {
        let indexes = self.lock();
        let documents: Vec<&Document> = indexes
            .get(&index.name)
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|document| {
                search
                    .filter
                    .as_ref()
                    .is_none_or(|filter| holds(index, document, &filter.clone().without_not()))
            })
            .collect();
        let vector = match &search.ranking {
            Ranking::Semantic { vector, .. } | Ranking::Hybrid { vector, .. } => match vector {
                Some(vector) => Some(vector),
                None => return Err(no_embedding_field("semantic or hybrid search", index.model)),
            },
            _ => None,
        };
        let keys: Vec<Json> = match (&search.ranking, vector) {
            (Ranking::Semantic { min_similarity, .. }, Some(vector)) => {
                similar(index, &documents, vector, *min_similarity)
            }
            (
                Ranking::Hybrid {
                    min_similarity,
                    text_weight,
                    semantic_weight,
                    ..
                },
                Some(vector),
            ) => {
                let text = matching(index, &documents, search);
                let meaning = similar(index, &documents, vector, *min_similarity);
                return Ok(fuse(
                    &[(&text, *text_weight), (&meaning, *semantic_weight)],
                    super::engines::searched_key_value(index, search.terms.trim()).as_ref(),
                    search.offset,
                    search.limit,
                ));
            }
            _ => matching(index, &documents, search),
        };

        let total = keys.len() as u64;
        let offset = usize::try_from(search.offset).unwrap_or(usize::MAX);
        let limit = search
            .limit
            .map_or(usize::MAX, |limit| usize::try_from(limit).unwrap_or(usize::MAX));

        Ok(Hits::new(keys.into_iter().skip(offset).take(limit).collect(), total))
    }

    async fn flush(&self, index: &Index) -> Result<bool> {
        Ok(self.lock().remove(&index.name).is_some())
    }

    async fn sync_index(&self, _index: &Index) -> Result<SyncedIndex> {
        Ok(SyncedIndex::UpToDate)
    }

    async fn delete_index(&self, name: &str) -> Result<bool> {
        Ok(self.lock().remove(name).is_some())
    }
}

/// The keys of the documents whose text matches the terms, in the search's order, with the
/// newest keys first otherwise.
fn matching(index: &Index, documents: &[&Document], search: &Search) -> Vec<Json> {
    let terms = search.terms.trim().to_lowercase();
    let mut found: Vec<&Document> = documents
        .iter()
        .copied()
        .filter(|document| matches_terms(index, document, &terms))
        .collect();
    found.sort_by(|a, b| {
        search
            .sort
            .iter()
            .map(|sort| {
                let ordering = compare(&value(index, a, &sort.field), &value(index, b, &sort.field));
                if sort.descending { ordering.reverse() } else { ordering }
            })
            .chain([compare(&b.key, &a.key)])
            .find(|ordering| ordering.is_ne())
            .unwrap_or(Ordering::Equal)
    });

    found.into_iter().map(|document| document.key.clone()).collect()
}

/// The keys of the documents whose embedding's cosine similarity to `vector` is at least
/// `min_similarity`, most similar first, then the newest keys.
fn similar(index: &Index, documents: &[&Document], vector: &[f32], min_similarity: f64) -> Vec<Json> {
    let Some((field, _)) = index.embedding() else {
        return Vec::new();
    };
    let mut found: Vec<(f64, &Document)> = documents
        .iter()
        .filter_map(|document| {
            let embedding = json_vector(document.fields.get(field.name)?)?;
            let similarity = cosine(&embedding, vector);
            (similarity >= min_similarity).then_some((similarity, *document))
        })
        .collect();
    found.sort_by(|(a_similarity, a), (b_similarity, b)| {
        b_similarity
            .partial_cmp(a_similarity)
            .unwrap_or(Ordering::Equal)
            .then_with(|| compare(&b.key, &a.key))
    });

    found.into_iter().map(|(_, document)| document.key.clone()).collect()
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
            Text::Prefix => value.starts_with(terms),
            Text::Contains | Text::FullText => value.contains(terms),
        }
    })
}

/// Whether the document meets `filter`, whose `Not`s are pushed down. A comparison with a
/// missing value doesn't hold, even negated, as in SQL.
fn holds(index: &Index, document: &Document, filter: &Filter) -> bool {
    match filter {
        Filter::All(filters) => filters.iter().all(|inner| holds(index, document, inner)),
        Filter::Any(filters) => filters.iter().any(|inner| holds(index, document, inner)),
        Filter::Not(inner) => match inner.as_ref() {
            Filter::In(field, _) | Filter::Null(field) => {
                !value(index, document, field).is_null() && !holds(index, document, inner)
            }
            inner => !holds(index, document, inner),
        },
        Filter::Compare(field, operator, right) => {
            let left = value(index, document, field);
            if left.is_null() || right.is_null() {
                return false;
            }
            let ordering = compare(&left, right);
            match operator {
                Operator::Eq => ordering.is_eq(),
                Operator::Ne => ordering.is_ne(),
                Operator::Lt => ordering.is_lt(),
                Operator::Le => ordering.is_le(),
                Operator::Gt => ordering.is_gt(),
                Operator::Ge => ordering.is_ge(),
            }
        }
        Filter::In(field, values) => {
            let value = value(index, document, field);
            !value.is_null() && values.iter().any(|item| compare(&value, item).is_eq())
        }
        Filter::Null(field) => value(index, document, field).is_null(),
        Filter::Between(field, low, high) => {
            let value = value(index, document, field);
            !value.is_null() && compare(&value, low).is_ge() && compare(&value, high).is_le()
        }
    }
}

fn value(index: &Index, document: &Document, field: &str) -> Json {
    document.get(index.key, field).cloned().unwrap_or(Json::Null)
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
