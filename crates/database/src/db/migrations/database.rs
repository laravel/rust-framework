//! Dropping every table and view in a database, for `migrate:fresh`.

use crate::Result;
#[cfg(any(feature = "database-mysql", feature = "database-sqlite"))]
use crate::db::sqlx;
use crate::db::sqlx::AssertSqlSafe;
use crate::db::{AnyConnection, Driver};

/// Drop every view and table in the connection's database, including those no migration created.
/// Foreign keys between the tables don't stop the drop.
#[doc(hidden)]
pub async fn drop_all(connection: &AnyConnection) -> Result<()> {
    let (views, tables) = objects(connection).await?;
    let mut statements = Vec::new();
    if !views.is_empty() {
        statements.push(format!("DROP VIEW {}", views.join(", ")));
    }
    if !tables.is_empty() {
        statements.push(format!("DROP TABLE {}", tables.join(", ")));
    }
    if statements.is_empty() {
        return Ok(());
    }

    match connection.driver() {
        Driver::Postgres => {
            let sql = statements
                .iter()
                .map(|drop| format!("{drop} CASCADE"))
                .collect::<Vec<_>>()
                .join("; ");
            connection.query(AssertSqlSafe(sql)).unprepared().await?;
        }
        #[cfg(feature = "database-mysql")]
        Driver::MySql | Driver::MariaDb => {
            // Foreign key checks are a session setting, so they're turned off and back on with the
            // drop, on one physical connection.
            let mut native = connection.typed::<sqlx::MySql>()?.acquire().await?;
            let dropped = sqlx::raw_sql(AssertSqlSafe(format!(
                "SET FOREIGN_KEY_CHECKS = 0; {}",
                statements.join("; ")
            )))
            .execute(&mut *native)
            .await;
            let restored = sqlx::raw_sql("SET FOREIGN_KEY_CHECKS = 1").execute(&mut *native).await;
            dropped?;
            restored?;
        }
        #[cfg(feature = "database-sqlite")]
        Driver::Sqlite => {
            // SQLite ignores `PRAGMA foreign_keys` inside a transaction, so this runs on one physical
            // connection outside any, and restores the setting it found. It drops one object per
            // statement...
            let mut native = connection.typed::<sqlx::Sqlite>()?.acquire().await?;
            let enforced: bool = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&mut *native)
                .await?;
            sqlx::raw_sql("PRAGMA foreign_keys = OFF").execute(&mut *native).await?;
            let drops = views
                .iter()
                .map(|view| format!("DROP VIEW {view}"))
                .chain(tables.iter().map(|table| format!("DROP TABLE {table}")));
            let mut dropped = Ok(());
            for statement in drops {
                dropped = sqlx::raw_sql(AssertSqlSafe(statement))
                    .execute(&mut *native)
                    .await
                    .map(drop);
                if dropped.is_err() {
                    break;
                }
            }
            if enforced {
                sqlx::raw_sql("PRAGMA foreign_keys = ON").execute(&mut *native).await?;
            }
            dropped?;
        }
        #[cfg_attr(
            all(feature = "database-mysql", feature = "database-sqlite"),
            expect(unreachable_patterns, reason = "every driver is enabled")
        )]
        _ => unreachable!("a connection's driver is always an enabled one"),
    }

    Ok(())
}

/// The connection's views and tables, as quoted identifiers. On PostgreSQL, those in every schema
/// on the search path, except PostGIS's `spatial_ref_sys` table. On SQLite, a virtual table but not
/// its shadow tables, which SQLite drops with it.
async fn objects(connection: &AnyConnection) -> Result<(Vec<String>, Vec<String>)> {
    let sql = match connection.driver() {
        Driver::Postgres => {
            "SELECT quote_ident(schemaname) || '.' || quote_ident(viewname) AS name, 1 AS is_view FROM pg_views \
             WHERE schemaname = ANY (current_schemas(false)) \
             UNION ALL SELECT quote_ident(schemaname) || '.' || quote_ident(tablename), 0 FROM pg_tables \
             WHERE schemaname = ANY (current_schemas(false)) AND tablename <> 'spatial_ref_sys' ORDER BY name"
        }
        Driver::MySql | Driver::MariaDb => {
            "SELECT CONCAT('`', REPLACE(table_name, '`', '``'), '`') AS name, table_type = 'VIEW' AS is_view \
             FROM information_schema.tables WHERE table_schema = DATABASE() \
             AND table_type IN ('BASE TABLE', 'SYSTEM VERSIONED', 'VIEW') ORDER BY name"
        }
        Driver::Sqlite => {
            "SELECT '\"' || REPLACE(name, '\"', '\"\"') || '\"' AS name, type = 'view' AS is_view \
             FROM pragma_table_list WHERE schema = 'main' AND type IN ('table', 'virtual', 'view') \
             AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name"
        }
    };
    let rows = connection.query(sql).use_write_connection().select().await?;
    let (mut views, mut tables) = (Vec::new(), Vec::new());
    for row in &rows {
        let name: String = row.try_get("name")?;
        if row.try_get::<i64>("is_view")? != 0 {
            views.push(name);
        } else {
            tables.push(name);
        }
    }

    Ok((views, tables))
}
