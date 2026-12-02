use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::schema::Blueprint;
use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::{self, AnyConnection, AnyTransaction, DatabaseManager};
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use rstest::rstest;
use serde_json::Value;

fn connection(url: &str, precision: u8) -> AnyConnection {
    let mut config = ConnectionConfig::new(url);
    config.time_precision = precision;
    DatabaseManager::new(&Database::default(), "/tmp")
        .connect(config)
        .unwrap()
}

fn temporal_columns(table: &mut Blueprint, precision: u8) {
    table.date_time("local").precision(precision);
    table.timestamp("instant").precision(precision).nullable().use_current();
    table.timestamps().precision(precision);
    table.soft_deletes().precision(precision);
}

#[rstest]
#[case(0)]
#[case(3)]
#[case(6)]
fn postgres_timestamp_types_compile_for_create_add_and_change(#[case] precision: u8) {
    let db = connection("postgres://localhost/laravel", precision);
    for statements in [
        db.schema()
            .create("moments", |table| temporal_columns(table, precision))
            .to_sql()
            .unwrap(),
        db.schema()
            .alter("moments", |table| temporal_columns(table, precision))
            .to_sql()
            .unwrap(),
    ] {
        let sql = statements.join("; ");
        assert!(
            sql.contains(&format!("\"local\" timestamp({precision}) without time zone not null")),
            "{sql}"
        );
        assert!(
            sql.contains(&format!(
                "\"instant\" timestamp({precision}) with time zone null default current_timestamp"
            )),
            "{sql}"
        );
        for column in ["created_at", "updated_at", "deleted_at"] {
            assert!(
                sql.contains(&format!("\"{column}\" timestamp({precision}) with time zone null")),
                "{sql}"
            );
        }
    }
    let sql = db
        .schema()
        .alter("moments", |table| {
            table.date_time("local").precision(precision).change();
            table
                .timestamp("instant")
                .precision(precision)
                .nullable()
                .use_current()
                .change();
        })
        .to_sql()
        .unwrap()
        .join("; ");
    assert!(
        sql.contains(&format!(
            "alter column \"local\" type timestamp({precision}) without time zone"
        )),
        "{sql}"
    );
    assert!(
        sql.contains(&format!(
            "alter column \"instant\" type timestamp({precision}) with time zone"
        )),
        "{sql}"
    );
}

// Every test gets its own schema, and all DDL and session settings are rolled back with the transaction.
async fn isolated_transaction(db: &AnyConnection) -> laravel::Result<AnyTransaction<'_>> {
    let mut tx = db.begin().await?;
    let schema = format!("timestamp_{}", ulid::Ulid::new().to_string().to_lowercase());
    tx.query(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .statement()
        .await?;
    tx.query(AssertSqlSafe(format!("SET LOCAL search_path = {schema}, public")))
        .statement()
        .await?;
    Ok(tx)
}

fn has_timestamp_index_condition(plan: &Value) -> bool {
    match plan {
        Value::Object(fields) => {
            (fields.get("Index Name").and_then(Value::as_str) == Some("events_published_at_index")
                && fields
                    .get("Index Cond")
                    .and_then(Value::as_str)
                    .is_some_and(|condition| condition.contains("published_at")))
                || fields.values().any(has_timestamp_index_condition)
        }
        Value::Array(items) => items.iter().any(has_timestamp_index_condition),
        _ => false,
    }
}

#[rstest]
#[case::rls(false)]
#[case::security_barrier(true)]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database with a superuser"]
async fn postgres_timestamp_indexes_survive_security_boundaries(#[case] barrier: bool) -> laravel::Result<()> {
    let db = connection(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?, 6);
    let mut tx = isolated_transaction(&db).await?;
    tx.schema()
        .create("events", |table| {
            table.integer("id");
            table.integer("team_id");
            table.timestamp("published_at").index();
        })
        .await?;
    tx.query("INSERT INTO events SELECT i, i % 2, '2026-01-01T00:00:00Z'::timestamptz - i * interval '1 minute' FROM generate_series(1, 10000) i")
        .statement().await?;
    tx.query("ANALYZE events").statement().await?;

    let role = format!("timestamp_reader_{}", ulid::Ulid::new().to_string().to_lowercase());
    tx.query(AssertSqlSafe(format!("CREATE ROLE {role} NOSUPERUSER NOBYPASSRLS")))
        .statement()
        .await?;
    let schema = tx.query("SELECT current_schema()").scalar::<String>().await?.unwrap();
    tx.query(AssertSqlSafe(format!("GRANT USAGE ON SCHEMA {schema} TO {role}")))
        .statement()
        .await?;
    let policy = "CASE WHEN current_setting('app.issue557_team') = 'all' THEN true ELSE team_id = current_setting('app.issue557_team')::integer END";
    let target = if barrier {
        tx.query(AssertSqlSafe(format!(
            "CREATE VIEW visible_events WITH (security_barrier = true) AS SELECT * FROM events WHERE {policy}"
        )))
        .statement()
        .await?;
        "visible_events"
    } else {
        tx.query("ALTER TABLE events ENABLE ROW LEVEL SECURITY")
            .statement()
            .await?;
        tx.query(AssertSqlSafe(format!(
            "CREATE POLICY tenant ON events USING ({policy})"
        )))
        .statement()
        .await?;
        "events"
    };
    tx.query(AssertSqlSafe(format!("GRANT SELECT ON {target} TO {role}")))
        .statement()
        .await?;
    tx.query(AssertSqlSafe(format!("SET LOCAL ROLE {role}")))
        .statement()
        .await?;
    assert_eq!(
        tx.query("SELECT NOT rolsuper AND NOT rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .scalar::<bool>()
            .await?,
        Some(true)
    );
    tx.query("SET LOCAL enable_seqscan = off").statement().await?;
    let cutoff: Timestamp = "2025-12-31T23:55:00Z".parse()?;
    for (team, expected) in [("1", 2_i64), ("all", 4_i64)] {
        tx.query("SELECT set_config('app.issue557_team', $1, true)")
            .bind(team)
            .statement()
            .await?;
        assert_eq!(
            tx.query(AssertSqlSafe(format!(
                "SELECT count(*) FROM {target} WHERE published_at > $1"
            )))
            .bind(cutoff)
            .scalar::<i64>()
            .await?,
            Some(expected)
        );
        let plan = tx
            .query(AssertSqlSafe(format!(
                "EXPLAIN (FORMAT JSON) SELECT id FROM {target} WHERE published_at > $1"
            )))
            .bind(cutoff)
            .scalar::<Value>()
            .await?
            .unwrap();
        assert!(has_timestamp_index_condition(&plan), "{plan:#}");
    }
    tx.rollback().await
}

#[rstest]
#[case::seconds(0, "2024-02-29T17:47:41Z", "1969-12-31T23:59:59Z")]
#[case::milliseconds(3, "2024-02-29T17:47:41.654Z", "1969-12-31T23:59:59.123Z")]
#[case::microseconds(6, "2024-02-29T17:47:41.654321Z", "1969-12-31T23:59:59.123456Z")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_timestamp_columns_match_their_binds(
    #[case] precision: u8,
    #[case] recent: &str,
    #[case] past: &str,
) -> laravel::Result<()> {
    let db = connection(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?, precision);
    let mut tx = isolated_transaction(&db).await?;
    tx.schema()
        .create("moments", |table| temporal_columns(table, precision))
        .await?;
    let columns = tx.query("SELECT attname::text AS name, format_type(atttypid, atttypmod) AS kind FROM pg_attribute WHERE attrelid = 'moments'::regclass AND attnum > 0 AND NOT attisdropped").select().await?;
    for column in columns {
        let name: String = column.try_get("name")?;
        let kind: String = column.try_get("kind")?;
        let zone = if name == "local" { "without" } else { "with" };
        assert_eq!(kind, format!("timestamp({precision}) {zone} time zone"), "{name}");
    }
    for (input, expected) in [
        ("2024-02-29T23:17:41.654321987+05:30", recent),
        ("1969-12-31T23:59:59.123456789Z", past),
    ] {
        let input: Timestamp = input.parse()?;
        let expected: Timestamp = expected.parse()?;
        let local = input.in_tz("UTC")?.datetime();
        let expected_local = expected.in_tz("UTC")?.datetime();
        assert_eq!(
            tx.query("SELECT pg_typeof($1)::text")
                .bind(input)
                .scalar::<String>()
                .await?
                .as_deref(),
            Some("timestamp with time zone")
        );
        tx.query("DELETE FROM moments").statement().await?;
        tx.query("INSERT INTO moments (instant, local) VALUES ($1, $2)")
            .bind(input)
            .bind(local)
            .insert()
            .await?;
        let row = tx
            .query("SELECT instant, local, created_at, updated_at, deleted_at FROM moments")
            .select_one()
            .await?
            .unwrap();
        for name in ["instant", "local"] {
            assert_eq!(row.try_get::<Timestamp>(name)?, expected);
            assert_eq!(row.try_get::<DateTime>(name)?, expected_local);
        }
        for name in ["created_at", "updated_at", "deleted_at"] {
            assert_eq!(row.try_get::<Option<Timestamp>>(name)?, None);
        }
        tx.query("UPDATE moments SET instant = $1")
            .bind(None::<Timestamp>)
            .update()
            .await?;
        assert_eq!(
            tx.query("SELECT instant FROM moments")
                .scalar::<Option<Timestamp>>()
                .await?,
            Some(None)
        );
    }
    tx.rollback().await
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_timestamp_migration_preserves_legacy_utc_instants() -> laravel::Result<()> {
    let db = connection(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?, 6);
    let mut tx = isolated_transaction(&db).await?;
    tx.schema()
        .create("legacy", |table| {
            table.date_time("instant").nullable().use_current().index();
        })
        .await?;
    tx.query(
        "INSERT INTO legacy (instant) VALUES ('1969-12-31 23:59:59.123456'), ('2024-02-29 17:47:41.654321'), (NULL)",
    )
    .insert()
    .await?;
    let before = tx
        .query("SELECT instant FROM legacy ORDER BY instant NULLS LAST")
        .select()
        .await?;
    tx.query("SET LOCAL TIME ZONE 'Asia/Tokyo'").statement().await?;
    tx.schema()
        .alter("legacy", |table| {
            table
                .timestamp("instant")
                .nullable()
                .use_current()
                .change()
                .using(db::raw!("instant AT TIME ZONE 'UTC'"));
        })
        .await?;
    // The column's result type changed, so use a new prepared statement after the migration.
    let after = tx
        .query("SELECT instant AS migrated_instant FROM legacy ORDER BY instant NULLS LAST")
        .select()
        .await?;
    assert_eq!(before.len(), after.len());
    for (before, after) in before.iter().zip(&after) {
        assert_eq!(
            before.try_get::<Option<Timestamp>>("instant")?,
            after.try_get::<Option<Timestamp>>("migrated_instant")?
        );
    }
    assert_eq!(tx.query("SELECT format_type(atttypid, atttypmod) FROM pg_attribute WHERE attrelid = 'legacy'::regclass AND attname = 'instant'").scalar::<String>().await?.as_deref(), Some("timestamp(6) with time zone"));
    assert!(tx.schema().has_index("legacy", "legacy_instant_index").await?);
    tx.query("INSERT INTO legacy DEFAULT VALUES").insert().await?;
    assert_eq!(
        tx.query("SELECT count(*) FROM legacy WHERE instant IS NOT NULL")
            .scalar::<i64>()
            .await?,
        Some(3)
    );
    tx.rollback().await
}
