use bytes::Bytes;
use http::Method;
use http::header::{self, HeaderMap};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use url::Url;

/// A request as it was sent: its final URL, headers, body and files. Fakes receive it, and
/// record it for assertions.
#[derive(Debug, Clone)]
pub struct Request {
    pub(super) method: Method,
    pub(super) url: Url,
    pub(super) headers: HeaderMap,
    pub(super) body: Bytes,
    /// A multipart form's text fields.
    pub(super) fields: Vec<(String, String)>,
    pub(super) files: Vec<SentFile>,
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

    /// The raw body: empty when there was none, and for a multipart form, whose fields are in
    /// [`data`](Self::data) and files in [`files`](Self::files).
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

    /// The JSON or form body's data, including a multipart form's text fields, for quick checks
    /// in assertions: `Null` when there's none.
    ///
    /// ```
    /// # fn check(request: &laravel::http::client::Request) -> bool {
    /// request.data()["name"] == "Taylor"
    /// # }
    /// ```
    pub fn data(&self) -> Value {
        if self.is_multipart() {
            let fields: Map<String, Value> = self
                .fields
                .iter()
                .map(|(name, value)| (name.clone(), Value::String(value.clone())))
                .collect();

            return Value::Object(fields);
        }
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

    /// The files attached to a multipart form, in order.
    pub fn files(&self) -> &[SentFile] {
        &self.files
    }

    /// Whether a file was attached under this field name, with this file name.
    pub fn has_file(&self, name: &str, file_name: &str) -> bool {
        self.files
            .iter()
            .any(|file| file.name == name && file.file_name == file_name)
    }

    fn is_multipart(&self) -> bool {
        self.header(header::CONTENT_TYPE.as_str())
            .is_some_and(|content_type| content_type.starts_with("multipart/form-data"))
    }

    fn is_form(&self) -> bool {
        self.header(header::CONTENT_TYPE.as_str())
            .is_some_and(|content_type| content_type.starts_with("application/x-www-form-urlencoded"))
    }
}

/// A file attached to a sent request, with its contents, for assertions.
#[derive(Debug, Clone)]
pub struct SentFile {
    pub(super) name: String,
    pub(super) file_name: String,
    pub(super) content_type: String,
    pub(super) contents: Bytes,
}

impl SentFile {
    /// The form field it was attached under.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The file name sent with it.
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// Its content type: the one given, or one guessed from its file name.
    pub fn content_type(&self) -> &str {
        &self.content_type
    }

    /// Its contents.
    pub fn contents(&self) -> &[u8] {
        &self.contents
    }
}
