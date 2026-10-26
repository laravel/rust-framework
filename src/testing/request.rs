use std::future::{Future, IntoFuture};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::panic::Location;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;

use ::url::Url;
use axum::body::Body;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use http_body_util::BodyExt;
use serde::Serialize;
use serde_json::{Map, Value};
use tower::ServiceExt;

use super::TestResponse;
use crate::cookie::PlaintextCookies;
use crate::exceptions::{Handled, RecordReports};
use crate::foundation::{Application, RecordRoot};
use crate::http::client::Attachment;
use crate::http::client::attachment::Source;
use crate::session::{RecordSession, SavedSession, SessionSeed};
use crate::view::RenderedView;

#[track_caller]
fn parse_uri(uri: &str) -> http::Uri {
    let parsed = match uri.parse::<http::Uri>() {
        Ok(parsed) if parsed.scheme().is_some() || uri.starts_with('/') => Ok(parsed),
        _ => format!("/{uri}").parse::<http::Uri>(),
    };

    parsed.unwrap_or_else(|error| panic!("the test request URI `{uri}` is invalid: {error}"))
}

fn host(uri: &http::Uri, app_url: &str) -> HeaderValue {
    let host = match uri.authority() {
        Some(authority) => authority.as_str(),
        None => app_url
            .split_once("://")
            .map_or(app_url, |(_, rest)| rest)
            .split('/')
            .next()
            .filter(|host| !host.is_empty())
            .unwrap_or("localhost"),
    };

    HeaderValue::try_from(host).unwrap_or_else(|_| HeaderValue::from_static("localhost"))
}

/// A request to send to the application. Await it to get the response.
#[derive(Debug)]
#[must_use = "a test request does nothing unless awaited"]
pub struct TestRequest {
    application: Application,
    method: Method,
    uri: http::Uri,
    headers: HeaderMap,
    cookies: Vec<RequestCookie>,
    body: Bytes,
    attachments: Vec<(String, Attachment)>,
    session: Option<Map<String, Value>>,
    extensions: http::Extensions,
    ip: IpAddr,
    follow_redirects: bool,
    location: &'static Location<'static>,
}

impl TestRequest {
    #[track_caller]
    pub(super) fn new(application: Application, method: Method, uri: &str) -> Self {
        let uri = parse_uri(uri);
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, host(&uri, &application.config().app.url));
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));

        Self {
            application,
            method,
            uri,
            headers,
            cookies: Vec::new(),
            body: Bytes::new(),
            attachments: Vec::new(),
            session: None,
            extensions: http::Extensions::new(),
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            follow_redirects: false,
            location: Location::caller(),
        }
    }

    /// Add a header.
    ///
    /// # Panics
    ///
    /// Panics when the name or value isn't a valid header.
    #[track_caller]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        let name = HeaderName::try_from(name)
            .unwrap_or_else(|error| panic!("the test request header name `{name}` is invalid: {error}"));
        let value = HeaderValue::try_from(value)
            .unwrap_or_else(|error| panic!("the test request header `{name}` value `{value}` is invalid: {error}"));
        self.headers.insert(name, value);
        self
    }

    /// Send a cookie as plain text. The route reads the given value whether or
    /// not its middleware decrypts cookies, as the `web` group's
    /// [`EncryptCookies`](crate::cookie::EncryptCookies) does. The cookie
    /// replaces one of the same name, including one sent
    /// [`with_cookies_from`](Self::with_cookies_from) a response.
    ///
    /// ```no_run
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test(app: laravel::Application) {
    /// app.get("/").cookie("theme", "dark").await.assert_see("dark");
    /// # }
    /// ```
    pub fn cookie(mut self, name: &str, value: &str) -> Self {
        self.put_cookie(name, value, true);
        self
    }

    fn put_cookie(&mut self, name: &str, value: &str, plaintext: bool) {
        let cookie = RequestCookie {
            name: name.to_owned(),
            value: value.to_owned(),
            plaintext,
        };

        match self.cookies.iter_mut().find(|existing| existing.name == name) {
            Some(existing) => *existing = cookie,
            None => self.cookies.push(cookie),
        }
    }

    /// Send the cookies a previous response set, as a browser would receive
    /// them. The request doesn't send cookies the response removed, such as with
    /// [`Response::without_cookie`](crate::http::Response::without_cookie). It
    /// doesn't send cookies that expire on the application's clock after the
    /// response arrives either. After
    /// [`follow_redirects`](Self::follow_redirects), the request sends the
    /// cookies that every response along the redirects set, and later responses
    /// win. A [`cookie`](Self::cookie) of the same name takes precedence.
    pub fn with_cookies_from(mut self, response: &TestResponse) -> Self {
        for cookie in response.cookies_on_the_way() {
            let given = self
                .cookies
                .iter()
                .any(|own| own.plaintext && own.name == cookie.name());

            if !given {
                self.receive_cookie(response, &cookie);
            }
        }
        self
    }

    fn receive_cookie(&mut self, response: &TestResponse, cookie: &cookie::Cookie<'_>) {
        if response.has_expired(cookie) {
            self.cookies.retain(|existing| existing.name != cookie.name());
        } else {
            self.put_cookie(cookie.name(), cookie.value(), false);
        }
    }

    /// Send a JSON body, asking for a JSON response.
    ///
    /// # Panics
    ///
    /// Panics when the body can't be serialized as JSON.
    #[track_caller]
    pub fn json(mut self, body: impl Serialize) -> Self {
        self.body = serde_json::to_vec(&body)
            .expect("the JSON body should serialize")
            .into();
        self.headers
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        self.headers
            .insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        self
    }

    /// Send a form body.
    ///
    /// # Panics
    ///
    /// Panics when the body can't be serialized as a form.
    #[track_caller]
    pub fn form(mut self, body: impl Serialize) -> Self {
        self.body = serde_urlencoded::to_string(body)
            .expect("the form body should serialize")
            .into();
        self.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        self
    }

    /// Send a body exactly as given, such as a webhook's payload or input that
    /// isn't valid JSON. Set its `content-type` with [`header`](Self::header).
    /// If you call more than one of `body`, [`json`](Self::json), and
    /// [`form`](Self::form), the last call sets the body. Files can't be
    /// [attached](Self::attach) to a raw body.
    ///
    /// ```no_run
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test(app: laravel::Application) {
    /// app.post("/webhooks/stripe")
    ///     .header("content-type", "application/json")
    ///     .body(r#"{"type": "invoice.paid"}"#)
    ///     .await
    ///     .assert_ok();
    /// # }
    /// ```
    pub fn body(mut self, content: impl Into<Bytes>) -> Self {
        self.body = content.into();
        self
    }

    /// Start the request's session with these values, such as a user's cart.
    /// Keys may use dot notation. The route must start a
    /// session, as the `web` group does.
    ///
    /// ```no_run
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test(app: laravel::Application) {
    /// app.get("/checkout")
    ///     .with_session(serde_json::json!({ "cart": [1, 2] }))
    ///     .await
    ///     .assert_ok();
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the values aren't a map, or can't be serialized.
    #[track_caller]
    pub fn with_session(mut self, values: impl Serialize) -> Self {
        let Value::Object(values) = serde_json::to_value(values).expect("the session values should serialize") else {
            panic!("the session values should be a map, such as `json!({{ \"cart\": [1] }})`");
        };
        self.session.get_or_insert_with(Map::new).extend(values);
        self
    }

    /// Send the request as a logged-in user, for the guard that authenticates the user's type.
    /// The session isn't involved, and [`Authenticate::via`](crate::auth::Authenticate::via)
    /// doesn't run its guard. Followed redirects act as the user too, even after a handler logs
    /// them out.
    ///
    /// ```no_run
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test<U: laravel::auth::Authenticatable>(app: laravel::Application, user: U) {
    /// app.get("/dashboard").acting_as(&user).await.assert_ok();
    /// # }
    /// ```
    pub fn acting_as<U: crate::auth::Authenticatable>(mut self, user: &U) -> Self {
        self.extensions.insert(crate::auth::RequestUser(user.clone()));
        self
    }

    /// Send the request from an IP address other than `127.0.0.1`. Use a load
    /// balancer's address to test [`TrustProxies`](crate::http::middleware::TrustProxies),
    /// or a client's address to test `request.ip()`:
    ///
    /// ```no_run
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test(app: laravel::Application) {
    /// app.get("/")
    ///     .with_ip([10, 0, 0, 1])
    ///     .header("x-forwarded-for", "203.0.113.7")
    ///     .await
    ///     .assert_ok();
    /// # }
    /// ```
    pub fn with_ip(mut self, ip: impl Into<IpAddr>) -> Self {
        self.ip = ip.into();
        self
    }

    /// Upload a file, as a form with a file input named `name` does. The
    /// request is sent as `multipart/form-data`, along with any
    /// [`form`](TestRequest::form) fields. It can't have a [`json`](TestRequest::json)
    /// or raw [`body`](TestRequest::body). Unless the [`Attachment`] sets a content type, the request guesses it
    /// from the file name, as browsers do. A relative path resolves against the
    /// application's base path.
    ///
    /// ```no_run
    /// use laravel::http::client::Attachment;
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test(app: laravel::Application, png: Vec<u8>) {
    ///
    /// app.post("/avatar")
    ///     .attach("avatar", Attachment::from_data(png, "taylor.png"))
    ///     .form(&[("name", "Taylor")])
    ///     .await
    ///     .assert_ok();
    ///
    /// app.post("/avatar")
    ///     .attach("avatar", Attachment::from_path("tests/fixtures/taylor.png"))
    ///     .await
    ///     .assert_ok();
    /// # }
    /// ```
    pub fn attach(mut self, name: &str, attachment: impl Into<Attachment>) -> Self {
        self.attachments.push((name.to_owned(), attachment.into()));
        self
    }

    /// Follow the response's redirects, as a browser would, and return the
    /// response for the page they lead to, such as after a form is saved:
    ///
    /// ```no_run
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test(app: laravel::Application) {
    /// app.post("/posts")
    ///     .form([("title", "Hello")])
    ///     .follow_redirects()
    ///     .await
    ///     .assert_ok()
    ///     .assert_see("Post created!");
    /// # }
    /// ```
    ///
    /// The request follows each redirect with a `GET`, or with the same method
    /// and body for a `307` or `308`. It sends the cookies the responses set, so
    /// the session continues. The request doesn't follow a redirect to another
    /// scheme or host, and returns the redirect response instead.
    ///
    /// # Panics
    ///
    /// Panics after ten redirects, which is likely a redirect loop.
    pub fn follow_redirects(mut self) -> Self {
        self.follow_redirects = true;
        self
    }

    async fn multipart(&mut self) {
        const BOUNDARY: &str = "laravel-omega-test-boundary";

        let is_form = self
            .headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|content_type| content_type == "application/x-www-form-urlencoded");
        let fields: Vec<(String, String)> = if is_form {
            serde_urlencoded::from_bytes(&self.body).unwrap_or_default()
        } else {
            assert!(
                self.body.is_empty(),
                "files can't be attached to a JSON or raw body: give the other fields to `form` instead\n\nat {}",
                self.location
            );
            Vec::new()
        };

        let mut body = Vec::new();
        for (name, value) in fields {
            body.extend_from_slice(
                format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                    .as_bytes(),
            );
        }
        for (name, attachment) in std::mem::take(&mut self.attachments) {
            let (file_name, content_type) = (&attachment.file_name, attachment.content_type());
            let contents = match &attachment.source {
                Source::Data(contents) => contents.clone(),
                Source::Path(path) => {
                    let path = self.application.config().app.base_path.join(path);
                    match tokio::fs::read(&path).await {
                        Ok(contents) => Bytes::from(contents),
                        Err(error) => panic!(
                            "the attachment `{}` can't be read: {error}\n\nat {}",
                            path.display(),
                            self.location
                        ),
                    }
                }
            };
            body.extend_from_slice(
                format!(
                    "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\nContent-Type: {content_type}\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(&contents);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());

        self.body = body.into();
        self.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data; boundary=laravel-omega-test-boundary"),
        );
    }

    /// Send the request, booting the application first if needed.
    ///
    /// A response whose body fails part way, as an erroring stream does, fails
    /// the test unless the test asserts the failure with
    /// [`assert_body_failed`](TestResponse::assert_body_failed).
    ///
    /// # Panics
    ///
    /// Panics when the application fails to boot, an
    /// [attached](Self::attach) file can't be read or goes with a
    /// [`json`](Self::json) or raw [`body`](Self::body), or [`follow_redirects`](Self::follow_redirects)
    /// follows more than ten redirects.
    pub async fn send(mut self) -> TestResponse {
        if let Err(error) = self.application.boot().await {
            panic!("the application failed to boot: {error}\n\nat {}", self.location);
        }

        if !self.attachments.is_empty() {
            self.multipart().await;
        }

        let mut response = self.dispatch().await;
        let mut redirects = 0;

        while self.follow_redirects && self.follow(&response) {
            redirects += 1;
            if redirects > MAX_REDIRECTS {
                panic!(
                    "followed {MAX_REDIRECTS} redirects without arriving at a page, which is likely a redirect loop\n\n{}\n\nat {}",
                    response.summary(),
                    self.location
                );
            }

            let mut next = self.dispatch().await;
            let mut reported = std::mem::take(&mut response.reports);
            if let Some(handled) = response.handled.take().filter(|handled| handled.reported) {
                reported.insert(0, handled.error);
            }
            next.reports.splice(0..0, reported);
            next.earlier_cookies = response.cookies_on_the_way().collect();
            response = next;
        }

        response
    }

    async fn dispatch(&mut self) -> TestResponse {
        let mut headers = self.headers.clone();
        if !self.cookies.is_empty() {
            headers.insert(header::COOKIE, self.cookie_header());
        }
        if !self.body.is_empty() && !headers.contains_key(header::CONTENT_LENGTH) {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(self.body.len()));
        }

        let mut request = http::Request::builder()
            .method(self.method.clone())
            .uri(self.url(&headers))
            .body(Body::from(self.body.clone()))
            .expect("the request URI was parsed when the request was made");
        *request.headers_mut() = headers;
        let path = request
            .uri()
            .path_and_query()
            .map_or("/", http::uri::PathAndQuery::as_str)
            .to_owned();

        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::new(self.ip, 0)));
        request.extensions_mut().insert(RecordSession);
        let reports = RecordReports::default();
        request.extensions_mut().insert(reports.clone());
        let root = RecordRoot::default();
        request.extensions_mut().insert(root.clone());

        request.extensions_mut().extend(self.extensions.clone());
        if let Some(values) = self.session.take() {
            request.extensions_mut().insert(SessionSeed(values));
        }
        request.extensions_mut().insert(self.plaintext_cookies());

        let response = self
            .application
            .router()
            .clone()
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
        let (parts, body) = response.into_parts();
        let (body, failed_body) = read_body(body).await;

        TestResponse {
            root: root
                .0
                .get()
                .cloned()
                .expect("the kernel records each test request's root"),
            path,
            handled: parts.extensions.get::<Handled>().cloned(),
            // Read reports after reading the body because streaming may report errors...
            reports: std::mem::take(&mut *reports.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)),
            view: parts.extensions.get::<RenderedView>().cloned(),
            session: parts.extensions.get::<SavedSession>().map(|saved| saved.0.clone()),
            status: parts.status,
            headers: parts.headers,
            body,
            failed_body,
            asserted_failed_body: AtomicBool::new(false),
            earlier_cookies: Vec::new(),
            received_at: self.application.clock().now(),
            requested_at: self.location,
            application: self.application.clone(),
        }
    }

    fn url(&self, headers: &HeaderMap) -> http::Uri {
        let app_url = Url::parse(&self.application.config().app.url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"));
        let host = headers.get(header::HOST).and_then(|host| host.to_str().ok());

        match (app_url, host) {
            (Some(app_url), Some(host)) if self.uri.scheme().is_none() => {
                format!("{}://{host}{}", app_url.scheme(), self.uri)
                    .parse()
                    .unwrap_or_else(|_| self.uri.clone())
            }
            _ => self.uri.clone(),
        }
    }

    fn cookie_header(&self) -> HeaderValue {
        let own = self.headers.get(header::COOKIE).and_then(|value| value.to_str().ok());
        let cookies = self.cookies.iter().map(|cookie| {
            cookie::Cookie::new(cookie.name.as_str(), cookie.value.as_str())
                .encoded()
                .to_string()
        });
        let header = own.map(str::to_owned).into_iter().chain(cookies).collect::<Vec<_>>();

        HeaderValue::try_from(header.join("; ")).expect("encoded cookies are a valid header")
    }

    fn plaintext_cookies(&self) -> PlaintextCookies {
        PlaintextCookies(
            self.cookies
                .iter()
                .filter(|cookie| cookie.plaintext)
                .map(|cookie| (cookie.name.clone(), cookie.value.clone()))
                .collect(),
        )
    }

    fn follow(&mut self, response: &TestResponse) -> bool {
        let status = response.status.as_u16();
        let Some(location) = response
            .location()
            .filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308) && response.failed_body.is_none())
        else {
            return false;
        };
        if response
            .root_url()
            .is_none_or(|root| root.origin() != location.origin())
        {
            return false;
        }

        if !matches!(status, 307 | 308) {
            if self.method != Method::HEAD {
                self.method = Method::GET;
            }
            self.body = Bytes::new();
            self.headers.remove(header::CONTENT_TYPE);
            self.headers.remove(header::CONTENT_LENGTH);
        }
        self.uri = location[..::url::Position::AfterQuery]
            .parse()
            .expect("a redirect within the application is a valid URI");
        for cookie in response.set_cookies() {
            self.receive_cookie(response, &cookie);
        }

        true
    }
}

async fn read_body(mut body: Body) -> (Bytes, Option<String>) {
    let mut bytes = Vec::new();
    let failed = loop {
        match body.frame().await {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref() {
                    bytes.extend_from_slice(data);
                }
            }
            Some(Err(error)) => break Some(error.to_string()),
            None => break None,
        }
    };

    (bytes.into(), failed)
}

#[derive(Debug)]
struct RequestCookie {
    name: String,
    value: String,
    plaintext: bool,
}

const MAX_REDIRECTS: usize = 10;

impl IntoFuture for TestRequest {
    type Output = TestResponse;
    type IntoFuture = Pin<Box<dyn Future<Output = TestResponse> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::MakesHttpRequests;

    #[test]
    fn request_bodies_accept_owned_and_borrowed_values() {
        let app = Application::configure()
            .replace_env(crate::config::Env::default())
            .create();
        let json = serde_json::json!({"name": "Taylor & Abigail", "count": 2});
        let borrowed = app.post("/").json(&json);
        let owned = app.post("/").json(json);
        for request in [borrowed, owned] {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body, serde_json::json!({"name": "Taylor & Abigail", "count": 2}));
            assert_eq!(request.headers[header::CONTENT_TYPE], "application/json");
            assert_eq!(request.headers[header::ACCEPT], "application/json");
        }

        let form = vec![("name".to_owned(), "Taylor & Abigail".to_owned())];
        let borrowed = app.post("/").form(&form);
        let owned = app.post("/").form(form);
        for request in [borrowed, owned] {
            assert_eq!(request.body.as_ref(), b"name=Taylor+%26+Abigail");
            assert_eq!(
                request.headers[header::CONTENT_TYPE],
                "application/x-www-form-urlencoded"
            );
        }
    }
}
