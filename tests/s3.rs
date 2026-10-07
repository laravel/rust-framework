//! Disks in S3-compatible buckets, against a real server, such as MinIO:
//!
//! ```shell
//! docker run -d --rm -p 9000:9000 -e MINIO_ROOT_USER=omega -e MINIO_ROOT_PASSWORD=omega-secret pgsty/minio server /data
//! aws --endpoint-url http://127.0.0.1:9000 s3 mb s3://omega-test
//! OMEGA_TEST_S3_ENDPOINT=http://127.0.0.1:9000 OMEGA_TEST_S3_KEY=omega OMEGA_TEST_S3_SECRET=omega-secret \
//!     cargo test --features s3 --test s3
//! ```
//!
//! The bucket is `OMEGA_TEST_S3_BUCKET`, `omega-test` by default, and each
//! test keeps its files in a directory of its own, which it deletes. Without
//! `OMEGA_TEST_S3_ENDPOINT`, the tests pass without running.
#![cfg(feature = "s3")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::config::Env;
use laravel::config::filesystems::S3Disk;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::StartupError;
use laravel::http::middleware::BodyLimit;
use laravel::routing::{Path as RouteParameter, Router};
use laravel::storage::{self, Visibility};
use laravel::testing::MakesHttpRequests;
use laravel::{Application, OrAbort, Request};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The first bytes of a PNG, which is how its format is recognized.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

/// Larger than the size above which files are uploaded in parts.
const LARGE: usize = 20 * 1024 * 1024;

struct Server {
    endpoint: String,
    key: String,
    secret: String,
    bucket: String,
}

/// The server to test against, if one is configured.
fn server() -> Option<Server> {
    let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let Some(endpoint) = var("OMEGA_TEST_S3_ENDPOINT") else {
        eprintln!("Skipped: set OMEGA_TEST_S3_ENDPOINT to test against an S3-compatible server");
        return None;
    };

    Some(Server {
        endpoint,
        key: var("OMEGA_TEST_S3_KEY").unwrap_or_else(|| "minioadmin".to_owned()),
        secret: var("OMEGA_TEST_S3_SECRET").unwrap_or_else(|| "minioadmin".to_owned()),
        bucket: var("OMEGA_TEST_S3_BUCKET").unwrap_or_else(|| "omega-test".to_owned()),
    })
}

/// A directory of the bucket's for one test.
fn unique_root(name: &str) -> String {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "laravel-tests/{name}-{}-{nanos}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    )
}

impl Server {
    fn disk(&self, root: &str) -> S3Disk {
        S3Disk::new(&self.bucket)
            .credentials(&self.key, &self.secret)
            .endpoint(&self.endpoint)
            .use_path_style_endpoint(true)
            .root(root)
    }

    /// An application whose default disk, `s3`, is in its own directory of
    /// the bucket, with `acl`, the same directory with ACLs, and
    /// `public-acl`, the same, whose files are public by default.
    fn app(&self, root: &str) -> Application {
        let s3 = self.disk(root);
        let acl = self.disk(root).acl(true);
        let public_acl = self.disk(root).acl(true).visibility(Visibility::Public);

        Application::configure()
            .with_env(Env::from_iter([("APP_URL", "https://example.com")]))
            .with_config(move |config, _| {
                config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
                config.session.driver = Driver::Array;
                config.filesystems.disks.insert("s3".into(), s3.into());
                config.filesystems.disks.insert("acl".into(), acl.into());
                config.filesystems.disks.insert("public-acl".into(), public_acl.into());
                config.filesystems.default = "s3".into();
            })
            .with_routing(|routing, _| {
                routing.web(|route: &mut Router| {
                    route
                        .post("/avatar", |request: Request| async move {
                            request.file("avatar").or_abort(422)?.store("avatars").await
                        })
                        .middleware(BodyLimit::megabytes(64));
                    route.get(
                        "/reports/{name}",
                        |RouteParameter(name): RouteParameter<String>| async move {
                            storage::disk("s3").download(&format!("reports/{name}")).await
                        },
                    );
                    route.get("/invoice", || async {
                        storage::disk("s3")
                            .temporary_url("invoice.pdf", Duration::from_secs(60))
                            .await
                    });
                });
            })
            .create()
    }
}

/// Run a test against the server in an application of its own, then delete
/// the test's files.
async fn with_app<F, Fut>(name: &str, test: F)
where
    F: FnOnce(Application, String) -> Fut,
    Fut: Future<Output = ()>,
{
    let Some(server) = server() else { return };
    let root = unique_root(name);
    let app = server.app(&root);

    test(app.clone(), root).await;

    app.scope(async { storage::disk("s3").delete_directory("").await })
        .await
        .unwrap();
}

/// GET a plain HTTP URL, as a browser given it would.
async fn http_get(url: &str) -> (u16, Vec<u8>) {
    let rest = url.strip_prefix("http://").expect("an http:// URL");
    let (host, target) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
    let request = format!("GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();

    let end = response.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&response[..end]).into_owned();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, response[end + 4..].to_vec())
}

#[tokio::test]
async fn files_are_written_read_and_deleted() {
    with_app("basics", |app, _| async move {
        app.scope(async {
            let disk = storage::disk("s3");
            disk.put("reports/q3.txt", "Revenue is up.").await?;

            assert_eq!(
                disk.get("reports/q3.txt").await?.as_deref(),
                Some(&b"Revenue is up."[..])
            );
            assert!(disk.exists("reports/q3.txt").await?);
            assert!(disk.file_exists("reports/q3.txt").await?);
            assert!(disk.directory_exists("reports").await?);
            assert!(!disk.file_exists("reports").await?);
            assert_eq!(disk.size("reports/q3.txt").await?, 14);
            let modified = disk.last_modified("reports/q3.txt").await?;
            assert!(modified > laravel::time::Timestamp::now() - Duration::from_secs(300));
            assert_eq!(disk.get("reports/q4.txt").await?, None);
            assert!(disk.missing("reports/q4.txt").await?);

            disk.delete("reports/q3.txt").await?;
            disk.delete("reports/q3.txt").await?;
            assert!(disk.missing("reports/q3.txt").await?);
            assert!(disk.missing("reports").await?);

            let error = disk.size("reports/q3.txt").await.unwrap_err();
            assert!(error.is::<storage::Error>(), "{error:?}");
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
async fn files_are_copied_moved_and_listed() {
    with_app("listing", |app, _| async move {
        app.scope(async {
            let disk = storage::disk("s3");
            disk.put("a.txt", "a").await?;
            disk.put("docs/b.txt", "b").await?;
            disk.copy("a.txt", "docs/nested/c.txt").await?;
            disk.rename("a.txt", "docs/a.txt").await?;
            disk.rename("docs/a.txt", "docs/a.txt").await?;
            disk.copy("docs/a.txt", "docs/a.txt").await?;

            assert!(disk.missing("a.txt").await?);
            assert_eq!(disk.get("docs/a.txt").await?.as_deref(), Some(&b"a"[..]));
            assert_eq!(disk.files("").await?, Vec::<String>::new());
            assert_eq!(disk.files("docs").await?, ["docs/a.txt", "docs/b.txt"]);
            assert_eq!(
                disk.all_files("").await?,
                ["docs/a.txt", "docs/b.txt", "docs/nested/c.txt"]
            );
            assert_eq!(disk.all_files("docs/nested").await?, ["docs/nested/c.txt"]);
            assert_eq!(disk.directories("").await?, ["docs"]);
            assert_eq!(disk.directories("docs").await?, ["docs/nested"]);
            assert_eq!(disk.all_directories("").await?, ["docs", "docs/nested"]);
            assert_eq!(disk.all_directories("docs").await?, ["docs/nested"]);
            assert_eq!(disk.files("nowhere").await?, Vec::<String>::new());

            let missing = disk.copy("nowhere.txt", "b.txt").await.unwrap_err();
            assert_eq!(
                missing.downcast_ref::<storage::Error>(),
                Some(&storage::Error::NotFound("nowhere.txt".to_owned()))
            );
            assert!(disk.rename("nowhere.txt", "b.txt").await.is_err());
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
async fn directories_are_made_and_deleted() {
    with_app("directories", |app, _| async move {
        app.scope(async {
            let disk = storage::disk("s3");

            disk.make_directory("empty/inside").await?;
            assert!(disk.directory_exists("empty/inside").await?);
            assert!(disk.directory_exists("empty").await?);
            assert_eq!(disk.directories("").await?, ["empty"]);
            assert_eq!(disk.all_directories("").await?, ["empty", "empty/inside"]);
            assert_eq!(disk.all_files("").await?, Vec::<String>::new());

            disk.put("docs/a.txt", "a").await?;
            disk.put("docs/deep/b.txt", "b").await?;
            disk.delete_directory("docs").await?;
            disk.delete_directory("docs").await?;
            disk.delete_directory("empty").await?;
            assert!(disk.missing("docs").await?);
            assert!(disk.missing("empty").await?);
            assert_eq!(disk.all_directories("").await?, Vec::<String>::new());
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
async fn paths_stay_on_the_disk() {
    with_app("paths", |app, root| async move {
        app.scope(async {
            let disk = storage::disk("s3");
            disk.put("/photos/old/../me 1.jpg", "me").await.unwrap();
            assert!(disk.exists("photos/me 1.jpg").await.unwrap());

            let error = disk.get("../other/secret.txt").await.unwrap_err();
            assert_eq!(
                error.downcast_ref::<storage::Error>(),
                Some(&storage::Error::OutsideRoot("../other/secret.txt".to_owned()))
            );
            assert!(disk.delete("").await.is_err());
            assert_eq!(disk.get("").await.unwrap(), None);
            assert!(disk.directory_exists("").await.unwrap());

            // The disk's files are in its root, in the bucket.
            let url = disk.url("photos/me 1.jpg").unwrap();
            assert!(url.ends_with(&format!("/omega-test/{root}/photos/me%201.jpg")), "{url}");
        })
        .await;
    })
    .await;
}

#[tokio::test]
async fn content_types_come_from_contents_then_extensions() {
    with_app("mime", |app, _| async move {
        app.scope(async {
            let disk = storage::disk("s3");
            disk.put("image", PNG).await?;
            disk.put("styles.css", "body {}").await?;
            disk.put("notes", "Remember the milk.").await?;
            disk.put("empty.bin", "").await?;

            assert_eq!(disk.mime_type("image").await?, "image/png");
            assert_eq!(disk.mime_type("styles.css").await?, "text/css");
            assert_eq!(disk.mime_type("notes").await?, "text/plain");
            assert_eq!(disk.mime_type("empty.bin").await?, "application/octet-stream");
            assert!(disk.mime_type("nowhere").await.is_err());
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
async fn large_files_are_uploaded_in_parts() {
    with_app("multipart", |app, _| async move {
        app.scope(async {
            let disk = storage::disk("s3");
            let contents: Vec<u8> = (0..LARGE).map(|index| (index % 251) as u8).collect();
            disk.put("large.bin", contents.clone()).await?;

            assert_eq!(disk.size("large.bin").await?, LARGE as u64);
            assert!(disk.get("large.bin").await?.unwrap() == contents);
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
async fn private_files_have_temporary_urls() {
    with_app("temporary", |app, _| async move {
        let (url, public_url) = app
            .scope(async {
                let disk = storage::disk("s3");
                disk.put("invoice.pdf", "%PDF-1.7").await?;
                let url = disk.temporary_url("invoice.pdf", Duration::from_secs(60)).await?;
                Ok::<_, laravel::Error>((url, disk.url("invoice.pdf")?))
            })
            .await
            .unwrap();

        assert!(url.contains("X-Amz-Signature="), "{url}");
        assert!(url.contains("X-Amz-Expires=60&"), "{url}");
        assert_eq!(http_get(&url).await, (200, b"%PDF-1.7".to_vec()));
        // The bucket is private, so its plain URL is refused.
        assert_eq!(http_get(&public_url).await.0, 403);

        app.scope(async {
            let disk = storage::disk("s3");
            let expired = laravel::time::Timestamp::now() - Duration::from_secs(1);
            assert!(disk.temporary_url("invoice.pdf", expired).await.is_err());
            assert!(
                disk.temporary_url("../invoice.pdf", Duration::from_secs(60))
                    .await
                    .is_err()
            );
        })
        .await;
    })
    .await;
}

#[tokio::test]
async fn files_have_their_buckets_visibility() {
    with_app("visibility", |app, _| async move {
        app.scope(async {
            let disk = storage::disk("s3");
            disk.put("a.txt", "a").await?;

            assert_eq!(disk.visibility("a.txt").await?, Visibility::Private);
            assert_eq!(disk.visibility("").await?, Visibility::Private);
            disk.set_visibility("a.txt", Visibility::Private).await?;
            let error = disk.set_visibility("a.txt", Visibility::Public).await.unwrap_err();
            assert_eq!(
                error.downcast_ref::<storage::Error>(),
                Some(&storage::Error::FixedVisibility("s3".to_owned()))
            );
            let error = disk.visibility("nowhere.txt").await.unwrap_err();
            assert!(error.is::<storage::Error>(), "{error:?}");

            // With ACLs, a file's own visibility is read from its ACL.
            let acl = storage::disk("acl");
            acl.put("b.txt", "b").await?;
            assert_eq!(acl.visibility("b.txt").await?, Visibility::Private);
            acl.set_visibility("b.txt", Visibility::Private).await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
async fn uploads_are_stored_in_the_bucket() {
    with_app("uploads", |app, _| async move {
        let response = app.post("/avatar").attach("avatar", "me.jpg", PNG).await;
        response.assert_ok();
        let path = response.text();
        assert!(path.starts_with("avatars/") && path.ends_with(".png"), "{path}");

        let large: Vec<u8> = (0..LARGE).map(|index| (index % 253) as u8).collect();
        let response = app.post("/avatar").attach("avatar", "large.bin", large.clone()).await;
        response.assert_ok();
        let large_path = response.text();

        app.scope(async {
            let disk = storage::disk("s3");
            assert_eq!(disk.get(&path).await?.as_deref(), Some(PNG));
            assert_eq!(disk.mime_type(&path).await?, "image/png");
            assert!(disk.get(&large_path).await?.unwrap() == large);
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
async fn files_are_downloaded_from_the_bucket() {
    with_app("downloads", |app, _| async move {
        app.scope(async { storage::disk("s3").put("reports/q3.txt", "Revenue is up.").await })
            .await
            .unwrap();

        app.get("/reports/q3.txt")
            .await
            .assert_ok()
            .assert_header("content-disposition", "attachment; filename=\"q3.txt\"")
            .assert_header("content-type", "text/plain")
            .assert_see("Revenue is up.");
        app.get("/reports/q4.txt").await.assert_not_found();
    })
    .await;
}

#[tokio::test]
async fn faked_buckets_keep_their_urls_and_give_temporary_ones() {
    with_app("fake", |app, root| async move {
        let disk = app.fake_storage("s3");

        let response = app.post("/avatar").attach("avatar", "me.png", PNG).await;
        response.assert_ok();
        disk.assert_exists_with(&response.text(), PNG)
            .assert_count("avatars", 1);

        let url = app.get("/invoice").await.assert_ok().text();
        assert!(
            url.contains(&format!("/omega-test/{root}/invoice.pdf?expiration=")),
            "{url}"
        );
    })
    .await;
}

#[tokio::test]
async fn failures_say_what_failed_without_the_secret() {
    let Some(server) = server() else { return };
    let mut disk = server.disk(&unique_root("credentials"));
    disk.secret = Some("not-the-secret-key".to_owned());
    let app = Application::configure()
        .with_config(move |config, _| {
            config.filesystems.disks.insert("s3".into(), disk.into());
        })
        .create();

    let error = app
        .scope(async { storage::disk("s3").put("a.txt", "a").await })
        .await
        .unwrap_err();
    let message = format!("{error:?}");
    assert!(
        message.contains("Unable to write [a.txt] on the `s3` disk"),
        "{message}"
    );
    assert!(!message.contains("not-the-secret-key"), "{message}");
}

#[tokio::test]
async fn names_with_any_characters_are_kept() {
    with_app("names", |app, _| async move {
        let url = app
            .scope(async {
                let disk = storage::disk("s3");
                disk.put("odd/a+b & c (1).txt", "odd").await?;
                disk.copy("odd/a+b & c (1).txt", "odd/caf\u{e9} 100%.txt").await?;

                assert_eq!(
                    disk.files("odd").await?,
                    ["odd/a+b & c (1).txt", "odd/caf\u{e9} 100%.txt"]
                );
                assert_eq!(disk.get("odd/caf\u{e9} 100%.txt").await?.as_deref(), Some(&b"odd"[..]));
                disk.temporary_url("odd/a+b & c (1).txt", Duration::from_secs(60)).await
            })
            .await
            .unwrap();

        assert_eq!(http_get(&url).await, (200, b"odd".to_vec()));
    })
    .await;
}

/// Needs a server with ACLs, such as moto: set `OMEGA_TEST_S3_ACL`.
#[tokio::test]
async fn files_keep_their_own_visibility_when_moved() {
    if std::env::var_os("OMEGA_TEST_S3_ACL").is_none() {
        return;
    }
    with_app("acl-moves", |app, _| async move {
        app.scope(async {
            let disk = storage::disk("public-acl");
            disk.put("a.txt", "a").await?;
            assert_eq!(disk.visibility("a.txt").await?, Visibility::Public);
            disk.set_visibility("a.txt", Visibility::Private).await?;

            disk.rename("a.txt", "b.txt").await?;
            disk.copy("b.txt", "c.txt").await?;

            assert_eq!(disk.visibility("b.txt").await?, Visibility::Private);
            assert_eq!(disk.visibility("c.txt").await?, Visibility::Private);
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    })
    .await;
}

#[test]
fn a_root_outside_the_bucket_stops_the_application_from_starting() {
    let error = Application::configure()
        .with_config(|config, _| {
            let disk = S3Disk::new("acme").root("../other");
            config.filesystems.disks.insert("tenant".into(), disk.into());
        })
        .try_create()
        .unwrap_err();

    assert_eq!(
        error,
        StartupError::InvalidDisk("tenant".to_owned(), storage::Error::OutsideRoot("../other".to_owned()))
    );
}
