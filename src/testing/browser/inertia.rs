//! Inertia in the browser: the page the client shows, and the visits it
//! makes, read from Inertia's own document events and the requests it sends.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::Page;
use crate::http::{IntoStatusCode, StatusCode};
use crate::inertia::AssertablePage;

impl Page {
    /// The Inertia page the client shows, once it has one and no visit is
    /// in flight, with the assertions HTTP tests use:
    ///
    /// ```no_run
    /// # use laravel::testing::browser::VisitsPages;
    /// # async fn test(app: laravel::Application) {
    /// let page = app.visit("/users");
    /// page.click("Next page");
    ///
    /// page.inertia().component("Users/Index").equals("users.current_page", 2);
    /// # }
    /// ```
    ///
    /// After a partial reload, it's the client's page with the reloaded
    /// props merged in. [`inertia_visit`](Page::inertia_visit) is the
    /// server's answer itself.
    ///
    /// # Panics
    ///
    /// Panics when the page doesn't start an Inertia app, or a visit stays in
    /// progress.
    #[track_caller]
    pub fn inertia(&self) -> AssertablePage {
        let page: Value = self.read("inertia", json!({}));
        AssertablePage::from_body(&page.to_string())
    }

    /// The Inertia request the last action, such as a click, made, and the
    /// server's answer, waiting for it. For an action that made several,
    /// it's the last: see [`inertia_visits`](Page::inertia_visits).
    ///
    /// ```no_run
    /// # use laravel::testing::browser::VisitsPages;
    /// # async fn test(app: laravel::Application) {
    /// let page = app.visit("/dashboard");
    /// page.press("Refresh stats");
    ///
    /// page.inertia_visit()
    ///     .assert_partial(&["stats"])
    ///     .page()
    ///     .has("stats")
    ///     .missing("users");
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the last action made no Inertia request.
    #[track_caller]
    pub fn inertia_visit(&self) -> InertiaVisit {
        let mut visits = self.inertia_visits();
        visits.pop().expect("the helper waits for a visit")
    }

    /// Every Inertia request the last action made, in order, such as a form
    /// post and a partial reload its page starts. A request the server
    /// redirected is one visit, with the server's final answer.
    ///
    /// # Panics
    ///
    /// Panics when the last action made no Inertia request.
    #[track_caller]
    pub fn inertia_visits(&self) -> Vec<InertiaVisit> {
        self.read("visits", json!({}))
    }
}

/// An Inertia request the browser made, and the server's answer: the
/// request's partial reload headers and the page the server sent, as
/// opposed to the page the client merged it into.
#[derive(Debug, Clone, Deserialize)]
pub struct InertiaVisit {
    method: String,
    url: String,
    #[serde(deserialize_with = "status_code")]
    status: StatusCode,
    /// The request's `X-Inertia-*` headers.
    request: Map<String, Value>,
    /// The response's headers.
    response: Map<String, Value>,
    page: Option<Value>,
}

impl InertiaVisit {
    /// The method of the request the page made, such as `POST` for a form,
    /// even when the server redirected it.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// The URL the server answered, after any redirects.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The response's status.
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The page the server sent.
    ///
    /// # Panics
    ///
    /// Panics when the server sent no page, such as for a `409` location visit.
    #[track_caller]
    pub fn page(&self) -> AssertablePage {
        match &self.page {
            Some(page) => AssertablePage::from_body(&page.to_string()),
            None => panic!("{} answered {} without an Inertia page", self.describe(), self.status),
        }
    }

    /// Assert the response's status code, as a number or a [`StatusCode`].
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails, or the number isn't a status code.
    #[track_caller]
    pub fn assert_status(&self, expected: impl IntoStatusCode) -> &Self {
        let expected = expected.into_status_code();
        assert!(
            self.status == expected,
            "expected {} to answer {expected}, but it answered {}",
            self.describe(),
            self.status
        );
        self
    }

    /// Assert the visit was a partial reload of only these props, as
    /// `router.reload({ only })` makes.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_partial(&self, only: &[&str]) -> &Self {
        self.assert_list("X-Inertia-Partial-Data", "a partial reload of only", only)
    }

    /// Assert the visit was a partial reload of every prop but these, as
    /// `router.reload({ except })` makes.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_partial_except(&self, except: &[&str]) -> &Self {
        self.assert_list("X-Inertia-Partial-Except", "a partial reload except", except)
    }

    /// Assert the visit asked to reset these props, rather than merge them.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_reset(&self, props: &[&str]) -> &Self {
        self.assert_list("X-Inertia-Reset", "a reset of", props)
    }

    /// Assert the visit's validation errors go in this error bag.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_error_bag(&self, bag: &str) -> &Self {
        let actual = self.request_header("x-inertia-error-bag");
        assert!(
            actual == Some(bag),
            "expected {} to use the error bag {bag:?}, but it used {}",
            self.describe(),
            actual.map_or_else(|| "none".to_owned(), |actual| format!("{actual:?}"))
        );
        self
    }

    /// Assert the server answered with a `409` and `X-Inertia-Location`,
    /// sending the browser to this URL with a full page load, as for an
    /// external redirect or new assets.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_location(&self, url: &str) -> &Self {
        let actual = self.response.get("x-inertia-location").and_then(Value::as_str);
        // A path matches the absolute URL the server sends.
        let base = url::Url::parse(&self.url).ok();
        let resolve = |url: &str| base.as_ref().and_then(|base| base.join(url).ok());
        assert!(
            self.status == StatusCode::CONFLICT && actual.is_some_and(|actual| resolve(actual) == resolve(url)),
            "expected {} to answer 409 with the location {url:?}, but it answered {} with {}",
            self.describe(),
            self.status,
            actual.map_or_else(|| "no location".to_owned(), |actual| format!("{actual:?}"))
        );
        self
    }

    #[track_caller]
    fn assert_list(&self, header: &str, expectation: &str, expected: &[&str]) -> &Self {
        let actual = self.request_header(&header.to_ascii_lowercase());
        let listed: Option<BTreeSet<&str>> = actual.map(|actual| {
            actual
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .collect()
        });
        assert!(
            listed == Some(expected.iter().copied().collect()),
            "expected {} to be {expectation} {expected:?}, but its `{header}` was {}",
            self.describe(),
            actual.map_or_else(|| "missing".to_owned(), |actual| format!("{actual:?}"))
        );
        self
    }

    fn request_header(&self, name: &str) -> Option<&str> {
        self.request.get(name).and_then(Value::as_str)
    }

    fn describe(&self) -> String {
        format!("{} {}", self.method, self.url)
    }
}

fn status_code<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<StatusCode, D::Error> {
    let status = u16::deserialize(deserializer)?;
    StatusCode::from_u16(status).map_err(serde::de::Error::custom)
}
