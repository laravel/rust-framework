use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use futures_util::TryStreamExt;
use laravel::Application;
use laravel::config::Env;
use laravel::config::filesystems::{CustomDisk, LocalDisk, ReadThroughDisk};
use laravel::foundation::{ApplicationBuilder, StartupError};
use laravel::http::client::Attachment;
use laravel::http::{Request, StatusCode};
use laravel::storage::{
    self, ByteStream, DiskDriver, EntryStream, InvalidPath, MemoryDisk, Metadata, NotFound, ReadFile, SignedRequest,
};
use laravel::testing::MakesHttpRequests;

#[derive(Debug)]
struct Settings {
    label: &'static str,
}

/// A `MemoryDisk` that counts native copies and moves, and offers URLs when asked.
#[derive(Clone, Default)]
struct Spy {
    files: MemoryDisk,
    native: bool,
    urls: bool,
    copies: Arc<AtomicUsize>,
    renames: Arc<AtomicUsize>,
}

impl DiskDriver for Spy {
    async fn read_range(&self, path: &str, range: Option<Range<u64>>) -> laravel::Result<ReadFile> {
        DiskDriver::read_range(&self.files, path, range).await
    }
    async fn write(&self, path: &str, contents: ByteStream) -> laravel::Result<()> {
        DiskDriver::write(&self.files, path, contents).await
    }
    async fn metadata(&self, path: &str) -> laravel::Result<Metadata> {
        DiskDriver::metadata(&self.files, path).await
    }
    async fn delete(&self, path: &str) -> laravel::Result<()> {
        DiskDriver::delete(&self.files, path).await
    }
    async fn make_directory(&self, path: &str) -> laravel::Result<()> {
        DiskDriver::make_directory(&self.files, path).await
    }
    async fn directory_exists(&self, path: &str) -> laravel::Result<bool> {
        DiskDriver::directory_exists(&self.files, path).await
    }
    async fn delete_directory(&self, path: &str) -> laravel::Result<()> {
        DiskDriver::delete_directory(&self.files, path).await
    }
    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream {
        DiskDriver::list(&self.files, path, recursive, directories)
    }
    async fn copy(&self, path: &str, destination: &str) -> laravel::Result<bool> {
        if !self.native {
            return Ok(false);
        }
        self.copies.fetch_add(1, Ordering::SeqCst);
        let read = DiskDriver::read_range(&self.files, path, None).await?;
        DiskDriver::write(&self.files, destination, read.stream).await?;
        Ok(true)
    }
    async fn rename(&self, path: &str, destination: &str) -> laravel::Result<bool> {
        if !self.native {
            return Ok(false);
        }
        self.renames.fetch_add(1, Ordering::SeqCst);
        let read = DiskDriver::read_range(&self.files, path, None).await?;
        DiskDriver::write(&self.files, destination, read.stream).await?;
        DiskDriver::delete(&self.files, path).await?;
        Ok(true)
    }
    async fn public_url(&self, path: &str) -> laravel::Result<Option<String>> {
        Ok(self.urls.then(|| format!("https://cdn.example.com/{path}")))
    }
    async fn presign(&self, path: &str, expires: SystemTime, upload: bool) -> laravel::Result<Option<SignedRequest>> {
        if !self.urls {
            return Ok(None);
        }
        let seconds = expires.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        let method = if upload { "PUT" } else { "GET" };
        Ok(Some(SignedRequest::new(
            format!("https://cdn.example.com/{path}?expires={seconds}"),
            method.parse().unwrap(),
            Default::default(),
        )))
    }
    fn location(&self, path: &str) -> String {
        format!("spy://{path}")
    }
}

fn app(root: &std::path::Path) -> ApplicationBuilder {
    let root = root.to_owned();
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = root;
            config.app.key = Some(laravel::crypt::Encrypter::generate_key(
                laravel::crypt::Cipher::Aes256Cbc,
            ));
            config.session.driver = laravel::config::session::Driver::Memory;
            config.filesystems.add_disk("local", LocalDisk::new("local-files"));
            config
                .filesystems
                .add_disk(
                    "scratch",
                    CustomDisk::new("Spy").settings(Settings { label: "scratch" }),
                )
                .add_disk("other", CustomDisk::new("spy").settings(Settings { label: "other" }))
                .add_disk(
                    "native",
                    CustomDisk::new("native").settings(Settings { label: "native" }),
                )
                .add_disk("urls", CustomDisk::new("urls").settings(Settings { label: "urls" }));
        })
        .with_services(|app| {
            app.storage().extend("SPY", |_app, definition| async move {
                definition.settings::<Settings>()?;
                Ok(Spy::default())
            });
            app.storage().extend("native", |_app, _definition| async {
                Ok(Spy {
                    native: true,
                    ..Spy::default()
                })
            });
            app.storage().extend("urls", |_app, _definition| async {
                Ok(Spy {
                    urls: true,
                    ..Spy::default()
                })
            });
        })
}

#[tokio::test]
async fn files_round_trip_and_missing_files_are_not_found() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path()).create();

    app.scope(async || {
        let disk = storage::disk("scratch")?;
        disk.put("reports/one.json", r#"{"count":2}"#).await?;
        assert_eq!(disk.get("reports/one.json").await?, r#"{"count":2}"#);
        assert_eq!(disk.json::<serde_json::Value>("reports/one.json").await?["count"], 2);
        assert_eq!(disk.size("reports/one.json").await?, 11);
        assert_eq!(
            disk.mime_type("reports/one.json").await?.as_deref(),
            Some("application/json")
        );
        assert!(disk.last_modified("reports/one.json").await?.is_some());
        assert!(disk.exists("reports/one.json").await?);

        let error = disk.get("missing.txt").await.unwrap_err();
        assert!(error.is::<NotFound>(), "{error}");
        assert_eq!(error.downcast_ref::<NotFound>().unwrap().path(), "missing.txt");
        assert!(disk.missing("missing.txt").await?);

        let error = disk.put("../outside", "x").await.unwrap_err();
        assert!(
            error.is::<InvalidPath>(),
            "paths are checked before the driver sees them"
        );

        disk.delete("reports/one.json").await?;
        disk.delete("reports/one.json").await?;
        assert!(disk.missing("reports/one.json").await?);

        disk.write_stream(
            "streamed.txt",
            futures_util::stream::iter([Ok::<_, laravel::Error>("ab".into()), Ok("cd".into())]),
        )
        .await?;
        assert_eq!(disk.get("streamed.txt").await?, "abcd");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn driver_errors_name_the_drivers_location() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path()).create();

    app.scope(async || {
        let error = storage::disk("scratch")?
            .write_stream(
                "broken.txt",
                futures_util::stream::once(async { Err::<bytes::Bytes, _>(std::io::Error::other("stream broke")) }),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("can't write `spy://broken.txt`"), "{error}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn listings_and_directories_use_the_driver() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path()).create();

    app.scope(async || {
        let disk = storage::disk("scratch")?;
        disk.put("a.txt", "a").await?;
        disk.put("docs/b.txt", "b").await?;
        disk.put("docs/deep/c.txt", "c").await?;

        assert_eq!(disk.files("").try_collect::<Vec<_>>().await?, ["a.txt"]);
        assert_eq!(
            disk.all_files("").try_collect::<Vec<_>>().await?,
            ["a.txt", "docs/b.txt", "docs/deep/c.txt"]
        );
        assert_eq!(disk.files("docs").try_collect::<Vec<_>>().await?, ["docs/b.txt"]);
        assert_eq!(disk.directories("").try_collect::<Vec<_>>().await?, ["docs"]);
        assert_eq!(
            disk.all_directories("").try_collect::<Vec<_>>().await?,
            ["docs", "docs/deep"]
        );
        assert!(disk.files("../up").try_collect::<Vec<_>>().await.is_err());

        assert!(disk.directory_exists("docs/deep").await?);
        assert!(!disk.directory_exists("empty").await?);
        disk.make_directory("empty").await?;
        assert!(disk.directory_exists("empty").await?);

        disk.delete_directory("docs").await?;
        assert!(!disk.directory_exists("docs").await?);
        assert!(disk.missing("docs/b.txt").await?);
        assert!(disk.exists("a.txt").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn copies_and_moves_stream_between_disks_and_use_native_operations_within_one() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path()).create();

    app.scope(async || {
        let local = storage::disk("local")?;
        let scratch = storage::disk("scratch")?;
        let other = storage::disk("other")?;

        local.put("report.txt", "from local").await?;
        local.copy_to_disk(&scratch, "report.txt").await?;
        assert_eq!(scratch.get("report.txt").await?, "from local");
        assert!(local.exists("report.txt").await?);

        scratch.copy_to_disk_as(&local, "report.txt", "back.txt").await?;
        assert_eq!(local.get("back.txt").await?, "from local");

        scratch.move_to_disk_as(&other, "report.txt", "moved.txt").await?;
        assert_eq!(other.get("moved.txt").await?, "from local");
        assert!(scratch.missing("report.txt").await?, "a move deletes the original");

        local.move_to_disk(&scratch, "back.txt").await?;
        assert!(local.missing("back.txt").await?);
        assert_eq!(scratch.get("back.txt").await?, "from local");

        // Without native hooks, copy and move within a disk stream.
        scratch.copy("back.txt", "copy.txt").await?;
        scratch.move_to("copy.txt", "renamed.txt").await?;
        assert_eq!(scratch.get("renamed.txt").await?, "from local");
        assert!(scratch.missing("copy.txt").await?);

        let error = scratch.copy("back.txt", "back.txt").await.unwrap_err();
        assert!(error.is::<InvalidPath>(), "{error}");
        let error = scratch.copy("absent.txt", "x.txt").await.unwrap_err();
        assert!(error.is::<NotFound>(), "{error}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_driver_copies_and_renames_within_its_own_disk_natively() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let counts = Arc::new(Mutex::new(None::<(Arc<AtomicUsize>, Arc<AtomicUsize>)>));
    let app = app(root.path())
        .with_services({
            let counts = Arc::clone(&counts);
            move |app| {
                app.storage().extend("native", move |_app, _definition| {
                    let counts = Arc::clone(&counts);
                    async move {
                        let spy = Spy {
                            native: true,
                            ..Spy::default()
                        };
                        *counts.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some((Arc::clone(&spy.copies), Arc::clone(&spy.renames)));
                        Ok(spy)
                    }
                });
            }
        })
        .create();

    app.scope(async || {
        let disk = storage::disk("native")?;
        disk.put("a.txt", "native").await?;
        disk.copy("a.txt", "b.txt").await?;
        disk.move_to("b.txt", "c.txt").await?;
        disk.copy_to_disk_as(&disk, "a.txt", "d.txt").await?;
        assert_eq!(disk.get("c.txt").await?, "native");
        assert_eq!(disk.get("d.txt").await?, "native");
        assert!(disk.missing("b.txt").await?);

        // A different disk of the same driver is another backend, so bytes stream.
        let local = storage::disk("local")?;
        disk.copy_to_disk(&local, "a.txt").await?;
        assert_eq!(local.get("a.txt").await?, "native");
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let (copies, renames) = counts.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap();
    assert_eq!((copies.load(Ordering::SeqCst), renames.load(Ordering::SeqCst)), (2, 1));
    Ok(())
}

#[tokio::test]
async fn file_responses_read_ranges_from_the_driver() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path())
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/file", || async { storage::disk("scratch")?.response("digits.txt") });
                route.get("/gone", || async { storage::disk("scratch")?.response("gone.txt") });
            });
        })
        .create();
    app.scope(async || {
        storage::disk("scratch")
            .unwrap()
            .put("digits.txt", "0123456789")
            .await
            .unwrap()
    })
    .await;

    let whole = app.get("/file").await;
    whole.assert_ok().assert_header("content-length", "10");
    assert_eq!(whole.text(), "0123456789");
    let range = app.get("/file").header("range", "bytes=2-5").await;
    range.assert_status(206).assert_header("content-range", "bytes 2-5/10");
    assert_eq!(range.text(), "2345");
    assert_eq!(app.get("/file").header("range", "bytes=-3").await.text(), "789");
    app.get("/file").header("range", "bytes=10-").await.assert_status(416);
    app.request(laravel::http::Method::HEAD, "/file")
        .await
        .assert_ok()
        .assert_header("content-length", "10");
    app.get("/gone").await.assert_status(404);
}

#[test]
fn disks_with_unregistered_drivers_stop_the_application_from_starting() {
    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.filesystems.add_disk("archive", CustomDisk::new("webdav"));
        })
        .try_create()
        .unwrap_err();

    assert!(matches!(error, StartupError::Storage(_)));
    assert!(
        error
            .to_string()
            .contains("storage disk `archive` uses driver `webdav`, which isn't registered"),
        "{error}"
    );
}

#[tokio::test]
async fn an_unnamed_disk_needs_a_registered_driver() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path()).create();

    app.scope(async || {
        let error = storage::build(CustomDisk::new("webdav")).unwrap_err().to_string();
        assert!(
            error.contains("the storage driver `webdav` isn't registered"),
            "{error}"
        );

        let disk = storage::build(CustomDisk::new("native")).unwrap();
        disk.put("a.txt", "built").await.unwrap();
        assert_eq!(disk.get("a.txt").await.unwrap(), "built");
    })
    .await;
}

async fn first_use_error(disk: CustomDisk) -> String {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path())
        .with_config(move |config, _| {
            config.filesystems.add_disk("checked", disk);
        })
        .create();

    app.scope(async || {
        storage::disk("checked")
            .unwrap()
            .get("a.txt")
            .await
            .unwrap_err()
            .to_string()
    })
    .await
}

#[tokio::test]
async fn missing_settings_or_settings_of_another_type_fail_the_first_operation() {
    let wrong = first_use_error(CustomDisk::new("spy").settings("not the settings")).await;
    assert!(wrong.contains("failed to create storage disk `checked`"), "{wrong}");
    assert!(wrong.contains("has settings of type `&str`"), "{wrong}");

    let missing = first_use_error(CustomDisk::new("spy")).await;
    assert!(missing.contains("storage disk `checked` has no settings"), "{missing}");
}

#[tokio::test]
async fn a_factory_runs_once_per_disk_on_first_use_and_failures_are_retried() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let created = Arc::new(Mutex::new(Vec::new()));
    let app = app(root.path())
        .with_services({
            let (attempts, created) = (Arc::clone(&attempts), Arc::clone(&created));
            move |app| {
                app.storage().extend("spy", move |_app, definition| {
                    let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                    let created = Arc::clone(&created);
                    async move {
                        if attempt == 0 {
                            return Err(std::io::Error::other("the server is unreachable").into());
                        }
                        let label = definition.settings::<Settings>()?.label;
                        created
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((definition.name().map(str::to_owned), label));
                        Ok(Spy::default())
                    }
                });
            }
        })
        .create();

    app.boot().await?;
    app.scope(async || {
        let scratch = storage::disk("scratch")?;
        let other = storage::disk("other")?;
        assert_eq!(attempts.load(Ordering::SeqCst), 0, "looking up a disk creates nothing");

        let error = scratch.put("a.txt", "one").await.unwrap_err();
        assert!(error.is::<std::io::Error>(), "{error}");
        assert!(
            error.to_string().contains("failed to create storage disk `scratch`"),
            "{error}"
        );

        scratch.put("a.txt", "one").await?;
        scratch.put("b.txt", "two").await?;
        other.put("a.txt", "other").await?;
        assert_eq!(scratch.get("a.txt").await?, "one");
        assert_eq!(other.get("a.txt").await?, "other", "each disk has its own backend");
        assert!(
            storage::disk("scratch")?.exists("b.txt").await?,
            "lookups share the disk"
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let mut created = created.lock().unwrap_or_else(PoisonError::into_inner).clone();
    created.sort();
    assert_eq!(
        created,
        [
            (Some("other".to_owned()), "other"),
            (Some("scratch".to_owned()), "scratch")
        ]
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn urls_come_from_the_driver_when_it_provides_them() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path()).create();

    app.scope(async || {
        let urls = storage::disk("urls")?;
        assert_eq!(urls.url("a b.txt").await?, "https://cdn.example.com/a b.txt");
        let download = urls.temporary_url("a.txt", Duration::from_secs(60)).await?;
        assert!(
            download.starts_with("https://cdn.example.com/a.txt?expires="),
            "{download}"
        );
        let upload = urls.temporary_upload_url("a.txt", Duration::from_secs(60)).await?;
        assert_eq!(upload.method.as_str(), "PUT");
        assert!(
            upload.url.starts_with("https://cdn.example.com/a.txt?expires="),
            "{}",
            upload.url
        );

        let scratch = storage::disk("scratch")?;
        let error = scratch.url("a.txt").await.unwrap_err().to_string();
        assert!(error.contains("this disk has no public URL"), "{error}");
        let error = scratch
            .temporary_url("a.txt", Duration::from_secs(60))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("this disk can't sign URLs"), "{error}");
        let error = scratch
            .temporary_upload_url("a.txt", Duration::from_secs(60))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("this disk can't sign URLs"), "{error}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_read_through_disk_can_use_a_custom_primary() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path())
        .with_config(|config, _| {
            config
                .filesystems
                .add_disk("through", ReadThroughDisk::new("scratch", "local"))
                .add_disk("custom-fallback", ReadThroughDisk::new("local", "scratch"));
        })
        .create();

    app.scope(async || {
        let (local, scratch, through) = (
            storage::disk("local")?,
            storage::disk("scratch")?,
            storage::disk("through")?,
        );
        local.put("old.txt", "legacy").await?;

        assert_eq!(through.get("old.txt").await?, "legacy");
        assert_eq!(scratch.get("old.txt").await?, "legacy", "the read promoted the file");

        through.put("new.txt", "fresh").await?;
        assert_eq!(scratch.get("new.txt").await?, "fresh", "writes go to the primary");
        assert!(local.missing("new.txt").await?);

        through.delete("old.txt").await?;
        assert!(local.missing("old.txt").await? && scratch.missing("old.txt").await?);

        // A custom disk can also be the fallback.
        storage::disk("scratch")?.put("only-custom.txt", "fallback").await?;
        assert_eq!(
            storage::disk("custom-fallback")?.get("only-custom.txt").await?,
            "fallback"
        );
        Ok(())
    })
    .await
}

#[derive(serde::Deserialize, laravel::validation::Validate)]
#[validate(anyone)]
struct Avatar {
    #[validate(required)]
    avatar: laravel::http::UploadedFile,
}

#[tokio::test]
async fn uploaded_files_store_on_custom_disks() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path())
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post("/avatar", |request: Request| async move {
                    let avatar = request.validate::<Avatar>().await?.avatar;
                    avatar.store_as("avatars", "chosen.png").disk("scratch").await?;
                    avatar.store("avatars").disk("scratch").await
                });
            });
        })
        .create();
    let png = b"\x89PNG\r\n\x1a\nbody";

    let response = app
        .post("/avatar")
        .attach("avatar", Attachment::from_data(png.to_vec(), "avatar.png"))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let path = response.text();
    assert!(path.starts_with("avatars/") && path.ends_with(".png"), "{path}");

    app.scope(async || {
        let disk = storage::disk("scratch").unwrap();
        assert_eq!(disk.get(&path).await.unwrap(), &png[..]);
        assert_eq!(disk.get("avatars/chosen.png").await.unwrap(), &png[..]);
    })
    .await;
}

#[tokio::test]
async fn a_custom_disk_can_be_faked_without_running_its_factory() -> laravel::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let app = app(root.path())
        .with_services({
            let attempts = Arc::clone(&attempts);
            move |app| {
                app.storage().extend("spy", move |_app, _definition| {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    async { Ok(Spy::default()) }
                });
            }
        })
        .create();

    app.scope(async || {
        let fake = storage::fake("scratch")?;
        storage::disk("scratch")?.put("a.txt", "faked").await?;
        fake.assert_contents("a.txt", "faked").await;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    Ok(())
}
