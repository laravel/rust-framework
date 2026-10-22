//! Uploaded files: `multipart/form-data` bodies, read into input and files.

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::client::Attachment;
use laravel::http::middleware::{LimitBody, LimitUploads};
use laravel::http::{HeaderValue, Json, Middleware, Next, Request, Response};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use serde_json::{Value, json};

/// The first bytes of a PNG, which is how its format is recognized.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn describe(request: &Request, name: &str) -> Value {
    match request.file(name) {
        Some(file) => json!({
            "client_name": file.client_name(),
            "client_extension": file.client_extension(),
            "client_content_type": file.client_content_type(),
            "content_type": file.content_type(),
            "extension": file.extension(),
            "size": file.size(),
        }),
        None => Value::Null,
    }
}

/// Notes whether a middleware sees the upload, once it reads the body.
struct SeesUploads;

impl Middleware for SeesUploads {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        request.load_input().await?;
        let seen = request.has_file("avatar").to_string();
        let mut response = next.run(request).await;
        response
            .headers_mut()
            .insert("x-middleware-saw-file", HeaderValue::from_str(&seen).unwrap());
        Ok(response)
    }
}

fn app() -> Application {
    app_with(|_| {})
}

fn app_with(configure: impl FnOnce(&mut laravel::config::Config) + 'static) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
            configure(config);
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.post("/avatar", |request: Request| async move {
                    Json(json!({
                        "avatar": describe(&request, "avatar"),
                        "name": request.string("name"),
                        "has_avatar": request.has_file("avatar"),
                    }))
                });
                route.put("/avatar", |request: Request| async move {
                    Json(json!({ "method": "PUT", "avatar": describe(&request, "avatar") }))
                });
                route.post("/gallery", |request: Request| async move {
                    let names = |name: &str| -> Vec<String> {
                        request
                            .files(name)
                            .iter()
                            .map(|file| file.client_name().to_owned())
                            .collect()
                    };
                    Json(json!({
                        "photos": names("photos"),
                        "second": request.file("photos.1").map(|file| file.client_name().to_owned()),
                        "user_avatar": request.file("user.avatar").map(|file| file.client_name().to_owned()),
                        "all": request.all_files().map(|(name, _)| name.to_owned()).collect::<Vec<_>>(),
                        "caption": request.input("captions"),
                    }))
                });
                route.post("/temporary", |request: Request| async move {
                    let file = request.file("avatar").unwrap();
                    let contents = file.bytes().await.unwrap();
                    json!({ "path": file.path(), "length": contents.len() }).to_string()
                });
                route
                    .post("/small", |request: Request| async move {
                        request.has_file("avatar").to_string()
                    })
                    .middleware(LimitUploads::bytes(100));
                route
                    .post("/seen", |request: Request| async move {
                        request.has_file("avatar").to_string()
                    })
                    .middleware(SeesUploads);
                route
                    .put("/large", |request: Request| async move {
                        request.file("video").map_or(0, |file| file.size()).to_string()
                    })
                    .middleware(LimitUploads::bytes(10_000));
                route
                    .post("/notes", |request: Request| async move {
                        request.string("note").map_or(0, str::len).to_string()
                    })
                    .middleware(LimitUploads::bytes(10_000))
                    .middleware(LimitBody::bytes(100));
            });
            routing.api(|route: &mut Router| {
                route.delete("/posts/1", || async { "deleted" });
                route.put("/stream", |mut multipart: axum::extract::Multipart| async move {
                    let mut fields = Vec::new();
                    while let Some(field) = multipart.next_field().await.unwrap() {
                        let name = field.name().unwrap_or_default().to_owned();
                        let length = field.bytes().await.unwrap().len();
                        fields.push(format!("{name}:{length}"));
                    }
                    fields.join(",")
                });
            });
        })
        .with_middleware(|middleware, _| {
            // The limit is below the size of the uploads in the tests below, so method spoofing can't read them all...
            middleware.prepend(LimitUploads::bytes(2_000));
        })
        .create()
}

#[tokio::test]
async fn files_are_uploaded_with_the_forms_fields() {
    let response = app()
        .post("/avatar")
        .attach("avatar", Attachment::from_data(PNG, "Taylor's photo.PNG"))
        .form([("name", "  Taylor  ")])
        .await;

    response.assert_ok().assert_json(json!({
        "avatar": {
            "client_name": "Taylor's photo.PNG",
            "client_extension": "PNG",
            "client_content_type": "image/png",
            "content_type": "image/png",
            "extension": "png",
            "size": PNG.len(),
        },
        "name": "Taylor",
        "has_avatar": true,
    }));
}

#[tokio::test]
async fn a_files_content_decides_its_type_whatever_its_name() {
    let response = app()
        .post("/avatar")
        .attach("avatar", Attachment::from_data(PNG, "notes.txt"))
        .await;

    assert_eq!(response.json()["avatar"]["client_content_type"], "text/plain");
    assert_eq!(response.json()["avatar"]["content_type"], "image/png");
    assert_eq!(response.json()["avatar"]["extension"], "png");

    let text = app()
        .post("/avatar")
        .attach("avatar", Attachment::from_data("Just text", "notes.txt"))
        .await;
    assert_eq!(text.json()["avatar"]["content_type"], Value::Null);
}

#[tokio::test]
async fn lists_and_nested_names_are_dot_paths() {
    let response = app()
        .post("/gallery")
        .attach("photos[]", Attachment::from_data(PNG, "one.png"))
        .attach("photos[]", Attachment::from_data(PNG, "two.png"))
        .attach("user[avatar]", Attachment::from_data(PNG, "me.png"))
        .form([("captions[]", "First"), ("captions[]", "Second")])
        .await;

    response.assert_ok().assert_json(json!({
        "photos": ["one.png", "two.png"],
        "second": "two.png",
        "user_avatar": "me.png",
        "all": ["photos.0", "photos.1", "user.avatar"],
        "caption": ["First", "Second"],
    }));
}

#[tokio::test]
async fn an_empty_file_input_uploads_nothing() {
    let response = app()
        .post("/avatar")
        .attach("avatar", Attachment::from_data(Vec::new(), ""))
        .await;

    response.assert_ok();
    assert_eq!(response.json()["has_avatar"], false);
}

#[tokio::test]
async fn uploads_are_deleted_when_the_request_is_done() {
    let response = app()
        .post("/temporary")
        .attach("avatar", Attachment::from_data(PNG, "photo.png"))
        .await;
    let body: Value = serde_json::from_str(&response.text()).unwrap();

    assert_eq!(body["length"], PNG.len());
    let path = std::path::PathBuf::from(body["path"].as_str().unwrap());
    assert!(!path.exists(), "{path:?} should be deleted");
}

#[tokio::test]
async fn uploads_are_held_to_the_routes_upload_limit() {
    app()
        .post("/small")
        .attach("avatar", Attachment::from_data(vec![0; 1000], "photo.png"))
        .await
        .assert_status(413);
}

#[tokio::test]
async fn text_fields_are_held_to_the_body_limit_and_files_to_the_upload_limit() {
    let app = app();
    app.post("/notes")
        .form([("note", "x".repeat(60)), ("title", "y".repeat(60))])
        .attach("photo", Attachment::from_data(vec![0; 5000], "photo.png"))
        .await
        .assert_status(413);
    app.post("/notes")
        .form([("note", "x".repeat(60))])
        .attach("photo", Attachment::from_data(vec![0; 5000], "photo.png"))
        .await
        .assert_ok()
        .assert_see("60");
}

#[tokio::test]
async fn middleware_see_uploads_once_they_read_the_body_and_so_does_the_handler() {
    app()
        .post("/seen")
        .attach("avatar", Attachment::from_data(PNG, "photo.png"))
        .await
        .assert_see("true")
        .assert_header("x-middleware-saw-file", "true");
}

#[tokio::test]
async fn client_names_leave_out_directories() {
    for (sent, kept) in [("../../.env", ".env"), ("C:\\Users\\taylor\\photo.png", "photo.png")] {
        let response = app()
            .post("/avatar")
            .attach("avatar", Attachment::from_data(PNG, sent))
            .await;

        response.assert_ok();
        assert_eq!(response.json()["avatar"]["client_name"], kept);
    }
}

#[tokio::test]
async fn forms_with_files_spoof_their_method() {
    let response = app()
        .post("/avatar")
        .attach("avatar", Attachment::from_data(PNG, "photo.png"))
        .form([("_method", "PUT")])
        .await;

    response.assert_ok();
    assert_eq!(response.json()["method"], "PUT");
    assert_eq!(response.json()["avatar"]["client_name"], "photo.png");
}

#[tokio::test]
async fn the_query_string_may_spoof_the_method() {
    app()
        .post("/api/posts/1?_method=DELETE")
        .json(json!({}))
        .await
        .assert_ok()
        .assert_see("deleted");
}

#[tokio::test]
async fn malformed_multipart_bodies_are_bad_requests() {
    app()
        .post("/avatar")
        .form([("not", "multipart")])
        .header("content-type", "multipart/form-data; boundary=nope")
        .await
        .assert_status(400);
}

#[tokio::test]
async fn method_spoofing_leaves_the_upload_for_the_route() {
    app()
        .post("/api/stream")
        .form([("_method", "PUT")])
        .attach("avatar", Attachment::from_data(vec![1; 1_500], "photo.png"))
        .await
        .assert_ok()
        .assert_see("_method:3,avatar:1500");
}

#[tokio::test]
async fn uploads_over_the_global_limit_are_spoofed_under_the_routes() {
    app()
        .post("/large")
        .form([("_method", "PUT")])
        .attach("video", Attachment::from_data(vec![0; 5_000], "clip.mp4"))
        .await
        .assert_ok()
        .assert_see("5000");
}

#[tokio::test]
async fn a_method_after_a_file_isnt_seen() {
    let body = concat!(
        "--b\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.png\"\r\n\r\npng\r\n",
        "--b\r\nContent-Disposition: form-data; name=\"_method\"\r\n\r\nPUT\r\n",
        "--b--\r\n",
    );
    let request = http::Request::post("/avatar")
        .header("host", "localhost")
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "multipart/form-data; boundary=b")
        .body(laravel::axum::body::Body::from(body))
        .unwrap();
    let response = tower::ServiceExt::oneshot(app().into_router(), request).await.unwrap();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    let json: Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(json["has_avatar"], true, "{json}");
    assert!(json.get("method").is_none(), "{json}");
}

#[tokio::test]
async fn forms_may_upload_only_so_many_files_and_fields() {
    let app = app_with(|config| {
        config.server.max_file_uploads = 2;
        config.server.max_input_vars = 2;
    });

    app.post("/gallery")
        .attach("photos[]", Attachment::from_data(PNG, "1.png"))
        .attach("photos[]", Attachment::from_data(PNG, "2.png"))
        .attach("photos[]", Attachment::from_data(PNG, "3.png"))
        .await
        .assert_status(413)
        .assert_see("more than 2 files");
    app.post("/gallery")
        .form([("a", "1"), ("b", "2"), ("c", "3")])
        .attach("photos[]", Attachment::from_data(PNG, "1.png"))
        .await
        .assert_status(413)
        .assert_see("more than 2 fields");
}

#[tokio::test]
async fn forms_without_files_may_send_only_so_many_fields_too() {
    let app = app_with(|config| config.server.max_input_vars = 2);

    app.post("/avatar").form([("a", "1"), ("b", "2")]).await.assert_ok();
    app.post("/avatar")
        .form([("a", "1"), ("b", "2"), ("c", "3")])
        .await
        .assert_status(413)
        .assert_see("more than 2 fields");
}

#[tokio::test]
async fn file_inputs_left_empty_dont_count_toward_the_limit() {
    let app = app_with(|config| config.server.max_file_uploads = 2);

    let response = app
        .post("/gallery")
        .attach("photos[]", Attachment::from_data(PNG, "1.png"))
        .attach("photos[]", Attachment::from_data(PNG, "2.png"))
        .attach("photos[]", Attachment::from_data(Vec::new(), ""))
        .await;

    response.assert_ok();
    assert_eq!(response.json()["photos"], json!(["1.png", "2.png"]));
}
