use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, DatabaseManager, Notification, Notifications};
use laravel::stream::StreamExt;
use serde::{Deserialize, Serialize};

fn application() -> Application {
    Application::configure().replace_env(Env::default()).create()
}

async fn postgres() -> laravel::Result<db::Connection> {
    let manager = application().resolve::<DatabaseManager>().await;
    manager.connect(ConnectionConfig::new(std::env::var("LARAVEL_TEST_POSTGRES_URL")?))
}

async fn next(notifications: &mut Notifications) -> Option<Notification> {
    tokio::time::timeout(Duration::from_secs(5), notifications.next())
        .await
        .ok()
        .flatten()
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct OrderShipped {
    id: i64,
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_subscriptions_receive_notifications_sent_from_other_connections() -> laravel::Result<()> {
    let connection = postgres().await?;
    let mut notifications = connection.subscribe(["laravel_orders", "Laravel Refunds"]).await?;
    let sender = postgres().await?;

    sender.notify("laravel_orders", OrderShipped { id: 42 }).await?;
    sender.notify("Laravel Refunds", "7").await?;
    sender.notify("laravel_other", "ignored").await?;

    let shipped = next(&mut notifications).await.expect("the order notification arrives");
    assert_eq!(shipped.channel(), "laravel_orders");
    assert_eq!(shipped.json::<OrderShipped>()?, OrderShipped { id: 42 });
    assert!(shipped.process_id() > 0);

    let refunded = next(&mut notifications).await.expect("the refund notification arrives");
    assert_eq!(refunded.channel(), "Laravel Refunds");
    assert_eq!(refunded.payload(), "7");

    sender.notify("laravel_orders", "").await?;
    assert_eq!(
        next(&mut notifications)
            .await
            .expect("an empty payload arrives")
            .payload(),
        ""
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_notifications_in_a_transaction_arrive_only_once_it_commits() -> laravel::Result<()> {
    let connection = postgres().await?;
    let mut notifications = connection.subscribe("laravel_committed").await?;

    let rolled_back: laravel::Result<()> = connection
        .transaction(async |_| {
            connection.notify("laravel_committed", "rolled back").await?;
            Err(laravel::abort_with(409, "Roll back"))
        })
        .await;
    assert!(rolled_back.is_err());

    connection
        .transaction(async |_| {
            connection.notify("laravel_committed", "committed").await?;
            let early = tokio::time::timeout(Duration::from_millis(200), notifications.next()).await;
            assert!(early.is_err(), "nothing arrives before the commit");
            Ok(())
        })
        .await?;

    let notification = next(&mut notifications)
        .await
        .expect("the committed notification arrives");
    assert_eq!(notification.payload(), "committed");
    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_subscriptions_listen_again_after_losing_their_connection() -> laravel::Result<()> {
    let connection = postgres().await?;
    let mut notifications = connection.subscribe("laravel_reconnects").await?;
    let terminated = connection
        .query(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE query = 'LISTEN \"laravel_reconnects\";' AND pid <> pg_backend_pid()",
        )
        .select()
        .await?;
    assert_eq!(terminated.len(), 1, "the subscription's backend is terminated");

    let received = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            connection.notify("laravel_reconnects", "again").await?;
            if let Ok(notification) = tokio::time::timeout(Duration::from_millis(250), notifications.next()).await {
                return Ok::<_, laravel::Error>(notification);
            }
        }
    })
    .await
    .expect("the subscription reconnects")?;

    assert_eq!(received.expect("the stream continues").payload(), "again");
    Ok(())
}

#[tokio::test]
async fn subscribing_needs_a_postgres_connection() -> laravel::Result<()> {
    let manager = application().resolve::<DatabaseManager>().await;
    let connection = manager.connect(ConnectionConfig::new("sqlite::memory:"))?;

    let error = connection
        .subscribe("orders")
        .await
        .expect_err("SQLite can't subscribe");
    assert!(error.to_string().contains("only PostgreSQL can subscribe"), "{error}");
    let error = connection
        .notify("orders", "42")
        .await
        .expect_err("SQLite can't notify");
    assert!(error.to_string().contains("only PostgreSQL can notify"), "{error}");
    Ok(())
}
