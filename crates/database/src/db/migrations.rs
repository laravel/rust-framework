//! Migrations, which change the database schema in order and record each change in a `migrations`
//! table.
//!
//! As an application grows, its tables change, and every machine that runs the application needs
//! the same changes in the same order. A migration is a Rust file with a `migrate` function, and
//! the `migrate` command runs the migrations that haven't run yet. Migrations only run forward, so
//! to undo a change, add a new migration. The
//! [migrations guide](https://github.com/laravel/rust-framework/blob/0.x/docs/migrations.md)
//! explains how to write and run them.
//!
//! [`migrations!`](crate::db::migrations!) compiles a directory of migrations into the binary.
//! Each file in the directory looks like this one:
//!
//! ```ignore
//! // database/migrations/2026_10_27_143000_create_posts_table.rs
//! use laravel::db::AnyTransaction;
//!
//! pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
//!     tx.schema()
//!         .create("posts", |table| {
//!             table.id();
//!             table.string("title");
//!             table.timestamps();
//!         })
//!         .await
//! }
//! ```

#[doc(hidden)]
pub mod database;
#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
mod missing_database;
#[doc(hidden)]
#[cfg(not(target_arch = "wasm32"))]
pub mod refresh;
#[doc(hidden)]
pub mod schema_dump;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
use self::missing_database::MissingDatabase;
use super::schema::Blueprint;
use super::sqlx::AssertSqlSafe;
use super::{AnyConnection, AnyTransaction};
use crate::Result;
use crate::error::ErrorInternals as _;

/// The migrations that an application runs, in name order.
///
/// If two migrations have the same name, the application fails to start. Each `migrate` run
/// records its migrations under one batch number, which is one higher than the previous run's.
///
/// `migrate:fresh` drops every table and view, whatever created them, regardless of foreign keys.
/// On PostgreSQL, it drops them in every schema on the search path, along with the functions,
/// procedures, types such as enums, domains, and sequences there. It leaves extensions and the
/// objects they own alone.
///
/// If a PostgreSQL or MySQL database doesn't exist, `migrate` and `migrate:fresh` offer to create
/// it. With `--force`, they create it without asking. With `--no-interaction` and without
/// `--force`, they don't create the database and fail.
///
/// Build a set with [`migrations!`](crate::db::migrations!), then register it with
/// [`ApplicationBuilder::with_migrations`](crate::foundation::ApplicationBuilder::with_migrations),
/// or from a package with [`Registrar::migrations`](crate::container::Registrar::migrations).
#[derive(Clone, Debug, Default)]
pub struct Migrations {
    migrations: Vec<Migration>,
    /// One number for each `migrations!` call, new each time its crate compiles.
    builds: Vec<u64>,
    /// Whether a `migrations!` call was compiled into its crate's own unit tests. Cargo compiles
    /// that crate twice for `cargo test`, with different builds, so those tests get their own test
    /// databases.
    pub(in crate::db) unit_tests: bool,
}

impl Migrations {
    /// Add the migrations of another set, such as a package's migrations.
    ///
    /// ```
    /// use laravel::db::Migrations;
    ///
    /// let mut migrations = Migrations::default();
    /// migrations.add(Migrations::default());
    /// ```
    pub fn add(&mut self, migrations: Self) -> &mut Self {
        self.migrations.extend(migrations.migrations);
        self.builds.extend(migrations.builds);
        self.unit_tests |= migrations.unit_tests;
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn __new(build: u64, unit_tests: bool, migrations: Vec<Migration>) -> Self {
        Self {
            migrations,
            builds: vec![build],
            unit_tests,
        }
    }

    #[doc(hidden)]
    pub fn validate(&self) -> Result<(), String> {
        let mut names = BTreeSet::new();
        let duplicates: BTreeSet<_> = self
            .migrations
            .iter()
            .filter(|migration| !names.insert(migration.name))
            .map(|migration| format!("`{}`", migration.name))
            .collect();
        if duplicates.is_empty() {
            Ok(())
        } else {
            let duplicates: Vec<_> = duplicates.into_iter().collect();
            Err(format!(
                "migrations are registered more than once: {}",
                duplicates.join(", ")
            ))
        }
    }

    #[doc(hidden)]
    pub fn by_name(&self) -> BTreeMap<&'static str, &Migration> {
        self.migrations
            .iter()
            .map(|migration| (migration.name, migration))
            .collect()
    }
}

/// One migration, created by [`migrations!`](crate::db::migrations!).
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Migration {
    name: &'static str,
    step: Step,
}

impl Migration {
    #[doc(hidden)]
    #[must_use]
    pub const fn __new(name: &'static str, step: Step) -> Self {
        Self { name, step }
    }
}

#[doc(hidden)]
pub type StepFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

/// How a migration's `migrate` function runs, which its parameter type decides.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum Step {
    /// A `migrate` function that takes `&mut AnyTransaction<'_>` runs in a transaction, which
    /// also writes the `migrations` row.
    Transaction(for<'a, 'b> fn(&'a mut AnyTransaction<'b>) -> StepFuture<'a>),
    /// A `migrate` function that takes `&AnyConnection` runs without a transaction. The migrator
    /// writes the `migrations` row after the function succeeds.
    Connection(for<'a> fn(&'a AnyConnection) -> StepFuture<'a>),
    /// Builds all schema statements before any of them run.
    Plan(fn(&mut MigrationPlan<'_>) -> Result<()>),
}

/// A migration whose additive schema changes can run as one batch.
#[derive(Debug)]
pub struct MigrationPlan<'a> {
    connection: &'a AnyConnection,
    statements: Vec<String>,
}

impl MigrationPlan<'_> {
    /// Add one trusted SQL statement to the plan, such as a trigger definition.
    pub fn statement(&mut self, sql: &'static str) {
        self.statements.push(sql.to_owned());
    }

    /// Add a table and its indexes using the schema builder.
    ///
    /// # Errors
    ///
    /// Returns an error when the change cannot be compiled before execution.
    pub fn create(&mut self, table: impl Into<String>, define: impl FnOnce(&mut Blueprint)) -> Result<()> {
        self.statements
            .extend(self.connection.schema().create(table, define).to_sql()?);
        Ok(())
    }

    /// Add statically known changes to an existing table using the schema builder.
    ///
    /// # Errors
    ///
    /// Returns an error when the change cannot be compiled before execution, such as a
    /// SQLite table rebuild.
    pub fn alter(&mut self, table: impl Into<String>, define: impl FnOnce(&mut Blueprint)) -> Result<()> {
        self.statements
            .extend(self.connection.schema().alter(table, define).to_sql()?);
        Ok(())
    }
}

/// A row of the `migrations` table.
#[derive(Debug)]
pub struct Ran {
    /// The migration name, without the file extension.
    pub name: String,
    /// The batch in which the migration ran.
    pub batch: i64,
}

/// Runs migrations on one connection and records them in its `migrations` table.
pub struct Migrator<'m> {
    pub connection: AnyConnection,
    pub migrations: &'m Migrations,
}

impl<'m> std::fmt::Debug for Migrator<'m> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Migrator").finish_non_exhaustive()
    }
}

impl<'m> Migrator<'m> {
    /// Run a set of migrations on `connection`.
    #[must_use]
    pub const fn new(connection: AnyConnection, migrations: &'m Migrations) -> Self {
        Self { connection, migrations }
    }

    async fn create_table(&self) -> Result<()> {
        #[cfg(all(feature = "database-d1", target_arch = "wasm32"))]
        if let AnyConnection::D1(connection) = &self.connection {
            use super::Backend as _;
            let database = sqlx_cloudflare_d1::D1::open_direct(&connection.configuration().source)?;
            database.execute_batch([
                super::sqlx::query("CREATE TABLE IF NOT EXISTS migrations (id INTEGER PRIMARY KEY AUTOINCREMENT, migration VARCHAR NOT NULL, batch INTEGER NOT NULL)"),
                super::sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS migrations_migration_unique ON migrations (migration)"),
            ]).await?;
            return Ok(());
        }

        if self.table_exists().await? {
            return Ok(());
        }

        self.connection
            .schema()
            .create("migrations", |table| {
                table.increments("id");
                table.string("migration");
                table.integer("batch");
            })
            .await
    }

    async fn table_exists(&self) -> Result<bool> {
        self.connection.schema().has_table("migrations").await
    }

    /// Return the connection's database if it doesn't exist yet, as on a new machine.
    #[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
    pub async fn missing_database(&self) -> Result<Option<MissingDatabase>> {
        let Err(error) = self.table_exists().await else {
            return Ok(None);
        };
        match MissingDatabase::from_error(&self.connection, &error)? {
            Some(missing) => Ok(Some(missing)),
            None => Err(error),
        }
    }

    /// Whether any migration has run, which a new database's `migrations` table doesn't record yet.
    pub async fn has_run(&self) -> Result<bool> {
        Ok(!self.ran().await?.is_empty())
    }

    /// Load a schema dump, which creates the `migrations` table and records the migrations it
    /// squashed, so drop the table first.
    pub async fn load_schema(&self, dump: &schema_dump::SchemaFile) -> Result<()> {
        if self.table_exists().await? {
            self.connection.schema().drop("migrations").await?;
        }
        schema_dump::load(&self.connection, dump).await.map_err(|error| {
            let path = dump.display_path(&self.connection.base_path());
            error.for_boot(format!("loading the schema dump `{path}` failed"))
        })
    }

    /// Run the pending migrations in one new batch, and return how many migrations ran. Before
    /// each migration runs, `migrate` calls `starting` with its name.
    pub async fn migrate(&self, mut starting: impl FnMut(&str)) -> Result<usize> {
        self.create_table().await?;
        let ran = self.ran().await?;
        let pending = self.pending(&ran);
        let batch = ran.iter().map(|ran| ran.batch).max().unwrap_or(0) + 1;
        let mut applied = 0;
        for migration in &pending {
            starting(migration.name);
            applied += usize::from(self.run(migration, batch).await?);
        }
        Ok(applied)
    }

    /// Record a planned migration that the caller has verified is already reflected in D1.
    ///
    /// Adoption records batch zero and runs no schema statements. Returns whether this invocation
    /// inserted the history row.
    ///
    /// # Errors
    ///
    /// Returns an error if the migration is unknown, is not a plan, or the database rejects the write.
    #[cfg(all(feature = "database-d1", target_arch = "wasm32"))]
    pub async fn adopt(&self, name: &str) -> Result<bool> {
        if !matches!(
            self.migrations.by_name().get(name).map(|migration| migration.step),
            Some(Step::Plan(_))
        ) {
            return Err(crate::error::fail("only a registered migration plan can be adopted"));
        }
        if !matches!(self.connection, AnyConnection::D1(_)) {
            return Err(crate::error::fail("migration adoption is available for D1"));
        }

        self.create_table().await?;
        let inserted = self
            .connection
            .query("INSERT INTO migrations (migration, batch) VALUES (?, 0) ON CONFLICT (migration) DO NOTHING")
            .bind(name)
            .insert()
            .await?;
        Ok(inserted.rows_affected() == 1)
    }

    /// Return the recorded migrations, oldest first. If there is no `migrations` table, no
    /// migration has run.
    pub async fn ran(&self) -> Result<Vec<Ran>> {
        if !self.table_exists().await? {
            return Ok(Vec::new());
        }

        let rows = self
            .connection
            .query("SELECT migration, batch FROM migrations ORDER BY batch, migration")
            .use_write_connection()
            .select()
            .await?;
        rows.iter()
            .map(|row| {
                Ok(Ran {
                    name: row.try_get("migration")?,
                    batch: row.try_get("batch")?,
                })
            })
            .collect()
    }

    /// The registered migrations that haven't run, in name order.
    fn pending(&self, ran: &[Ran]) -> Vec<&'m Migration> {
        let ran: BTreeSet<_> = ran.iter().map(|ran| ran.name.as_str()).collect();
        self.migrations
            .by_name()
            .into_values()
            .filter(|migration| !ran.contains(migration.name))
            .collect()
    }

    /// Run a migration, then record it in `batch`. In a transaction step, both commit together.
    async fn run(&self, migration: &Migration, batch: i64) -> Result<bool> {
        let name = migration.name;
        let run = async {
            #[cfg(all(feature = "database-d1", target_arch = "wasm32"))]
            if matches!(self.connection, AnyConnection::D1(_)) && !matches!(migration.step, Step::Plan(_)) {
                return Err(crate::error::fail("D1 migrations must use a MigrationPlan"));
            }

            match migration.step {
                Step::Plan(build) => {
                    let mut plan = MigrationPlan {
                        connection: &self.connection,
                        statements: Vec::new(),
                    };
                    build(&mut plan)?;
                    return self.run_plan(plan.statements, name, batch).await;
                }
                Step::Transaction(step) => {
                    super::schema::transaction(&self.connection, async |tx| {
                        step(tx).await?;
                        record(tx, name, batch).await
                    })
                    .await?;
                }
                Step::Connection(step) => {
                    step(&self.connection).await?;
                    self.connection
                        .transaction(async |tx| record(tx, name, batch).await)
                        .await?;
                }
            }
            Ok(true)
        };
        run.await
            .map_err(|error| error.for_boot(format!("migration `{name}` failed")))
    }

    async fn run_plan(&self, statements: Vec<String>, name: &str, batch: i64) -> Result<bool> {
        #[cfg(all(feature = "database-d1", target_arch = "wasm32"))]
        if let AnyConnection::D1(connection) = &self.connection {
            use super::{Backend as _, sqlx};
            let database = sqlx_cloudflare_d1::D1::open_direct(&connection.configuration().source)?;
            // Claim the migration before its DDL so concurrent attempts cannot run it twice.
            // D1 rolls back the claim along with the DDL if any statement fails.
            let record = sqlx::query("INSERT INTO migrations (migration, batch) VALUES (?, ?)")
                .bind(name)
                .bind(batch);
            let ddl = statements.into_iter().map(|sql| sqlx::query(AssertSqlSafe(sql)));
            let result = database.execute_batch(std::iter::once(record).chain(ddl)).await;
            return match result {
                Ok(_) => Ok(true),
                Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
                    let already_ran = self
                        .connection
                        .query("SELECT 1 FROM migrations WHERE migration = ?")
                        .bind(name)
                        .select_one()
                        .await?
                        .is_some();
                    if already_ran {
                        Ok(false)
                    } else {
                        Err(sqlx::Error::Database(error).into())
                    }
                }
                Err(error) => Err(error.into()),
            };
        }

        super::schema::transaction(&self.connection, async |tx| {
            for sql in statements {
                tx.query(AssertSqlSafe(sql)).statement().await?;
            }
            record(tx, name, batch).await
        })
        .await?;
        Ok(true)
    }
}

async fn record(tx: &mut AnyTransaction<'_>, name: &str, batch: i64) -> Result<()> {
    crate::db::query!(tx, "INSERT INTO migrations (migration, batch) VALUES ({name}, {batch})")
        .insert()
        .await?;
    Ok(())
}
