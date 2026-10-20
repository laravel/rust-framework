#![cfg(feature = "redis")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use laravel::Application;
use laravel::config::Env;
use laravel::config::redis::{ConnectionConfig, Redis};
use laravel::redis::client::{self, aio::ConnectionLike};
use laravel::redis::{self, Commands, Message, RedisManager, Subscription};
use laravel::stream::StreamExt;
use laravel::testing::MakesHttpRequests;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn resp3_nested_server_errors_emit_failure_without_changing_replies() {
    use laravel::redis::events::{CommandExecuted, CommandFailed};

    let replies: &[&[u8]] = &[
        b"%1\r\n+failure\r\n-ERR map value\r\n",
        b"%1\r\n*1\r\n-ERR map key\r\n+value\r\n",
        b"~2\r\n+first\r\n%1\r\n+key\r\n-ERR set member\r\n",
        b"|1\r\n+key\r\n+value\r\n*1\r\n-ERR attribute data\r\n",
        b"|1\r\n*1\r\n-ERR attribute key\r\n+value\r\n+data\r\n",
        b"|1\r\n+key\r\n~1\r\n-ERR attribute value\r\n+data\r\n",
        b"|1\r\n+key\r\n-ERR later attribute\r\n-ERR first data\r\n",
        b"%1\r\n-ERR first key\r\n-ERR later value\r\n",
    ];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("redis://{}/?protocol=resp3", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = socket.into_split();
        let mut reader = tokio::io::BufReader::new(reader);
        let mut next = 0;
        while let Some(command) = read_command(&mut reader).await {
            let reply: &[u8] = match command.as_str() {
                "HELLO" => b"%2\r\n+server\r\n+redis\r\n+proto\r\n:3\r\n",
                "EVAL" => {
                    let reply = replies[next / 3];
                    next += 1;
                    reply
                }
                "PING" => b"%1\r\n+healthy\r\n~2\r\n:1\r\n:2\r\n",
                _ => b"+OK\r\n",
            };
            writer.write_all(reply).await.unwrap();
            if next == replies.len() * 3 && command == "PING" {
                return;
            }
        }
    });
    let manager = manager([("observed", ConnectionConfig::new(url))]);
    let app = Application::configure().replace_env(Env::default()).create();
    app.scope(async {
        let events = laravel::event::fake();
        let mut connection = manager.named("observed").unwrap();
        for (index, reply) in replies.iter().enumerate() {
            let expected = client::parse_redis_value(reply).unwrap();
            let expected_error = expected.clone().extract_error().unwrap_err();
            let command = client::cmd("EVAL");
            let raw = connection.req_packed_command(&command).await.unwrap();
            assert_eq!(raw, expected);

            let error = command.query_async::<client::Value>(&mut connection).await.unwrap_err();
            assert_eq!(error.kind(), expected_error.kind());
            assert_eq!(error.to_string(), expected_error.to_string());

            let error = client::pipe()
                .cmd("EVAL")
                .query_async::<Vec<client::Value>>(&mut connection)
                .await
                .unwrap_err();
            assert_eq!(error.kind(), expected_error.kind());
            assert_eq!(error.to_string(), expected_error.to_string());

            let failed = events.dispatched::<CommandFailed>();
            assert_eq!(failed.len(), (index + 1) * 3);
            for (event, command) in failed[index * 3..].iter().zip(["EVAL", "EVAL", "PIPELINE"]) {
                assert_eq!(event.operation.connection, "observed");
                assert_eq!(event.operation.command, command);
                assert_eq!(event.error.kind(), expected_error.kind());
                assert_eq!(event.error.to_string(), expected_error.to_string());
            }
            events.assert_not_dispatched::<CommandExecuted>();
        }

        let reply = client::cmd("PING")
            .query_async::<client::Value>(&mut connection)
            .await
            .unwrap();
        assert_eq!(
            reply,
            client::Value::Map(vec![(
                client::Value::SimpleString("healthy".to_owned()),
                client::Value::Set(vec![client::Value::Int(1), client::Value::Int(2)]),
            )])
        );
        events.assert_dispatched_times::<CommandExecuted>(1);
        events.assert_dispatched_times::<CommandFailed>(replies.len() * 3);
    })
    .await;
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn lifecycle_events_observe_commands_pipeline_and_preserve_server_errors() {
    use laravel::redis::events::{CommandExecuted, CommandFailed};

    let manager = manager([("observed", ConnectionConfig::new(server()))]);
    let app = Application::configure().replace_env(Env::default()).create();
    app.scope(async {
        let events = laravel::event::fake();
        let mut connection = manager.named("observed").unwrap();
        let pong: String = client::cmd("PING").query_async(&mut connection).await.unwrap();
        assert_eq!(pong, "PONG");
        events.assert_dispatched_where::<CommandExecuted>(|event| {
            event.connection == "observed" && event.command == "PING" && event.parameters.is_empty()
        });
        let replies: (String, String) = connection
            .pipeline(|pipe| {
                pipe.cmd("PING").cmd("PING");
            })
            .await
            .unwrap();
        assert_eq!(replies, ("PONG".to_owned(), "PONG".to_owned()));
        events.assert_dispatched_times::<CommandExecuted>(2);
        events.assert_dispatched_where::<CommandExecuted>(|event| event.command == "PIPELINE");

        let error = client::cmd("OMEGA_INVALID_COMMAND")
            .query_async::<String>(&mut connection)
            .await
            .unwrap_err();
        events.assert_dispatched_times::<CommandFailed>(1);
        events.assert_dispatched_where::<CommandFailed>(|event| {
            event.operation.command == "OMEGA_INVALID_COMMAND" && event.error.to_string() == error.to_string()
        });
    })
    .await;
}

/// The server for tests marked `#[ignore]`, such as `redis://127.0.0.1:6379`. They use databases 13 to 15.
pub(crate) fn server() -> String {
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
pub(crate) fn key(name: &str) -> String {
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

/// A primary that a failover demoted: its first connection answers writes with `READONLY`, and later
/// connections, to the new primary, accept them. Returns its URL and how many connections it accepted...
async fn demoted_primary() -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("redis://{}", listener.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let accepted = Arc::clone(&connections);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let replica = accepted.fetch_add(1, Ordering::SeqCst) == 0;
            tokio::spawn(answer(socket, replica));
        }
    });

    (url, connections)
}

async fn answer(socket: tokio::net::TcpStream, replica: bool) {
    let (reader, mut writer) = socket.into_split();
    let mut reader = tokio::io::BufReader::new(reader);
    while let Some(command) = read_command(&mut reader).await {
        let reply: &[u8] = match command.as_str() {
            "SET" | "INCRBY" if replica => b"-READONLY You can't write against a read only replica.\r\n",
            "INCRBY" => b":1\r\n",
            _ => b"+OK\r\n",
        };
        if writer.write_all(reply).await.is_err() {
            return;
        }
    }
}

/// Read one command, an array of bulk strings, and return its name...
async fn read_command(reader: &mut (impl AsyncBufRead + Unpin)) -> Option<String> {
    let mut line = String::new();
    reader.read_line(&mut line).await.ok().filter(|&read| read > 0)?;
    let count: usize = line.trim_end().strip_prefix('*')?.parse().ok()?;

    let mut name = None;
    for _ in 0..count {
        line.clear();
        reader.read_line(&mut line).await.ok()?;
        let length: usize = line.trim_end().strip_prefix('$')?.parse().ok()?;
        let mut argument = vec![0; length + 2];
        reader.read_exact(&mut argument).await.ok()?;
        name.get_or_insert_with(|| String::from_utf8_lossy(&argument[..length]).to_uppercase());
    }

    name
}

#[tokio::test]
async fn a_demoted_primary_reconnects_and_repeats_safe_commands() {
    let (url, connections) = demoted_primary().await;
    let mut connection = manager([("default", ConnectionConfig::new(url))]).connection().unwrap();

    connection.set("name", "Taylor").await.unwrap();

    assert_eq!(connections.load(Ordering::SeqCst), 2);

    let (url, connections) = demoted_primary().await;
    let mut connection = manager([("default", ConnectionConfig::new(url))]).connection().unwrap();

    let error = connection.incr("visits", 1).await.unwrap_err();
    assert_eq!(
        error.kind(),
        client::ErrorKind::Server(client::ServerErrorKind::ReadOnly)
    );
    assert_eq!(connection.incr("visits", 1).await.unwrap(), 1);
    assert_eq!(connections.load(Ordering::SeqCst), 2);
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

/// A proxy in front of the test server, so a test can drop its own connections without touching other tests'...
struct Proxy {
    url: String,
    connections: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
    refusing: Arc<AtomicBool>,
    accepting: tokio::task::JoinHandle<()>,
}

impl Proxy {
    async fn start() -> Self {
        let upstream = server().trim_start_matches("redis://").trim_end_matches('/').to_owned();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let connections = Arc::<Mutex<Vec<tokio::task::AbortHandle>>>::default();
        let refusing = Arc::new(AtomicBool::new(false));
        let (open, refused) = (Arc::clone(&connections), Arc::clone(&refusing));
        let accepting = tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                if refused.load(Ordering::SeqCst) {
                    continue;
                }
                let upstream = upstream.clone();
                let forwarding = tokio::spawn(async move {
                    let mut redis = tokio::net::TcpStream::connect(upstream).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut redis).await;
                });
                open.lock().unwrap().push(forwarding.abort_handle());
            }
        });

        Self {
            url,
            connections,
            refusing,
            accepting,
        }
    }

    /// Close every connection open now, and with `refuse`, every later one too...
    fn drop_connections(&self, refuse: bool) {
        self.refusing.store(refuse, Ordering::SeqCst);
        for connection in self.connections.lock().unwrap().drain(..) {
            connection.abort();
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.accepting.abort();
        self.drop_connections(true);
    }
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn subscriptions_resubscribe_after_a_lost_connection() {
    let proxy = Proxy::start().await;
    let manager = manager([("default", ConnectionConfig::new(proxy.url.clone()))]);
    let (channel, pattern) = (key("orders"), key("users"));
    let messages = manager.connection().unwrap().subscribe(channel.as_str()).await.unwrap();
    let matching = manager
        .connection()
        .unwrap()
        .psubscribe(format!("{pattern}*"))
        .await
        .unwrap();
    // Read the way a listener does, so each subscription reconnects while it waits for its next message...
    let read_until = |mut messages: Subscription, last: &'static str| {
        tokio::spawn(async move {
            loop {
                let message = messages.next().await.expect("the subscription is open");
                if message.text() == last {
                    return message;
                }
            }
        })
    };
    let (orders, users) = (read_until(messages, "shipped"), read_until(matching, "joined"));

    proxy.drop_connections(false);

    // Publish until both subscriptions are back, since a message sent while they reconnect is lost...
    let mut publisher = manager.connection().unwrap();
    let started = Instant::now();
    while publisher.publish(&channel, "probe").await.unwrap_or(0) == 0
        || publisher.publish(&format!("{pattern}.42"), "probe").await.unwrap_or(0) == 0
    {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the subscriptions didn't come back"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    publisher.publish(&channel, "shipped").await.unwrap();
    publisher.publish(&format!("{pattern}.42"), "joined").await.unwrap();

    let within = |task| tokio::time::timeout(Duration::from_secs(5), task);
    let order = within(orders).await.unwrap().unwrap();
    let user = within(users).await.unwrap().unwrap();
    assert_eq!(order.channel(), channel);
    assert_eq!(user.channel(), format!("{pattern}.42"));
    assert_eq!(user.pattern(), Some(format!("{pattern}*").as_str()));
}

#[tokio::test]
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn subscriptions_end_when_they_cant_reconnect_within_30_seconds() {
    let proxy = Proxy::start().await;
    let manager = manager([("default", ConnectionConfig::new(proxy.url.clone()))]);
    let mut messages = manager
        .connection()
        .unwrap()
        .subscribe(key("orders").as_str())
        .await
        .unwrap();

    // Skip through the retries' sleeps, so the test takes milliseconds rather than 30 seconds. A paused clock
    // jumps to its next timer whenever the runtime waits, so the time limit is a thread's sleep...
    tokio::time::pause();
    proxy.drop_connections(true);
    let started = tokio::time::Instant::now();
    let (expired, limit) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let _ = expired.send(());
    });
    let ended = tokio::select! {
        message = messages.next() => message,
        _ = limit => panic!("the subscription didn't end within 10 real seconds"),
    };

    assert!(ended.is_none(), "the subscription received a message");
    assert!(
        started.elapsed() >= Duration::from_secs(30),
        "it ended after {:?}",
        started.elapsed()
    );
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
async fn commands_and_scripts_without_methods_run_on_a_connection() {
    let manager = manager([("default", ConnectionConfig::new(server()).database(14))]);
    let mut connection = manager.connection().unwrap();
    let (first, second, third) = (key("first"), key("second"), key("third"));

    let () = connection.command("SET").arg(second.as_str()).arg(2).await.unwrap();
    let encoding: String = connection
        .command("OBJECT")
        .arg("ENCODING")
        .arg(second.as_str())
        .await
        .unwrap();
    assert_eq!(encoding, "int");

    // The server forgets cached scripts, so the first call sends the whole script...
    let () = connection.command("SCRIPT").arg("FLUSH").await.unwrap();
    let script = "return {redis.call('INCRBY', KEYS[1], ARGV[1]) + redis.call('GET', KEYS[2]), #KEYS, #ARGV}";
    for expected in [12, 22] {
        let (total, keys, args): (i64, i64, i64) = connection
            .eval(script)
            .key(first.as_str())
            .key(vec![second.as_str(), third.as_str()])
            .arg(10)
            .await
            .unwrap();
        assert_eq!((total, keys, args), (expected, 3, 1));
    }

    let failure = connection
        .eval::<()>("return redis.error_reply('nope')")
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("nope"), "{failure}");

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
