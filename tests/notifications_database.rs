use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::crypt::{Cipher, Encrypter};
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::model::{create, model};
use laravel::notification;
use laravel::notification::{Channel, Database, DatabaseMessage, DatabaseNotification, DatabaseRoute};
use laravel::str::Uuid;
use laravel::testing::{InteractsWithDatabase, MakesConsoleRequests};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[model]
pub struct User {
    pub id: i64,
    pub name: String,
}

#[model(morph = "team")]
pub struct Organization {
    pub id: i64,
    pub name: String,
}

#[model]
pub struct Device {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Invoice {
    number: u64,
    amount: u64,
}

struct InvoicePaid {
    number: u64,
}

#[notification]
impl InvoicePaid {
    fn database(&self, _user: &User) -> Invoice {
        Invoice {
            number: self.number,
            amount: 4_200,
        }
    }
}

struct Welcome {
    by: &'static str,
}

#[notification]
impl Welcome {
    fn database(&self, user: &User) -> serde_json::Value {
        json!({ "user": user.name, "by": self.by })
    }
}

#[notification]
impl Welcome {
    fn database(&self, team: &Organization) -> serde_json::Value {
        json!({ "team": team.name, "by": self.by })
    }
}

struct Paired;

#[notification]
impl Paired {
    fn database(&self, device: &Device) -> serde_json::Value {
        json!({ "device": device.name })
    }
}

fn configure(connection: ConnectionConfig) -> ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing")]))
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), connection);
        })
        .refresh_database()
}

fn app_on(connection: ConnectionConfig) -> Application {
    configure(connection)
        .with_migrations(db::migrations!("tests/fixtures/migrations/notifications"))
        .create()
}

fn uuid_app_on(connection: ConnectionConfig) -> Application {
    configure(connection)
        .with_migrations(db::migrations!("tests/fixtures/migrations/notifications-uuid"))
        .create()
}

fn app() -> Application {
    app_on(ConnectionConfig::new("sqlite::memory:"))
}

async fn users() -> laravel::Result<(User, User)> {
    let taylor = create!(User { name: "Taylor" }).await?;
    let abigail = create!(User { name: "Abigail" }).await?;

    Ok((taylor, abigail))
}

#[tokio::test]
async fn notifications_are_stored_read_and_marked_on_sqlite() {
    stored_notifications_contract(&app()).await;
}

#[tokio::test]
async fn notifiables_with_uuid_keys_receive_notifications_on_sqlite() {
    uuid_contract(&uuid_app_on(ConnectionConfig::new("sqlite::memory:"))).await;
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn notifications_are_stored_read_and_marked_on_postgres() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    stored_notifications_contract(&app_on(
        crate::support::fresh_database(&url, "laravel_notifications").await?,
    ))
    .await;
    uuid_contract(&uuid_app_on(
        crate::support::fresh_database(&url, "laravel_notifications").await?,
    ))
    .await;

    Ok(())
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn notifications_are_stored_read_and_marked_on_mysql() -> laravel::Result<()> {
    let url = crate::support::mysql_or_mariadb_url().await?;
    stored_notifications_contract(&app_on(
        crate::support::fresh_database(&url, "laravel_notifications").await?,
    ))
    .await;
    uuid_contract(&uuid_app_on(
        crate::support::fresh_database(&url, "laravel_notifications").await?,
    ))
    .await;

    Ok(())
}

async fn stored_notifications_contract(app: &Application) {
    app.scope(async || {
        let (taylor, abigail) = users().await?;
        let team = create!(Organization { name: "Laravel" }).await?;
        assert_eq!(team.id, taylor.id);

        for number in 1..=3 {
            notification::to(vec![&taylor, &abigail])
                .send(InvoicePaid { number })
                .await?;
        }
        notification::to(&taylor).send(Welcome { by: "Abigail" }).await?;
        notification::to(&team).send(Welcome { by: "Taylor" }).await?;

        let stored = DatabaseNotification::of(&taylor).get().await?;
        assert_eq!(stored.len(), 4);
        assert!(stored.iter().all(DatabaseNotification::is_unread));
        let welcome = stored.iter().find(|stored| stored.kind == "welcome").unwrap();
        assert_eq!(welcome.data, json!({ "user": "Taylor", "by": "Abigail" }));
        let third_invoice = stored
            .iter()
            .find(|stored| stored.kind == "invoice_paid" && stored.data["number"] == 3)
            .unwrap();
        assert_eq!(
            third_invoice.data_as::<Invoice>()?,
            Invoice {
                number: 3,
                amount: 4_200
            }
        );

        let teams = DatabaseNotification::of(&team).get().await?;
        assert_eq!(teams.len(), 1);
        assert_eq!(teams[0].data, json!({ "team": "Laravel", "by": "Taylor" }));

        let mut newest_invoice = third_invoice.clone();
        newest_invoice.mark_as_read().await?;
        assert!(newest_invoice.is_read());
        assert_eq!(DatabaseNotification::of(&taylor).unread().count().await?, 3);
        assert_eq!(
            DatabaseNotification::of(&taylor).read().get().await?,
            vec![newest_invoice.clone()]
        );
        assert_eq!(DatabaseNotification::of(&taylor).unread().mark_as_read().await?, 3);
        assert_eq!(DatabaseNotification::of(&abigail).unread().count().await?, 3);
        assert_eq!(DatabaseNotification::of(&team).unread().count().await?, 1);

        newest_invoice.mark_as_unread().await?;
        assert!(newest_invoice.is_unread());
        assert_eq!(DatabaseNotification::of(&taylor).unread().count().await?, 1);
        assert_eq!(DatabaseNotification::of(&taylor).mark_as_unread().await?, 3);

        let theirs = DatabaseNotification::of(&abigail).get().await?.remove(0);
        assert_eq!(DatabaseNotification::of(&taylor).find(theirs.id).await?, None);
        assert_eq!(
            DatabaseNotification::of(&abigail).find(theirs.id).await?.as_ref(),
            Some(&theirs)
        );

        let types: Vec<String> = DatabaseNotification::of(&abigail)
            .query()
            .limit(2)
            .pluck("type")
            .await?;
        assert_eq!(types, ["invoice_paid", "invoice_paid"]);

        theirs.delete().await?;
        assert_eq!(DatabaseNotification::of(&abigail).count().await?, 2);
        assert_eq!(DatabaseNotification::of(&taylor).read().delete().await?, 0);
        assert_eq!(DatabaseNotification::of(&taylor).delete().await?, 4);

        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.assert_database_count("notifications", 3).await;
    app.assert_database_has(
        "notifications",
        json!({ "notifiable_type": "team", "notifiable_id": 1 }),
    )
    .await;
    app.assert_database_missing(
        "notifications",
        json!({ "notifiable_type": "user", "notifiable_id": 1 }),
    )
    .await;
}

async fn uuid_contract(app: &Application) {
    app.scope(async || {
        let phone = create!(Device { name: "Phone" }).await?;
        let laptop = create!(Device { name: "Laptop" }).await?;

        notification::to(&phone).send(Paired).await?;

        let stored = DatabaseNotification::of(&phone).get().await?;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].kind, "paired");
        assert_eq!(stored[0].data, json!({ "device": "Phone" }));
        assert_eq!(DatabaseNotification::of(&laptop).count().await?, 0);
        assert_eq!(DatabaseNotification::of(&phone).unread().mark_as_read().await?, 1);

        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.assert_database_count("notifications", 1).await;
}

#[tokio::test]
async fn a_queued_notification_is_stored_once_even_when_its_delivery_runs_again() {
    let app = app();
    let taylor = app
        .scope(async || {
            let (taylor, _) = users().await?;
            notification::to(&taylor).queue(InvoicePaid { number: 9 }).await?;

            Ok::<_, laravel::Error>(taylor)
        })
        .await
        .unwrap();
    app.assert_database_empty("notifications").await;

    app.command("queue:work --stop-when-empty").await.assert_successful();

    app.scope(async || {
        let stored = DatabaseNotification::of(&taylor).get().await?;
        assert_eq!(stored.len(), 1);
        assert_eq!(
            stored[0].data_as::<Invoice>()?,
            Invoice {
                number: 9,
                amount: 4_200
            }
        );

        let message = DatabaseMessage::__new("invoice_paid", &json!({ "number": 10 }))?;
        <Database as Channel>::send(DatabaseRoute::of(&taylor), message.clone()).await?;
        <Database as Channel>::send(DatabaseRoute::of(&taylor), message.clone()).await?;

        let stored = DatabaseNotification::of(&taylor).find(message.id()).await?.unwrap();
        assert_eq!(stored.data, json!({ "number": 10 }));

        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.assert_database_count("notifications", 2).await;
}

#[tokio::test]
async fn a_notification_sent_in_a_rolled_back_transaction_isnt_stored() {
    let app = app();
    app.scope(async || {
        let (taylor, _) = users().await?;

        let failed: laravel::Result<()> = db::transaction(async |_| {
            notification::to(&taylor).send(InvoicePaid { number: 1 }).await?;
            Err(laravel::Error::msg("payment reversed"))
        })
        .await;

        assert!(failed.is_err());
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.assert_database_empty("notifications").await;
}

#[tokio::test]
async fn the_fake_records_the_message_instead_of_storing_it() {
    let app = app();
    app.scope(async || {
        let (taylor, _) = users().await?;
        let notifications = notification::fake();

        notification::to(&taylor).send(InvoicePaid { number: 5 }).await?;

        notifications.assert_sent_where::<InvoicePaid>(|sent| {
            sent.message::<Database>().is_some_and(|message| {
                message.kind() == "invoice_paid"
                    && message.data_as::<Invoice>().is_ok_and(|invoice| invoice.number == 5)
            })
        });

        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.assert_database_empty("notifications").await;
}
