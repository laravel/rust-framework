//! File storage: disks, uploads stored on them, and fakes for tests.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use laravel::axum::body::Bytes;
use laravel::config::Env;
use laravel::config::filesystems::LocalDisk;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::StartupError;
use laravel::routing::{Path as RouteParameter, Router};
use laravel::storage::{self, Entry, Filesystem, Metadata, Visibility};
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use laravel::{Application, OrAbort, Request};

mod support;

use support::TempDir;

/// The first bytes of a PNG, which is how its format is recognized.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn app(root: &Path) -> Application {
    Application::configure()
        .with_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_URL", "https://example.com"),
        ]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Array;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.post("/avatar", |request: Request| async move {
                    request.file("avatar").or_abort(422)?.store("avatars").await
                });
                route.post("/avatar/public", |request: Request| async move {
                    let avatar = request.file("avatar").or_abort(422)?;
                    storage::disk("public").put_file_as("avatars", avatar, "me.png").await
                });
                route.get(
                    "/reports/{name}",
                    |RouteParameter(name): RouteParameter<String>| async move {
                        storage::disk("local").download(&format!("reports/{name}")).await
                    },
                );
                route.get(
                    "/images/{name}",
                    |RouteParameter(name): RouteParameter<String>| async move {
                        storage::disk("public").response(&format!("images/{name}")).await
                    },
                );
            });
        })
        .create()
}

#[tokio::test]
async fn files_are_written_read_and_deleted() {
    let root = TempDir::new("storage-basics");
    let app = app(&root);

    app.scope(async {
        let disk = storage::disk("local");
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
        assert_eq!(disk.get("reports/q4.txt").await?, None);
        assert!(disk.missing("reports/q4.txt").await?);

        disk.delete("reports/q3.txt").await?;
        disk.delete("reports/q3.txt").await?;
        assert!(disk.missing("reports/q3.txt").await?);
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    // The `local` disk keeps its files in `storage/app/private`.
    assert!(root.join("storage/app/private/reports").is_dir());
}

#[tokio::test]
async fn files_are_copied_moved_and_listed() {
    let root = TempDir::new("storage-listing");
    let app = app(&root);

    app.scope(async {
        let disk = storage::disk("local");
        disk.put("a.txt", "a").await?;
        disk.put("docs/b.txt", "b").await?;
        disk.copy("a.txt", "docs/nested/c.txt").await?;
        disk.rename("a.txt", "docs/a.txt").await?;

        assert!(disk.missing("a.txt").await?);
        assert_eq!(disk.files("").await?, Vec::<String>::new());
        assert_eq!(disk.files("docs").await?, ["docs/a.txt", "docs/b.txt"]);
        assert_eq!(
            disk.all_files("").await?,
            ["docs/a.txt", "docs/b.txt", "docs/nested/c.txt"]
        );
        assert_eq!(disk.directories("").await?, ["docs"]);
        assert_eq!(disk.all_directories("").await?, ["docs", "docs/nested"]);
        assert_eq!(disk.files("nowhere").await?, Vec::<String>::new());

        let missing = disk.copy("nowhere.txt", "b.txt").await.unwrap_err();
        assert!(missing.is::<storage::Error>(), "{missing:?}");

        disk.make_directory("empty/inside").await?;
        assert!(disk.directory_exists("empty/inside").await?);
        disk.delete_directory("docs").await?;
        disk.delete_directory("docs").await?;
        assert_eq!(disk.all_files("").await?, Vec::<String>::new());
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn paths_stay_on_the_disk() {
    let root = TempDir::with_files("storage-paths", &[(".env", "APP_KEY=secret")]);
    let app = app(&root);

    app.scope(async {
        let disk = storage::disk("local");
        disk.put("/photos/old/../me.jpg", "me").await.unwrap();
        assert!(disk.exists("photos/me.jpg").await.unwrap());

        for path in ["../../../.env", "photos/../../../../.env", "..\\..\\..\\.env"] {
            let error = disk.get(path).await.unwrap_err();
            assert_eq!(
                error.downcast_ref::<storage::Error>(),
                Some(&storage::Error::OutsideRoot(path.to_owned()))
            );
        }
        assert!(disk.put("me\0.jpg", "me").await.is_err());
    })
    .await;
}

#[tokio::test]
async fn json_files_are_read() {
    let root = TempDir::new("storage-json");
    let app = app(&root);

    app.scope(async {
        let disk = storage::disk("local");
        disk.put("settings.json", r#"{"theme":"dark"}"#).await?;

        let settings: Option<BTreeMap<String, String>> = disk.json("settings.json").await?;
        assert_eq!(settings.unwrap()["theme"], "dark");
        assert_eq!(disk.json::<BTreeMap<String, String>>("nowhere.json").await?, None);

        disk.put("broken.json", "{").await?;
        assert!(disk.json::<BTreeMap<String, String>>("broken.json").await.is_err());
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn content_types_come_from_contents_then_extensions() {
    let root = TempDir::new("storage-mime");
    let app = app(&root);

    app.scope(async {
        let disk = storage::disk("local");
        disk.put("image", PNG).await?;
        disk.put("styles.css", "body {}").await?;
        disk.put("notes", "Remember the milk.").await?;
        disk.put("blob", vec![0xff, 0xfe, 0x00, 0x80]).await?;

        assert_eq!(disk.mime_type("image").await?, "image/png");
        assert_eq!(disk.mime_type("styles.css").await?, "text/css");
        assert_eq!(disk.mime_type("notes").await?, "text/plain");
        assert_eq!(disk.mime_type("blob").await?, "application/octet-stream");
        assert!(disk.mime_type("nowhere").await.is_err());
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn files_have_a_last_modified_time() {
    let root = TempDir::new("storage-modified");
    let app = app(&root);

    app.scope(async {
        let before = laravel::time::Timestamp::now() - std::time::Duration::from_secs(5);
        storage::disk("local").put("a.txt", "a").await?;

        assert!(storage::disk("local").last_modified("a.txt").await? > before);
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn the_public_disk_has_urls() {
    let root = TempDir::new("storage-urls");
    let app = app(&root);

    app.scope(async {
        assert_eq!(
            storage::disk("public").url("/avatars/me 1.jpg").unwrap(),
            "https://example.com/storage/avatars/me%201.jpg"
        );

        let error = storage::disk("local").url("a.txt").unwrap_err();
        assert_eq!(
            error.downcast_ref::<storage::Error>(),
            Some(&storage::Error::NoUrl("local".to_owned()))
        );
        assert_eq!(
            storage::disk("public").path("avatars/me.jpg").unwrap(),
            root.join("storage/app/public/avatars/me.jpg")
        );
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn files_have_their_disks_visibility() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new("storage-visibility");
    let app = app(&root);
    let mode = |path: &str| std::fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o777;

    app.scope(async {
        storage::disk("local").put("secrets/a.txt", "a").await?;
        storage::disk("public").put("images/a.txt", "a").await?;

        assert_eq!(
            storage::disk("local").visibility("secrets/a.txt").await?,
            Visibility::Private
        );
        assert_eq!(
            storage::disk("public").visibility("images/a.txt").await?,
            Visibility::Public
        );

        storage::disk("public")
            .set_visibility("images/a.txt", Visibility::Private)
            .await?;
        assert_eq!(
            storage::disk("public").visibility("images/a.txt").await?,
            Visibility::Private
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    assert_eq!(mode("storage/app/private/secrets/a.txt"), 0o600);
    assert_eq!(mode("storage/app/private/secrets"), 0o700);
    assert_eq!(mode("storage/app/public/images"), 0o755);
    assert_eq!(mode("storage/app/public/images/a.txt"), 0o600);
}

#[tokio::test]
async fn uploads_are_stored_on_the_default_disk() {
    let root = TempDir::new("storage-uploads");
    let app = app(&root);

    let response = app.post("/avatar").attach("avatar", "me.jpg", PNG).await;

    response.assert_ok();
    let path = response.text();
    let name = path.strip_prefix("avatars/").expect("stored in avatars");
    let (hash, extension) = name.split_once('.').expect("an extension");
    assert_eq!(hash.len(), 40, "{name}");
    assert!(hash.bytes().all(|byte| byte.is_ascii_alphanumeric()), "{name}");
    // The extension is for the content, not the name the user gave it.
    assert_eq!(extension, "png");
    assert_eq!(
        std::fs::read(root.join("storage/app/private").join(&path)).unwrap(),
        PNG
    );
}

#[tokio::test]
async fn uploads_can_be_faked() {
    let root = TempDir::new("storage-fake");
    let app = app(&root);
    let local = app.fake_storage("local");
    let public = app.fake_storage("public");

    app.post("/avatar").attach("avatar", "me.png", PNG).await.assert_ok();
    app.post("/avatar/public")
        .attach("avatar", "me.png", PNG)
        .await
        .assert_ok()
        .assert_see("avatars/me.png");

    local.assert_count("avatars", 1).assert_missing("avatars/me.png");
    public
        .assert_exists("avatars/me.png")
        .assert_exists("avatars")
        .assert_exists_with("avatars/me.png", PNG)
        .assert_count("avatars", 1)
        .assert_count("", 0);
    assert_eq!(
        public.url("avatars/me.png").unwrap(),
        "https://example.com/storage/avatars/me.png"
    );
    // The real disks are untouched.
    assert!(!root.join("storage").exists());
}

#[tokio::test]
async fn fakes_start_empty_and_are_for_one_application() {
    let root = TempDir::new("storage-fake-isolation");
    let first = app(&root);
    let second = app(&root);

    let disk = first.fake_storage("local");
    disk.assert_empty();
    disk.put("reports/q3.txt", "Revenue is up.").await.unwrap();
    disk.assert_exists_with("reports/q3.txt", "Revenue is up.")
        .assert_directory_empty("elsewhere");

    second
        .scope(async {
            assert!(storage::disk("local").missing("reports/q3.txt").await.unwrap());
        })
        .await;
    assert!(
        second
            .fake_storage("local")
            .get("reports/q3.txt")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
#[should_panic(expected = "Expected [2] files in [avatars] on the `public` disk, but found [0].")]
async fn fake_assertions_fail_with_the_disks_files() {
    let root = TempDir::new("storage-fake-failure");
    let app = app(&root);

    app.fake_storage("public").assert_count("avatars", 2);
}

#[tokio::test]
async fn files_are_downloaded_from_disks() {
    let root = TempDir::new("storage-downloads");
    let app = app(&root);
    let disk = app.fake_storage("local");
    disk.put("reports/q3.txt", "Revenue is up.").await.unwrap();

    app.get("/reports/q3.txt")
        .await
        .assert_ok()
        .assert_header("content-disposition", "attachment; filename=\"q3.txt\"")
        .assert_see("Revenue is up.");
    app.get("/reports/q4.txt").await.assert_not_found();
}

#[tokio::test]
async fn files_are_shown_from_disks() {
    let root = TempDir::with_files("storage-responses", &[("storage/app/public/images/a.svg", "<svg/>")]);
    let app = app(&root);

    let response = app.get("/images/a.svg").await;

    response
        .assert_ok()
        .assert_header("content-type", "image/svg+xml")
        .assert_header_missing("content-disposition")
        .assert_see("<svg/>");
}

/// A disk that keeps its files in memory, as a package's driver might keep
/// them elsewhere.
#[derive(Default)]
struct Memory(Mutex<BTreeMap<String, Bytes>>);

impl Filesystem for Memory {
    async fn read(&self, path: &str) -> laravel::Result<Option<Bytes>> {
        Ok(self.0.lock().unwrap().get(path).cloned())
    }

    async fn write(&self, path: &str, contents: Bytes) -> laravel::Result<()> {
        self.0.lock().unwrap().insert(path.to_owned(), contents);
        Ok(())
    }

    async fn metadata(&self, path: &str) -> laravel::Result<Option<Metadata>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(path)
            .map(|contents| Metadata::file(contents.len() as u64, None)))
    }

    async fn list(&self, _: &str, _: bool) -> laravel::Result<Vec<Entry>> {
        Ok(self.0.lock().unwrap().keys().rev().map(Entry::file).collect())
    }

    async fn copy(&self, from: &str, to: &str) -> laravel::Result<()> {
        let contents = self
            .read(from)
            .await?
            .ok_or(storage::Error::NotFound(from.to_owned()))?;
        self.write(to, contents).await
    }

    async fn delete(&self, path: &str) -> laravel::Result<()> {
        self.0.lock().unwrap().remove(path);
        Ok(())
    }

    async fn make_directory(&self, _: &str) -> laravel::Result<()> {
        Ok(())
    }

    async fn delete_directory(&self, _: &str) -> laravel::Result<()> {
        Ok(())
    }

    async fn visibility(&self, _: &str) -> laravel::Result<Visibility> {
        Ok(Visibility::Public)
    }

    async fn set_visibility(&self, _: &str, _: Visibility) -> laravel::Result<()> {
        Ok(())
    }

    fn url(&self, path: &str) -> Option<String> {
        Some(format!("https://cdn.example.com/{path}"))
    }
}

fn app_with_memory_disk(root: &Path) -> Application {
    Application::configure()
        .with_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("FILESYSTEM_DISK", "memory"),
        ]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Array;
        })
        .with_disks(|disks, _| {
            disks.add("memory", Memory::default());
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get(
                    "/files/{name}",
                    |RouteParameter(name): RouteParameter<String>| async move {
                        storage::default_disk().download(&name).await
                    },
                );
            });
        })
        .create()
}

#[tokio::test]
async fn packages_can_add_disks_kept_elsewhere() {
    let root = TempDir::new("storage-memory");
    let app = app_with_memory_disk(&root);

    app.scope(async {
        let disk = storage::default_disk();
        assert_eq!(disk.name(), "memory");
        disk.put("/b.txt", "b").await?;
        disk.put("a.txt", "Revenue is up.").await?;
        disk.rename("b.txt", "c.txt").await?;

        assert_eq!(disk.all_files("").await?, ["a.txt", "c.txt"]);
        assert_eq!(disk.size("a.txt").await?, 14);
        assert_eq!(disk.mime_type("a.txt").await?, "text/plain");
        assert_eq!(disk.url("a.txt")?, "https://cdn.example.com/a.txt");
        assert!(disk.last_modified("a.txt").await.is_err());
        assert_eq!(
            disk.path("a.txt").unwrap_err().downcast_ref::<storage::Error>(),
            Some(&storage::Error::NotLocal("memory".to_owned()))
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.get("/files/a.txt")
        .await
        .assert_ok()
        .assert_header("content-type", "text/plain")
        .assert_header("content-length", "14")
        .assert_header("content-disposition", "attachment; filename=\"a.txt\"")
        .assert_see("Revenue is up.");
    app.get("/files/nowhere.txt").await.assert_not_found();
    // The application's own disks are still there.
    app.scope(async { assert_eq!(storage::disk("public").name(), "public") })
        .await;
}

#[test]
fn the_default_disk_must_exist() {
    let error = Application::configure()
        .with_env(Env::from_iter([("FILESYSTEM_DISK", "ftp")]))
        .try_create()
        .unwrap_err();

    assert_eq!(error, StartupError::DefaultDisk("ftp".to_owned()));
}

#[tokio::test]
async fn disks_can_be_added_in_config_files() {
    let root = TempDir::new("storage-config");
    let base = root.to_str().unwrap().to_owned();
    let app = Application::configure()
        .with_env(Env::from_iter([("APP_BASE_PATH", base.as_str())]))
        .with_config(|config, _| {
            config
                .filesystems
                .disks
                .insert("backups".into(), LocalDisk::new("storage/backups").into());
        })
        .create();

    app.scope(async { storage::disk("backups").put("db.sql", "SELECT 1;").await })
        .await
        .unwrap();

    assert!(root.join("storage/backups/db.sql").is_file());
}

#[tokio::test]
#[should_panic(expected = "The application has no `ftp` disk")]
async fn unknown_disks_are_a_mistake() {
    let root = TempDir::new("storage-unknown");
    let app = app(&root);

    app.scope(async {
        storage::disk("ftp");
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn the_public_disk_is_linked_into_public() {
    let root = TempDir::with_files("storage-link", &[("storage/app/public/a.txt", "a")]);
    std::fs::create_dir_all(root.join("public")).unwrap();
    let app = app(&root);
    let link = root.join("public/storage");

    app.command("storage:link")
        .await
        .assert_successful()
        .assert_output_contains("link has been connected to");
    assert_eq!(std::fs::read_to_string(link.join("a.txt")).unwrap(), "a");
    assert!(std::fs::read_link(&link).unwrap().is_absolute());

    app.command("storage:link")
        .await
        .assert_error_output_contains("link already exists");

    app.command("storage:link --relative --force").await.assert_successful();
    assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("../storage/app/public"));
    assert_eq!(std::fs::read_to_string(link.join("a.txt")).unwrap(), "a");

    app.command("storage:unlink")
        .await
        .assert_successful()
        .assert_output_contains("link has been deleted");
    assert!(link.symlink_metadata().is_err());
    assert!(root.join("storage/app/public/a.txt").is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn directories_arent_replaced_by_links() {
    let root = TempDir::with_files("storage-link-directory", &[("public/storage/keep.txt", "keep")]);
    let app = app(&root);

    app.command("storage:link --force")
        .await
        .assert_error_output_contains("link already exists");
    app.command("storage:unlink").await.assert_successful();

    assert!(root.join("public/storage/keep.txt").is_file());
}

#[tokio::test]
async fn local_disks_have_no_temporary_urls_but_fakes_do() {
    let root = TempDir::new("storage-temporary-urls");
    let app = app(&root);

    app.scope(async {
        let error = storage::disk("local")
            .temporary_url("a.txt", std::time::Duration::from_secs(60))
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<storage::Error>(),
            Some(&storage::Error::NoTemporaryUrls("local".to_owned()))
        );
    })
    .await;

    app.fake_storage("public");
    app.fake_storage("local");
    app.scope(async {
        let expires = laravel::time::Timestamp::from_second(2_000_000_000).unwrap();
        assert_eq!(
            storage::disk("public")
                .temporary_url("avatars/me 1.jpg", expires)
                .await
                .unwrap(),
            "https://example.com/storage/avatars/me%201.jpg?expiration=2000000000"
        );
        // An expiration too far away to reckon never comes.
        let forever = storage::disk("public")
            .temporary_url("a.txt", std::time::Duration::MAX)
            .await
            .unwrap();
        assert!(forever.ends_with(&format!("?expiration={}", laravel::time::Timestamp::MAX.as_second())));
        // A disk without a URL's are at the application's.
        assert_eq!(
            storage::disk("local").temporary_url("a.txt", expires).await.unwrap(),
            "https://example.com/a.txt?expiration=2000000000"
        );
    })
    .await;
}
