//! Atomic `.trash()` archiving into `graveyard` and restoration across SQLite, PostgreSQL,
//! MySQL, and MariaDB.

use std::sync::Mutex;

use crate::support::on_each_database;
use laravel::auth::RememberToken;
use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::crypt::Encrypted;
use laravel::db;
use laravel::event::Event;
use laravel::hash::PasswordHash;
use laravel::model::{BelongsTo, HasMany, Hooks, Restored, Trashed, create, model, purge_graveyard_before};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

mod graveyard_migration {
    laravel::model::graveyard_table!();
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Embed)]
pub struct Balance {
    pub cents: i64,
    pub currency: String,
}

#[model]
pub struct Account {
    pub id: i64,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    #[serde(skip)]
    pub api_secret: Option<Encrypted<String>>,
    #[embed]
    pub balance: Balance,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[model]
pub struct Author {
    pub id: i64,
    pub name: String,
    #[has_many]
    pub books: HasMany<Book>,
}

#[model]
pub struct Book {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    #[belongs_to]
    pub author: BelongsTo<Author>,
}

#[model(hooks)]
pub struct Note {
    pub id: i64,
    pub title: String,
    #[default]
    pub locked: bool,
    #[default]
    pub votes: i64,
}

impl Hooks for Note {
    async fn trashing(&self) -> laravel::Result<()> {
        laravel::abort_if(self.locked, 409)
    }

    async fn restoring(&mut self) -> laravel::Result<()> {
        self.title = format!("{} (restored)", self.title);
        Ok(())
    }
}

#[derive(Default)]
struct RecordedEvents(Mutex<Vec<String>>);

impl RecordedEvents {
    fn push(&self, entry: String) {
        self.0.lock().unwrap().push(entry);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

fn app(connection: ConnectionConfig) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .with_services(|services| {
            services.instance(RecordedEvents::default());
        })
        .with_events(|events, _| {
            events.listen(
                |event: Event<Trashed<Note>>, recorded: Inject<RecordedEvents>| async move {
                    recorded.push(format!("trashed:{}:{}", event.model.id, !event.batch_id.is_nil()));
                },
            );
            events.listen(
                |event: Event<Restored<Note>>, recorded: Inject<RecordedEvents>| async move {
                    recorded.push(format!("restored:{}:{}", event.model.title, !event.batch_id.is_nil()));
                },
            );
        })
        .create()
}

async fn setup_schema() -> laravel::Result<()> {
    let conn = db::default_connection()?;
    conn.transaction(async |tx| graveyard_migration::migrate(tx).await)
        .await?;

    conn.schema()
        .create("accounts", |table| {
            table.id();
            table.string("email").unique();
            table.string("password");
            table.string("remember_token").nullable();
            table.text("api_secret").nullable();
            table.big_integer("balance_cents");
            table.string("balance_currency");
            table.timestamps();
        })
        .await?;

    conn.schema()
        .create("authors", |table| {
            table.id();
            table.string("name");
        })
        .await?;

    conn.schema()
        .create("books", |table| {
            table.id();
            table.foreign_id("author_id").constrained().restrict_on_delete();
            table.string("title");
        })
        .await?;

    conn.schema()
        .create("notes", |table| {
            table.id();
            table.string("title");
            table.boolean("locked").default(false);
            table.big_integer("votes").default(0);
        })
        .await?;

    Ok(())
}

async fn unique_constraints_and_secrets_survive_graveyard_cycle(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        setup_schema().await?;

        let original = create!(Account {
            email: "taylor@laravel.com",
            password: "super-secret-password",
            remember_token: "remember-abc",
            api_secret: "sk_live_999",
            balance: (Balance {
                cents: 4200,
                currency: "USD".into(),
            }),
        })
        .await?;
        let original_id = original.id;
        let original_hash = original.password.clone();

        let batch_id = original.trash().await?;

        // Live table and raw queries are 100% empty without global scopes:
        assert!(Account::all().await?.is_empty());
        assert_eq!(db::table("accounts").count().await?, 0);
        assert_eq!(Account::graveyard().batch(batch_id).count().await?, 1);

        // UNIQUE(email) is completely free for a brand-new live row:
        let replacement = create!(Account {
            email: "taylor@laravel.com",
            password: "other-password",
            balance: (Balance {
                cents: 100,
                currency: "EUR".into(),
            }),
        })
        .await?;
        replacement.delete().await?;

        // Restore original row from graveyard:
        let mut restored = Account::restore_batch(batch_id).await?;
        assert_eq!(restored.len(), 1);
        let restored = restored.pop().unwrap();
        assert_eq!(restored.id, original_id);
        assert_eq!(restored.email, "taylor@laravel.com");
        assert_eq!(restored.password, original_hash);
        assert_eq!(
            restored.remember_token.as_ref().map(RememberToken::as_str),
            Some("remember-abc")
        );
        assert_eq!(restored.api_secret.as_deref().map(String::as_str), Some("sk_live_999"));
        assert_eq!(
            restored.balance,
            Balance {
                cents: 4200,
                currency: "USD".into(),
            }
        );
        assert_eq!(Account::graveyard().batch(batch_id).count().await?, 0);

        Ok(())
    })
    .await
}

async fn shared_batch_id_handles_strict_foreign_keys_and_hooks(app: Application) -> laravel::Result<()> {
    let recorded = app.resolve::<RecordedEvents>().await;
    app.scope(async || {
        setup_schema().await?;

        let author = create!(Author {
            name: "Ada",
            books: [
                Book {
                    title: "Analytical Engine"
                },
                Book {
                    title: "Notes on Sketch"
                }
            ],
        })
        .await?;
        let author_id = author.id;

        let batch_id = db::transaction(async |_| {
            let batch_id = laravel::str::uuid7();
            let books_batch = author.books().trash().batch(batch_id).await?;
            assert_eq!(books_batch.count, 2);
            author.trash().batch(batch_id).await?;
            Ok(batch_id)
        })
        .await?;

        assert_eq!(Author::all().await?.len(), 0);
        assert_eq!(Book::all().await?.len(), 0);

        let (authors, books) = db::transaction(async |_| {
            let authors = Author::restore_batch(batch_id).await?;
            let books = Book::restore_batch(batch_id).await?;
            Ok((authors, books))
        })
        .await?;
        assert_eq!(authors.len(), 1);
        assert_eq!(authors[0].id, author_id);
        assert_eq!(books.len(), 2);

        // Hooks, events, quietly, query limit trash, and purge:
        let locked = create!(Note {
            title: "Pinned",
            locked: true
        })
        .await?;
        assert!(locked.trash().await.is_err());
        assert_eq!(Note::all().await?.len(), 1);
        assert_eq!(Note::graveyard().count().await?, 0);

        let note = create!(Note {
            title: "Draft",
            votes: -5
        })
        .await?;
        let note_id = note.id;
        let note_batch = note.trash().await?;
        let restored_note = Note::restore_key(note_id).await?.expect("restored note");
        assert_eq!(restored_note.title, "Draft (restored)");
        assert_eq!(
            recorded.take(),
            vec![
                format!("trashed:{note_id}:true"),
                "restored:Draft (restored):true".to_owned(),
            ]
        );

        let quiet_batch = restored_note.trash().quietly().await?;
        assert!(recorded.take().is_empty());
        assert_eq!(Note::purge_batch(quiet_batch).await?, 1);
        assert_eq!(Note::purge_batch(note_batch).await?, 0);

        let extra = create!(Note {
            title: "Old",
            votes: -20
        })
        .await?;
        extra.trash().quietly().await?;
        let purged = purge_graveyard_before(laravel::now().timestamp() + 1.hours()).await?;
        assert_eq!(purged, 1);

        Ok(())
    })
    .await
}

on_each_database! {
    unique_constraints_and_secrets_survive_graveyard_cycle => "laravel_graveyard_accounts",
    shared_batch_id_handles_strict_foreign_keys_and_hooks => "laravel_graveyard_relations",
}
