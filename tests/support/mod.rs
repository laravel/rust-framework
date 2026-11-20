#![allow(dead_code, reason = "each test file uses what it needs")]

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;

#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);

        let path = std::env::temp_dir().join(format!(
            "laravel-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the directory should be created");

        Self(path)
    }

    pub fn with_files(name: &str, files: &[(&str, &str)]) -> Self {
        let directory = Self::new(name);
        for (path, contents) in files {
            directory.write(path, contents);
        }
        directory
    }

    pub fn write(&self, path: &str, contents: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().expect("a file's directory")).expect("the directory should be created");
        std::fs::write(path, contents).expect("the file should be written");
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct WithDir {
    app: Application,
    _directory: TempDir,
}

impl WithDir {
    pub fn new(app: Application, directory: TempDir) -> Self {
        Self {
            app,
            _directory: directory,
        }
    }
}

impl Deref for WithDir {
    type Target = Application;

    fn deref(&self) -> &Application {
        &self.app
    }
}

pub trait Invalid {
    fn invalid(&self) -> &laravel::validation::InvalidInput;
}

impl Invalid for laravel::validation::ValidationError {
    fn invalid(&self) -> &laravel::validation::InvalidInput {
        match self {
            Self::Invalid(errors) => errors,
            Self::Failed(error) => panic!("validation failed operationally: {error}"),
        }
    }
}

pub fn received_cookie(response: &laravel::testing::TestResponse, name: &str) -> Option<String> {
    response
        .headers()
        .get_all(laravel::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| cookie::Cookie::parse_encoded(value.to_str().ok()?).ok())
        .find(|cookie| cookie.name() == name)
        .map(|cookie| cookie.value().to_owned())
}

/// The outcome of each `queue:work` line in a command's stderr: `done`, or the word after the
/// job's name, such as `failed`.
pub fn outcomes(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter_map(|line| {
            let (job, duration) = line.rsplit_once("  ")?;
            duration.starts_with(|c: char| c.is_ascii_digit()).then_some(())?;
            Some(job.split_once(' ').map_or("done", |(_, outcome)| outcome))
        })
        .collect()
}

/// `OMEGA_TEST_MYSQL_URL` with the scheme of the server it points at. The variable may name a MySQL
/// or a MariaDB server, and the scheme tells the query and schema builders which one they write for.
#[cfg(feature = "database-mysql")]
pub async fn mysql_or_mariadb_url() -> laravel::Result<String> {
    use laravel::config::database::{ConnectionConfig, Database};

    let url = std::env::var("OMEGA_TEST_MYSQL_URL")?;
    let connection =
        laravel::db::DatabaseManager::new(&Database::default(), "/tmp").connect(ConnectionConfig::new(url.clone()))?;
    let version = connection.server_version().await?;
    connection.close().await;

    Ok(match url.split_once("://") {
        Some((_, rest)) if version.contains("MariaDB") => format!("mariadb://{rest}"),
        _ => url,
    })
}

/// A connection to a new, empty database named `name` on the server that `url` points at.
#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
pub async fn fresh_database(url: &str, name: &str) -> laravel::Result<laravel::config::database::ConnectionConfig> {
    use laravel::config::database::{ConnectionConfig, Database};
    use laravel::db::DatabaseManager;
    use laravel::db::sqlx::AssertSqlSafe;

    let (server, _) = url.rsplit_once('/').expect("the URL names a database");
    let force = if url.starts_with("postgres") {
        " WITH (FORCE)"
    } else {
        ""
    };
    let connection = DatabaseManager::new(&Database::default(), "/tmp").connect(ConnectionConfig::new(url))?;
    for sql in [
        format!("DROP DATABASE IF EXISTS {name}{force}"),
        format!("CREATE DATABASE {name}"),
    ] {
        connection.query(AssertSqlSafe(sql)).statement().await?;
    }
    connection.close().await;

    Ok(ConnectionConfig::new(format!("{server}/{name}")))
}

/// The message of the panic that `assertion` fails with.
#[track_caller]
pub fn failure(assertion: impl FnOnce()) -> String {
    let panic =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(assertion)).expect_err("the assertion should fail");

    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(ToString::to_string))
        .unwrap_or_default()
}
