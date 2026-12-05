//! `&self` controller methods as route handlers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::container::Inject;
use laravel::http::{Json, Query, Request};
use laravel::routing::{Params, Router};
use laravel::testing::{MakesHttpRequests, TestResponse};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify, Semaphore};

fn configure(routes: impl FnOnce(&mut Router) + Send + 'static) -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing")]))
        .with_routing(move |routing, _| {
            routing.routes(routes);
        })
}

// Registers `controller` as the one instance, so a test can inspect the state its handlers see.
fn application<C: Send + Sync + 'static>(
    controller: &Arc<C>,
    routes: impl FnOnce(&mut Router) + Send + 'static,
) -> Application {
    let controller = controller.clone();
    configure(routes)
        .with_services(move |services| {
            services.instance_as(controller);
        })
        .create()
}

// A deadlock safeguard, not a timing assertion: a healthy test finishes in milliseconds.
async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .expect("the requests should finish: a handler is deadlocked or never resumed")
}

// Like `all_at_once` in tests/concurrency.rs, but with a request count, and requests that don't
// need an `async move` wrapper. Their handlers wait for each other, so they only finish when the
// requests really overlap.
async fn all_at_once<F, R>(count: usize, send: F) -> Vec<TestResponse>
where
    F: Fn(usize) -> R,
    R: IntoFuture<Output = TestResponse>,
    R::IntoFuture: Send + 'static,
{
    let tasks: Vec<_> = (0..count)
        .map(|index| tokio::spawn(send(index).into_future()))
        .collect();

    within(async {
        let mut responses = Vec::with_capacity(count);
        for task in tasks {
            responses.push(task.await.expect("the request shouldn't panic"));
        }
        responses
    })
    .await
}

fn texts(responses: &[TestResponse]) -> Vec<String> {
    responses.iter().map(|response| response.assert_ok().text()).collect()
}

#[laravel::routing::stateful_handler]
struct DefaultPath;

impl DefaultPath {
    async fn index(&self) -> &'static str {
        "default"
    }
}

#[laravel::routing::stateful_handler(crate = ::laravel)]
struct ExplicitDefaultPath;

impl ExplicitDefaultPath {
    async fn index(&self) -> &'static str {
        "explicit"
    }
}

fn assert_stateful<T: laravel::routing::StatefulHandler>() {}

#[test]
fn the_impls_name_the_same_trait_through_every_path() {
    assert_stateful::<DefaultPath>();
    assert_stateful::<ExplicitDefaultPath>();
}

#[tokio::test]
async fn each_path_serves_requests() {
    let app = configure(|route| {
        route.get("/default", DefaultPath::index);
        route.get("/explicit", ExplicitDefaultPath::index);
    })
    .with_services(|services| {
        services.instance(DefaultPath);
        services.instance(ExplicitDefaultPath);
    })
    .create();

    app.get("/default").await.assert_ok().assert_see("default");
    app.get("/explicit").await.assert_ok().assert_see("explicit");
}

#[derive(Debug)]
struct ManualController;

impl laravel::routing::StatefulHandler for ManualController {}

impl ManualController {
    async fn index(&self) -> &'static str {
        "manual"
    }
}

struct Directory;
struct Ledger;

#[laravel::container::singleton]
async fn directory() -> laravel::Result<Directory> {
    Ok(Directory)
}

#[laravel::container::singleton]
async fn ledger() -> laravel::Result<Ledger> {
    Ok(Ledger)
}

#[laravel::container::singleton]
#[laravel::routing::stateful_handler]
struct SingletonFields {
    #[inject]
    _directory: Arc<Directory>,
    #[inject]
    _ledger: Arc<Ledger>,
}

impl SingletonFields {
    async fn index(&self) -> &'static str {
        "shared"
    }
}

#[laravel::container::bind]
#[laravel::routing::stateful_handler]
struct BoundFields {
    #[inject]
    _directory: Arc<Directory>,
}

impl BoundFields {
    async fn index(&self) -> &'static str {
        "fresh"
    }
}

#[tokio::test]
async fn a_manual_impl_resolves_the_controller_from_the_container() {
    let app = configure(|route| {
        route.get("/", ManualController::index);
    })
    .with_services(|services| {
        services.instance(ManualController);
    })
    .create();

    app.get("/").await.assert_ok().assert_see("manual");
}

#[tokio::test]
async fn singleton_and_bind_attributes_inject_fields_from_the_container() {
    let app = configure(|route| {
        route.get("/shared", SingletonFields::index);
        route.get("/fresh", BoundFields::index);
    })
    .with_services(|services| {
        services.discover(env!("CARGO_CRATE_NAME"));
    })
    .create();

    app.get("/shared").await.assert_ok().assert_see("shared");
    app.get("/fresh").await.assert_ok().assert_see("fresh");
}

#[tokio::test]
async fn a_controller_missing_from_the_container_is_a_server_error() {
    let app = configure(|route| {
        route.get("/", ManualController::index);
    })
    .create();

    app.get("/").await.assert_internal_server_error();
}

#[laravel::routing::stateful_handler]
struct Guarded {
    value: std::sync::Mutex<u32>,
}

impl Guarded {
    // The guard is dropped before the `.await`, so the future stays `Send`.
    async fn index(&self) -> String {
        let value = {
            let mut guard = self.value.lock().unwrap();
            *guard += 1;
            *guard
        };
        tokio::task::yield_now().await;
        value.to_string()
    }
}

#[tokio::test]
async fn a_guard_dropped_before_the_await_is_accepted() {
    let app = configure(|route| {
        route.get("/guarded", Guarded::index);
    })
    .with_services(|services| {
        services.instance(Guarded {
            value: std::sync::Mutex::new(0),
        });
    })
    .create();

    app.get("/guarded").await.assert_ok().assert_see("1");
}

#[laravel::routing::stateful_handler]
struct Singleton {
    instance: usize,
    hits: AtomicUsize,
    barrier: Barrier,
}

impl Singleton {
    // Every request has bumped the counter before any request is released from the barrier.
    async fn index(&self) -> String {
        self.hits.fetch_add(1, Ordering::SeqCst);
        self.barrier.wait().await;
        format!("{}:{}", self.instance, self.hits.load(Ordering::SeqCst))
    }
}

#[tokio::test]
async fn a_singleton_is_one_instance_shared_by_overlapping_requests() {
    const REQUESTS: usize = 8;
    let builds = Arc::new(AtomicUsize::new(0));
    let app = configure(|route| {
        route.get("/", Singleton::index);
    })
    .with_services({
        let builds = builds.clone();
        move |services| {
            services.singleton(move |_| {
                let instance = builds.fetch_add(1, Ordering::SeqCst);
                async move {
                    Ok(Singleton {
                        instance,
                        hits: AtomicUsize::new(0),
                        barrier: Barrier::new(REQUESTS),
                    })
                }
            });
        }
    })
    .create();

    // The barrier releases only when all handlers are suspended at once, so every request
    // saw all of the updates, and all of them ran on instance 0.
    let responses = all_at_once(REQUESTS, |_| app.get("/")).await;
    assert_eq!(texts(&responses), vec![format!("0:{REQUESTS}"); REQUESTS]);
    assert_eq!(builds.load(Ordering::SeqCst), 1);

    // A second round reuses the instance, so its counter continues and nothing is rebuilt.
    let responses = all_at_once(REQUESTS, |_| app.get("/")).await;
    assert_eq!(texts(&responses), vec![format!("0:{}", REQUESTS * 2); REQUESTS]);
    assert_eq!(builds.load(Ordering::SeqCst), 1);

    // The container resolves that same instance, and it holds every update.
    let resolved = Arc::<Singleton>::from(app.resolve::<Singleton>().await);
    assert!(Arc::ptr_eq(&resolved, &app.resolve::<Singleton>().await.into()));
    assert_eq!(resolved.hits.load(Ordering::SeqCst), REQUESTS * 2);
}

#[laravel::routing::stateful_handler]
struct Visits {
    count: AtomicUsize,
}

impl Visits {
    async fn record(&self) -> String {
        (self.count.fetch_add(1, Ordering::SeqCst) + 1).to_string()
    }
}

#[tokio::test]
async fn a_registered_instance_keeps_its_state_between_requests() {
    let visits = Arc::new(Visits {
        count: AtomicUsize::new(0),
    });
    let app = application(&visits, |route| {
        route.get("/", Visits::record);
    });

    for expected in ["1", "2", "3"] {
        app.get("/").await.assert_ok().assert_see(expected);
    }
    assert_eq!(visits.count.load(Ordering::SeqCst), 3);
}

// What every bound controller shares: a singleton dependency, and the barrier of one round.
struct Dependencies {
    builds: AtomicUsize,
    hits: AtomicUsize,
    barrier: Barrier,
}

#[laravel::routing::stateful_handler]
struct Scoped {
    id: usize,
    hits: AtomicUsize,
    shared: Arc<Dependencies>,
}

impl Scoped {
    // Updates its own counter on both sides of the barrier, while every other instance does the same.
    async fn index(&self) -> String {
        self.hits.fetch_add(1, Ordering::SeqCst);
        self.shared.hits.fetch_add(1, Ordering::SeqCst);
        self.shared.barrier.wait().await;
        self.hits.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        format!("{}:{}", self.id, self.hits.load(Ordering::SeqCst))
    }
}

fn dependencies(requests: usize) -> Arc<Dependencies> {
    Arc::new(Dependencies {
        builds: AtomicUsize::new(0),
        hits: AtomicUsize::new(0),
        barrier: Barrier::new(requests),
    })
}

fn bound_application(shared: &Arc<Dependencies>) -> Application {
    let shared = shared.clone();
    configure(|route| {
        route.get("/", Scoped::index);
    })
    .with_services(move |services| {
        services.bind(move |_| {
            let scoped = Scoped {
                id: shared.builds.fetch_add(1, Ordering::SeqCst),
                hits: AtomicUsize::new(0),
                shared: shared.clone(),
            };
            async move { Ok(scoped) }
        });
    })
    .create()
}

async fn assert_every_request_gets_its_own_controller(requests: usize) {
    let shared = dependencies(requests);
    let app = bound_application(&shared);

    let responses = all_at_once(requests, |_| app.get("/")).await;

    // Every instance counted only its own two updates, and each was built once for one request.
    let mut ids: Vec<usize> = texts(&responses)
        .iter()
        .map(|body| {
            let (id, hits) = body.split_once(':').unwrap();
            assert_eq!(hits, "2", "{body}");
            id.parse().unwrap()
        })
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, (0..requests).collect::<Vec<_>>());
    assert_eq!(shared.builds.load(Ordering::SeqCst), requests);
    assert_eq!(shared.hits.load(Ordering::SeqCst), requests);
}

#[tokio::test]
async fn a_bound_controller_is_built_for_every_overlapping_request() {
    assert_every_request_gets_its_own_controller(4).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_get_their_own_controller_and_share_its_dependencies() {
    assert_every_request_gets_its_own_controller(16).await;
}

#[tokio::test]
async fn a_bound_controller_does_not_keep_state_between_sequential_requests() {
    let shared = dependencies(1);
    let app = bound_application(&shared);

    app.get("/").await.assert_ok().assert_see("0:2");
    app.get("/").await.assert_ok().assert_see("1:2");
    assert_eq!(shared.builds.load(Ordering::SeqCst), 2);
    assert_eq!(shared.hits.load(Ordering::SeqCst), 2);
}

trait Greeting: Clone + Send + Sync + 'static {
    fn greet(&self) -> String;
}

#[derive(Clone)]
struct English;

impl Greeting for English {
    fn greet(&self) -> String {
        "hello".to_owned()
    }
}

#[derive(Clone)]
struct Pirate;

impl Greeting for Pirate {
    fn greet(&self) -> String {
        "ahoy".to_owned()
    }
}

#[laravel::routing::stateful_handler]
struct Greeter<G: Greeting, const REPEAT: usize = 1>
where
    G: Clone,
{
    greeting: G,
}

impl<G: Greeting, const REPEAT: usize> Greeter<G, REPEAT> {
    async fn index(&self, Params(name): Params<String>) -> String {
        vec![format!("{} {name}", self.greeting.greet()); REPEAT].join(", ")
    }
}

#[tokio::test]
async fn a_generic_controller_is_resolved_for_each_instantiation() {
    let app = configure(|route| {
        route.get("/english/{name}", Greeter::<English>::index);
        route.get("/pirate/{name}", Greeter::<Pirate, 2>::index);
    })
    .with_services(|services| {
        services.instance(Greeter::<English> { greeting: English });
        services.instance(Greeter::<Pirate, 2> { greeting: Pirate });
    })
    .create();

    app.get("/english/ada").await.assert_ok().assert_see("hello ada");
    app.get("/pirate/ada")
        .await
        .assert_ok()
        .assert_see("ahoy ada, ahoy ada");
}

#[tokio::test]
async fn an_unregistered_instantiation_is_a_server_error() {
    let app = configure(|route| {
        route.get("/english/{name}", Greeter::<English>::index);
    })
    .with_services(|services| {
        services.instance(Greeter::<Pirate> { greeting: Pirate });
    })
    .create();

    app.get("/english/ada").await.assert_internal_server_error();
}

#[derive(Deserialize)]
struct UserPath {
    account: String,
    user: u64,
}

#[laravel::query]
#[derive(Debug)]
struct Filter {
    #[default]
    q: String,
    #[default = 1]
    page: u32,
}

struct Clock(&'static str);

#[laravel::routing::stateful_handler]
struct Users {
    prefix: &'static str,
}

impl Users {
    async fn none(&self) -> String {
        self.prefix.to_owned()
    }

    async fn path(&self, Params(path): Params<UserPath>) -> String {
        format!("{}:{}:{}", self.prefix, path.account, path.user)
    }

    async fn query(&self, Query(filter): Query<Filter>) -> String {
        format!("{}:{}:{}", self.prefix, filter.q, filter.page)
    }

    async fn injected(&self, clock: Inject<Clock>, Params(path): Params<UserPath>) -> String {
        format!("{}:{}:{}", self.prefix, clock.0, path.user)
    }

    async fn everything(
        &self,
        Params(path): Params<UserPath>,
        Query(filter): Query<Filter>,
        clock: Inject<Clock>,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        Json(json!({
            "prefix": self.prefix,
            "account": path.account,
            "user": path.user,
            "q": filter.q,
            "page": filter.page,
            "clock": clock.0,
            "body": body,
        }))
    }

    async fn raw(&self, request: Request) -> String {
        format!("{}:{}", self.prefix, request.path())
    }

    async fn fallible(&self, Params(path): Params<UserPath>) -> laravel::Result<String> {
        if path.user == 0 {
            return Err(laravel::Error::new(
                laravel::http::StatusCode::NOT_FOUND,
                std::io::Error::other("missing"),
            ));
        }
        Ok(format!("{}:{}", self.prefix, path.user))
    }
}

async fn free_path(Params(path): Params<UserPath>) -> String {
    format!("free:{}:{}", path.account, path.user)
}

async fn free_everything(
    Params(_): Params<UserPath>,
    Query(_): Query<Filter>,
    _clock: Inject<Clock>,
    Json(body): Json<Value>,
) -> Json<Value> {
    Json(body)
}

fn extractor_app() -> Application {
    configure(|route| {
        route.get("/none", Users::none);
        route.get("/{account}/path/{user}", Users::path);
        route.get("/{account}/free/{user}", free_path);
        route.get("/query", Users::query);
        route.get("/{account}/injected/{user}", Users::injected);
        route.post("/{account}/everything/{user}", Users::everything);
        route.post("/{account}/free-everything/{user}", free_everything);
        route.post("/raw", Users::raw);
        route.get("/{account}/fallible/{user}", Users::fallible);
    })
    .with_services(|services| {
        services.instance(Users { prefix: "users" });
        services.instance(Clock("noon"));
    })
    .create()
}

#[tokio::test]
async fn a_method_without_extractors_is_a_handler() {
    extractor_app().get("/none").await.assert_ok().assert_see("users");
}

#[tokio::test]
async fn path_parameters_reach_the_method() {
    extractor_app()
        .get("/acme/path/7")
        .await
        .assert_ok()
        .assert_see("users:acme:7");
}

#[tokio::test]
async fn query_parameters_reach_the_method_with_their_defaults() {
    let app = extractor_app();
    app.get("/query?q=freight&page=3")
        .await
        .assert_ok()
        .assert_see("users:freight:3");
    app.get("/query").await.assert_ok().assert_see("users::1");
}

#[tokio::test]
async fn container_services_are_injected_beside_the_controller() {
    extractor_app()
        .get("/acme/injected/7")
        .await
        .assert_ok()
        .assert_see("users:noon:7");
}

#[tokio::test]
async fn path_query_service_and_json_body_work_together() {
    extractor_app()
        .post("/acme/everything/7?q=freight&page=2")
        .json(json!({ "item": [1, 2] }))
        .await
        .assert_ok()
        .assert_json(json!({
            "prefix": "users",
            "account": "acme",
            "user": 7,
            "q": "freight",
            "page": 2,
            "clock": "noon",
            "body": { "item": [1, 2] },
        }));
}

#[tokio::test]
async fn the_request_extractor_can_take_the_body_position() {
    extractor_app()
        .post("/raw")
        .json(json!({}))
        .await
        .assert_ok()
        .assert_see("users:/raw");
}

#[tokio::test]
async fn an_unparsable_path_parameter_fails_like_a_plain_function_handler() {
    let app = extractor_app();

    let stateful = app.get("/acme/path/not-a-number").await.status();
    let free = app.get("/acme/free/not-a-number").await.status();

    assert_eq!(stateful, free);
    assert!(stateful.is_client_error(), "{stateful}");
}

#[tokio::test]
async fn a_malformed_json_body_fails_like_a_plain_function_handler() {
    let app = extractor_app();

    let stateful = app
        .post("/acme/everything/7")
        .body("{ not json")
        .header("content-type", "application/json")
        .await
        .status();
    let free = app
        .post("/acme/free-everything/7")
        .body("{ not json")
        .header("content-type", "application/json")
        .await
        .status();

    assert_eq!(stateful, free);
    assert!(stateful.is_client_error(), "{stateful}");
}

#[tokio::test]
async fn an_unparsable_query_value_falls_back_to_its_default() {
    extractor_app()
        .get("/query?page=two")
        .await
        .assert_ok()
        .assert_see("users::1");
}

#[tokio::test]
async fn a_returned_error_becomes_its_response() {
    let app = extractor_app();
    app.get("/acme/fallible/3").await.assert_ok().assert_see("users:3");
    app.get("/acme/fallible/0").await.assert_not_found();
}

#[laravel::routing::stateful_handler]
struct Tickets {
    issued: AtomicUsize,
    barrier: Barrier,
}

impl Tickets {
    // Returns this request's ticket, and the tickets issued once every request has taken one.
    async fn take(&self) -> String {
        let ticket = self.issued.fetch_add(1, Ordering::SeqCst);
        self.barrier.wait().await;
        tokio::task::yield_now().await;
        format!("{ticket}:{}", self.issued.load(Ordering::SeqCst))
    }
}

async fn assert_every_ticket_is_issued_once(requests: usize) {
    let tickets = Arc::new(Tickets {
        issued: AtomicUsize::new(0),
        barrier: Barrier::new(requests),
    });
    let app = application(&tickets, |route| {
        route.get("/", Tickets::take);
    });

    let responses = all_at_once(requests, |_| app.get("/")).await;

    // One instance served everyone, handing out each ticket once, and no update was lost.
    let mut issued: Vec<usize> = texts(&responses)
        .iter()
        .map(|body| {
            let (ticket, total) = body.split_once(':').unwrap();
            assert_eq!(total, requests.to_string(), "{body}");
            ticket.parse().unwrap()
        })
        .collect();
    issued.sort_unstable();
    assert_eq!(issued, (0..requests).collect::<Vec<_>>());
    // The test's own handle is the instance the handlers used.
    assert_eq!(tickets.issued.load(Ordering::SeqCst), requests);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_requests_than_workers_share_one_instance() {
    assert_every_ticket_is_issued_once(16).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_requests_on_four_workers_lose_no_updates() {
    assert_every_ticket_is_issued_once(64).await;
}

#[derive(Deserialize)]
struct OrderPath {
    shop: String,
    order: u64,
}

#[laravel::query]
#[derive(Debug)]
struct Page {
    #[default]
    note: String,
    #[default = 1]
    page: u32,
}

struct Region(&'static str);

#[laravel::routing::stateful_handler]
struct Orders {
    served: AtomicUsize,
    barrier: Barrier,
}

impl Orders {
    // Extracts everything, then waits for the other requests, so each response proves that its
    // values weren't replaced by those of a request that overlapped it.
    async fn show(
        &self,
        Params(path): Params<OrderPath>,
        Query(page): Query<Page>,
        region: Inject<Region>,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        self.served.fetch_add(1, Ordering::SeqCst);
        self.barrier.wait().await;
        Json(json!({
            "shop": path.shop,
            "order": path.order,
            "note": page.note,
            "page": page.page,
            "region": region.0,
            "body": body,
            "served": self.served.load(Ordering::SeqCst),
        }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_request_keeps_its_own_extracted_values() {
    const REQUESTS: usize = 24;
    let orders = Arc::new(Orders {
        served: AtomicUsize::new(0),
        barrier: Barrier::new(REQUESTS),
    });
    let app = configure(|route| {
        route.post("/{shop}/orders/{order}", Orders::show);
    })
    .with_services(move |services| {
        services.instance_as(orders);
        services.instance(Region("emea"));
    })
    .create();

    let responses = all_at_once(REQUESTS, |number| {
        app.post(format!(
            "/shop-{number}/orders/{}?note=note-{number}&page={}",
            1000 + number,
            number + 1
        ))
        .json(json!({ "lines": [number, number * 2] }))
    })
    .await;

    for (number, response) in responses.iter().enumerate() {
        response.assert_ok().assert_json(json!({
            "shop": format!("shop-{number}"),
            "order": 1000 + number,
            "note": format!("note-{number}"),
            "page": number + 1,
            "region": "emea",
            "body": { "lines": [number, number * 2] },
            "served": REQUESTS,
        }));
    }
}

#[laravel::routing::stateful_handler]
struct Journal {
    arrived: AtomicUsize,
    entries: tokio::sync::Mutex<Vec<u32>>,
    requests: usize,
}

impl Journal {
    // Holds an async lock across suspension points. Every other request is waiting for the
    // lock, or about to, by the time the holder resumes, so the holder's two entries stay adjacent
    // only if the lock held.
    async fn record(&self, Params(id): Params<u32>) -> String {
        self.arrived.fetch_add(1, Ordering::SeqCst);
        let mut entries = self.entries.lock().await;
        entries.push(id);
        while self.arrived.load(Ordering::SeqCst) < self.requests {
            tokio::task::yield_now().await;
        }
        entries.push(id);
        id.to_string()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_async_guard_held_across_await_serializes_overlapping_requests() {
    const REQUESTS: usize = 16;
    let journal = Arc::new(Journal {
        arrived: AtomicUsize::new(0),
        entries: tokio::sync::Mutex::new(Vec::new()),
        requests: REQUESTS,
    });
    let app = application(&journal, |route| {
        route.get("/{id}", Journal::record);
    });

    let responses = all_at_once(REQUESTS, |number| app.get(format!("/{number}"))).await;

    assert_eq!(
        texts(&responses),
        (0..REQUESTS).map(|number| number.to_string()).collect::<Vec<_>>()
    );
    let entries = journal.entries.lock().await;
    assert_eq!(entries.len(), REQUESTS * 2);
    assert!(entries.chunks(2).all(|pair| pair[0] == pair[1]), "{entries:?}");
    let mut firsts: Vec<u32> = entries.chunks(2).map(|pair| pair[0]).collect();
    firsts.sort_unstable();
    assert_eq!(firsts, (0..REQUESTS as u32).collect::<Vec<_>>());
}

#[laravel::routing::stateful_handler]
struct Rendezvous {
    value: AtomicUsize,
    parked: Notify,
    release: Notify,
}

impl Rendezvous {
    // Reads the state before and after a suspension that another request ends.
    async fn park(&self) -> String {
        let before = self.value.fetch_add(1, Ordering::SeqCst) + 1;
        self.parked.notify_one();
        self.release.notified().await;
        format!("{before}:{}", self.value.load(Ordering::SeqCst))
    }

    async fn open(&self) -> &'static str {
        self.value.fetch_add(10, Ordering::SeqCst);
        self.release.notify_one();
        "opened"
    }
}

#[tokio::test]
async fn a_suspended_request_neither_blocks_the_runtime_nor_misses_later_updates() {
    let rendezvous = Arc::new(Rendezvous {
        value: AtomicUsize::new(0),
        parked: Notify::new(),
        release: Notify::new(),
    });
    let app = application(&rendezvous, |route| {
        route.get("/park", Rendezvous::park);
        route.get("/open", Rendezvous::open);
    });

    let parked = tokio::spawn(app.get("/park").into_future());
    within(rendezvous.parked.notified()).await;

    // The only thread is free to serve this request while the first one is suspended.
    app.get("/open").await.assert_ok().assert_see("opened");

    within(parked).await.unwrap().assert_ok().assert_see("1:11");
}

struct InFlight<'a>(&'a Slot);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

#[laravel::routing::stateful_handler]
struct Slot {
    live: AtomicUsize,
    dropped: AtomicUsize,
    entered: Notify,
    release: Notify,
}

impl Slot {
    async fn park(&self) -> &'static str {
        self.live.fetch_add(1, Ordering::SeqCst);
        let _in_flight = InFlight(self);
        self.entered.notify_one();
        self.release.notified().await;
        "finished"
    }

    async fn status(&self) -> String {
        format!(
            "{}:{}",
            self.live.load(Ordering::SeqCst),
            self.dropped.load(Ordering::SeqCst)
        )
    }
}

#[tokio::test]
async fn a_cancelled_request_is_dropped_and_the_controller_keeps_serving() {
    let slot = Arc::new(Slot {
        live: AtomicUsize::new(0),
        dropped: AtomicUsize::new(0),
        entered: Notify::new(),
        release: Notify::new(),
    });
    let app = application(&slot, |route| {
        route.get("/park", Slot::park);
        route.get("/status", Slot::status);
    });

    let request = tokio::spawn(app.get("/park").into_future());
    within(slot.entered.notified()).await;
    app.get("/status").await.assert_ok().assert_see("1:0");

    request.abort();
    assert!(within(request).await.unwrap_err().is_cancelled());

    // The handler's future was dropped at its suspension point, running its destructors.
    app.get("/status").await.assert_ok().assert_see("0:1");

    // The abandoned wait left nothing behind that a later request could consume or trip over.
    let next = tokio::spawn(app.get("/park").into_future());
    within(slot.entered.notified()).await;
    slot.release.notify_one();
    within(next).await.unwrap().assert_ok().assert_see("finished");
    app.get("/status").await.assert_ok().assert_see("0:2");
}

#[laravel::routing::stateful_handler]
struct Fragile {
    attempts: AtomicUsize,
    completed: AtomicUsize,
    entered: Barrier,
    gate: Semaphore,
}

impl Fragile {
    async fn wait(&self) -> &'static str {
        self.entered.wait().await;
        self.gate.acquire().await.unwrap().forget();
        self.completed.fetch_add(1, Ordering::SeqCst);
        "done"
    }

    async fn explode(&self) -> &'static str {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        panic!("the handler failed")
    }

    async fn status(&self) -> String {
        format!(
            "{}:{}",
            self.attempts.load(Ordering::SeqCst),
            self.completed.load(Ordering::SeqCst)
        )
    }
}

// The framework turns a handler panic into a 500 response, so the panic never reaches the
// runtime. Suspended requests keep waiting and the controller stays usable.
async fn assert_a_panic_leaves_the_other_requests_untouched() {
    const WAITERS: usize = 3;
    let fragile = Arc::new(Fragile {
        attempts: AtomicUsize::new(0),
        completed: AtomicUsize::new(0),
        entered: Barrier::new(WAITERS + 1),
        gate: Semaphore::new(0),
    });
    let app = application(&fragile, |route| {
        route.get("/wait", Fragile::wait);
        route.get("/explode", Fragile::explode);
        route.get("/status", Fragile::status);
    });

    let (waiting, ()) = tokio::join!(all_at_once(WAITERS, |_| app.get("/wait")), async {
        within(fragile.entered.wait()).await;

        app.get("/explode").await.assert_internal_server_error();
        app.get("/status").await.assert_ok().assert_see("1:0");

        fragile.gate.add_permits(WAITERS);
    });
    assert_eq!(texts(&waiting), vec!["done"; WAITERS]);

    app.get("/explode").await.assert_internal_server_error();
    app.get("/status").await.assert_ok().assert_see("2:3");
}

#[tokio::test]
async fn a_panic_on_the_only_thread_does_not_stop_the_runtime() {
    assert_a_panic_leaves_the_other_requests_untouched().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_on_a_worker_does_not_stop_its_siblings_or_the_worker() {
    assert_a_panic_leaves_the_other_requests_untouched().await;
}
