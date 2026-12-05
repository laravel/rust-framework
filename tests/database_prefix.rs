//! A connection's table prefix, which the query builder and the schema builder write before every
//! table name.

use std::sync::{Arc, Mutex};

use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::{self, AnyConnection, Builder, DatabaseManager, col, values};
use serde_json::json;

fn connect(config: ConnectionConfig) -> AnyConnection {
    DatabaseManager::new(&Database::default(), "/tmp")
        .connect(config)
        .unwrap()
}

fn prefixed(url: &str) -> AnyConnection {
    connect(ConnectionConfig::new(url).prefix("app_"))
}

#[track_caller]
fn sql(query: &Builder) -> String {
    query.to_sql().unwrap().text().to_owned()
}

/// The SQL that `write` sends, captured by a guard that stops it before it reaches a database.
async fn written_sql<T>(
    connection: &AnyConnection,
    write: impl AsyncFnOnce(&AnyConnection) -> laravel::Result<T>,
) -> Vec<String> {
    let statements = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&statements);
    connection.before_executing(move |query| {
        captured.lock().unwrap().push(query.sql.clone());
        Err(laravel::abort_with(500, "captured"))
    });
    assert!(write(connection).await.is_err());

    statements.lock().unwrap().clone()
}

#[test]
fn selects_prefix_tables_their_aliases_and_the_tables_of_qualified_columns() {
    let connection = prefixed("sqlite::memory:");

    assert_eq!(
        sql(&connection
            .table("users")
            .select(["users.id", "users.name as author"])
            .join("posts as p", col("p.user_id").eq(col("users.id")))
            .filter(col("p.published").eq(true))
            .order_by("users.name")),
        "select `app_users`.`id`, `app_users`.`name` as `author` from `app_users` \
         inner join `app_posts` as `app_p` on `app_p`.`user_id` = `app_users`.`id` \
         where `app_p`.`published` = ? order by `app_users`.`name` asc"
    );

    let recent = connection
        .table("posts")
        .select(["user_id"])
        .filter(col("views").gt(10));
    assert_eq!(
        sql(&connection
            .table(db::sub(recent, "recent"))
            .filter(col("recent.user_id").eq(1))),
        "select * from (select `user_id` from `app_posts` where `views` > ?) as `app_recent` \
         where `app_recent`.`user_id` = ?"
    );

    let admins = connection.table("users").select(["name"]).filter(col("admin").eq(true));
    let guests = connection.table("guests").select(["name"]);
    assert_eq!(
        sql(&connection
            .table(db::sub(db::union([admins, guests]), "people"))
            .filter(col("people.name").ne("Taylor"))),
        "select * from (select * from (select `name` from `app_users` where `admin` = ?) union \
         select * from (select `name` from `app_guests`)) as `app_people` where `app_people`.`name` <> ?"
    );
}

#[test]
fn a_schema_qualified_table_keeps_its_schema_and_prefixes_its_table() {
    let events = |connection: &AnyConnection| {
        connection
            .table("analytics.events")
            .select(["analytics.events.id"])
            .filter(col("analytics.events.kind").eq("visit"))
    };

    assert_eq!(
        sql(&events(&prefixed("sqlite::memory:"))),
        "select `analytics`.`app_events`.`id` from `analytics`.`app_events` \
         where `analytics`.`app_events`.`kind` = ?"
    );
    #[cfg(feature = "database-postgres")]
    assert_eq!(
        sql(&events(&prefixed("postgres://localhost/laravel"))),
        r#"select "analytics"."app_events"."id" from "analytics"."app_events" where "analytics"."app_events"."kind" = $1"#
    );
    #[cfg(feature = "database-mysql")]
    assert_eq!(
        sql(&events(&prefixed("mysql://localhost/laravel"))),
        "select `analytics`.`app_events`.`id` from `analytics`.`app_events` \
         where `analytics`.`app_events`.`kind` = ?"
    );
}

#[test]
fn raw_sql_and_names_that_arent_tables_are_written_as_given() {
    let connection = prefixed("sqlite::memory:");
    let active = true;

    assert_eq!(
        sql(&connection
            .table(db::raw!("legacy_users as u"))
            .select((col("name").alias("author"), db::raw!("legacy_users.votes * 2")))
            .filter(db::raw!("u.active = {active}"))
            .filter(col("options->languages").json_contains("en"))),
        "select `name` as `author`, legacy_users.votes * 2 from legacy_users as u \
         where (u.active = ?) and exists (select 1 from json_each(`options`, '$.\"languages\"') \
         where `json_each`.`value` is ?)"
    );
    assert_eq!(
        sql(&connection.table("users").filter(db::raw!("users.votes > 1"))),
        "select * from `app_users` where users.votes > 1"
    );
}

#[tokio::test]
async fn writes_prefix_the_table_they_change() {
    let connection = || prefixed("sqlite::memory:");

    let insert = async |connection: &AnyConnection| connection.table("users").insert(values! { name: "A" }).await;
    assert_eq!(
        written_sql(&connection(), insert).await,
        ["insert into `app_users` (`name`) values (?)"]
    );

    let update = async |connection: &AnyConnection| {
        connection
            .table("users as u")
            .filter(col("u.id").eq(1))
            .update(values! { name: "B" })
            .await
    };
    assert_eq!(
        written_sql(&connection(), update).await,
        ["update `app_users` as `app_u` set `name` = ? where `app_u`.`id` = ?"]
    );

    let upsert = async |connection: &AnyConnection| {
        connection
            .table("users")
            .upsert(values! { email: "a@example.com", name: "A" }, ["email"], ["name"])
            .await
    };
    assert_eq!(
        written_sql(&connection(), upsert).await,
        ["insert into `app_users` (`email`, `name`) values (?, ?) \
          on conflict (`email`) do update set `name` = `excluded`.`name`"]
    );
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
async fn mysql_names_a_deletes_prefixed_alias_and_leaves_the_upserts_row_alias() {
    let connection = || prefixed("mysql://localhost/laravel");

    let delete = async |connection: &AnyConnection| {
        connection
            .table("users as u")
            .filter(col("u.banned").eq(true))
            .delete()
            .await
    };
    assert_eq!(
        written_sql(&connection(), delete).await,
        ["delete `app_u` from `app_users` as `app_u` where `app_u`.`banned` = ?"]
    );

    let upsert = async |connection: &AnyConnection| {
        connection
            .table("users")
            .upsert(values! { email: "a@example.com", name: "A" }, ["email"], ["name"])
            .await
    };
    assert_eq!(
        written_sql(&connection(), upsert).await,
        ["insert into `app_users` (`email`, `name`) values (?, ?) as `excluded` \
          on duplicate key update `name` = `excluded`.`name`"]
    );
}

/// A prefixed connection and a second one, without a prefix, to the same database.
struct Shared {
    app: AnyConnection,
    plain: AnyConnection,
}

impl Shared {
    fn new(config: &ConnectionConfig) -> Self {
        Self {
            app: connect(config.clone().prefix("app_")),
            plain: connect(config.clone()),
        }
    }
}

/// Queries on the prefixed connection read and write `app_users` and `app_posts`, and the
/// connection without a prefix reads the `users` table beside them.
async fn queries_contract(shared: Shared) -> laravel::Result<()> {
    let Shared { app, plain } = shared;
    for connection in [&app, &plain] {
        connection
            .schema()
            .create("users", |table| {
                table.increments("id");
                table.string("name").unique();
                table.json("options").nullable();
            })
            .await?;
    }
    app.schema()
        .create("posts", |table| {
            table.increments("id");
            table.integer("user_id");
            table.string("title");
        })
        .await?;
    plain.table("users").insert(values! { name: "Unprefixed" }).await?;

    let users = || app.table("users");
    let taylor = users()
        .insert_get_id(
            values! { name: "Taylor", options: json!({ "languages": ["en"] }) },
            "id",
        )
        .await?;
    users()
        .insert([values! { name: "Abigail" }, values! { name: "Dries" }])
        .await?;
    users()
        .upsert(
            values! { name: "Dries", options: json!({ "languages": ["nl"] }) },
            ["name"],
            ["options"],
        )
        .await?;
    app.table("posts")
        .insert([
            values! { user_id: taylor, title: "Prefixes" },
            values! { user_id: taylor, title: "Aliases" },
        ])
        .await?;

    assert_eq!(
        users().order_by("name").pluck::<String>("name").await?,
        ["Abigail", "Dries", "Taylor"]
    );
    assert_eq!(
        plain.table("users").pluck::<String>("name").await?,
        ["Unprefixed"],
        "the connection without a prefix reads its own table"
    );
    assert_eq!(
        plain
            .table("app_users")
            .order_by("name")
            .pluck::<String>("name")
            .await?,
        ["Abigail", "Dries", "Taylor"],
        "the prefixed rows are in `app_users`"
    );
    assert_eq!(
        app.query("SELECT name FROM users").scalar::<String>().await?.as_deref(),
        Some("Unprefixed"),
        "raw SQL is run as written"
    );

    assert_eq!(
        users()
            .join("posts as p", col("p.user_id").eq(col("users.id")))
            .order_by("p.title")
            .pluck::<String>("p.title")
            .await?,
        ["Aliases", "Prefixes"]
    );
    let authors = app.table("posts").select(["user_id"]);
    assert_eq!(
        app.table(db::sub(authors, "authors"))
            .join("users", col("users.id").eq(col("authors.user_id")))
            .distinct()
            .pluck::<String>("users.name")
            .await?,
        ["Taylor"]
    );
    assert_eq!(
        users()
            .filter(col("options->languages").json_contains("nl"))
            .pluck::<String>("name")
            .await?,
        ["Dries"]
    );

    assert_eq!(
        app.table("users as u")
            .filter(col("u.name").eq("Abigail"))
            .update(values! { name: "Abi" })
            .await?,
        1
    );
    assert_eq!(
        app.table("users as u").filter(col("u.name").eq("Abi")).delete().await?,
        1
    );
    assert_eq!(users().count().await?, 2);

    users().truncate().await?;
    assert_eq!(users().count().await?, 0);
    assert_eq!(
        users().insert_get_id(values! { name: "Jess" }, "id").await?,
        1,
        "truncating restarts the prefixed table's ids"
    );
    assert_eq!(
        plain.table("users").count().await?,
        1,
        "the table beside it keeps its rows"
    );

    Ok(())
}

#[tokio::test]
async fn queries_run_against_the_prefixed_tables_on_sqlite() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!("sqlite://{}?mode=rwc", directory.path().join("shared.sqlite").display());

    queries_contract(Shared::new(&ConnectionConfig::new(url))).await
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn queries_run_against_the_prefixed_tables_on_postgres() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let config = crate::support::fresh_database(&url, "laravel_prefix_queries").await?;

    queries_contract(Shared::new(&config)).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn queries_run_against_the_prefixed_tables_on_mysql() -> laravel::Result<()> {
    let url = crate::support::mysql_or_mariadb_url().await?;
    let config = crate::support::fresh_database(&url, "laravel_prefix_queries").await?;

    queries_contract(Shared::new(&config)).await
}

fn members(table: &mut laravel::db::schema::Blueprint) {
    table.id();
    table.foreign_id("team_id").constrained();
    table.string("name").index();
    table.string("email").unique();
    table.integer("votes");
    table.check("members_votes_check", col("votes").ge(0));
}

fn dropped(table: &mut laravel::db::schema::Blueprint) {
    table.drop_index(["name"]);
    table.drop_unique(["email"]);
    table.drop_foreign(["team_id"]);
}

#[cfg(feature = "database-postgres")]
#[test]
fn the_schema_builder_prefixes_tables_and_the_names_it_derives_from_them() {
    let connection = prefixed("postgres://localhost/laravel");
    let schema = || connection.schema();

    assert_eq!(
        schema().create("members", members).to_sql().unwrap(),
        [
            r#"create table "app_members" ("id" bigserial not null primary key, "team_id" bigint not null, "name" varchar(255) not null, "email" varchar(255) not null, "votes" integer not null, constraint "app_members_team_id_foreign" foreign key ("team_id") references "app_teams" ("id"), constraint "members_votes_check" check ("votes" >= 0))"#,
            r#"create index "app_members_name_index" on "app_members" ("name")"#,
            r#"alter table "app_members" add constraint "app_members_email_unique" unique ("email")"#,
        ]
    );
    assert_eq!(
        schema().alter("members", dropped).to_sql().unwrap(),
        [
            r#"drop index "app_members_name_index""#,
            r#"alter table "app_members" drop constraint "app_members_email_unique""#,
            r#"alter table "app_members" drop constraint "app_members_team_id_foreign""#,
        ]
    );
    assert_eq!(
        schema()
            .alter("members", |table| table
                .check("members_votes_check", col("members.votes").ge(0)))
            .to_sql()
            .unwrap(),
        [r#"alter table "app_members" add constraint "members_votes_check" check ("app_members"."votes" >= 0)"#],
        "a fragment's qualified column names the prefixed table"
    );
    assert_eq!(
        schema().rename("members", "people").to_sql().unwrap(),
        [
            r#"alter table "app_members" rename to "app_people""#,
            r#"alter index if exists "app_members_pkey" rename to "app_people_pkey""#,
        ]
    );
    assert_eq!(
        schema().drop_if_exists("analytics.events").to_sql().unwrap(),
        [r#"drop table if exists "analytics"."app_events""#]
    );
    assert_eq!(
        schema()
            .create("analytics.events", |table| {
                table.id().starting_value(1000);
                table.string("kind").index();
            })
            .to_sql()
            .unwrap(),
        [
            r#"create table "analytics"."app_events" ("id" bigserial not null primary key, "kind" varchar(255) not null)"#,
            r#"alter sequence "analytics"."app_events_id_seq" restart with 1000"#,
            r#"create index "analytics_app_events_kind_index" on "analytics"."app_events" ("kind")"#,
        ]
    );
}

#[cfg(feature = "database-postgres")]
#[test]
fn without_prefix_indexes_index_and_foreign_key_names_start_from_the_table_as_written() {
    let connection = connect(
        ConnectionConfig::new("postgres://localhost/laravel")
            .prefix("app_")
            .prefix_indexes(false),
    );

    assert_eq!(
        connection.schema().create("members", members).to_sql().unwrap(),
        [
            r#"create table "app_members" ("id" bigserial not null primary key, "team_id" bigint not null, "name" varchar(255) not null, "email" varchar(255) not null, "votes" integer not null, constraint "members_team_id_foreign" foreign key ("team_id") references "app_teams" ("id"), constraint "members_votes_check" check ("votes" >= 0))"#,
            r#"create index "members_name_index" on "app_members" ("name")"#,
            r#"alter table "app_members" add constraint "members_email_unique" unique ("email")"#,
        ]
    );
    assert_eq!(
        connection.schema().alter("members", dropped).to_sql().unwrap(),
        [
            r#"drop index "members_name_index""#,
            r#"alter table "app_members" drop constraint "members_email_unique""#,
            r#"alter table "app_members" drop constraint "members_team_id_foreign""#,
        ]
    );
}

#[cfg(feature = "database-mysql")]
#[test]
fn mysql_schema_changes_name_the_prefixed_table() {
    let connection = prefixed("mysql://localhost/laravel");

    assert_eq!(
        connection.schema().rename("members", "people").to_sql().unwrap(),
        ["rename table `app_members` to `app_people`"]
    );
    assert_eq!(
        connection.schema().alter("members", dropped).to_sql().unwrap(),
        [
            "alter table `app_members` drop index `app_members_name_index`",
            "alter table `app_members` drop index `app_members_email_unique`",
            "alter table `app_members` drop foreign key `app_members_team_id_foreign`",
        ]
    );
}

fn names<T>(items: &[T], name: impl Fn(&T) -> String) -> Vec<String> {
    let mut names: Vec<String> = items.iter().map(name).collect();
    names.sort();
    names
}

/// The schema builder, on the connection and in a transaction, changes and inspects `app_teams`
/// and `app_members`, and dropping an index or a foreign key by its columns finds the name that
/// creating it gave it.
async fn schema_contract(config: &ConnectionConfig, prefix_indexes: bool) -> laravel::Result<()> {
    let app = connect(config.clone().prefix("app_").prefix_indexes(prefix_indexes));
    let plain = connect(config.clone());
    let driver = app.driver();
    let index_table = if prefix_indexes { "app_members" } else { "members" };

    app.schema()
        .create("teams", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    app.transaction(async |tx| tx.schema().create("members", members).await)
        .await?;

    for (table, exists) in [("teams", true), ("members", true), ("app_members", false)] {
        assert_eq!(
            app.schema().has_table(table).await?,
            exists,
            "`{table}` on the prefixed connection"
        );
    }
    for (table, exists) in [("app_teams", true), ("app_members", true), ("members", false)] {
        assert_eq!(
            plain.schema().has_table(table).await?,
            exists,
            "`{table}` without a prefix"
        );
    }
    assert!(
        app.transaction(async |tx| tx.schema().has_column("members", "email").await)
            .await?
    );
    assert_eq!(
        names(&app.schema().columns("members").await?, |column| column.name.clone()),
        ["email", "id", "name", "team_id", "votes"]
    );
    assert!(
        names(&app.schema().indexes("members").await?, |index| index.name.clone())
            .contains(&format!("{index_table}_name_index"))
    );
    assert!(app.schema().has_index("members", ["name"]).await?);
    assert!(app.schema().has_unique("members", ["email"]).await?);
    let foreign_keys = app.schema().foreign_keys("members").await?;
    assert_eq!(
        names(&foreign_keys, |key| key.foreign_table.clone()),
        ["app_teams"],
        "the foreign key references the prefixed table"
    );
    if driver != laravel::db::Driver::Sqlite {
        assert_eq!(
            foreign_keys[0].name.as_deref(),
            Some(format!("{index_table}_team_id_foreign").as_str())
        );
    }

    let team = app.table("teams").insert_get_id(values! { name: "Core" }, "id").await?;
    let member =
        |name: &str| values! { team_id: team, name: name.to_owned(), email: format!("{name}@example.com"), votes: 1 };
    app.table("members")
        .insert([member("taylor"), member("jess"), member("dries")])
        .await?;
    app.table("members").filter(col("name").eq("dries")).delete().await?;

    app.transaction(async |tx| tx.schema().alter("members", dropped).await)
        .await?;
    assert!(!app.schema().has_index("members", ["name"]).await?);
    assert!(!app.schema().has_unique("members", ["email"]).await?);
    assert!(app.schema().foreign_keys("members").await?.is_empty());

    // An enum's check is named after the stored table whatever `prefix_indexes` says, so that
    // changing the column on PostgreSQL finds the check to replace.
    app.schema()
        .create("tickets", |table| {
            table.id();
            table.enumeration("status", ["open", "closed"]);
        })
        .await?;
    app.schema()
        .alter("tickets", |table| {
            table.enumeration("status", ["open", "closed", "held"]).change();
        })
        .await?;
    app.table("tickets").insert(values! { status: "held" }).await?;
    assert_eq!(plain.table("app_tickets").pluck::<String>("status").await?, ["held"]);

    plain
        .query("CREATE VIEW app_team_names AS SELECT name FROM app_teams")
        .statement()
        .await?;
    assert!(app.schema().has_view("team_names").await?);
    assert!(!app.schema().has_view("app_team_names").await?);
    plain.query("DROP VIEW app_team_names").statement().await?;

    // On SQLite, changing a column rebuilds the table from its definition.
    app.schema()
        .alter("members", |table| {
            table.string("name").length(100).change();
        })
        .await?;
    assert_eq!(
        app.table("members").order_by("id").pluck::<String>("name").await?,
        ["taylor", "jess"],
        "the rows are kept"
    );
    assert_eq!(
        app.table("members").insert_get_id(member("nuno"), "id").await?,
        4,
        "the key keeps counting where it left off"
    );

    app.schema().rename("members", "people").await?;
    assert!(app.schema().has_table("people").await?);
    assert!(plain.schema().has_table("app_people").await?);
    assert!(!plain.schema().has_table("app_members").await?);
    if driver == laravel::db::Driver::Postgres {
        app.schema().alter("people", |table| table.drop_primary()).await?;
        assert!(!app.schema().indexes("people").await?.iter().any(|index| index.primary));
    }

    app.schema().drop("people").await?;
    app.schema().drop("tickets").await?;
    app.schema().drop_if_exists("teams").await?;
    assert!(plain.schema().tables().await?.is_empty());

    Ok(())
}

#[tokio::test]
async fn the_schema_builder_changes_and_inspects_the_prefixed_tables_on_sqlite() -> laravel::Result<()> {
    for prefix_indexes in [true, false] {
        let directory = tempfile::tempdir()?;
        let url = format!("sqlite://{}?mode=rwc", directory.path().join("shared.sqlite").display());

        schema_contract(&ConnectionConfig::new(url), prefix_indexes).await?;
    }

    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn the_schema_builder_changes_and_inspects_the_prefixed_tables_on_postgres() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    for prefix_indexes in [true, false] {
        let config = crate::support::fresh_database(&url, "laravel_prefix_schema").await?;

        schema_contract(&config, prefix_indexes).await?;
    }

    Ok(())
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_MYSQL_URL pointing to a disposable MySQL or MariaDB database"]
async fn the_schema_builder_changes_and_inspects_the_prefixed_tables_on_mysql() -> laravel::Result<()> {
    let url = crate::support::mysql_or_mariadb_url().await?;
    for prefix_indexes in [true, false] {
        let config = crate::support::fresh_database(&url, "laravel_prefix_schema").await?;

        schema_contract(&config, prefix_indexes).await?;
    }

    Ok(())
}
