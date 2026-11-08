use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use laravel::auth::{Access, Authenticatable, RememberToken, UserProvider, policy};
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, Value};
use laravel::hash::{Password, PasswordHash};
use laravel::model::{BelongsTo, Draft, Fill, Hooks, ModelNotFound, create, model, update};
use laravel::str::Uuid;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::{Valid, Validate};
use serde::Deserialize;
use serde_json::json;

#[model]
#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub password: PasswordHash,
    #[default]
    pub votes: i64,
    pub nickname: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Fill)]
#[fills(User)]
pub struct Register {
    pub name: String,
    pub email: String,
    pub password: String,
}

#[derive(Deserialize, Validate, Fill)]
#[fills(User)]
pub struct UpdateProfile {
    #[validate(required, max_length = 255)]
    pub name: String,
    #[validate(required)]
    #[fill(column = "nickname")]
    pub handle: String,
}

#[model(table = "people", connection = "directory", route_key = "slug")]
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    #[key]
    pub uuid: Uuid,
    pub slug: String,
    #[column("is_admin")]
    pub admin: bool,
}

#[model]
#[derive(Clone, Debug, PartialEq)]
pub struct BlogPost {
    pub id: i64,
    pub user_id: i64,
    pub editor_id: Option<i64>,
    pub title: String,
    #[belongs_to]
    pub editor: BelongsTo<Option<User>>,
    #[belongs_to]
    pub user: BelongsTo<User>,
}

#[derive(Deserialize, Validate, Fill)]
#[fills(BlogPost)]
#[validate(authorize(BlogPostPolicy::update, route("blog_post")))]
pub struct Retitle {
    #[validate(required)]
    pub title: String,
}

#[model]
#[derive(Clone, Debug, PartialEq)]
pub struct Badge {
    pub id: i64,
    pub person_uuid: Uuid,
    pub name: String,
    #[belongs_to(foreign_key = "person_uuid")]
    pub person: BelongsTo<Person>,
}

fn register(name: &str, email: &str) -> Register {
    Register {
        name: name.into(),
        email: email.into(),
        password: "secret".into(),
    }
}

fn connection() -> ConnectionConfig {
    let mut connection = ConnectionConfig::new("sqlite::memory:");
    connection.max_connections = 1;
    connection
}

fn app() -> Application {
    app_on(connection)
}

fn app_on(connection: fn() -> ConnectionConfig) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection());
            config.database.add_connection("directory", connection());
        })
        .with_services(|app| {
            app.instance(Accounts);
        })
        .with_auth(|auth, _| {
            auth.session::<Accounts>();
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/users/{user}", |user: User| async move { user.name });
                route.get("/people/{person}", show_person);
                route.put("/blog-posts/{blog_post}", retitle);
                route.get("/posts/{blog_post}", |post: BlogPost| async move { post.title });
                route.get("/users/{user}/posts/{blog_post}", user_post);
                route
                    .get("/unscoped/users/{user}/posts/{blog_post}", user_post)
                    .without_scoped_bindings();
                route.without_scoped_bindings().prefix("/archive").group(|route| {
                    route.get("/users/{user}/posts/{blog_post}", user_post);
                });
                route.get(
                    "/people/{person}/badges/{badge}",
                    |person: Person, badge: Badge| async move { format!("{}: {}", person.slug, badge.name) },
                );
            });
        })
        .create()
}

async fn retitle(mut post: BlogPost, Valid(input): Valid<Retitle>) -> laravel::Result<String> {
    update!(post { ..input }).await?;

    Ok(post.title)
}

async fn show_person(person: Person) -> String {
    person.slug
}

async fn user_post(user: User, post: BlogPost) -> String {
    format!("{}: {}", user.name, post.title)
}

async fn create_tables() -> laravel::Result<()> {
    db::default_connection()?
        .schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email").unique();
            table.string("password");
            table.big_integer("votes").default(0);
            table.string("nickname").nullable();
            table.timestamps();
        })
        .await?;
    db::default_connection()?
        .schema()
        .create("blog_posts", |table| {
            table.id();
            table.big_integer("user_id");
            table.big_integer("editor_id").nullable();
            table.string("title");
        })
        .await?;
    db::default_connection()?
        .schema()
        .create("badges", |table| {
            table.id();
            table.uuid("person_uuid");
            table.string("name");
        })
        .await?;
    db::connection("directory")?
        .schema()
        .create("people", |table| {
            table.uuid("uuid").primary();
            table.string("slug").unique();
            table.boolean("is_admin");
        })
        .await?;

    Ok(())
}

/// The SQL of every query that runs while `run` does.
async fn statements<T>(run: impl AsyncFnOnce() -> laravel::Result<T>) -> laravel::Result<(T, Vec<String>)> {
    let statements = Arc::new(Mutex::new(Vec::new()));
    let listening = Arc::new(Mutex::new(true));
    db::listen({
        let statements = Arc::clone(&statements);
        let listening = Arc::clone(&listening);
        move |query| {
            if *listening.lock().unwrap() {
                statements.lock().unwrap().push(query.sql.clone());
            }
        }
    });
    let result = run().await?;
    *listening.lock().unwrap() = false;
    let statements = statements.lock().unwrap().clone();

    Ok((result, statements))
}

fn value(value: impl Into<Value<'static>>) -> Value<'static> {
    value.into()
}

fn at(time: &str) -> Timestamp {
    time.parse().unwrap()
}

#[tokio::test]
async fn create_returns_the_stored_row_with_its_key_timestamps_and_defaults() -> laravel::Result<()> {
    let app = app();
    app.travel_to(at("2026-11-03T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        let taylor = create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        let abigail = create!(User {
            ..register("Abigail", "abigail@laravel.com")
        })
        .await?;

        assert_eq!((taylor.id, abigail.id), (1, 2));
        assert_eq!(taylor.name, "Taylor");
        assert_eq!(taylor.votes, 0, "the database supplies the default");
        assert_eq!(taylor.nickname, None);
        assert_eq!(taylor.created_at, at("2026-11-03T09:00:00Z"));
        assert_eq!(taylor.updated_at, at("2026-11-03T09:00:00Z"));
        assert!(
            laravel::hash::check("secret", &taylor.password).await,
            "the password is hashed"
        );
        assert_eq!(User::all().await?, [taylor, abigail]);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn create_reads_the_new_row_back_from_its_insert() -> laravel::Result<()> {
    let app = app();
    app.travel_to(at("2026-11-03T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        create!(User {
            ..register("Abigail", "abigail@laravel.com")
        })
        .await?;

        let (taylor, sql) = statements(async || {
            create!(User {
                ..register("Taylor", "taylor@laravel.com")
            })
            .await
        })
        .await?;
        assert_eq!(
            sql,
            [
                "insert into `users` (`name`, `email`, `password`, `created_at`, `updated_at`) values (?, ?, ?, ?, ?) \
                 returning *"
            ]
        );
        assert_eq!(taylor.id, 2, "the database generates the key");
        assert_eq!(taylor.votes, 0, "the database supplies the default");
        assert_eq!(User::find(2).await?, Some(taylor));

        let (person, sql) = statements(async || Person::create().slug("taylor").admin(true).await).await?;
        assert_eq!(sql.len(), 1, "a generated key needs no second query: {sql:#?}");
        assert_eq!(Person::query().find(person.uuid).await?, Some(person));

        Ok(())
    })
    .await
}

#[tokio::test]
async fn writes_set_timestamps_to_whole_seconds() -> laravel::Result<()> {
    let app = app();
    app.travel_to(at("2026-11-03T09:00:33.954Z"));

    app.scope(async || {
        create_tables().await?;
        let mut user = create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        assert_eq!(user.created_at, at("2026-11-03T09:00:33Z"));
        assert_eq!(user.updated_at, at("2026-11-03T09:00:33Z"));

        app.travel_to(at("2026-11-03T10:00:12.5Z"));
        update!(user { name: "Taylor Otwell" }).await?;
        assert_eq!(user.updated_at, at("2026-11-03T10:00:12Z"));
        assert_eq!(user.fresh().await?, Some(user.clone()));

        app.travel_to(at("2026-11-03T11:00:07.25Z"));
        user.increment(User::votes, 1).await?;
        assert_eq!(user.updated_at, at("2026-11-03T11:00:07Z"));
        assert_eq!(user.fresh().await?, Some(user.clone()));

        User::upsert([register("Jess", "jess@laravel.com")], [User::email], (User::name,)).await?;
        let jess = User::first_where(User::email.eq("jess@laravel.com")).await?.unwrap();
        assert_eq!(jess.created_at, at("2026-11-03T11:00:07Z"));

        Ok(())
    })
    .await
}

#[tokio::test]
async fn borrowed_keys_find_and_destroy_string_models() -> laravel::Result<()> {
    #[model(table = "orders")]
    #[derive(Clone, Debug, PartialEq)]
    struct Order {
        id: String,
        total: i64,
    }

    app()
        .scope(async || {
            db::query!("CREATE TABLE orders (id TEXT PRIMARY KEY, total INTEGER NOT NULL)")
                .statement()
                .await?;
            db::table("orders")
                .insert([
                    db::values! { id: "first", total: 17 },
                    db::values! { id: "second", total: 29 },
                ])
                .await?;
            let id = String::from("second");

            assert_eq!(Order::find(&id).await?.unwrap().total, 29);
            assert_eq!(Order::query().find_or_fail(&id).await?.total, 29);
            assert_eq!(Order::find_or_fail(&id).await?.id, id);
            assert_eq!(Order::query().find(&id).await?.unwrap().total, 29);
            let ids = vec![String::from("first"), id];
            let found = Order::find_many(&ids).await?;

            assert_eq!(found.len(), 2);
            assert_eq!(found.iter().map(|order| order.total).sum::<i64>(), 46);
            assert_eq!(Order::query().find_many(ids.as_slice()).await?.len(), 2);
            assert_eq!(Order::destroy(&ids).await?, 2);
            assert_eq!(ids, ["first", "second"]);
            assert!(Order::all().await?.is_empty());

            Ok(())
        })
        .await
}

#[tokio::test]
async fn find_uses_the_key_and_find_or_fail_is_a_404() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let taylor = create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        let abigail = create!(User {
            ..register("Abigail", "abigail@laravel.com")
        })
        .await?;

        assert_eq!(User::find(1).await?, Some(taylor.clone()));
        assert_eq!(User::find(3).await?, None);
        assert_eq!(User::find_or_fail(2).await?, abigail);
        assert_eq!(User::find_many([2, 1]).await?.len(), 2);
        assert_eq!(
            User::first_where(User::email.eq("abigail@laravel.com")).await?,
            Some(abigail.clone())
        );
        assert_eq!(User::query().filter(User::name.eq("Taylor")).sole().await?, taylor);

        let missing = User::find_or_fail(3).await.unwrap_err();
        assert_eq!(missing.status(), 404);
        assert_eq!(missing.to_string(), "no `User` has the key `3`");
        assert!(missing.is::<ModelNotFound>());

        Ok(())
    })
    .await
}

#[tokio::test]
async fn typed_columns_compile_to_qualified_sql() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        let query = User::query()
            .filter(User::votes.gt(100) & User::email.ends_with("@laravel.com") | User::nickname.is_null())
            .filter(User::updated_at.gt(User::created_at))
            .filter(User::id.is_in([1, 2]))
            .order_by(User::name.desc())
            .order_by(User::id);
        let sql = query.to_sql()?;
        assert_eq!(
            sql.text(),
            "select * from `users` where ((`users`.`votes` > ? and `users`.`email` like ? escape '\\') or \
             `users`.`nickname` is null) and `users`.`updated_at` > `users`.`created_at` and `users`.`id` in \
             (?, ?) order by `users`.`name` desc, `users`.`id` asc"
        );
        assert_eq!(
            sql.bindings(),
            [value(100_i32), value("%@laravel.com"), value(1_i32), value(2_i32)]
        );

        let sql = User::query()
            .filter(User::nickname.eq("taylor") & User::name.contains("50%_off"))
            .to_sql()?;
        assert_eq!(
            sql.text(),
            "select * from `users` where `users`.`nickname` = ? and `users`.`name` like ? escape '\\'"
        );
        assert_eq!(sql.bindings(), [value("taylor"), value("%50\\%\\_off%")]);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn text_matches_treat_wildcards_in_the_text_literally() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        create!(User {
            ..register("50% off", "sale@laravel.com")
        })
        .await?;
        create!(User {
            ..register("500 off", "bulk@laravel.com")
        })
        .await?;

        let names = User::query()
            .filter(User::name.contains("0%"))
            .pluck(User::name)
            .await?;
        assert_eq!(names, ["50% off"]);
        let names = User::query()
            .filter(User::name.like("50%"))
            .order_by(User::id)
            .pluck(User::name)
            .await?;
        assert_eq!(names, ["50% off", "500 off"]);
        assert_eq!(User::query().filter(User::email.starts_with("bulk@")).count().await?, 1);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn update_writes_only_the_changed_columns_and_updated_at() -> laravel::Result<()> {
    let app = app();
    app.travel_to(at("2026-11-03T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        let mut user = create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        app.travel_to(at("2026-11-03T10:00:00Z"));

        let input = UpdateProfile {
            name: "Taylor Otwell".into(),
            handle: "taylor".into(),
        };
        let ((), sql) = statements(async || update!(user { ..input }).await).await?;
        assert_eq!(
            sql,
            ["update `users` set `name` = ?, `nickname` = ?, `updated_at` = ? where `users`.`id` = ?"]
        );
        assert_eq!(user.name, "Taylor Otwell");
        assert_eq!(user.nickname.as_deref(), Some("taylor"));
        assert_eq!(user.updated_at, at("2026-11-03T10:00:00Z"));
        assert_eq!(user.created_at, at("2026-11-03T09:00:00Z"));
        assert_eq!(user.fresh().await?, Some(user.clone()));

        let unchanged = UpdateProfile {
            name: "Taylor Otwell".into(),
            handle: "taylor".into(),
        };
        let ((), sql) = statements(async || update!(user { ..unchanged }).await).await?;
        assert_eq!(sql, Vec::<String>::new(), "no query runs when nothing changed");

        let ((), sql) = statements(async || user.update().votes(2).await).await?;
        assert_eq!(
            sql,
            ["update `users` set `votes` = ?, `updated_at` = ? where `users`.`id` = ?"]
        );
        update!(user { nickname: None }).await?;
        assert_eq!(User::find_or_fail(user.id).await?, user);
        assert_eq!(user.votes, 2);
        assert_eq!(user.nickname, None);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn borrowed_strings_fill_and_update_optional_columns() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let (name, email, password) = (
            "Taylor".to_string(),
            "taylor@laravel.com".to_string(),
            "secret".to_string(),
        );
        let nickname = "taylor".to_string();
        let mut user = create!(User {
            name: &name,
            email: &email,
            password: &password,
            nickname: &nickname,
        })
        .await?;
        assert_eq!(user.nickname.as_deref(), Some("taylor"));
        assert!(laravel::hash::check("secret", &user.password).await);

        let nickname = "otwell".to_string();
        update!(user { nickname: &nickname }).await?;
        assert_eq!(User::find_or_fail(user.id).await?.nickname.as_deref(), Some("otwell"));

        let profile = User::find_or_fail(user.id).await?;
        let renamed = create!(User {
            name: Cow::Borrowed("Abigail"),
            email: "abigail@laravel.com",
            password: "secret",
            nickname: profile.nickname.as_deref(),
        })
        .await?;
        assert_eq!(renamed.name, "Abigail");
        assert_eq!(renamed.nickname.as_deref(), Some("otwell"));

        update!(user {
            nickname: Some(name.as_str())
        })
        .await?;
        assert_eq!(User::find_or_fail(user.id).await?.nickname.as_deref(), Some("Taylor"));
        update!(user { nickname: Some(&email) }).await?;
        assert_eq!(
            User::find_or_fail(user.id).await?.nickname.as_deref(),
            Some("taylor@laravel.com")
        );
        let handle: Cow<'_, str> = Cow::Owned("tay".to_string());
        update!(user {
            name: Cow::Owned("Taylor Otwell".to_string()),
            nickname: handle
        })
        .await?;
        let stored = User::find_or_fail(user.id).await?;
        assert_eq!(
            (stored.name.as_str(), stored.nickname.as_deref()),
            ("Taylor Otwell", Some("tay"))
        );
        update!(user { nickname: None::<&str> }).await?;
        assert_eq!(User::find_or_fail(user.id).await?.nickname, None);

        Ok(())
    })
    .await
}

#[model]
#[derive(Clone, Debug)]
pub struct Member {
    pub id: i64,
    pub password: Option<PasswordHash>,
}

/// A form's password field, as the hashing guide declares it.
#[derive(Fill)]
#[fills(Member)]
pub struct ChangePassword {
    pub password: Password,
}

#[derive(Fill)]
#[fills(User)]
pub struct SignUp {
    pub name: String,
    pub email: String,
    pub password: Password,
}

#[tokio::test]
async fn passwords_fill_optional_password_columns_with_their_hash() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        db::default_connection()?
            .schema()
            .create("members", |table| {
                table.id();
                table.string("password").nullable();
            })
            .await?;
        let logged = Arc::new(Mutex::new(Vec::new()));
        db::listen({
            let logged = Arc::clone(&logged);
            move |query| logged.lock().unwrap().push(format!("{query:?}"))
        });

        let mut member = create!(Member { password: "secret" }).await?;
        assert!(laravel::hash::check("secret", member.password.as_ref().unwrap()).await);

        let password = "new-secret".to_string();
        update!(member { password: &password }).await?;
        let stored = Member::find_or_fail(member.id).await?.password.unwrap();
        assert!(laravel::hash::check("new-secret", &stored).await);

        // A form's `Password`, owned or borrowed...
        let form = ChangePassword {
            password: Password::from("plain-from-form"),
        };
        let mut member = create!(Member {
            password: form.password
        })
        .await?;
        assert!(laravel::hash::check("plain-from-form", member.password.as_ref().unwrap()).await);
        let password = Password::from("plain-borrowed-form");
        update!(member { password: &password }).await?;
        let stored = Member::find_or_fail(member.id).await?.password.unwrap();
        assert!(laravel::hash::check("plain-borrowed-form", &stored).await);
        assert!(!laravel::hash::check("plain-from-form", &stored).await);
        let input = ChangePassword {
            password: Password::from("plain-filled-form"),
        };
        update!(member { ..input }).await?;
        let stored = Member::find_or_fail(member.id).await?.password.unwrap();
        assert!(laravel::hash::check("plain-filled-form", &stored).await);

        // ...and for a password column that isn't optional.
        let form = SignUp {
            name: "Taylor".into(),
            email: "taylor@laravel.com".into(),
            password: Password::from("plain-sign-up"),
        };
        let mut user = create!(User { ..form }).await?;
        assert!(laravel::hash::check("plain-sign-up", &user.password).await);
        let password = Password::from("plain-owned");
        update!(user { password }).await?;
        assert!(laravel::hash::check("plain-owned", &User::find_or_fail(user.id).await?.password).await);
        let password = Password::from("plain-borrowed");
        update!(user { password: &password }).await?;
        assert!(laravel::hash::check("plain-borrowed", &User::find_or_fail(user.id).await?.password).await);
        let form = SignUp {
            name: "Abigail".into(),
            email: "abigail@laravel.com".into(),
            password: Password::from("plain-created"),
        };
        let abigail = create!(User {
            name: form.name,
            email: form.email,
            password: form.password
        })
        .await?;
        assert!(laravel::hash::check("plain-created", &abigail.password).await);

        let logged = logged.lock().unwrap();
        for plain in [
            "plain-from-form",
            "plain-borrowed-form",
            "plain-filled-form",
            "plain-sign-up",
            "plain-owned",
            "plain-borrowed",
            "plain-created",
        ] {
            assert!(!logged.iter().any(|query| query.contains(plain)), "{plain}: {logged:?}");
        }

        Ok(())
    })
    .await
}

#[model]
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: i64,
    pub token: Option<Vec<u8>>,
    pub score: Option<i64>,
    pub seen_at: Timestamp,
    pub verified_at: Option<Timestamp>,
}

#[tokio::test]
async fn zoned_times_and_optional_references_fill_their_columns() -> laravel::Result<()> {
    let app = app();
    app.travel_to(at("2026-11-03T09:00:00Z"));

    app.scope(async || {
        db::default_connection()?
            .schema()
            .create("devices", |table| {
                table.id();
                table.binary("token").nullable();
                table.big_integer("score").nullable();
                table.timestamp("seen_at");
                table.timestamp("verified_at").nullable();
            })
            .await?;

        let now = laravel::now();
        let verified = true;
        let score = Some(7);
        let token = b"abc".to_vec();
        let mut device = create!(Device {
            token: Some(token.as_slice()),
            score: score.as_ref(),
            seen_at: &now,
            verified_at: verified.then(laravel::now),
        })
        .await?;
        let expected = Device {
            id: device.id,
            token: Some(b"abc".to_vec()),
            score: Some(7),
            seen_at: at("2026-11-03T09:00:00Z"),
            verified_at: Some(at("2026-11-03T09:00:00Z")),
        };
        assert_eq!(device, expected);
        assert_eq!(Device::find_or_fail(device.id).await?, expected);

        let later = at("2026-11-04T10:30:00Z");
        let zoned = later.in_tz("America/Chicago").unwrap();
        update!(device {
            token: None::<&[u8]>,
            score: None::<&i64>,
            verified_at: Some(&later),
        })
        .await?;
        assert_eq!(
            Device::find_or_fail(device.id).await?,
            Device {
                token: None,
                score: None,
                verified_at: Some(later),
                ..expected.clone()
            }
        );
        update!(device {
            seen_at: &zoned,
            verified_at: false.then(laravel::now),
        })
        .await?;
        assert_eq!(
            Device::find_or_fail(device.id).await?,
            Device {
                token: None,
                score: None,
                seen_at: later,
                verified_at: None,
                ..expected.clone()
            }
        );
        update!(device { verified_at: &zoned }).await?;
        assert_eq!(Device::find_or_fail(device.id).await?.verified_at, Some(later));

        // A literal `None` still clears a column that takes more than one kind of `Option`...
        update!(device {
            verified_at: None,
            token: None
        })
        .await?;
        let blank = create!(Device {
            token: None,
            score: None,
            seen_at: laravel::now(),
            verified_at: None,
        })
        .await?;
        assert_eq!(
            (device.verified_at, blank.token, blank.score, blank.verified_at),
            (None, None, None, None)
        );
        assert_eq!(Device::find_or_fail(device.id).await?.verified_at, None);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn listed_fields_replace_the_values_of_the_input() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let mut user = create!(User {
            name: "Abigail",
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        assert_eq!(
            (user.name.as_str(), user.email.as_str()),
            ("Abigail", "taylor@laravel.com"),
            "`name` replaces the input's name, and the input still fills `email`"
        );

        let input = UpdateProfile {
            name: "Taylor Otwell".into(),
            handle: "taylor".into(),
        };
        update!(user {
            nickname: "otwell",
            ..input
        })
        .await?;
        assert_eq!(
            (user.name.as_str(), user.nickname.as_deref()),
            ("Taylor Otwell", Some("otwell"))
        );
        assert_eq!(User::find_or_fail(user.id).await?, user);

        let renamed = User::create()
            .name("Jess")
            .fill(register("James", "james@laravel.com"))
            .await?;
        assert_eq!(
            renamed.name, "James",
            "with the builder, a later `fill` replaces an earlier setter"
        );

        Ok(())
    })
    .await
}

#[test]
fn the_compile_time_check_names_the_relation_that_sets_a_missing_foreign_key() {
    let check = || {
        laravel::model::__require_columns(
            <BlogPost as laravel::model::Model>::META.name,
            BlogPost::__REQUIRED,
            &["editor_id"],
        );
    };
    let message = *std::panic::catch_unwind(check)
        .unwrap_err()
        .downcast::<String>()
        .unwrap();
    assert_eq!(
        message,
        "can't create a `BlogPost` without `user` (or `user_id`) and `title`"
    );
}

#[tokio::test]
async fn a_create_without_required_columns_names_them_all_and_runs_no_query() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let (error, sql) = statements(async || Ok(User::create().nickname("taylor").await.unwrap_err())).await?;
        assert_eq!(
            error.to_string(),
            "can't create a `User` without `name`, `email`, and `password`"
        );
        assert_eq!(error.status(), 500);
        assert_eq!(sql, Vec::<String>::new());

        let error = create!(BlogPost {
            ..Retitle { title: "Hello".into() }
        })
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "can't create a `BlogPost` without `user` (or `user_id`)"
        );

        let error = Person::create().admin(true).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "can't create a `Person` without `slug`",
            "`create` generates a `Uuid` key"
        );
        assert_eq!(User::query().count().await? + BlogPost::query().count().await?, 0);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn increment_adds_in_the_database_and_on_the_model() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let mut user = create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        app.travel(laravel::time::ToSpan::minutes(5));

        let ((), sql) = statements(async || user.increment(User::votes, 5).await).await?;
        assert_eq!(
            sql,
            ["update `users` set `votes` = `votes` + ?, `updated_at` = ? where `users`.`id` = ?"]
        );
        assert_eq!(user.votes, 5);
        user.decrement(User::votes, 2).await?;
        assert_eq!(user.votes, 3);
        assert_eq!(User::find_or_fail(user.id).await?, user);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn update_arithmetic_writes_sql_arithmetic() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let mut user = create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        let mut stale = user.clone();
        app.travel(laravel::time::ToSpan::minutes(5));

        let ((), sql) = statements(async || update!(user { votes += 5, name: "Otwell" }).await).await?;
        assert_eq!(
            sql,
            ["update `users` set `name` = ?, `votes` = `votes` + ?, `updated_at` = ? where `users`.`id` = ?"]
        );
        assert_eq!(user.votes, 5);

        let ((), sql) = statements(async || update!(stale { votes -= 2 }).await).await?;
        assert_eq!(
            sql,
            ["update `users` set `votes` = `votes` - ?, `updated_at` = ? where `users`.`id` = ?"]
        );
        assert_eq!(stale.votes, -2, "the stale copy subtracts from the value it read");
        assert_eq!(
            User::find_or_fail(user.id).await?.votes,
            3,
            "the database subtracts from the value it holds"
        );

        user.update().votes(10).increment(User::votes, 1).await?;
        assert_eq!(user.votes, 11);
        assert_eq!(
            User::find_or_fail(user.id).await?.votes,
            11,
            "a column that the update also sets is written as the value"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn delete_destroy_and_refresh() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let taylor = create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        let mut abigail = create!(User {
            ..register("Abigail", "abigail@laravel.com")
        })
        .await?;
        for (name, email) in [("James", "james@laravel.com"), ("Jess", "jess@laravel.com")] {
            create!(User {
                ..register(name, email)
            })
            .await?;
        }

        db::table("users")
            .filter(db::col("id").eq(abigail.id))
            .update(db::values! { votes: 7 })
            .await?;
        abigail.refresh().await?;
        assert_eq!(abigail.votes, 7);

        let id = taylor.id;
        taylor.delete().await?;
        assert_eq!(User::find(id).await?, None);
        assert_eq!(User::destroy([3, 4, 99]).await?, 2);
        assert_eq!(User::all().await?, [abigail.clone()]);

        abigail.clone().delete().await?;
        assert_eq!(abigail.fresh().await?, None);
        assert_eq!(abigail.refresh().await.unwrap_err().status(), 404);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn uuid_keys_custom_tables_columns_and_connections() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let ada = create!(Person {
            slug: "ada",
            admin: true
        })
        .await?;

        assert_eq!(ada.uuid.get_version_num(), 7);
        assert_eq!((ada.slug.as_str(), ada.admin), ("ada", true));
        assert_eq!(Person::find(ada.uuid).await?, Some(ada.clone()));
        assert_eq!(
            Person::query().filter(Person::admin.eq(true)).to_sql()?.text(),
            "select * from `people` where `people`.`is_admin` = ?"
        );
        let admins: Vec<bool> = db::connection("directory")?.table("people").pluck("is_admin").await?;
        assert_eq!(admins, [true]);
        assert!(
            db::table("people").count().await.is_err(),
            "the default connection has no people table"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn keys_lists_each_model_key_in_order() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let ada = create!(Person {
            slug: "ada",
            admin: true
        })
        .await?;
        let grace = create!(Person {
            slug: "grace",
            admin: false
        })
        .await?;

        let people = Person::query().order_by(Person::slug.desc()).get().await?;
        assert_eq!(people.keys(), [grace.uuid, ada.uuid]);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn first_or_create_update_or_create_and_upsert() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let taylor = User::first_or_create(
            User::email.eq("taylor@laravel.com"),
            register("Taylor", "taylor@laravel.com"),
        )
        .await?;
        let again = User::first_or_create(
            User::email.eq("taylor@laravel.com"),
            create!(User {
                name: "Someone else",
                email: "taylor@laravel.com",
                password: "secret"
            }),
        )
        .await?;
        assert_eq!(again, taylor);

        let updated = User::update_or_create(
            User::email.eq("taylor@laravel.com"),
            User::create().name("Taylor Otwell"),
        )
        .await?;
        assert_eq!((updated.id, updated.name.as_str()), (taylor.id, "Taylor Otwell"));
        assert_eq!(
            updated.password, taylor.password,
            "an update sets only the builder's columns"
        );
        let created =
            User::update_or_create(User::email.eq("jess@laravel.com"), register("Jess", "jess@laravel.com")).await?;
        assert_eq!(created.id, 2);

        let written = User::upsert(
            [
                create!(User {
                    name: "Jess Archer",
                    email: "jess@laravel.com",
                    password: "secret"
                }),
                create!(User {
                    name: "James",
                    email: "james@laravel.com",
                    password: "secret"
                }),
            ],
            [User::email],
            (User::name,),
        )
        .await?;
        assert_eq!(written, 2);
        let names = User::query().order_by(User::id).pluck(User::name).await?;
        assert_eq!(names, ["Taylor Otwell", "Jess Archer", "James"]);
        let name = User::query().order_by(User::id.desc()).value(User::name).await?;
        assert_eq!(name.as_deref(), Some("James"));
        assert_eq!(
            User::query().value(User::nickname).await?,
            Some(None),
            "a NULL is `Some(None)`"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_joined_query_returns_the_models_own_columns() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        let abigail = create!(User {
            ..register("Abigail", "abigail@laravel.com")
        })
        .await?;
        let post = create!(BlogPost {
            user: &abigail,
            title: "Hello"
        })
        .await?;

        let posts = BlogPost::query()
            .join("users", User::id.eq(BlogPost::user_id))
            .filter(User::name.eq("Abigail"))
            .get()
            .await?;
        let keys: Vec<(i64, i64)> = posts.iter().map(|post| (post.id, post.user_id)).collect();
        assert_eq!(
            keys,
            [(post.id, abigail.id)],
            "`users`.`id` doesn't replace the post's key"
        );

        Ok(())
    })
    .await
}

/// A model whose `creating` hook commits a competing row on another connection before a "Late"
/// insert, as a concurrent request would between `first_or_create`'s lookup and its insert.
#[model(hooks)]
#[derive(Clone, Debug, PartialEq)]
pub struct Contestant {
    pub id: i64,
    pub name: String,
    pub email: String,
}

impl Hooks for Contestant {
    async fn creating(contestant: &mut Draft<Self>) -> laravel::Result<()> {
        if contestant.get(Contestant::name).is_some_and(|name| name == "Late") {
            db::connection("directory")?
                .table("contestants")
                .insert(db::values! { name: "Winner", email: "taylor@laravel.com" })
                .await?;
        }
        Ok(())
    }
}

/// Inside a transaction, `first_or_create` loses a race with a row another connection commits
/// between its lookup and its insert, and returns that row.
async fn first_or_create_race(url: String) -> laravel::Result<()> {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config
                .database
                .add_connection("app", ConnectionConfig::new(url.clone()));
            config.database.add_connection("directory", ConnectionConfig::new(url));
        })
        .create();

    app.scope(async || {
        let connection = db::default_connection()?;
        connection.schema().drop_if_exists("contestants").await?;
        connection
            .schema()
            .create("contestants", |table| {
                table.id();
                table.string("name");
                table.string("email").unique();
            })
            .await?;

        let found = db::transaction(async |_| {
            let found = Contestant::first_or_create(
                Contestant::email.eq("taylor@laravel.com"),
                create!(Contestant { name: "Late", .. }),
            )
            .await?;
            create!(Contestant {
                name: "After",
                email: "after@laravel.com"
            })
            .await?;
            Ok(found)
        })
        .await?;

        assert_eq!(
            found.name, "Winner",
            "the insert loses the race and returns the committed row"
        );
        assert_eq!(
            Contestant::query()
                .order_by(Contestant::id)
                .pluck(Contestant::name)
                .await?,
            ["Winner", "After"],
            "the violation rolls back only its savepoint, so the transaction goes on and commits"
        );

        Ok(())
    })
    .await
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn first_or_create_returns_a_row_another_connection_committed_inside_a_postgres_transaction()
-> laravel::Result<()> {
    first_or_create_race(std::env::var("OMEGA_TEST_POSTGRES_URL")?).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn first_or_create_returns_a_row_another_connection_committed_inside_a_mysql_transaction() -> laravel::Result<()>
{
    first_or_create_race(crate::support::mysql_or_mariadb_url().await?).await
}

#[derive(Clone, Debug, Authenticatable)]
pub struct Account {
    id: i64,
    password: Option<PasswordHash>,
    remember_token: Option<RememberToken>,
}

struct Accounts;

impl UserProvider for Accounts {
    type User = Account;

    async fn find(&self, id: &i64) -> laravel::Result<Option<Account>> {
        Ok(Some(Account {
            id: *id,
            password: None,
            remember_token: None,
        }))
    }

    async fn find_for_login(&self, _: &str) -> laravel::Result<Option<Account>> {
        Ok(None)
    }

    async fn update_password(&self, _: &Account, _: &PasswordHash) -> laravel::Result<()> {
        Ok(())
    }

    async fn update_remember_token(&self, _: &Account, _: &str) -> laravel::Result<()> {
        Ok(())
    }
}

struct BlogPostPolicy;

#[policy]
impl BlogPostPolicy {
    fn update(account: &Account, post: &BlogPost) -> Access {
        if account.id == post.user_id {
            Access::allow()
        } else {
            Access::deny("You do not own this post.")
        }
    }
}

fn account(id: i64) -> Account {
    Account {
        id,
        password: None,
        remember_token: None,
    }
}

#[tokio::test]
async fn handlers_take_models_bound_by_their_route_key() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        create_tables().await?;
        create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        create!(Person {
            slug: "ada",
            admin: false
        })
        .await?;

        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.get("/users/1").await.assert_ok().assert_see("Taylor");
    app.get("/users/2").await.assert_not_found();
    app.get("/users/taylor").await.assert_not_found();
    app.get("/people/ada").await.assert_ok().assert_see("ada");
    app.get("/people/grace").await.assert_not_found();

    Ok(())
}

#[tokio::test]
async fn models_are_route_parameters_by_their_route_key() -> laravel::Result<()> {
    let app = app();
    app.scope(async || {
        create_tables().await?;
        create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        let post = create!(BlogPost {
            user_id: 1,
            title: "Hello"
        })
        .await?;
        let ada = create!(Person {
            slug: "ada",
            admin: false
        })
        .await?;

        assert_eq!(laravel::url::route(retitle, &post)?, "http://localhost/blog-posts/1");
        assert_eq!(laravel::url::route(show_person, &ada)?, "http://localhost/people/ada");

        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_nested_model_binds_only_when_it_belongs_to_the_earlier_parameters_model() -> laravel::Result<()> {
    let app = app();
    let selects = Arc::new(Mutex::new(Vec::new()));
    app.scope(async || {
        create_tables().await?;
        create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        create!(User {
            ..register("Abigail", "abigail@laravel.com")
        })
        .await?;
        create!(BlogPost {
            user_id: 1,
            title: "Taylor's post"
        })
        .await?;
        create!(BlogPost {
            user_id: 2,
            title: "Abigail's post"
        })
        .await?;
        db::table("blog_posts").update(db::values! { editor_id: 2 }).await?;
        let ada = create!(Person {
            slug: "ada",
            admin: false
        })
        .await?;
        let grace = create!(Person {
            slug: "grace",
            admin: false
        })
        .await?;
        create!(Badge {
            person: &ada,
            name: "Pioneer"
        })
        .await?;
        create!(Badge {
            person: &grace,
            name: "Admiral"
        })
        .await?;
        db::listen({
            let selects = Arc::clone(&selects);
            move |query| {
                if query.sql.starts_with("select") {
                    selects.lock().unwrap().push(query.sql.clone());
                }
            }
        });

        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.get("/users/1/posts/1")
        .await
        .assert_ok()
        .assert_see("Taylor: Taylor's post");
    assert_eq!(
        *selects.lock().unwrap(),
        [
            "select `users`.* from `users` where `users`.`id` = ? limit 1",
            "select `blog_posts`.* from `blog_posts` where `blog_posts`.`id` = ? and `blog_posts`.`user_id` = ? limit 1",
        ],
        "the user is read once, for the handler and the post's scope"
    );
    app.get("/users/1/posts/2").await.assert_not_found();
    app.get("/users/2/posts/1").await.assert_not_found();
    app.get("/users/1/posts/3").await.assert_not_found();
    app.get("/users/3/posts/1").await.assert_not_found();
    app.get("/posts/2").await.assert_ok().assert_see("Abigail's post");
    app.get("/unscoped/users/1/posts/2")
        .await
        .assert_ok()
        .assert_see("Taylor: Abigail's post");
    app.get("/archive/users/1/posts/2")
        .await
        .assert_ok()
        .assert_see("Taylor: Abigail's post");
    app.get("/people/ada/badges/1")
        .await
        .assert_ok()
        .assert_see("ada: Pioneer");
    app.get("/people/ada/badges/2").await.assert_not_found();

    Ok(())
}

#[tokio::test]
async fn a_policy_and_the_handler_share_one_lookup_of_the_bound_model() -> laravel::Result<()> {
    let app = app();
    let selects = Arc::new(Mutex::new(Vec::new()));
    app.scope(async || {
        create_tables().await?;
        create!(BlogPost {
            user_id: 1,
            title: "Hello"
        })
        .await?;
        db::listen({
            let selects = Arc::clone(&selects);
            move |query| {
                if query.sql.starts_with("select") {
                    selects.lock().unwrap().push(query.sql.clone());
                }
            }
        });

        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.put("/blog-posts/1")
        .acting_as(&account(2))
        .json(json!({ "title": "Mine now" }))
        .await
        .assert_forbidden()
        .assert_json_path("message", "You do not own this post.");
    selects.lock().unwrap().clear();

    app.put("/blog-posts/1")
        .acting_as(&account(1))
        .json(json!({ "title": "Hello, world" }))
        .await
        .assert_ok()
        .assert_see("Hello, world");
    assert_eq!(
        *selects.lock().unwrap(),
        ["select `blog_posts`.* from `blog_posts` where `blog_posts`.`id` = ? limit 1"],
        "`authorize` and the handler share one lookup"
    );
    app.put("/blog-posts/2")
        .acting_as(&account(1))
        .json(json!({ "title": "Hello" }))
        .await
        .assert_not_found();

    let title = app
        .scope(async || Ok::<_, laravel::Error>(BlogPost::find_or_fail(1).await?.title))
        .await?;
    assert_eq!(title, "Hello, world");

    Ok(())
}

#[tokio::test]
async fn an_update_keeps_an_updated_at_that_the_code_sets() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            let mut user = create!(User {
                ..register("Taylor", "taylor@example.com")
            })
            .await?;
            let imported: Timestamp = "2020-01-01T00:00:00Z".parse().unwrap();

            update!(user {
                name: "Taylor Otwell",
                updated_at: imported
            })
            .await?;

            assert_eq!(user.updated_at, imported);
            assert_eq!(user.fresh().await?.map(|user| user.updated_at), Some(imported));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn query_writes_of_a_model_set_updated_at() -> laravel::Result<()> {
    let app = app();
    app.travel_to(at("2026-11-03T09:00:00Z"));

    app.scope(async || {
        create_tables().await?;
        let user = create!(User {
            ..register("Taylor", "taylor@laravel.com")
        })
        .await?;
        app.travel_to(at("2026-11-03T10:00:00.5Z"));
        let taylor = User::query().filter(User::id.eq(user.id));

        let (_, sql) = statements(async || taylor.update(db::values! { name: "Taylor Otwell" }).await).await?;
        assert_eq!(
            sql,
            ["update `users` set `name` = ?, `updated_at` = ? where `users`.`id` = ?"]
        );
        let updated_at = async || Ok::<_, laravel::Error>(User::find_or_fail(user.id).await?.updated_at);
        assert_eq!(updated_at().await?, at("2026-11-03T10:00:00Z"));

        let imported = at("2020-01-01T00:00:00Z");
        taylor.update(db::values! { updated_at: imported }).await?;
        assert_eq!(updated_at().await?, imported, "the values' updated_at is kept");

        let (_, sql) = statements(async || {
            taylor.increment("votes", 2).await?;
            taylor.decrement("votes", 1).await
        })
        .await?;
        assert_eq!(
            sql,
            [
                "update `users` set `votes` = `votes` + ?, `updated_at` = ? where `users`.`id` = ?",
                "update `users` set `votes` = `votes` - ?, `updated_at` = ? where `users`.`id` = ?",
            ]
        );
        assert_eq!(updated_at().await?, at("2026-11-03T10:00:00Z"));

        app.travel_to(at("2026-11-03T11:00:00Z"));
        User::query()
            .upsert(
                [
                    db::values! { name: "Taylor", email: "taylor@laravel.com", password: "x" },
                    db::values! { name: "Jess", email: "jess@laravel.com", password: "x" },
                ],
                ["email"],
                ["name"],
            )
            .await?;
        let jess = User::first_where(User::email.eq("jess@laravel.com")).await?.unwrap();
        assert_eq!(
            (jess.created_at, jess.updated_at),
            (at("2026-11-03T11:00:00Z"), at("2026-11-03T11:00:00Z"))
        );
        assert_eq!(
            updated_at().await?,
            at("2026-11-03T11:00:00Z"),
            "the conflicting row's updated_at"
        );

        let (_, sql) = statements(async || {
            db::table("users")
                .filter(db::col("id").eq(user.id))
                .update(db::values! { name: "Taylor" })
                .await
        })
        .await?;
        assert_eq!(
            sql,
            ["update `users` set `name` = ? where `id` = ?"],
            "a table query sets no timestamp"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_bare_rest_in_create_takes_required_columns_from_the_condition() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let (email, name, password) = ("taylor@laravel.com", "Taylor", "secret");
        let user = User::first_or_create(User::email.eq(email), create!(User { name, password, .. })).await?;
        assert_eq!((user.email.as_str(), user.name.as_str()), (email, name));

        let error = create!(User { name, password, .. }).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "can't create a `User` without `email`",
            "the runtime check still runs"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn writes_that_cant_create_a_parent_with_the_row_reject_a_nested_parent() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let message = "`upsert` can't create the related models of a `BlogPost`; create a parent first and pass it \
                       by reference, such as `user: &user`, or pass its foreign key, and create children on their own";
        let (error, sql) = statements(async || {
            let row = create!(BlogPost {
                title: "Hello",
                user: User {
                    ..register("Taylor", "taylor@laravel.com")
                },
            });
            Ok(BlogPost::upsert([row], [BlogPost::id], (BlogPost::title,))
                .await
                .unwrap_err())
        })
        .await?;
        assert_eq!((error.to_string().as_str(), sql.len()), (message, 0), "{sql:#?}");
        assert_eq!(User::query().count().await?, 0, "the parent isn't created");

        let jess = create!(User {
            ..register("Jess", "jess@laravel.com")
        })
        .await?;
        let post = create!(BlogPost {
            title: "Hello",
            user: &jess
        })
        .await?;
        let error = BlogPost::update_or_create(
            BlogPost::id.eq(post.id),
            create!(BlogPost {
                title: "Retitled",
                user: User {
                    ..register("James", "james@laravel.com")
                },
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), message.replace("upsert", "update_or_create"));

        let existing = BlogPost::first_or_create(
            BlogPost::id.eq(post.id),
            create!(BlogPost {
                title: "Duplicate",
                user: User {
                    ..register("Nuno", "nuno@laravel.com")
                },
            }),
        )
        .await?;
        assert_eq!((existing.id, existing.title.as_str()), (post.id, "Hello"));
        assert_eq!(
            User::query().pluck(User::name).await?,
            ["Jess"],
            "a rejected write creates no parent, and a found row creates none"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn find_or_create_functions_create_from_the_conditions_equalities_and_the_values() -> laravel::Result<()> {
    let app = app();

    app.scope(async || {
        create_tables().await?;
        let email = "taylor@laravel.com";
        let taylor =
            User::update_or_create(User::email.eq(email), User::create().name("Taylor").password("secret")).await?;
        assert_eq!((taylor.email.as_str(), taylor.name.as_str()), (email, "Taylor"));

        let updated = User::update_or_create(User::email.eq(email), User::create().name("Taylor Otwell")).await?;
        assert_eq!((updated.id, updated.name.as_str()), (taylor.id, "Taylor Otwell"));
        assert_eq!(updated.password, taylor.password, "an update sets only the values");

        let jess = User::first_or_create(
            User::email.eq("jess@laravel.com") & User::name.eq("From the condition") & User::votes.gt(5),
            User::create().name("Jess").password("secret"),
        )
        .await?;
        assert_eq!(
            (jess.email.as_str(), jess.name.as_str(), jess.votes),
            ("jess@laravel.com", "Jess", 0),
            "the values win, and a comparison that isn't `=` only filters"
        );
        assert_eq!(
            User::first_or_create(User::email.eq("jess@laravel.com"), User::create().name("Other")).await?,
            jess
        );

        let (_, sql) = statements(async || {
            User::first_or_create(
                User::email.eq("nuno@laravel.com") & User::nickname.eq(None::<String>),
                User::create().name("Nuno").password("secret"),
            )
            .await
        })
        .await?;
        assert!(
            sql[1].starts_with("insert into `users` (`email`, `nickname`, `name`, `password`"),
            "{sql:#?}"
        );

        let error = User::first_or_create(
            User::email.eq("a@laravel.com") | User::email.eq("b@laravel.com"),
            User::create().name("Either").password("secret"),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "can't create a `User` without `email`",
            "an `or` only filters"
        );

        Ok(())
    })
    .await
}
