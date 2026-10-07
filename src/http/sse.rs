//! Server-sent events: a response that pushes events to the browser over one
//! long-lived connection, for its `EventSource` API.

use crate::http::response_headers::PendingHeaders;
use std::convert::Infallible;
use std::time::Duration;

use axum::response::sse::{self, KeepAlive, Sse};
use futures_util::stream::{BoxStream, Stream, StreamExt};
use http::HeaderValue;

use crate::context::Context;
use crate::error::Error;
use crate::view::{Html, View};
use axum::response::{IntoResponse, Response};

/// A stream of server-sent events, as a response: PHP Laravel's
/// `response()->eventStream(..)`.
///
/// ```no_run
/// use laravel::http::sse::{Event, EventStream};
/// use laravel::stream::{self, Stream, StreamExt};
/// use laravel::view::{data, view};
///
/// # fn added_tasks() -> impl Stream<Item = String> + Send + 'static { stream::empty() }
/// async fn stream() -> EventStream {
///     EventStream::new(added_tasks().map(|task| {
///         Event::new("task-added", view("tasks.index", data! { task }).fragment("row"))
///     }))
/// }
/// ```
///
/// As in PHP Laravel, data sent without a name is an `update` event, and
/// the stream ends with an `update` event of `</stream>`, which the
/// `@laravel/stream` hooks listen for:
///
/// ```no_run
/// use laravel::http::Json;
/// use laravel::http::sse::EventStream;
/// use laravel::stream::{self, StreamExt};
///
/// async fn progress() -> EventStream {
///     // `update` events of `{"done":1}`, `{"done":2}` and `{"done":3}`.
///     EventStream::new(stream::iter(1..=3).map(|done| Json(serde_json::json!({ "done": done }))))
/// }
/// ```
///
/// Views are rendered as their events are sent. One that fails to render is
/// reported, like any failure, and skipped: by then the response has begun,
/// so it can't become an error page. (PHP Laravel ends the stream instead.)
/// A comment is sent every 15 seconds on a quiet stream, so proxies don't
/// close it, and the stream ends when the server begins to stop, so it
/// doesn't hold up a deploy. It ends without its end event then, so browsers
/// reconnect, to the new server.
#[must_use = "an event stream does nothing unless it's returned as a response"]
pub struct EventStream {
    events: BoxStream<'static, Event>,
    keep_alive: Duration,
    end: Option<Event>,
    headers: PendingHeaders,
}

impl EventStream {
    super::response_headers::header_methods!();

    /// Send the stream's events: [`Event`]s, or data for `update` events.
    pub fn new<E>(events: impl Stream<Item = E> + Send + 'static) -> Self
    where
        E: Into<Event> + 'static,
    {
        Self {
            events: events.map(Into::into).boxed(),
            keep_alive: Duration::from_secs(15),
            end: Some(Event::from("</stream>")),
            headers: PendingHeaders::default(),
        }
    }

    /// End the stream with this event, rather than an `update` of `</stream>`.
    pub fn end_with(mut self, event: impl Into<Event>) -> Self {
        self.end = Some(event.into());
        self
    }

    /// End the stream without an end event.
    pub fn without_end_event(mut self) -> Self {
        self.end = None;
        self
    }

    /// Send a comment this often on a quiet stream, so proxies don't close
    /// it: every 15 seconds by default.
    pub fn keep_alive(mut self, every: Duration) -> Self {
        self.keep_alive = every;
        self
    }
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EventStream")
            .field("keep_alive", &self.keep_alive)
            .finish_non_exhaustive()
    }
}

impl IntoResponse for EventStream {
    fn into_response(self) -> Response {
        let context = Context::current();
        let events = self
            .events
            .chain(futures_util::stream::iter(self.end))
            .filter_map(|event| std::future::ready(event.into_sse()))
            .map(Ok::<_, Infallible>);
        let events = match context.as_ref() {
            Some(context) => events.take_until(context.shutdown()).boxed(),
            None => events.boxed(),
        };

        let mut response = Sse::new(events)
            .keep_alive(KeepAlive::new().interval(self.keep_alive))
            .into_response();
        // Proxies such as nginx buffer responses by default, which would hold
        // events back.
        response
            .headers_mut()
            .insert("x-accel-buffering", HeaderValue::from_static("no"));
        self.headers.finish(response)
    }
}

/// One server-sent event: data, usually with a name the page listens for.
#[derive(Debug, Clone)]
#[must_use = "an event does nothing unless it's sent in an event stream"]
pub struct Event {
    name: Option<String>,
    data: EventData,
    id: Option<String>,
}

impl Event {
    /// An event with a name, which the page listens for with `EventSource::addEventListener`.
    pub fn new(name: impl Into<String>, data: impl Into<EventData>) -> Self {
        Self {
            name: Some(name.into()),
            data: data.into(),
            id: None,
        }
    }

    /// An event without a name, which browsers call `message`. Data sent
    /// as it is, rather than as an `Event`, is an `update` event instead,
    /// as in PHP Laravel.
    pub fn message(data: impl Into<EventData>) -> Self {
        Self {
            name: None,
            data: data.into(),
            id: None,
        }
    }

    /// Give the event an ID. A browser that reconnects sends the last one it
    /// received as `Last-Event-ID`, so the stream can resume after it.
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// The event for Axum, or `None`, reported, when it can't be sent.
    fn into_sse(self) -> Option<sse::Event> {
        match self.sse() {
            Ok(event) => Some(event),
            Err(error) => {
                if let Some(context) = Context::current() {
                    context.report(error);
                }
                None
            }
        }
    }

    fn sse(self) -> crate::Result<sse::Event> {
        let fields = [("name", self.name.as_deref()), ("ID", self.id.as_deref())];
        for (field, value) in fields {
            if let Some(value) = value
                && value.contains(['\n', '\r', '\0'])
            {
                return Err(Error::msg(
                    500,
                    format!("an event's {field} can't contain line breaks: `{value}`"),
                ));
            }
        }

        let mut data = match self.data.0 {
            Data::Text(text) => text,
            Data::Html(html) => html.into_string(),
            Data::View(view) => view.render()?.into_string(),
            Data::Json(json) => json.map_err(|error| Error::msg(500, error))?,
        };
        // Each line break starts a `data:` line, and Axum breaks lines at
        // `\r` and at `\n`, so a `\r\n`, such as a template's written on
        // Windows, would be two: the page would see a blank line between.
        if data.contains("\r\n") {
            data = data.replace("\r\n", "\n");
        }
        // Browsers drop an event without data, so an empty one is sent as a
        // single line break, which still triggers the page's listeners.
        if data.is_empty() {
            data.push('\n');
        }

        let mut event = sse::Event::default();
        if let Some(name) = self.name {
            event = event.event(name);
        }
        event = event.data(data);
        if let Some(id) = self.id {
            event = event.id(id);
        }
        Ok(event)
    }
}

/// Data on its own is an `update` event, PHP Laravel's name for events
/// without one.
impl<D: Into<EventData>> From<D> for Event {
    fn from(data: D) -> Self {
        Self::new("update", data)
    }
}

/// An event's data: text, `Html`, a view, rendered as the event is sent, or
/// JSON, with [`Json`](crate::http::Json).
#[derive(Debug, Clone)]
pub struct EventData(Data);

#[derive(Debug, Clone)]
enum Data {
    Text(String),
    Html(Html),
    View(Box<View>),
    /// The JSON, or why the value couldn't be serialized, reported when
    /// the event is sent.
    Json(Result<String, String>),
}

impl<T: serde::Serialize> From<axum::Json<T>> for EventData {
    fn from(axum::Json(value): axum::Json<T>) -> Self {
        Self(Data::Json(serde_json::to_string(&value).map_err(|error| {
            format!("an event's JSON can't be serialized: {error}")
        })))
    }
}

impl From<String> for EventData {
    fn from(text: String) -> Self {
        Self(Data::Text(text))
    }
}

impl From<&str> for EventData {
    fn from(text: &str) -> Self {
        Self(Data::Text(text.to_owned()))
    }
}

impl From<Html> for EventData {
    fn from(html: Html) -> Self {
        Self(Data::Html(html))
    }
}

impl From<View> for EventData {
    fn from(view: View) -> Self {
        Self(Data::View(Box::new(view)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::stream;

    use super::*;
    use crate::Application;
    use crate::routing::Router;
    use crate::testing::MakesHttpRequests;

    #[tokio::test]
    async fn event_streams_end_when_the_server_begins_to_stop() {
        let app = Application::configure()
            .with_env(crate::config::Env::from_iter([("APP_KEY", "")]))
            .with_routing(|routing, _| {
                routing.api(|route: &mut Router| {
                    route.get("/forever", || async {
                        EventStream::new(stream::iter([Event::new("first", "1")]).chain(stream::pending()))
                    });
                });
            })
            .create();

        let stop = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            app.begin_shutdown();
        };
        let streamed = tokio::time::timeout(Duration::from_secs(5), app.get("/api/forever").send());
        let (response, ()) = tokio::join!(streamed, stop);

        let response = response.expect("the stream ends once the server begins to stop");
        assert_eq!(response.text(), "event: first\ndata: 1\n\n");
    }
}

crate::http::response_headers::pending_headers!(EventStream);
