use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::container::{Inject, Registrar};
use laravel::event::{self, Event, listener};
use laravel::foundation::ServiceProvider;
use laravel::testing::MakesHttpRequests;
use tokio::sync::{Barrier, Notify};

#[derive(Default)]
struct Records(Mutex<Vec<String>>);
impl Records {
    fn push(&self, value: impl Into<String>) {
        self.0.lock().unwrap().push(value.into());
    }
    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}
#[derive(Event)]
struct OrderPlaced {
    id: u64,
}
struct Empty;

fn configure() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.debug = true;
        })
        .with_services(|services| {
            services.instance(Records::default());
        })
}

async fn record(event: Event<OrderPlaced>, records: Inject<Records>) {
    records.push(event.id.to_string());
}
async fn place_order() -> laravel::Result<&'static str> {
    OrderPlaced { id: 42 }.dispatch().await?;
    Ok("placed")
}

#[tokio::test]
async fn handlers_dispatch_to_functions_with_injected_services() {
    struct Prefix(&'static str);
    async fn receipt(
        event: Event<OrderPlaced>,
        records: Inject<Records>,
        prefix: Inject<Prefix>,
    ) -> laravel::Result<()> {
        records.push(format!("{} {}", prefix.0, event.id));
        Ok(())
    }
    let app = configure()
        .with_services(|services| {
            services.instance(Prefix("receipt"));
        })
        .with_events(|events, _| {
            events.listen(record).listen(receipt);
        })
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.post("/orders", place_order);
            });
        })
        .create();
    app.post("/orders").await.assert_ok().assert_see("placed");
    assert_eq!(app.resolve::<Records>().await.all(), ["42", "receipt 42"]);
}

#[tokio::test]
async fn metadata_records_dispatch_time_and_originating_request_in_fake_snapshots() {
    let at: laravel::time::Timestamp = "2026-10-20T12:34:56.123456789Z".parse().unwrap();
    let later: laravel::time::Timestamp = "2026-10-20T13:00:00Z".parse().unwrap();
    let app = configure()
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.get("/metadata", || async {
                    event::dispatch(OrderPlaced { id: 1 }).await?;
                    event::dispatch_background(OrderPlaced { id: 2 })?;
                    Ok::<_, laravel::Error>("recorded")
                });
            });
        })
        .create();
    let events = app.scope(async { event::fake().only::<OrderPlaced>() }).await;
    app.travel_to(at);
    app.get("/metadata")
        .header("x-request-id", "timeline-origin")
        .await
        .assert_ok()
        .assert_header("x-request-id", "timeline-origin");
    let recorded = events.dispatched::<OrderPlaced>();
    assert_eq!(recorded.len(), 2);
    assert_eq!([recorded[0].id, recorded[1].id], [1, 2]);
    for event in &recorded {
        assert_eq!(event.metadata().occurred_at, at);
        assert_eq!(
            event.metadata().invocation_id.as_ref().unwrap().as_str(),
            "timeline-origin"
        );
        assert_eq!(event.clone().metadata(), event.metadata());
    }

    app.travel_to(later);
    let response = app.get("/metadata").await;
    response.assert_ok();
    let request_id = response.header("x-request-id").unwrap();
    assert_ne!(request_id, "timeline-origin");
    for event in &events.dispatched::<OrderPlaced>()[2..] {
        assert_eq!(event.metadata().occurred_at, later);
        assert_eq!(event.metadata().invocation_id.as_ref().unwrap().as_str(), request_id);
    }
    assert_eq!(recorded[0].metadata().occurred_at, at);

    let dispatch = event::dispatch(OrderPlaced { id: 3 });
    app.travel_to(at);
    app.scope(dispatch).await.unwrap();
    let recorded = events.dispatched::<OrderPlaced>();
    assert_eq!(recorded.len(), 5);
    assert_eq!(recorded[4].metadata().occurred_at, at);
    assert_eq!(recorded[4].metadata().invocation_id, None);
}

#[tokio::test]
async fn derived_generic_events_dispatch_themselves() {
    #[derive(Event)]
    struct Imported<T>(T);

    let app = configure()
        .with_events(|events, _| {
            events.listen(|event: Event<Imported<u64>>, records: Inject<Records>| async move {
                records.push(format!("imported {}", event.0));
            });
        })
        .create();
    app.scope(async {
        Imported(7_u64).dispatch().await.unwrap();
        Imported("unheard").dispatch().await.unwrap();
    })
    .await;
    assert_eq!(app.resolve::<Records>().await.all(), ["imported 7"]);
}

#[tokio::test]
async fn providers_and_builder_hooks_see_final_config_and_preserve_order() {
    struct OrdersProvider(&'static str);
    impl ServiceProvider for OrdersProvider {
        fn register(&self, app: &mut Registrar) {
            assert!(app.config().app.debug);
            let name = self.0;
            app.events()
                .listen(move |_: Event<Empty>, records: Inject<Records>| async move {
                    records.push(name);
                });
        }
    }
    let app = configure()
        .with_providers(|providers| {
            providers.add(OrdersProvider("first provider"));
            providers.add(OrdersProvider("second provider"));
        })
        .with_events(|events, _| {
            events.listen(|_: Event<Empty>, records: Inject<Records>| async move {
                records.push("first hook");
            });
        })
        .with_events(|events, _| {
            events.listen(|_: Event<Empty>, records: Inject<Records>| async move {
                records.push("second hook");
            });
        })
        .with_events(|events, _| {
            events.listen(|_: Event<Empty>, records: Inject<Records>| async move {
                records.push("third hook");
            });
        })
        .create();
    app.scope(event::dispatch(Empty)).await.unwrap();
    assert_eq!(
        app.resolve::<Records>().await.all(),
        [
            "first provider",
            "second provider",
            "first hook",
            "second hook",
            "third hook"
        ]
    );
}

#[tokio::test]
async fn one_owned_non_clone_payload_is_shared_and_released() {
    struct Payload {
        drops: Arc<AtomicUsize>,
    }
    impl Drop for Payload {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    let drops = Arc::new(AtomicUsize::new(0));
    let addresses = Arc::new(Mutex::new(Vec::new()));
    let app = configure()
        .with_events({
            let addresses = Arc::clone(&addresses);
            move |events, _| {
                for _ in 0..2 {
                    let addresses = Arc::clone(&addresses);
                    events.listen(move |event: Event<Payload>| {
                        let addresses = Arc::clone(&addresses);
                        async move {
                            let clone = event.clone();
                            assert!(std::ptr::eq(&*event, &*clone));
                            addresses.lock().unwrap().push((&*event as *const Payload) as usize);
                            tokio::task::yield_now().await;
                        }
                    });
                }
            }
        })
        .create();
    app.scope(event::dispatch(Payload {
        drops: Arc::clone(&drops),
    }))
    .await
    .unwrap();
    let addresses = addresses.lock().unwrap();
    assert_eq!(addresses.len(), 2);
    assert_eq!(addresses[0], addresses[1]);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn dispatch_without_listeners_succeeds_and_exact_types_are_used() {
    let app = configure()
        .with_events(|events, _| {
            events.listen(record);
        })
        .create();
    app.scope(event::dispatch(Empty)).await.unwrap();
    assert!(app.resolve::<Records>().await.all().is_empty());
    app.scope(event::dispatch(OrderPlaced { id: 7 })).await.unwrap();
    assert_eq!(app.resolve::<Records>().await.all(), ["7"]);
}

#[tokio::test]
async fn returning_early_only_skips_that_listeners_work() {
    let app = configure()
        .with_events(|events, _| {
            events
                .listen(|event: Event<OrderPlaced>| async move {
                    if event.id == 0 {
                        return Ok(());
                    }
                    Err(laravel::Error::msg(500, "unexpected order"))
                })
                .listen(record);
        })
        .create();
    app.scope(event::dispatch(OrderPlaced { id: 0 })).await.unwrap();
    assert_eq!(app.resolve::<Records>().await.all(), ["0"]);
}

async fn failing(_: Event<OrderPlaced>) -> laravel::Result<()> {
    Err(std::io::Error::other("audit unavailable").into())
}

#[tokio::test]
async fn errors_preserve_their_type_stop_later_listeners_and_reach_http_reporting() {
    let app = configure()
        .with_events(|events, _| {
            events.listen(failing).listen(record);
        })
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.post("/orders", place_order);
            });
        })
        .create();
    let error = app.scope(event::dispatch(OrderPlaced { id: 1 })).await.unwrap_err();
    assert!(error.is::<std::io::Error>());
    app.post("/orders")
        .await
        .assert_server_error()
        .assert_reported::<std::io::Error>();
    assert!(app.resolve::<Records>().await.all().is_empty());
}

#[tokio::test]
async fn missing_injection_is_a_dispatch_error_naming_the_listener_and_service() {
    struct Missing;
    async fn needs_missing(_: Event<Empty>, _: Inject<Missing>) {}
    let app = configure()
        .with_events(|events, _| {
            events.listen(needs_missing);
        })
        .create();
    let error = app.scope(event::dispatch(Empty)).await.unwrap_err().to_string();
    assert!(error.contains("needs_missing"), "{error}");
    assert!(error.contains("Missing"), "{error}");
    assert!(error.contains("register it"), "{error}");
}

#[test]
fn listeners_can_dispatch_other_events_without_deadlocking() {
    let (sent, received) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                async fn nested(_: Event<Empty>) -> laravel::Result<()> {
                    event::dispatch(OrderPlaced { id: 9 }).await
                }
                let app = configure()
                    .with_events(|events, _| {
                        events.listen(nested).listen(record);
                    })
                    .create();
                app.scope(event::dispatch(Empty)).await.unwrap();
                sent.send(app.resolve::<Records>().await.all()).unwrap();
            });
    });
    assert_eq!(
        received
            .recv_timeout(Duration::from_secs(5))
            .expect("nested dispatch completed"),
        ["9"]
    );
    thread.join().unwrap();
}

#[tokio::test]
async fn concurrent_dispatches_overlap_and_keep_their_own_context() {
    let barrier = Arc::new(Barrier::new(2));
    let app = configure()
        .with_events(move |events, _| {
            events.listen(move |event: Event<OrderPlaced>, records: Inject<Records>| {
                let barrier = Arc::clone(&barrier);
                async move {
                    assert_eq!(
                        laravel::once(|| async { laravel::context::get::<u64>("order").unwrap() }).await,
                        event.id
                    );
                    barrier.wait().await;
                    assert_eq!(laravel::context::get::<u64>("order"), Some(event.id));
                    records.push(event.id.to_string());
                }
            });
        })
        .create();
    tokio::time::timeout(Duration::from_secs(5), async {
        let (first, second) = tokio::join!(
            app.scope(async {
                laravel::context::add("order", 1u64);
                event::dispatch(OrderPlaced { id: 1 }).await
            }),
            app.scope(async {
                laravel::context::add("order", 2u64);
                event::dispatch(OrderPlaced { id: 2 }).await
            }),
        );
        first.unwrap();
        second.unwrap();
    })
    .await
    .expect("dispatches do not serialize each other");
    let mut records = app.resolve::<Records>().await.all();
    records.sort();
    assert_eq!(records, ["1", "2"]);
}

#[tokio::test]
async fn cancelling_dispatch_drops_current_work_and_skips_remaining_listeners() {
    struct Cancelled {
        dropped: Arc<AtomicUsize>,
    }
    impl Drop for Cancelled {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    let entered = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicUsize::new(0));
    let app = configure()
        .with_events({
            let entered = Arc::clone(&entered);
            move |events, _| {
                events
                    .listen(move |event: Event<Cancelled>| {
                        let entered = Arc::clone(&entered);
                        async move {
                            entered.notify_one();
                            std::future::pending::<()>().await;
                            drop(event);
                        }
                    })
                    .listen(|_: Event<Cancelled>, records: Inject<Records>| async move {
                        records.push("must not run");
                    });
            }
        })
        .create();
    {
        let future = app.scope(event::dispatch(Cancelled {
            dropped: Arc::clone(&dropped),
        }));
        tokio::pin!(future);
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! { _ = &mut future => panic!("listener must remain pending"), () = entered.notified() => {} }
        })
        .await
        .unwrap();
    }
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert!(app.resolve::<Records>().await.all().is_empty());
}

mod discovered {
    use super::*;
    #[listener]
    async fn z_last(event: Event<OrderPlaced>, records: Inject<Records>) -> laravel::Result<()> {
        records.push(format!("z {}", event.id));
        Ok(())
    }
    #[listener]
    async fn a_first(event: Event<OrderPlaced>, records: Inject<Records>) {
        records.push(format!("a {}", event.id));
    }
    mod nested {
        use super::*;
        #[listener]
        async fn middle(event: Event<OrderPlaced>, records: Inject<Records>) {
            records.push(format!("nested {}", event.id));
        }
    }
    #[listener]
    #[cfg(any())]
    async fn excluded(_: Event<DoesNotExist>) {
        unreachable!();
    }
    #[cfg_attr(all(), listener)]
    async fn conditional(event: Event<Empty>, records: Inject<Records>) {
        records.push("conditional");
        drop(event);
    }
}

#[tokio::test]
async fn custom_crate_discovery_is_opt_in_scoped_sorted_idempotent_and_per_application() {
    let manual = configure()
        .with_events(|events, _| {
            events.listen(record);
        })
        .create();
    manual.scope(event::dispatch(OrderPlaced { id: 1 })).await.unwrap();
    assert_eq!(manual.resolve::<Records>().await.all(), ["1"]);
    for id in [2, 3] {
        let app = configure()
            .with_events(|events, _| {
                events.discover("unregistered-package");
                events.listen(record);
                events
                    .discover(env!("CARGO_CRATE_NAME"))
                    .discover(env!("CARGO_CRATE_NAME"));
            })
            .create();
        app.scope(event::dispatch(OrderPlaced { id })).await.unwrap();
        assert_eq!(
            app.resolve::<Records>().await.all(),
            [
                id.to_string(),
                format!("a {id}"),
                format!("nested {id}"),
                format!("z {id}")
            ]
        );
        app.scope(event::dispatch(Empty)).await.unwrap();
        assert_eq!(app.resolve::<Records>().await.all().last().unwrap(), "conditional");
    }
}

#[tokio::test]
async fn commands_dispatch_inside_their_application_context() {
    use laravel::console::clap;
    use laravel::testing::MakesConsoleRequests;
    #[derive(clap::Parser)]
    #[command(name = "place-order")]
    struct PlaceOrder;
    #[laravel::console::command]
    impl PlaceOrder {
        async fn handle(self) -> laravel::Result<()> {
            event::dispatch(OrderPlaced { id: 12 }).await
        }
    }
    let app = configure()
        .with_events(|events, _| {
            events.listen(record);
        })
        .with_commands(|commands, _| {
            commands.add::<PlaceOrder>();
        })
        .create();
    app.command("place-order").await.assert_successful();
    assert_eq!(app.resolve::<Records>().await.all(), ["12"]);
}

#[tokio::test]
#[should_panic(expected = "laravel::event::dispatch()")]
async fn missing_context_names_the_helper() {
    event::dispatch(Empty).await.unwrap();
}

#[tokio::test]
async fn events_may_be_dispatched_while_booting_and_building_services() {
    struct Warmed;
    let app = configure()
        .with_services(|services| {
            services.singleton(|_| async {
                event::dispatch(Empty).await?;
                Ok(Warmed)
            });
        })
        .booted(|_| async { event::dispatch_background(Empty) })
        .create();

    app.boot().await.unwrap();
    app.resolve::<Warmed>().await;
}

#[tokio::test]
async fn background_dispatch_returns_before_listeners_and_keeps_request_context() {
    struct Gate {
        entered: Notify,
        release: Notify,
        finished: Notify,
    }
    async fn slow(event: Event<OrderPlaced>, gate: Inject<Gate>, records: Inject<Records>) {
        assert!(laravel::context::Context::current().unwrap().is_request());
        assert!(laravel::config().app.debug);
        assert_eq!(laravel::context::get::<u64>("order"), Some(event.id));
        gate.entered.notify_one();
        gate.release.notified().await;
        assert_eq!(
            event.metadata().occurred_at,
            "2026-10-20T12:00:00Z".parse::<laravel::time::Timestamp>().unwrap()
        );
        assert_eq!(
            event.metadata().invocation_id.as_ref().unwrap().as_str(),
            "background-origin"
        );
        records.push(event.id.to_string());
        gate.finished.notify_one();
    }
    async fn place() -> laravel::Result<&'static str> {
        laravel::context::add("order", 21u64);
        event::dispatch_background(OrderPlaced { id: 21 })?;
        Ok("scheduled")
    }
    let app = configure()
        .with_services(|services| {
            services.instance(Gate {
                entered: Notify::new(),
                release: Notify::new(),
                finished: Notify::new(),
            });
        })
        .with_events(|events, _| {
            events.listen(slow);
        })
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.get("/background", place);
            });
        })
        .create();
    app.travel_to("2026-10-20T12:00:00Z".parse::<laravel::time::Timestamp>().unwrap());
    tokio::time::timeout(
        Duration::from_secs(5),
        app.get("/background")
            .header("x-request-id", "background-origin")
            .send(),
    )
    .await
    .unwrap()
    .assert_ok()
    .assert_see("scheduled");
    let gate = app.resolve::<Gate>().await;
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    assert!(app.resolve::<Records>().await.all().is_empty());
    app.travel_to("2026-10-20T13:00:00Z".parse::<laravel::time::Timestamp>().unwrap());
    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), gate.finished.notified())
        .await
        .unwrap();
    assert_eq!(app.resolve::<Records>().await.all(), ["21"]);
}

#[tokio::test]
async fn background_failures_and_panics_are_reported_once_and_stop_later_listeners() {
    for panic in [false, true] {
        let reported = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::new(Notify::new());
        let app = configure()
            .with_exceptions({
                let reported = Arc::clone(&reported);
                let finished = Arc::clone(&finished);
                move |exceptions, _| {
                    exceptions.report_all(move |error| {
                        reported.lock().unwrap().push(error.to_string());
                        finished.notify_one();
                    });
                }
            })
            .with_events(move |events, _| {
                events
                    .listen(move |_: Event<OrderPlaced>| async move {
                        assert!(!panic, "listener panicked");
                        Err::<(), _>(std::io::Error::other("listener failed").into())
                    })
                    .listen(record);
            })
            .create();
        app.scope(async {
            event::dispatch_background(OrderPlaced { id: 1 }).unwrap();
        })
        .await;
        tokio::time::timeout(Duration::from_secs(5), finished.notified())
            .await
            .unwrap();
        let reported = reported.lock().unwrap().clone();
        assert_eq!(reported.len(), 1);
        assert!(reported[0].contains(if panic { "listener panicked" } else { "listener failed" }));
        assert!(app.resolve::<Records>().await.all().is_empty());
    }
}
