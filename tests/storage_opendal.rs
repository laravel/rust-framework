use std::time::Duration;

use futures_util::{TryStreamExt, stream};
use laravel::config::Env;
use laravel::config::filesystems::{LocalDisk, OpendalDisk, ReadThroughDisk};
use laravel::http::{Method, Request, UploadedFile, client::Attachment};
use laravel::storage::opendal::{
    Operator,
    services::{Fs, Memory},
};
use laravel::storage::{self, Bytes, EntryStream, InvalidPath, NotFound, TooLarge};
use laravel::testing::MakesHttpRequests;
use laravel::{Application, Result};

fn memory() -> Result<Operator> {
    Ok(Operator::new(Memory::default())?)
}

async fn sorted(entries: EntryStream) -> Result<Vec<String>> {
    let mut paths: Vec<_> = entries.try_collect().await?;
    paths.sort();
    Ok(paths)
}

#[tokio::test]
async fn memory_and_fs_implement_file_and_directory_operations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let fs = Operator::new(Fs::default().root(root.path().to_str().unwrap()))?;
    let app = Application::configure().replace_env(Env::default()).create();
    app.scope(async || {
        for op in [memory()?, fs] {
            let disk = storage::build(OpendalDisk::new(op.clone()).public_url("https://files.example/assets/"))?;
            disk.make_directory("a/b").await?;
            assert!(disk.directory_exists("a/b").await?);
            for path in ["a/b", "missing"] {
                assert!(disk.missing(path).await?);
                assert!(disk.get(path).await.unwrap_err().is::<NotFound>());
            }
            disk.put("report.json", "[42]").await?;
            assert!(disk.exists("report.json").await?);
            assert_eq!(disk.json::<Vec<u32>>("report.json").await?, [42]);
            assert_eq!(disk.get_with_limit("report.json", 4).await?, "[42]");
            assert!(
                disk.get_with_limit("report.json", 3)
                    .await
                    .unwrap_err()
                    .is::<TooLarge>()
            );
            let chunks = [
                Ok::<_, laravel::Error>(Bytes::from_static(b"one")),
                Ok(Bytes::from_static(b"two")),
            ];
            disk.write_stream("a/b/notes.txt", stream::iter(chunks)).await?;
            let read = disk.read_stream("a/b/notes.txt").await?;
            assert_eq!(read.metadata.size, 6);
            assert_eq!(read.stream.try_collect::<Vec<_>>().await?.concat(), b"onetwo");
            assert_eq!(disk.metadata("report.json").await?.size, 4);
            assert_eq!(disk.size("report.json").await?, 4);
            assert_eq!(
                disk.mime_type("report.json").await?.as_deref(),
                Some("application/json")
            );
            let modified = op.stat("report.json").await?.last_modified().map(Into::into);
            assert_eq!(disk.last_modified("report.json").await?, modified);
            assert_eq!(sorted(disk.files("")).await?, ["report.json"]);
            assert_eq!(sorted(disk.all_files("")).await?, ["a/b/notes.txt", "report.json"]);
            assert_eq!(sorted(disk.directories("")).await?, ["a"]);
            assert_eq!(sorted(disk.all_directories("")).await?, ["a", "a/b"]);
            assert!(sorted(disk.files("missing")).await?.is_empty());
            assert_eq!(
                disk.url("a b/file #1").await?,
                "https://files.example/assets/a%20b/file%20%231"
            );
            let future = Duration::from_secs(60);
            assert!(
                disk.temporary_url("key", future)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("cannot sign download")
            );
            assert!(
                disk.temporary_upload_url("key", future)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("cannot sign upload")
            );
            let past = laravel::time::Timestamp::from_second(1)?;
            assert!(
                disk.temporary_url("key", past)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("future expiration")
            );
            assert!(
                disk.temporary_upload_url("key", past)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("future expiration")
            );
            disk.copy("report.json", "copy").await?;
            disk.move_to("copy", "moved").await?;
            assert!(disk.missing("copy").await?);
            assert!(disk.copy("moved", "./moved").await.unwrap_err().is::<InvalidPath>());
            assert!(disk.move_to("./moved", "moved").await.unwrap_err().is::<InvalidPath>());
            assert_eq!(disk.get("moved").await?, "[42]");
            disk.delete("moved").await?;
            assert!(disk.missing("moved").await?);
            disk.delete_directory("a").await?;
            assert!(!disk.directory_exists("a").await?);
            assert!(disk.missing("a/b/notes.txt").await?);
        }
        let error = storage::build(OpendalDisk::new(memory()?).public_url("ftp://example.com")).unwrap_err();
        assert!(error.to_string().contains("isn't an HTTP or HTTPS URL"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn transfers_distinguish_memory_instances_and_preserve_shared_objects() -> Result<()> {
    let root = tempfile::tempdir()?;
    let app = Application::configure().replace_env(Env::default()).create();
    app.scope(async || {
        let op = memory()?;
        let source = storage::build(OpendalDisk::new(op.clone()))?;
        let alias = storage::build(OpendalDisk::new(op))?;
        let other = storage::build(OpendalDisk::new(memory()?))?;
        let local = storage::build(LocalDisk::new(root.path()))?;
        source.put("key", "first").await?;
        assert!(
            source
                .move_to_disk(&alias, "key")
                .await
                .unwrap_err()
                .is::<InvalidPath>()
        );
        source.copy_to_disk(&other, "key").await?;
        assert_eq!(other.get("key").await?, "first");
        source.put("key", "second").await?;
        source.move_to_disk(&other, "key").await?;
        assert!(source.missing("key").await?);
        other.copy_to_disk(&local, "key").await?;
        assert_eq!(local.get("key").await?, "second");
        local.move_to_disk(&source, "key").await?;
        assert!(local.missing("key").await?);
        assert_eq!(source.get("key").await?, "second");
        Ok(())
    })
    .await
}

#[derive(serde::Deserialize, laravel::validation::Validate)]
#[validate(anyone)]
struct Upload {
    #[validate(required)]
    file: UploadedFile,
}

#[tokio::test]
async fn configured_disks_serve_http_store_uploads_and_promote_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let fs = Operator::new(Fs::default().root(root.path().join("fs").to_str().unwrap()))?;
    for op in [memory()?, fs] {
        let primary = op.clone();
        let base = root.path().to_owned();
        let app = Application::configure()
            .replace_env(Env::default())
            .with_config(move |config, _| {
                config.app.base_path = base;
                config.filesystems.default = "opendal_disk".into();
                config
                    .filesystems
                    .add_disk("opendal_disk", OpendalDisk::new(primary))
                    .add_disk("old", LocalDisk::new("old"))
                    .add_disk(
                        "migration",
                        ReadThroughDisk::new("opendal_disk", "old").throw_on_promotion_failure(),
                    );
            })
            .with_routing(|routing, _| {
                routing.api(|route| {
                    route.get("/download", || async { storage::download("report.txt") });
                    route.get("/inline", || async { storage::response("report.txt") });
                    route.post("/upload", |request: Request| async move {
                        request.validate::<Upload>().await?.file.store("uploads").await
                    });
                });
            })
            .create();
        app.get("/api/inline").await.assert_not_found();
        app.scope(async || -> Result<()> {
            storage::disk("old")?.put("report.txt", "0123456789").await?;
            assert_eq!(storage::disk("migration")?.get("report.txt").await?, "0123456789");
            assert_eq!(op.read("report.txt").await?.to_bytes(), "0123456789");
            Ok(())
        })
        .await?;
        let response = app.get("/api/download").await;
        response
            .assert_ok()
            .assert_header("content-disposition", "attachment; filename=\"report.txt\"");
        assert_eq!(response.text(), "0123456789");
        let head = app.request(Method::HEAD, "/api/inline").await;
        head.assert_ok()
            .assert_header("content-length", "10")
            .assert_header("content-disposition", "inline; filename=\"report.txt\"");
        assert!(head.text().is_empty());
        let partial = app.get("/api/inline").header("range", "bytes=2-5").await;
        partial
            .assert_status(206)
            .assert_header("content-range", "bytes 2-5/10");
        assert_eq!(partial.text(), "2345");
        app.get("/api/download")
            .header("range", "bytes=10-")
            .await
            .assert_status(416)
            .assert_header("content-range", "bytes */10");
        let uploaded = app
            .post("/api/upload")
            .attach("file", Attachment::from_data(b"upload".to_vec(), "notes.txt"))
            .await;
        uploaded.assert_ok();
        let path = uploaded.text();
        assert!(path.starts_with("uploads/"));
        assert_eq!(op.read(&path).await?.to_bytes(), "upload");
    }
    Ok(())
}

#[cfg(feature = "opendal-webdav")]
#[tokio::test]
async fn webdav_feature_supplies_the_http_transport() -> Result<()> {
    use laravel::storage::opendal::services::Webdav;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let (deleted, mut received) = tokio::sync::mpsc::channel(1);
    let route = axum::Router::new().route(
        "/notes",
        axum::routing::delete(move || async move {
            deleted.send(()).await.unwrap();
            http::StatusCode::NO_CONTENT
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, route).await });
    let app = Application::configure().replace_env(Env::default()).create();
    let result = app
        .scope(async || {
            let op = Operator::new(Webdav::default().endpoint(&endpoint))?;
            storage::build(OpendalDisk::new(op))?.delete("notes").await
        })
        .await;
    server.abort();
    result?;
    received.try_recv()?;
    Ok(())
}

#[tokio::test]
async fn fake_replaces_the_configured_operator() -> Result<()> {
    let op = memory()?;
    op.write("report.txt", "original").await?;
    let backing = op.clone();
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.filesystems.add_disk("opendal_disk", OpendalDisk::new(backing));
        })
        .create();
    app.scope(async || -> Result<()> {
        let fake = storage::fake("opendal_disk")?;
        storage::disk("opendal_disk")?.put("report.txt", "fake").await?;
        fake.assert_contents("report.txt", "fake").await;
        Ok(())
    })
    .await?;
    assert_eq!(op.read("report.txt").await?.to_bytes(), "original");
    Ok(())
}
