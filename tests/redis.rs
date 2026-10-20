#![cfg(feature = "redis")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use laravel::Application;
use laravel::config::Env;
use laravel::config::redis::{ConnectionConfig, Redis};
use laravel::redis::client::{self, aio::ConnectionLike};
use laravel::redis::{self, Commands, Message, RedisManager, Subscription};
use laravel::stream::StreamExt;
use laravel::testing::MakesHttpRequests;

/// The server for tests marked `#[ignore]`, such as `redis://127.0.0.1:6379`. They use databases 14 and 15.
fn server() -> String {
    std::env::var("OMEGA_TEST_REDIS_URL").expect("OMEGA_TEST_REDIS_URL points to a disposable Redis server")
}

fn manager(connections: impl IntoIterator<Item = (&'static str, ConnectionConfig)>) -> RedisManager {
    let mut config = Redis::default();
    config.connections.clear();
    for (name, connection) in connections {
        config.add_connection(name, connection);
    }

    RedisManager::new(&config)
}

/// A key no other test or run uses...
fn key(name: &str) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nanos = std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos();

    format!("omega-test:{name}:{nanos}:{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

#[test]
fn lookups_fail_for_undefined_and_invalid_connections_without_revealing_credentials() {
    let manager = manager([
        (
            "invalid",
            ConnectionConfig::new("redis://app:secret@127.0.0.1:6379/not-a-database"),
        ),
        (
            "sharded",
            ConnectionConfig::cluster(["redis://10.0.0.1:6379"]).database(2),
        ),
    ]);

    let undefined = manager.named("missing").unwrap_err().to_string();
    let invalid = manager.named("invalid").unwrap_err().to_string();
    let sharded = manager.named("sharded").unwrap_err().to_string();
    let default = manager.connection().unwrap_err().to_string();

    assert_eq!(undefined, "Redis connection `missing` is not defined");
    assert!(
        invalid.starts_with("Redis connection `invalid` is invalid"),
        "{invalid}"
    );
    assert!(!invalid.contains("secret"), "{invalid}");
    assert_eq!(
        sharded,
        "Redis connection `sharded` is a cluster, which only has database 0"
    );
    assert_eq!(default, "Redis connection `default` is not defined");
}

#[tokio::test]
async fn lookups_never_connect_and_the_first_command_reports_the_failure() {
    let manager = manager([("default", ConnectionConfig::new("redis://127.0.0.1:1"))]);

    let mut connection = manager.connection().unwrap();
    let error = connection.get("name").await.unwrap_err();

    assert_eq!(connection.name(), "default");
    assert!(error.is_io_error(), "{error:?}");
}

#[tokio::test]
async fn tls_connections_reach_the_handshake() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            drop(socket);
        }
    });
    let manager = manager([("default", ConnectionConfig::new(format!("rediss://127.0.0.1:{port}")))]);

    let error = manager.connection().unwrap().ping().await.unwrap_err();

    assert!(error.is_io_error(), "{error:?}");
}

#[tokio::test]
async fn replacing_a_connection_applies_to_future_lookups_only() {
    let manager = manager([("reports", ConnectionConfig::new("redis://127.0.0.1:6379/1"))]);
    let before = manager.named("reports").unwrap();

    manager.add_connection("reports", ConnectionConfig::new("redis://127.0.0.1:6379/1").database(2));

    assert_eq!(before.get_db(), 1);
    assert_eq!(manager.named("reports").unwrap().get_db(), 2);
}

#[tokio::test]
async fn dedicated_connections_and_subscriptions_need_a_single_server() {
    let manager = manager([("sharded", ConnectionConfig::cluster(["redis://127.0.0.1:1"]))]);
    let connection = manager.named("sharded").unwrap();

    let dedicated = connection.dedicated().await.unwrap_err().to_string();
    let Err(subscription) = connection.subscribe("orders").await else {
        panic!("a cluster connection subscribed");
    };

    assert_eq!(
        dedicated,
        "Redis connection `sharded` is a cluster, which doesn't support dedicated connections"
    );
    assert_eq!(
        subscription.to_string(),
        "Redis connection `sharded` is a cluster, which doesn't support subscriptions"
    );
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn handlers_run_commands_on_the_default_and_named_connections() {
    let url = server();
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config
                .redis
                .add_connection("default", ConnectionConfig::new(url.clone()).database(14));
            config
                .redis
                .add_connection("cache", ConnectionConfig::new(url).database(15));
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.post("/names/{key}", |key: laravel::routing::Params<String>| async move {
                    redis::connection()?.set(key.0.as_str(), "Taylor").await?;
                    Ok::<_, laravel::Error>("stored")
                });
                route.get("/names/{key}", |key: laravel::routing::Params<String>| async move {
                    let default = redis::connection()?.get(key.0.as_str()).await?;
                    let cache = redis::named("cache")?.get(key.0.as_str()).await?;
                    Ok::<_, laravel::Error>(format!("{default:?} {cache:?}"))
                });
            });
        })
        .create();
    let key = key("handlers");

    app.post(&format!("/names/{key}"))
        .await
        .assert_ok()
        .assert_see("stored");
    app.get(&format!("/names/{key}"))
        .await
        .assert_ok()
        .assert_see(r#"Some("Taylor") None"#);

    let mut connection = app.resolve::<RedisManager>().await.connection().unwrap();
    connection.del(key.as_str()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn a_lost_connection_repeats_safe_commands_but_not_others() {
    let manager = manager([("default", ConnectionConfig::new(server()).database(14))]);
    let mut connection = manager.connection().unwrap();
    let (name, visits) = (key("name"), key("visits"));
    connection.set(name.as_str(), "Taylor").await.unwrap();
    let mut admin = connection.dedicated().await.unwrap();
    let mut lose_connection = async |connection: &mut redis::Connection| {
        let id: i64 = client::cmd("CLIENT").arg("ID").query_async(connection).await.unwrap();
        let killed: i64 = client::cmd("CLIENT")
            .arg("KILL")
            .arg("ID")
            .arg(id)
            .query_async(&mut admin)
            .await
            .unwrap();
        assert_eq!(killed, 1);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    lose_connection(&mut connection).await;
    assert_eq!(connection.get(name.as_str()).await.unwrap().as_deref(), Some("Taylor"));

    lose_connection(&mut connection).await;
    let error = connection.incr(visits.as_str(), 1).await.unwrap_err();
    assert!(error.is_connection_dropped(), "{error:?}");
    assert_eq!(connection.incr(visits.as_str(), 1).await.unwrap(), 1);

    connection.del(&[name.as_str(), visits.as_str()]).await.unwrap();
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn dedicated_connections_block_without_holding_up_the_shared_connection() {
    let manager = manager([("default", ConnectionConfig::new(server()).database(14))]);
    let mut connection = manager.connection().unwrap();
    let mut worker = connection.dedicated().await.unwrap();
    let queue = key("queue");

    let started = Instant::now();
    let (job, ping) = tokio::join!(worker.blpop(queue.as_str(), 1.0), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let ping = connection.ping().await;
        (ping, started.elapsed())
    });

    assert_eq!(job.unwrap(), None);
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(ping.0.unwrap(), "PONG");
    assert!(ping.1 < Duration::from_millis(500), "PING waited {:?}", ping.1);
}

async fn next(messages: &mut Subscription) -> Message {
    let next = tokio::time::timeout(Duration::from_secs(5), messages.next());

    next.await
        .expect("a message within 5 seconds")
        .expect("an open subscription")
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn subscriptions_receive_published_messages() {
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct OrderShipped {
        id: u64,
    }

    let manager = manager([("default", ConnectionConfig::new(server()).database(14))]);
    let mut connection = manager.connection().unwrap();
    let channel = key("orders");
    let mut messages = connection.subscribe(channel.as_str()).await.unwrap();
    let mut matching = connection.psubscribe(format!("{channel}*")).await.unwrap();

    assert_eq!(connection.publish(&channel, OrderShipped { id: 42 }).await.unwrap(), 2);
    connection.publish(&channel, "shipped").await.unwrap();

    let order = next(&mut messages).await;
    let text = next(&mut messages).await;
    let matched = next(&mut matching).await;
    assert_eq!(order.channel(), channel);
    assert_eq!(order.pattern(), None);
    assert_eq!(order.json::<OrderShipped>().unwrap(), OrderShipped { id: 42 });
    assert_eq!(order.text(), r#"{"id":42}"#);
    assert_eq!(text.text(), "shipped");
    assert_eq!(text.body(), b"shipped");
    assert_eq!(matched.channel(), channel);
    assert_eq!(matched.pattern(), Some(format!("{channel}*").as_str()));
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn transactions_run_in_multi_and_pipelines_do_not() {
    let manager = manager([("default", ConnectionConfig::new(server()).database(14))]);
    let mut connection = manager.connection().unwrap();
    let (first, second) = (key("first"), key("second"));

    let (first_count, second_count, client): (i64, i64, String) = connection
        .transaction(|tx| {
            tx.set(first.as_str(), 10).ignore();
            tx.incr(first.as_str(), 1).incr(second.as_str(), 2);
            tx.cmd("CLIENT").arg("INFO");
        })
        .await
        .unwrap();
    let (values, pipelined): (Vec<i64>, String) = connection
        .pipeline(|pipe| {
            pipe.mget(&[first.as_str(), second.as_str()]);
            pipe.cmd("CLIENT").arg("INFO");
        })
        .await
        .unwrap();
    let () = connection
        .pipeline(|pipe| {
            pipe.del(&[first.as_str(), second.as_str()]).ignore();
        })
        .await
        .unwrap();

    assert_eq!((first_count, second_count), (11, 2));
    assert!(client.contains(" flags=x "), "{client}");
    assert_eq!(values, [11, 2]);
    assert!(pipelined.contains(" flags=N "), "{pipelined}");
    assert!(!connection.exists(first.as_str()).await.unwrap());
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn scripts_run_on_a_connection() {
    let manager = manager([("default", ConnectionConfig::new(server()).database(14))]);
    let mut connection = manager.connection().unwrap();
    let (first, second) = (key("first"), key("second"));
    connection.set(second.as_str(), 2).await.unwrap();

    let script = client::Script::new("return redis.call('INCRBY', KEYS[1], ARGV[1]) + redis.call('GET', KEYS[2])");
    let total: i64 = script
        .key(first.as_str())
        .key(second.as_str())
        .arg(10)
        .invoke_async(&mut connection)
        .await
        .unwrap();

    assert_eq!(total, 12);

    connection.del(&[first.as_str(), second.as_str()]).await.unwrap();
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_CLUSTER_URL pointing to a node of a disposable Redis Cluster"]
async fn cluster_connections_route_concurrent_commands_across_nodes() {
    let node =
        std::env::var("OMEGA_TEST_REDIS_CLUSTER_URL").expect("OMEGA_TEST_REDIS_CLUSTER_URL points to a cluster node");
    let manager = manager([("default", ConnectionConfig::cluster([node]))]);
    let connection = manager.connection().unwrap();
    let keys: Vec<String> = (0..20).map(|_| key("cluster")).collect();

    let writes = keys.iter().map(|key| {
        let mut connection = connection.clone();
        async move { connection.set(key.as_str(), key.as_str()).await }
    });
    for write in futures_util::future::join_all(writes).await {
        write.unwrap();
    }

    let mut connection = connection.clone();
    for key in &keys {
        assert_eq!(
            connection.get(key.as_str()).await.unwrap().as_deref(),
            Some(key.as_str())
        );
        connection.del(key.as_str()).await.unwrap();
    }
}
