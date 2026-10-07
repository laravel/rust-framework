use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::config::session::Driver;
use laravel::config::{Config, Env};
use laravel::container::{Container, Inject, Registrar};
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::{Routing, ServiceProvider};
use laravel::http::{HeaderValue, Middleware, MiddlewareConfig, Next, Response};
use laravel::testing::MakesHttpRequests;
use laravel::{Application, Request};

#[derive(Debug, PartialEq)]
struct Database {
    url: String,
}

#[derive(Debug)]
struct Mailer {
    from: String,
    database: String,
}

struct DatabaseConfig {
    url: String,
}

/// Registers a database and a mailer that depends on it, in the "wrong"
/// order: the mailer first.
struct DatabaseProvider;

impl ServiceProvider for DatabaseProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(DatabaseConfig {
            url: env
                .get("DATABASE_URL")
                .unwrap_or_else(|| "sqlite://default.sqlite".to_owned()),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let database = app.resolve::<Database>().await?;

            Ok(Mailer {
                from: "hello@example.com".to_owned(),
                database: database.url.clone(),
            })
        });

        app.singleton(|app| async move {
            Ok(Database {
                url: app.config().section::<DatabaseConfig>().url.clone(),
            })
        });
    }

    fn routes(&self, routing: &mut Routing, _: &Config) {
        routing.web(|route| {
            route.get("/mailer", mailer);
        });
    }
}

async fn mailer(mailer: Inject<Mailer>) -> String {
    format!("{} via {}", mailer.from, mailer.database)
}

/// Debug mode, to see server errors' messages, a key for the `web` group's
/// cookies, and sessions kept in memory rather than in files.
fn testing(config: &mut Config, _: &Env) {
    config.app.debug = true;
    config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
    config.session.driver = Driver::Array;
}

fn app(providers: impl FnOnce(&mut laravel::foundation::Providers)) -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_providers(providers)
        .create()
}

#[tokio::test]
async fn services_are_handler_arguments() {
    app(|providers| {
        providers.add(DatabaseProvider);
    })
    .get("/mailer")
    .await
    .assert_ok()
    .assert_see("hello@example.com via sqlite://default.sqlite");
}

#[tokio::test]
async fn services_are_built_in_dependency_order() {
    // The mailer is registered before the database it depends on.
    let app = app(|providers| {
        providers.add(DatabaseProvider);
    });

    assert!(app.boot().await.is_ok());
}

#[tokio::test]
async fn config_files_replace_a_providers_config_defaults() {
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_providers(|providers| {
            providers.add(DatabaseProvider);
        })
        .with_config(|config, _| {
            config.set(DatabaseConfig {
                url: "postgres://production".to_owned(),
            });
        })
        .create()
        .get("/mailer")
        .await
        .assert_see("via postgres://production");
}

#[tokio::test]
async fn providers_read_their_config_defaults_from_the_environment() {
    Application::configure()
        .with_env(Env::from_iter([("DATABASE_URL", "mysql://env")]))
        .with_config(testing)
        .with_providers(|providers| {
            providers.add(DatabaseProvider);
        })
        .create()
        .get("/mailer")
        .await
        .assert_see("via mysql://env");
}

struct ReportsConfig {
    enabled: bool,
}

struct Reports;

/// Adds its service and route only when it's enabled.
struct ReportsProvider;

impl ServiceProvider for ReportsProvider {
    fn config(&self, config: &mut Config, _: &Env) {
        config.set(ReportsConfig { enabled: false });
    }

    fn register(&self, app: &mut Registrar) {
        if app.config().section::<ReportsConfig>().enabled {
            app.instance(Reports);
        }
    }

    fn routes(&self, routing: &mut Routing, config: &Config) {
        if config.section::<ReportsConfig>().enabled {
            routing.routes(|route| {
                route.get("/reports", |_: Inject<Reports>| async { "reports" });
            });
        }
    }
}

fn reports_app(enabled: bool) -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_providers(|providers| {
            providers.add(ReportsProvider);
        })
        .with_config(move |config, _| {
            config.set(ReportsConfig { enabled });
        })
        .create()
}

#[tokio::test]
async fn providers_register_services_and_routes_from_the_final_config() {
    reports_app(true)
        .get("/reports")
        .await
        .assert_ok()
        .assert_see("reports");
}

#[tokio::test]
async fn providers_skip_what_the_final_config_disables() {
    let app = reports_app(false);

    app.get("/reports").await.assert_not_found();
    assert!(app.boot().await.is_ok());
}

/// Counts how many times its service is built.
struct Counted(Arc<AtomicUsize>);

struct Counter;

impl ServiceProvider for Counted {
    fn register(&self, app: &mut Registrar) {
        let builds = Arc::clone(&self.0);
        app.singleton(move |_| async move {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(Counter)
        });
    }

    fn routes(&self, routing: &mut Routing, _: &Config) {
        routing.routes(|route| {
            route.get("/counter", |_: Inject<Counter>| async { "counted" });
        });
    }
}

#[tokio::test]
async fn singletons_are_built_once() {
    let builds = Arc::new(AtomicUsize::new(0));
    let app = app(|providers| {
        providers.add(Counted(Arc::clone(&builds)));
    });

    app.get("/counter").await.assert_ok();
    app.get("/counter").await.assert_ok();
    app.clone().get("/counter").await.assert_ok();

    assert_eq!(builds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_application_gives_out_the_services_its_handlers_get() {
    let builds = Arc::new(AtomicUsize::new(0));
    let app = app(|providers| {
        providers
            .add(Counted(Arc::clone(&builds)))
            .add(DatabaseProvider)
            .add(AppProvider);
    });

    // The first call boots, so providers' `boot` has run.
    assert_eq!(app.resolve::<Mailer>().await.from, "taylor@laravel.com");

    app.resolve::<Counter>().await;
    app.get("/counter").await.assert_ok();
    assert_eq!(builds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[should_panic(expected = "There's no `integration::container::Database` service")]
async fn the_application_names_a_missing_service() {
    app(|_| {}).resolve::<Database>().await;
}

#[tokio::test]
async fn every_resolution_path_shares_the_same_service() {
    struct Visits(AtomicUsize);

    let app = Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_services(|app| {
            app.instance(Visits(AtomicUsize::new(0)));
        })
        .booted(|app| {
            assert!(app.try_resolve::<Database>().is_none());
            assert!(app.try_resolve_mut::<Database>().is_none());
            *app.resolve_mut::<Visits>().0.get_mut() = 10;
            assert_eq!(app.resolve::<Visits>().0.load(Ordering::SeqCst), 10);
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/visits", |visits: Inject<Visits>| async move {
                    visits.0.fetch_add(1, Ordering::SeqCst);
                    laravel::resolve::<Visits>().0.load(Ordering::SeqCst).to_string()
                });
            });
        })
        .create();

    let visits = app.resolve::<Visits>().await;
    assert_eq!(visits.0.fetch_add(1, Ordering::SeqCst), 10);

    // Cloning the handle works even though the service isn't Clone.
    let cloned = visits.clone();
    tokio::spawn(async move { cloned.0.fetch_add(1, Ordering::SeqCst) })
        .await
        .unwrap();

    let scoped = app.scope(async { laravel::resolve::<Visits>() }).await;
    assert_eq!(scoped.0.fetch_add(1, Ordering::SeqCst), 12);

    app.get("/visits").await.assert_ok().assert_see("14");
    assert_eq!(visits.0.load(Ordering::SeqCst), 14);
}

/// The application's own provider: swaps the package's database, and
/// changes the mailer once everything is built.
struct AppProvider;

impl ServiceProvider for AppProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(Database {
            url: "sqlite://app.sqlite".to_owned(),
        });
    }

    fn boot(&self, app: &mut Container) -> laravel::Result<()> {
        app.resolve_mut::<Mailer>().from = "taylor@laravel.com".to_owned();
        Ok(())
    }
}

#[tokio::test]
async fn later_providers_replace_services() {
    app(|providers| {
        providers.add(DatabaseProvider).add(AppProvider);
    })
    .get("/mailer")
    .await
    .assert_see("via sqlite://app.sqlite");
}

#[tokio::test]
async fn providers_change_built_services_when_booting() {
    app(|providers| {
        providers.add(DatabaseProvider).add(AppProvider);
    })
    .get("/mailer")
    .await
    .assert_see("taylor@laravel.com via");
}

#[tokio::test]
async fn the_applications_services_replace_every_providers() {
    // Registered before the provider is added, and still last.
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_services(|app| {
            app.instance(Database {
                url: "sqlite://inline.sqlite".to_owned(),
            });
        })
        .with_providers(|providers| {
            providers.add(DatabaseProvider);
        })
        .create()
        .get("/mailer")
        .await
        .assert_see("via sqlite://inline.sqlite");
}

#[tokio::test]
async fn the_application_boots_after_every_provider_in_order() {
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .booted(|app| {
            app.resolve_mut::<Mailer>().from.push_str(", first");
        })
        .with_providers(|providers| {
            providers.add(DatabaseProvider).add(AppProvider);
        })
        .booted(|app| {
            app.resolve_mut::<Mailer>().from.push_str(", second");
        })
        .create()
        .get("/mailer")
        .await
        .assert_see("taylor@laravel.com, first, second via");
}

#[tokio::test]
async fn the_applications_failing_boot_fails_the_boot() {
    let app = Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .booted(|_| {
            let seats: u32 = "unlimited".parse()?;
            assert!(seats > 0);

            Ok(())
        })
        .create();

    let error = app.boot().await.expect_err("booting should fail").to_string();
    assert!(
        error.contains("Booting the application failed: invalid digit found in string"),
        "{error}"
    );
}

#[tokio::test]
async fn the_applications_failing_factories_name_the_application() {
    let app = Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_services(|app| {
            app.singleton(|_| async { Err::<Database, _>(laravel::abort_with(500, "connection refused")) });
        })
        .create();

    let error = app.boot().await.expect_err("booting should fail").to_string();
    assert!(
        error.contains(
            "Building `integration::container::Database`, registered by the application, failed: connection refused"
        ),
        "{error}"
    );
}

/// Depends on a service nobody registers.
struct NeedsDatabase;

impl ServiceProvider for NeedsDatabase {
    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let database = app.resolve::<Database>().await?;
            Ok(Mailer {
                from: String::new(),
                database: database.url.clone(),
            })
        });
    }
}

async fn boot_error(providers: impl FnOnce(&mut laravel::foundation::Providers)) -> String {
    app(providers)
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string()
}

#[tokio::test]
async fn missing_dependencies_fail_the_boot() {
    let error = boot_error(|providers| {
        providers.add(NeedsDatabase);
    })
    .await;

    assert!(
        error.contains(
            "There's no `integration::container::Database` service, which `integration::container::Mailer` needs"
        ),
        "{error}"
    );
    assert!(
        error.contains("registered by `integration::container::NeedsDatabase`"),
        "{error}"
    );
}

struct A;
struct B;

/// Registers two services that need each other.
struct Cycle;

impl ServiceProvider for Cycle {
    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            app.resolve::<B>().await?;
            Ok(A)
        });
        app.singleton(|app| async move {
            app.resolve::<A>().await?;
            Ok(B)
        });
    }
}

#[tokio::test]
async fn cycles_fail_the_boot() {
    let error = boot_error(|providers| {
        providers.add(Cycle);
    })
    .await;

    assert!(
        error.contains("`integration::container::A` depends on itself: integration::container::A → integration::container::B → integration::container::A"),
        "{error}"
    );
}

struct Pool;
struct Exports;
struct Notifier;
struct Dashboard;

/// Registers a dashboard that resolves two services at once, each of
/// which needs the same, slow, connection pool.
struct Diamond(Arc<AtomicUsize>);

impl ServiceProvider for Diamond {
    fn register(&self, app: &mut Registrar) {
        let built = Arc::clone(&self.0);
        app.singleton(|app| async move {
            let (exports, notifier) = tokio::join!(app.resolve::<Exports>(), app.resolve::<Notifier>());
            exports?;
            notifier?;
            Ok(Dashboard)
        });
        app.singleton(|app| async move {
            app.resolve::<Pool>().await?;
            Ok(Exports)
        });
        app.singleton(|app| async move {
            app.resolve::<Pool>().await?;
            Ok(Notifier)
        });
        app.singleton(|_| async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            built.fetch_add(1, Ordering::SeqCst);
            Ok(Pool)
        });
    }
}

#[tokio::test]
async fn services_resolved_at_once_share_their_dependencies() {
    let built = Arc::new(AtomicUsize::new(0));
    let provider = Diamond(Arc::clone(&built));

    app(|providers| {
        providers.add(provider);
    })
    .boot()
    .await
    .unwrap();

    assert_eq!(built.load(Ordering::SeqCst), 1);
}

/// Registers two services that need each other, resolved at once by a third.
struct ConcurrentCycle;

impl ServiceProvider for ConcurrentCycle {
    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let (a, b) = tokio::join!(app.resolve::<A>(), app.resolve::<B>());
            a?;
            b?;
            Ok(Dashboard)
        });
        app.singleton(|app| async move {
            tokio::task::yield_now().await;
            app.resolve::<B>().await?;
            Ok(A)
        });
        app.singleton(|app| async move {
            tokio::task::yield_now().await;
            app.resolve::<A>().await?;
            Ok(B)
        });
    }
}

#[tokio::test]
async fn cycles_through_services_resolved_at_once_fail_the_boot() {
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        boot_error(|providers| {
            providers.add(ConcurrentCycle);
        }),
    )
    .await
    .expect("the cycle is found, rather than waited on forever");

    assert!(error.contains("depends on itself"), "{error}");
}

/// Registers a service that takes a while to build.
struct Slow;

impl ServiceProvider for Slow {
    fn register(&self, app: &mut Registrar) {
        app.singleton(|_| async {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            Ok(Pool)
        });
    }
}

#[tokio::test]
async fn a_boot_that_stops_being_awaited_is_resumed() {
    let app = app(|providers| {
        providers.add(Slow);
    });

    let cancelled = tokio::time::timeout(std::time::Duration::from_millis(5), app.boot()).await;
    assert!(cancelled.is_err());

    app.boot().await.unwrap();
}

/// Registers a service whose factory panics.
struct Panics;

impl ServiceProvider for Panics {
    fn register(&self, app: &mut Registrar) {
        app.singleton(|_| async {
            if true {
                panic!("no connection");
            }
            Ok(Pool)
        });
    }
}

#[tokio::test]
async fn panicking_factories_fail_the_boot_every_time() {
    let app = app(|providers| {
        providers.add(Panics);
    });

    for _ in 0..2 {
        let error = app.boot().await.unwrap_err().to_string();
        assert!(error.contains("Booting panicked: no connection"), "{error}");
    }
}

/// A factory that fails.
struct Unreachable;

impl ServiceProvider for Unreachable {
    fn register(&self, app: &mut Registrar) {
        app.singleton(|_| async { Err::<Database, _>(laravel::abort_with(500, "connection refused")) });
    }
}

#[tokio::test]
async fn failing_factories_fail_the_boot() {
    let error = boot_error(|providers| {
        providers.add(Unreachable);
    })
    .await;

    assert!(
        error.contains(
            "Building `integration::container::Database`, registered by `integration::container::Unreachable`, failed: connection refused"
        ),
        "{error}"
    );
}

/// Fails to boot.
struct FailsToBoot;

impl ServiceProvider for FailsToBoot {
    fn boot(&self, _app: &mut Container) -> laravel::Result<()> {
        Err(laravel::abort_with(500, "the license expired"))
    }
}

#[tokio::test]
async fn failing_boots_fail_every_time() {
    let app = app(|providers| {
        providers.add(FailsToBoot);
    });

    for _ in 0..2 {
        let error = app.boot().await.expect_err("booting should fail").to_string();
        assert!(
            error.contains("Booting `integration::container::FailsToBoot` failed: the license expired"),
            "{error}"
        );
    }
}

#[tokio::test]
#[should_panic(expected = "The application failed to boot")]
async fn test_requests_panic_when_booting_fails() {
    app(|providers| {
        providers.add(FailsToBoot);
    })
    .get("/")
    .await;
}

#[tokio::test]
async fn missing_services_are_server_errors() {
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/", |_: Inject<Database>| async { "unreachable" });
            });
        })
        .create()
        .get("/")
        .header("accept", "application/json")
        .await
        .assert_server_error()
        .assert_see("There's no `integration::container::Database` service");
}

/// Adds a header to every web response, using a service.
struct Signed;

impl Middleware for Signed {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let mailer = laravel::resolve::<Mailer>();
        let mut response = next.run(request).await;
        response.headers_mut().insert(
            "x-signed-by",
            HeaderValue::from_str(&mailer.from).expect("a valid header"),
        );

        Ok(response)
    }
}

/// A package that adds middleware.
struct SignedProvider;

impl ServiceProvider for SignedProvider {
    fn middleware(&self, middleware: &mut MiddlewareConfig, _: &Config) {
        middleware.web(|web| {
            web.append(Signed);
        });
    }
}

#[tokio::test]
async fn providers_add_middleware_that_reads_services() {
    app(|providers| {
        providers.add(DatabaseProvider).add(SignedProvider);
    })
    .get("/mailer")
    .await
    .assert_header("x-signed-by", "hello@example.com");
}

#[tokio::test]
async fn the_application_removes_a_providers_middleware() {
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_providers(|providers| {
            providers.add(DatabaseProvider).add(SignedProvider);
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.remove::<Signed>();
            });
        })
        .create()
        .get("/mailer")
        .await
        .assert_ok()
        .assert_header_missing("x-signed-by");
}

fn reports_app_inline(enabled: bool) -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_config(move |config, _| {
            config.set(ReportsConfig { enabled });
        })
        .with_routing(|routing, config| {
            if config.section::<ReportsConfig>().enabled {
                routing.web(|route| {
                    route.get("/reports", || async { "reports" });
                });
            }
        })
        .with_middleware(|middleware, config| {
            if config.section::<ReportsConfig>().enabled {
                middleware.web(|web| {
                    web.append(Signed);
                });
            }
        })
        .with_services(|app| {
            app.instance(Mailer {
                from: "reports@example.com".to_owned(),
                database: String::new(),
            });
        })
        .create()
}

#[tokio::test]
async fn the_application_adds_routes_and_middleware_from_the_final_config() {
    reports_app_inline(true)
        .get("/reports")
        .await
        .assert_ok()
        .assert_header("x-signed-by", "reports@example.com");

    reports_app_inline(false).get("/reports").await.assert_not_found();
}

/// Adds a fallback route.
struct FallbackProvider;

impl ServiceProvider for FallbackProvider {
    fn routes(&self, routing: &mut Routing, _: &Config) {
        routing.routes(|route| {
            route.fallback(|| async { "the package's fallback" });
        });
    }
}

#[tokio::test]
async fn the_applications_routes_are_added_after_every_providers() {
    // Routing is configured before the provider is added, and still last.
    Application::configure()
        .with_env(Env::default())
        .with_config(testing)
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.fallback(|| async { "the application's fallback" });
            });
        })
        .with_providers(|providers| {
            providers.add(FallbackProvider);
        })
        .create()
        .get("/anywhere")
        .await
        .assert_see("the application's fallback");
}

#[test]
fn providers_routes_are_listed() {
    let app = app(|providers| {
        providers.add(DatabaseProvider);
    });

    assert_eq!(
        app.routes().handled_by(mailer).next().map(|route| route.uri.as_str()),
        Some("/mailer")
    );
    assert!(app.providers().names().eq(["integration::container::DatabaseProvider"]));
}
