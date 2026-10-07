//! Server-sent events: event streams, and streamed bodies that render views.

#![cfg(feature = "minijinja")]

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::axum::response::sse::{self, Sse};
use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::Json;
use laravel::http::sse::{Event, EventData, EventStream};
use laravel::routing::Router;
use laravel::stream::{self, StreamExt};
use laravel::testing::MakesHttpRequests;
use laravel::view::{Html, data, view};
use serde_json::json;

use crate::support;

use support::{TempDir, WithDir};

fn root() -> TempDir {
    TempDir::with_files(
        "sse",
        &[(
            "resources/views/tasks.html",
            "<ul>{% block row %}<li>{{ task }}</li>{% endblock %}</ul>",
        )],
    )
}

fn app(reported: Arc<Mutex<Vec<String>>>) -> WithDir {
    let root = root();
    let app = Application::configure()
        .with_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/events", || async {
                    EventStream::new(stream::iter([
                        Event::new(
                            "task-added",
                            view("tasks", data! { task => "Write docs" }).fragment("row"),
                        ),
                        Event::new("count", Html::raw("<b>1</b>")).id("1"),
                        Event::message("hello"),
                        Event::new("lines", "one\r\ntwo"),
                        Event::new("done", ""),
                    ]))
                });
                route.get("/failures", || async {
                    EventStream::new(stream::iter([
                        Event::new("broken", view("missing", ())),
                        Event::new("two\nlines", "data"),
                        Event::new("fine", "still streaming"),
                    ]))
                });
                route.get("/updates", || async {
                    EventStream::new(stream::iter([
                        EventData::from("Writing docs"),
                        EventData::from(Json(json!({ "progress": 0.5 }))),
                    ]))
                });
                route.get("/ends-with", || async {
                    EventStream::new(stream::iter(["only"])).end_with(Event::new("finished", "bye"))
                });
                route.get("/endless", || async {
                    EventStream::new(stream::iter(["only"])).without_end_event()
                });
                // Axum's own `Sse`, read after the handler has returned.
                route.get("/axum", || async {
                    let events = stream::iter(["Write docs", "Ship it"]).map(|task| {
                        let row = view("tasks", data! { task })
                            .fragment("row")
                            .render()
                            .map_or_else(|error| error.to_string(), Html::into_string);
                        Ok::<_, Infallible>(sse::Event::default().data(row))
                    });
                    Sse::new(events)
                });
            });
        })
        .with_exceptions(move |exceptions, _| {
            exceptions.report_all(move |error| reported.lock().unwrap().push(error.to_string()));
        })
        .create();

    WithDir::new(app, root)
}

#[tokio::test]
async fn event_streams_send_named_events_with_rendered_views() {
    let response = app(Arc::default()).get("/events").await;

    response
        .assert_ok()
        .assert_header("content-type", "text/event-stream")
        .assert_header("cache-control", "no-cache")
        .assert_header("x-accel-buffering", "no");
    assert_eq!(
        response.text(),
        concat!(
            "event: task-added\ndata: <li>Write docs</li>\n\n",
            "event: count\ndata: <b>1</b>\nid: 1\n\n",
            "data: hello\n\n",
            // One line break each, however the data wrote it.
            "event: lines\ndata: one\ndata: two\n\n",
            // Browsers drop events without data.
            "event: done\ndata: \ndata: \n\n",
            "event: update\ndata: </stream>\n\n",
        )
    );
}

#[tokio::test]
async fn data_without_a_name_is_an_update_as_in_php_laravel() {
    assert_eq!(
        app(Arc::default()).get("/updates").await.text(),
        concat!(
            "event: update\ndata: Writing docs\n\n",
            "event: update\ndata: {\"progress\":0.5}\n\n",
            "event: update\ndata: </stream>\n\n",
        )
    );
}

#[tokio::test]
async fn streams_end_with_the_event_they_say() {
    let app = app(Arc::default());

    assert_eq!(
        app.get("/ends-with").await.text(),
        "event: update\ndata: only\n\nevent: finished\ndata: bye\n\n"
    );
    assert_eq!(app.get("/endless").await.text(), "event: update\ndata: only\n\n");
}

#[tokio::test]
async fn events_that_cant_be_sent_are_reported_and_skipped() {
    let reported = Arc::default();
    let response = app(Arc::clone(&reported)).get("/failures").await;

    assert_eq!(
        response.text(),
        "event: fine\ndata: still streaming\n\nevent: update\ndata: </stream>\n\n"
    );
    let reported = reported.lock().unwrap();
    assert_eq!(reported.len(), 2, "{reported:?}");
    assert!(reported[0].contains("`missing`"), "{reported:?}");
    assert!(reported[1].contains("line breaks"), "{reported:?}");
}

#[tokio::test]
async fn streamed_bodies_are_read_in_the_request_context() {
    let response = app(Arc::default()).get("/axum").await;

    assert_eq!(
        response.text(),
        "data: <li>Write docs</li>\n\ndata: <li>Ship it</li>\n\n"
    );
}
