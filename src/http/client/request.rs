use bytes::Bytes;
use http::Method;
use http::header::{self, HeaderMap};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use url::Url;

/// A request as it was sent: its final URL, headers and body. Fakes receive it, and record it
/// for assertions.
#[derive(Debug, Clone)]
pub struct Request {
    pub(super) method: Method,
    pub(super) url: Url,
    pub(super) headers: HeaderMap,
    pub(super) body: Bytes,
}

impl Request {
    /// The request's method.
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// The full URL, with the base URL and query parameters applied.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// A header's value, if it was sent and is text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// Whether the header was sent with exactly this value.
    pub fn has_header(&self, name: &str, value: &str) -> bool {
        self.headers.get_all(name).iter().any(|sent| sent == value)
    }

    /// Every header, including the client's `User-Agent`.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The raw body, empty when there was none.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The body decoded as JSON.
    ///
    /// # Errors
    ///
    /// Fails when the body isn't JSON of this type.
    pub fn json<T: DeserializeOwned>(&self) -> serde_json::Result<T> {
        serde_json::from_slice(&self.body)
    }

    /// The JSON or form body's data, for quick checks in assertions: `Null` when there's none.
    ///
    /// ```
    /// # fn check(request: &laravel::http::client::Request) -> bool {
    /// request.data()["name"] == "Taylor"
    /// # }
    /// ```
    pub fn data(&self) -> Value {
        if self.is_form() {
            let fields: Vec<(String, String)> = serde_urlencoded::from_bytes(&self.body).unwrap_or_default();
            let fields: Map<String, Value> = fields
                .into_iter()
                .map(|(name, value)| (name, Value::String(value)))
                .collect();

            return Value::Object(fields);
        }

        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn is_form(&self) -> bool {
        self.header(header::CONTENT_TYPE.as_str())
            .is_some_and(|content_type| content_type.starts_with("application/x-www-form-urlencoded"))
    }
}
