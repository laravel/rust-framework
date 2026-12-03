#![cfg(feature = "database-sqlite")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, CustomConnection};
use laravel::container::Registrar;
use laravel::db::{self, DatabaseManager};
use laravel::foundation::{ServiceProvider, StartupError};
use tokio::sync::Notify;

#[derive(Debug)]
struct DocumentClient {
    label: &'static str,
    generation: usize,
}

#[derive(Debug)]
struct DocumentSettings {
    label: &'static str,
}

fn documents(connection: impl Into<CustomConnection>, opened: &Arc<AtomicUsize>) -> Application {
    let connection = connection.into();
    let opened = Arc::clone(opened);
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config
                .database
                .add_connection("documents", ConnectionConfig::custom(connection))
                .add_connection("reporting", ConnectionConfig::new("sqlite::memory:"));
        })
        .with_services(move |app| {
            app.database().extend("documents", move |_app, definition| {
                let opened = Arc::clone(&opened);
                async move {
                    let label = definition
                        .settings::<DocumentSettings>()
                        .map_or("none", |settings| settings.label);
                    let generation = opened.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(DocumentClient { label, generation })
                }
            });
        })
        .create()
}

#[tokio::test]
async fn a_custom_connection_creates_its_client_once_on_first_use() -> laravel::Result<()> {
    let opened = Arc::new(AtomicUsize::new(0));
    let app = documents("documents", &opened);
    assert_eq!(
        opened.load(Ordering::SeqCst),
        0,
        "creating the application creates no client"
    );

    let (first, second) = app
        .scope(async || {
            let first = db::custom::<DocumentClient>("documents").await?;
            let second = db::custom::<DocumentClient>("documents").await?;
            Ok::<_, laravel::Error>((first, second))
        })
        .await?;

    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn a_driver_reads_its_connection_settings_and_matches_names_without_case() -> laravel::Result<()> {
    let opened = Arc::new(AtomicUsize::new(0));
    let app = documents(
        CustomConnection::new("DOCUMENTS").settings(DocumentSettings { label: "archive" }),
        &opened,
    );

    let client = app
        .scope(async || db::custom::<DocumentClient>("documents").await)
        .await?;

    assert_eq!(client.label, "archive");
    Ok(())
}

#[tokio::test]
async fn disconnecting_drops_the_client_so_the_next_lookup_creates_another() -> laravel::Result<()> {
    let app = documents("documents", &Arc::default());
    let manager = app.resolve::<DatabaseManager>().await;

    let before = manager.custom::<DocumentClient>("documents").await?;
    manager.disconnect("documents");
    let after = manager.custom::<DocumentClient>("documents").await?;

    assert_eq!((before.generation, after.generation), (1, 2));
    Ok(())
}

#[tokio::test]
async fn a_shut_down_manager_creates_no_more_clients() -> laravel::Result<()> {
    let app = documents("documents", &Arc::default());
    let manager = app.resolve::<DatabaseManager>().await;
    manager.custom::<DocumentClient>("documents").await?;

    manager.shutdown().await;
    let error = manager.custom::<DocumentClient>("documents").await.unwrap_err();

    assert!(
        error.to_string().contains("after the database manager shut down"),
        "{error}"
    );
    Ok(())
}

#[tokio::test]
async fn a_lookup_whose_factory_finishes_after_shutdown_fails() {
    let release = Arc::new(Notify::new());
    let app = with_documents_connection()
        .with_services({
            let release = Arc::clone(&release);
            move |app| {
                app.database().extend("documents", move |_app, _definition| {
                    let release = Arc::clone(&release);
                    async move {
                        release.notified().await;
                        Ok(DocumentClient {
                            label: "late",
                            generation: 1,
                        })
                    }
                });
            }
        })
        .create();
    let manager = app.resolve::<DatabaseManager>().await;

    let (late, ()) = tokio::join!(manager.custom::<DocumentClient>("documents"), async {
        tokio::task::yield_now().await;
        manager.shutdown().await;
        release.notify_one();
    });

    let error = late.unwrap_err();
    assert!(
        error.to_string().contains("after the database manager shut down"),
        "{error}"
    );
}

#[tokio::test]
async fn a_failing_factory_fails_the_lookup_and_the_next_lookup_asks_again() -> laravel::Result<()> {
    let attempts = Arc::new(Mutex::new(0));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config
                .database
                .add_connection("documents", ConnectionConfig::custom("documents"));
        })
        .with_services({
            let attempts = Arc::clone(&attempts);
            move |app| {
                app.database().extend("documents", move |_app, _definition| {
                    let attempts = Arc::clone(&attempts);
                    async move {
                        *attempts.lock().unwrap_or_else(PoisonError::into_inner) += 1;
                        Err::<DocumentClient, _>(laravel::Error::msg("the server refused the connection"))
                    }
                });
            }
        })
        .create();
    let manager = app.resolve::<DatabaseManager>().await;

    for _ in 0..2 {
        let error = manager.custom::<DocumentClient>("documents").await.unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("failed to create client of database connection `documents`"),
            "{message}"
        );
        assert!(message.contains("the server refused the connection"), "{message}");
    }
    assert_eq!(*attempts.lock().unwrap_or_else(PoisonError::into_inner), 2);
    Ok(())
}

#[tokio::test]
async fn asking_for_another_client_type_names_the_type_asked_for() -> laravel::Result<()> {
    let app = documents("documents", &Arc::default());
    let manager = app.resolve::<DatabaseManager>().await;

    let error = manager.custom::<String>("documents").await.unwrap_err();

    assert!(
        error
            .to_string()
            .contains("database connection `documents` doesn't hold a `alloc::string::String`"),
        "{error}"
    );
    Ok(())
}

#[tokio::test]
async fn sql_lookups_and_custom_lookups_reject_each_others_connections() -> laravel::Result<()> {
    let app = documents("documents", &Arc::default());
    let manager = app.resolve::<DatabaseManager>().await;

    let sql = manager.connection("documents").unwrap_err();
    let custom = manager.custom::<DocumentClient>("reporting").await.unwrap_err();

    assert!(sql.to_string().contains("get its client with `db::custom`"), "{sql}");
    assert!(
        custom
            .to_string()
            .contains("database connection `reporting` isn't a custom connection"),
        "{custom}"
    );
    Ok(())
}

#[test]
fn connections_with_unregistered_drivers_stop_the_application_from_starting() {
    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config
                .database
                .add_connection("documents", ConnectionConfig::custom("documents"));
        })
        .try_create()
        .unwrap_err();

    assert!(matches!(error, StartupError::Database(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("database connection `documents` uses driver `documents`, which isn't registered"),
        "{error}"
    );
}

#[tokio::test]
async fn a_manager_built_without_drivers_reports_the_driver_as_unregistered() {
    let mut config = laravel::config::database::Database::default();
    config.add_connection("documents", ConnectionConfig::custom("documents"));
    let manager = DatabaseManager::new(&config, "/tmp");

    let error = manager.custom::<DocumentClient>("documents").await.unwrap_err();

    assert!(
        error
            .to_string()
            .contains("uses driver `documents`, which isn't registered"),
        "{error}"
    );
}

struct DocumentsPackage;

impl ServiceProvider for DocumentsPackage {
    fn register(&self, app: &mut Registrar) {
        app.database().extend("documents", |_app, _definition| async {
            Ok(DocumentClient {
                label: "package",
                generation: 1,
            })
        });
    }
}

fn with_documents_connection() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config
                .database
                .add_connection("documents", ConnectionConfig::custom("documents"));
        })
}

#[tokio::test]
async fn a_package_registers_its_driver_in_its_service_provider() -> laravel::Result<()> {
    let app = with_documents_connection()
        .with_providers(|providers| {
            providers.add(DocumentsPackage);
        })
        .create();

    let client = app
        .resolve::<DatabaseManager>()
        .await
        .custom::<DocumentClient>("documents")
        .await?;

    assert_eq!(client.label, "package");
    Ok(())
}

struct DocumentServer {
    address: &'static str,
}

#[tokio::test]
async fn a_factory_resolves_the_services_its_client_needs() -> laravel::Result<()> {
    let app = with_documents_connection()
        .with_services(|app| {
            app.singleton(|_| async {
                Ok(DocumentServer {
                    address: "documents.internal",
                })
            });
            app.database().extend("documents", |app, _definition| async move {
                let server = app.resolve::<DocumentServer>().await?;
                Ok(DocumentClient {
                    label: server.address,
                    generation: 1,
                })
            });
        })
        .create();

    let client = app
        .resolve::<DatabaseManager>()
        .await
        .custom::<DocumentClient>("documents")
        .await?;

    assert_eq!(client.label, "documents.internal");
    Ok(())
}

#[tokio::test]
async fn purging_gives_later_lookups_a_new_client_and_earlier_ones_keep_theirs() -> laravel::Result<()> {
    let app = documents("documents", &Arc::default());
    let manager = app.resolve::<DatabaseManager>().await;

    let before = manager.custom::<DocumentClient>("documents").await?;
    manager.purge("documents");
    let after = manager.custom::<DocumentClient>("documents").await?;

    assert_eq!((before.generation, after.generation), (1, 2));
    Ok(())
}

#[tokio::test]
async fn lookups_that_race_for_a_new_client_share_one() -> laravel::Result<()> {
    let opened = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let app = with_documents_connection()
        .with_services({
            let opened = Arc::clone(&opened);
            let release = Arc::clone(&release);
            move |app| {
                app.database().extend("documents", move |_app, _definition| {
                    let opened = Arc::clone(&opened);
                    let release = Arc::clone(&release);
                    async move {
                        let generation = opened.fetch_add(1, Ordering::SeqCst) + 1;
                        release.notified().await;
                        Ok(DocumentClient {
                            label: "raced",
                            generation,
                        })
                    }
                });
            }
        })
        .create();
    let manager = app.resolve::<DatabaseManager>().await;

    let (first, second, ()) = tokio::join!(
        manager.custom::<DocumentClient>("documents"),
        manager.custom::<DocumentClient>("documents"),
        async {
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            release.notify_one();
        },
    );

    assert!(Arc::ptr_eq(&first?, &second?));
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn an_application_that_binds_its_own_manager_keeps_it() {
    let app = with_documents_connection()
        .with_services(|app| {
            let mut own = laravel::config::database::Database::default();
            own.add_connection("own", ConnectionConfig::new("sqlite::memory:"));
            app.instance(DatabaseManager::new(&own, "/tmp"));
            app.database().extend("documents", |_app, _definition| async {
                Ok(DocumentClient {
                    label: "unused",
                    generation: 1,
                })
            });
        })
        .create();

    let manager = app.resolve::<DatabaseManager>().await;

    assert_eq!(manager.connection_names(), ["own"]);
}

#[tokio::test]
async fn refreshing_a_custom_default_connection_fails_to_boot() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing"), ("DB_CONNECTION", "documents")]))
        .with_config(|config, _| {
            config
                .database
                .add_connection("documents", ConnectionConfig::custom("documents"));
        })
        .with_providers(|providers| {
            providers.add(DocumentsPackage);
        })
        .refresh_database()
        .create();

    let error = app.boot().await.unwrap_err();

    let message = format!("{error:#}");
    assert!(
        message.contains(
            "`refresh_database` can't refresh database connection `documents`, which uses the custom driver `documents`"
        ),
        "{message}"
    );
}
