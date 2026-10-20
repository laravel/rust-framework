use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::db::{self, sqlx::Sqlite};
use laravel::event::{self, Event};
use laravel::testing::MakesHttpRequests;
use tokio::sync::Notify;

#[derive(Event)]
#[event(after_commit)]
struct OrderPlaced {
    id: i64,
}

#[derive(Event)]
#[event(after_commit)]
#[cfg(any())]
struct Excluded(DoesNotExist);

struct OrderAudited {
    id: i64,
}

#[derive(Event)]
#[event(after_commit)]
struct ReportFiled {
    id: i64,
}

#[derive(Default)]
struct Records {
    values: Mutex<Vec<String>>,
    notify: Notify,
}

impl Records {
    fn push(&self, value: impl Into<String>) {
        self.values.lock().unwrap().push(value.into());
        self.notify.notify_one();
    }

    fn all(&self) -> Vec<String> {
        self.values.lock().unwrap().clone()
    }
}

fn application() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), connection);
        })
        .with_services(|services| {
            services.instance(Records::default());
        })
        .with_events(|events, _| {
            events.listen(record_order);
            events.listen(|event: Event<OrderAudited>, records: Inject<Records>| async move {
                records.push(format!("audited {}", event.id));
            });
        })
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.post("/orders", place_order);
                routes.post("/orders/failed", fail_order);
            });
        })
        .create()
}

/// Records the order, reading the committed row through the connection pool.
async fn record_order(event: Event<OrderPlaced>, records: Inject<Records>) -> laravel::Result<()> {
    let orders: Option<i64> = db::connection_for::<Sqlite>()?
        .query("SELECT COUNT(*) FROM orders WHERE id = ?")
        .bind(event.id)
        .scalar()
        .await?;
    records.push(format!("placed {} ({} stored)", event.id, orders.unwrap_or_default()));
    Ok(())
}

async fn create_orders() -> laravel::Result<()> {
    db::connection_for::<Sqlite>()?
        .query("CREATE TABLE IF NOT EXISTS orders (id INTEGER PRIMARY KEY)")
        .statement()
        .await?;
    Ok(())
}

async fn insert_and_dispatch(tx: &mut db::Transaction<'_, Sqlite>, id: i64) -> laravel::Result<()> {
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(id).insert().await?;
    OrderPlaced { id }.dispatch().await
}

async fn place_order(records: Inject<Records>) -> laravel::Result<&'static str> {
    create_orders().await?;
    db::connection_for::<Sqlite>()?
        .transaction(async move |tx| {
            insert_and_dispatch(tx, 1).await?;
            event::dispatch(OrderAudited { id: 1 }).await?;
            assert_eq!(records.all(), ["audited 1"]);
            Ok(())
        })
        .await?;
    Ok("placed")
}

async fn fail_order() -> laravel::Result<&'static str> {
    create_orders().await?;
    db::connection_for::<Sqlite>()?
        .transaction(async |tx| {
            insert_and_dispatch(tx, 2).await?;
            Err(laravel::Error::msg(409, "Order rejected"))
        })
        .await
}

#[tokio::test]
async fn marked_events_dispatch_after_commit_and_are_discarded_on_rollback() {
    let app = application();

    app.post("/orders").await.assert_ok().assert_see("placed");
    assert_eq!(
        app.resolve::<Records>().await.all(),
        ["audited 1", "placed 1 (1 stored)"]
    );

    app.post("/orders/failed").await.assert_status(409);
    assert_eq!(
        app.resolve::<Records>().await.all(),
        ["audited 1", "placed 1 (1 stored)"]
    );
}

#[tokio::test]
async fn marked_events_dispatch_immediately_without_a_transaction() -> laravel::Result<()> {
    let app = application();
    app.scope(async {
        create_orders().await?;
        OrderPlaced { id: 3 }.dispatch().await
    })
    .await?;
    assert_eq!(app.resolve::<Records>().await.all(), ["placed 3 (0 stored)"]);
    Ok(())
}

#[tokio::test]
async fn events_held_by_another_connections_transaction_dispatch_when_it_commits() -> laravel::Result<()> {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            for name in ["primary", "reporting"] {
                let connection = ConnectionConfig::new("sqlite::memory:");
                config.database.connections.insert(name.into(), connection);
            }
        })
        .with_services(|services| {
            services.instance(Records::default());
        })
        .with_events(|events, _| {
            events.listen(|event: Event<ReportFiled>, records: Inject<Records>| async move {
                records.push(format!("filed {}", event.id));
            });
        })
        .create();
    let result: laravel::Result<()> = app
        .scope(async {
            db::connection_for::<Sqlite>()?
                .transaction(async |_| {
                    db::named_for::<Sqlite>("reporting")?
                        .transaction(async |_| event::dispatch(ReportFiled { id: 1 }).await)
                        .await?;
                    event::dispatch(ReportFiled { id: 2 }).await?;
                    Err(laravel::Error::msg(409, "Roll back the outer transaction"))
                })
                .await
        })
        .await;
    assert!(result.is_err());
    assert_eq!(app.resolve::<Records>().await.all(), ["filed 1"]);
    Ok(())
}

#[tokio::test]
async fn savepoint_events_wait_for_the_root_and_rolled_back_savepoints_discard_theirs() -> laravel::Result<()> {
    let app = application();
    let records = app.resolve::<Records>().await;
    app.scope(async {
        create_orders().await?;
        db::connection_for::<Sqlite>()?
            .transaction(async |tx| {
                let mut committed = tx.begin().await?;
                committed
                    .scope(async |savepoint| insert_and_dispatch(savepoint, 4).await)
                    .await?;
                committed.commit().await?;

                let mut rolled_back = tx.begin().await?;
                rolled_back
                    .scope(async |savepoint| insert_and_dispatch(savepoint, 5).await)
                    .await?;
                rolled_back.rollback().await?;
                Ok(())
            })
            .await
    })
    .await?;
    assert_eq!(records.all(), ["placed 4 (1 stored)"]);
    Ok(())
}

#[tokio::test]
async fn listener_failures_after_commit_keep_committed_data() -> laravel::Result<()> {
    #[derive(Event)]
    #[event(after_commit)]
    struct Rejected;

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), connection);
        })
        .with_events(|events, _| {
            events.listen(|_: Event<Rejected>| async { Err(laravel::Error::msg(500, "Listener failed")) });
        })
        .create();
    app.scope(async {
        create_orders().await?;
        let connection = db::connection_for::<Sqlite>()?;
        let error = connection
            .transaction(async |tx| {
                tx.query("INSERT INTO orders (id) VALUES (6)").insert().await?;
                event::dispatch(Rejected).await
            })
            .await
            .unwrap_err();
        assert!(error.is::<db::AfterCommitError>());
        let orders: Option<i64> = connection.query("SELECT COUNT(*) FROM orders").scalar().await?;
        assert_eq!(orders, Some(1));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn background_dispatch_is_scheduled_at_commit_and_discarded_on_rollback() -> laravel::Result<()> {
    let app = application();
    let records = app.resolve::<Records>().await;
    app.scope(async {
        create_orders().await?;
        let connection = db::connection_for::<Sqlite>()?;
        let rejected: laravel::Result<()> = connection
            .transaction(async |tx| {
                tx.query("INSERT INTO orders (id) VALUES (7)").insert().await?;
                OrderPlaced { id: 7 }.dispatch_background()?;
                Err(laravel::Error::msg(409, "Order rejected"))
            })
            .await;
        assert!(rejected.is_err());

        connection
            .transaction(async |tx| {
                tx.query("INSERT INTO orders (id) VALUES (8)").insert().await?;
                OrderPlaced { id: 8 }.dispatch_background()?;
                Ok(())
            })
            .await
    })
    .await?;
    assert!(records.all().is_empty());
    tokio::time::timeout(Duration::from_secs(5), records.notify.notified())
        .await
        .expect("background listener runs after commit");
    assert_eq!(records.all(), ["placed 8 (1 stored)"]);
    Ok(())
}

#[tokio::test]
async fn fakes_record_marked_events_when_the_transaction_commits() -> laravel::Result<()> {
    let app = application();
    let at: laravel::time::Timestamp = "2026-10-20T12:00:00Z".parse().unwrap();
    app.scope(async {
        create_orders().await?;
        let events = Arc::new(event::fake().only::<OrderPlaced>());
        let connection = db::connection_for::<Sqlite>()?;
        let rejected: laravel::Result<()> = connection
            .transaction(async |tx| {
                insert_and_dispatch(tx, 9).await?;
                event::dispatch_background(OrderPlaced { id: 10 })?;
                Err(laravel::Error::msg(409, "Order rejected"))
            })
            .await;
        assert!(rejected.is_err());
        events.assert_nothing_dispatched();

        app.travel_to(at);
        connection
            .transaction({
                let events = Arc::clone(&events);
                let app = app.clone();
                async move |tx| {
                    insert_and_dispatch(tx, 11).await?;
                    event::dispatch_background(OrderPlaced { id: 12 })?;
                    events.assert_nothing_dispatched();
                    app.travel_to("2026-10-20T13:00:00Z".parse::<laravel::time::Timestamp>().unwrap());
                    Ok(())
                }
            })
            .await?;
        let ids: Vec<_> = events
            .dispatched::<OrderPlaced>()
            .iter()
            .map(|event| event.id)
            .collect();
        assert_eq!(ids, [11, 12]);
        for event in events.dispatched::<OrderPlaced>() {
            assert_eq!(event.metadata().occurred_at, at);
            assert_eq!(event.metadata().invocation_id, None);
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;
    assert!(app.resolve::<Records>().await.all().is_empty());
    Ok(())
}

#[tokio::test]
async fn metadata_precedes_commit_for_whole_events_and_deferred_listeners() -> laravel::Result<()> {
    let at: laravel::time::Timestamp = "2026-10-20T12:00:00Z".parse().unwrap();
    let committed_at: laravel::time::Timestamp = "2026-10-20T13:00:00Z".parse().unwrap();
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            config
                .database
                .connections
                .insert("primary".into(), ConnectionConfig::new("sqlite::memory:"));
        })
        .with_events(move |events, _| {
            let whole = sent.clone();
            events.listen(move |event: Event<OrderPlaced>| {
                let whole = whole.clone();
                async move { whole.send(("whole", event.id, event.metadata().clone())).unwrap() }
            });
            let immediate = sent.clone();
            events.listen(move |event: Event<OrderAudited>| {
                let immediate = immediate.clone();
                async move {
                    immediate
                        .send(("immediate", event.id, event.metadata().clone()))
                        .unwrap()
                }
            });
            events.listen_after_commit(move |event: Event<OrderAudited>| {
                let sent = sent.clone();
                async move { sent.send(("deferred", event.id, event.metadata().clone())).unwrap() }
            });
        })
        .create();
    for background in [false, true] {
        app.travel_to(at);
        app.scope(async {
            db::connection_for::<Sqlite>()?
                .transaction(async |_| {
                    if background {
                        event::dispatch_background(OrderPlaced { id: 41 })?;
                        event::dispatch_background(OrderAudited { id: 42 })?;
                    } else {
                        event::dispatch(OrderPlaced { id: 41 }).await?;
                        event::dispatch(OrderAudited { id: 42 }).await?;
                    }
                    app.travel_to(committed_at);
                    Ok(())
                })
                .await
        })
        .await?;
        let mut delivered = Vec::new();
        for _ in 0..3 {
            let (stage, id, metadata) = tokio::time::timeout(Duration::from_secs(5), received.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(metadata.occurred_at, at, "{stage}, background={background}");
            assert_eq!(metadata.invocation_id, None);
            delivered.push((stage, id));
        }
        delivered.sort_unstable();
        assert_eq!(delivered, [("deferred", 42), ("immediate", 42), ("whole", 41)]);
    }
    Ok(())
}

struct OrderShipped {
    id: i64,
}

#[laravel::event::listener(after_commit)]
async fn notify_customer(event: Event<OrderShipped>, records: Inject<Records>) {
    records.push(format!("notified {}", event.id));
}

fn shipping_application(events: impl Fn(&mut event::Dispatcher) + Send + Sync + 'static) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), connection);
        })
        .with_services(|services| {
            services.instance(Records::default());
        })
        .with_events(move |dispatcher, _| events(dispatcher))
        .create()
}

async fn record_shipment(event: Event<OrderShipped>, records: Inject<Records>) {
    records.push(format!("shipped {}", event.id));
}

async fn ship(id: i64, outcome: laravel::Result<()>) -> laravel::Result<()> {
    db::connection_for::<Sqlite>()?
        .transaction(async move |_| {
            event::dispatch(OrderShipped { id }).await?;
            outcome
        })
        .await
}

#[tokio::test]
async fn after_commit_listeners_wait_while_the_others_run_immediately() -> laravel::Result<()> {
    let app = shipping_application(|events| {
        events.listen_after_commit(notify_customer);
        events.listen(record_shipment);
    });
    let records = app.resolve::<Records>().await;
    app.scope(async {
        assert!(
            ship(1, Err(laravel::Error::msg(409, "Shipment rejected")))
                .await
                .is_err()
        );
        assert_eq!(records.all(), ["shipped 1"]);

        db::connection_for::<Sqlite>()?
            .transaction({
                let records = records.clone();
                async move |_| {
                    event::dispatch(OrderShipped { id: 2 }).await?;
                    assert_eq!(records.all(), ["shipped 1", "shipped 2"]);
                    Ok(())
                }
            })
            .await?;
        assert_eq!(records.all(), ["shipped 1", "shipped 2", "notified 2"]);

        event::dispatch(OrderShipped { id: 3 }).await
    })
    .await?;
    assert_eq!(
        records.all(),
        ["shipped 1", "shipped 2", "notified 2", "notified 3", "shipped 3"]
    );
    Ok(())
}

#[tokio::test]
async fn tagged_after_commit_listeners_are_discovered_and_failures_follow_the_commit() -> laravel::Result<()> {
    let app = shipping_application(|events| {
        events.discover(env!("CARGO_CRATE_NAME"));
        events.listen_after_commit(|_: Event<OrderShipped>| async {
            Err(laravel::Error::msg(500, "Notification failed"))
        });
    });
    let error = app.scope(ship(4, Ok(()))).await.unwrap_err();
    assert!(error.is::<db::AfterCommitError>());
    assert_eq!(app.resolve::<Records>().await.all(), ["notified 4"]);
    Ok(())
}

#[tokio::test]
async fn background_after_commit_listeners_are_scheduled_separately_at_commit() -> laravel::Result<()> {
    let app = shipping_application(|events| {
        events.listen_after_commit(notify_customer);
        events.listen(record_shipment);
    });
    let records = app.resolve::<Records>().await;
    let wait_for = |count: usize| {
        let records = records.clone();
        async move {
            while records.all().len() < count {
                tokio::time::timeout(Duration::from_secs(5), records.notify.notified())
                    .await
                    .expect("background listener runs");
            }
        }
    };
    app.scope(async {
        let connection = db::connection_for::<Sqlite>()?;
        let shipped = wait_for(1);
        let rejected: laravel::Result<()> = connection
            .transaction(async move |_| {
                event::dispatch_background(OrderShipped { id: 5 })?;
                shipped.await;
                Err(laravel::Error::msg(409, "Shipment rejected"))
            })
            .await;
        assert!(rejected.is_err());

        let shipped = wait_for(2);
        let records = records.clone();
        connection
            .transaction(async move |_| {
                event::dispatch_background(OrderShipped { id: 6 })?;
                shipped.await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                assert_eq!(records.all(), ["shipped 5", "shipped 6"]);
                Ok(())
            })
            .await
    })
    .await?;
    wait_for(3).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(records.all(), ["shipped 5", "shipped 6", "notified 6"]);
    Ok(())
}
