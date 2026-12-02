//! Serializable database and table inspection reports.

#[cfg(feature = "database-sqlite")]
use std::path::Path;

use serde::Serialize;

use super::identifier::TableName;
use super::schema::{ReferentialAction, Table, TypeKind};
use super::sqlx::AssertSqlSafe;
use super::{AnyConnection, Driver};
use crate::Result;

/// Options controlling work performed by [`AnyConnection::inspect_database`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DatabaseInspectionOptions {
    /// Count every table's rows exactly.
    pub counts: bool,
    /// Include views and their exact row counts.
    pub views: bool,
    /// Include PostgreSQL user-defined types.
    pub types: bool,
}

/// Which optional metadata a database can report.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct InspectionSupport {
    /// Whether the database reports its total size.
    pub database_size: bool,
    /// Whether the database has a server connection count.
    pub open_connections: bool,
    /// Whether tables report their size.
    pub table_sizes: bool,
    /// Whether tables report comments.
    pub table_comments: bool,
    /// Whether tables report storage engines.
    pub table_engines: bool,
    /// Whether tables report collations.
    pub table_collations: bool,
    /// Whether the database reports user-defined types.
    pub user_defined_types: bool,
}

/// Database server and connection metadata.
#[derive(Clone, Debug, Serialize)]
pub struct PlatformInspection {
    /// The configured connection name.
    pub connection: String,
    /// The database driver's human-readable name.
    pub driver: String,
    /// The database server version.
    pub version: String,
    /// The database name without connection credentials.
    pub database: String,
    /// The database size in bytes, when supported.
    pub size: Option<u64>,
    /// The database server's open connection count, when supported.
    pub open_connections: Option<u64>,
}

/// A table in a database inspection report.
#[derive(Clone, Debug, Serialize)]
pub struct InspectedTable {
    /// The table name without its schema.
    pub table: String,
    /// The schema or database containing the table.
    pub schema: String,
    /// The table name prefixed by its schema or database.
    pub schema_qualified_name: String,
    /// The table and its indexes' size in bytes, when supported.
    pub size: Option<u64>,
    /// The exact row count when it was requested.
    pub rows: Option<u64>,
    /// The storage engine, when supported.
    pub engine: Option<String>,
    /// The table collation, when supported.
    pub collation: Option<String>,
    /// The table comment, when supported.
    pub comment: Option<String>,
}

/// A view in a database inspection report.
#[derive(Clone, Debug, Serialize)]
pub struct InspectedView {
    /// The view name without its schema.
    pub view: String,
    /// The schema or database containing the view.
    pub schema: String,
    /// The view name prefixed by its schema or database.
    pub schema_qualified_name: String,
    /// The exact number of rows returned by the view.
    pub rows: u64,
}

/// A user-defined database type.
#[derive(Clone, Debug, Serialize)]
pub struct InspectedType {
    /// The type name.
    pub name: String,
    /// The schema containing the type.
    pub schema: String,
    /// The type kind, such as `enum` or `domain`.
    pub kind: String,
}

/// A complete database overview. Optional collections are absent unless requested.
#[derive(Clone, Debug, Serialize)]
pub struct DatabaseInspection {
    /// Database server and connection metadata.
    pub platform: PlatformInspection,
    /// Optional metadata supported by this driver.
    pub support: InspectionSupport,
    /// The database's tables.
    pub tables: Vec<InspectedTable>,
    /// The database's views when requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub views: Option<Vec<InspectedView>>,
    /// The database's user-defined types when requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub types: Option<Vec<InspectedType>>,
}

/// Summary metadata for one table.
#[derive(Clone, Debug, Serialize)]
pub struct TableSummary {
    /// The schema or database containing the table.
    pub schema: String,
    /// The table name without its schema.
    pub name: String,
    /// The table name prefixed by its schema or database.
    pub schema_qualified_name: String,
    /// The number of columns.
    pub columns: usize,
    /// The table and its indexes' size in bytes, when supported.
    pub size: Option<u64>,
    /// The table comment, when supported.
    pub comment: Option<String>,
    /// The table collation, when supported.
    pub collation: Option<String>,
    /// The storage engine, when supported.
    pub engine: Option<String>,
}

/// A column in a table inspection report.
#[derive(Clone, Debug, Serialize)]
pub struct InspectedColumn {
    /// The column name.
    pub name: String,
    /// The database-native type name.
    pub type_name: String,
    /// Whether the column allows NULL.
    pub nullable: bool,
    /// The database-native default expression.
    pub default: Option<String>,
    /// Whether the database generates values from a sequence.
    pub auto_increment: bool,
    /// The column comment, when supported.
    pub comment: Option<String>,
}

/// An index or primary key in a table inspection report.
#[derive(Clone, Debug, Serialize)]
pub struct InspectedIndex {
    /// The index or constraint name.
    pub name: String,
    /// Indexed columns in order.
    pub columns: Vec<String>,
    /// Whether indexed values must be unique.
    pub unique: bool,
    /// Whether this is the table's primary key.
    pub primary: bool,
}

/// A foreign key in a table inspection report.
#[derive(Clone, Debug, Serialize)]
pub struct InspectedForeignKey {
    /// The constraint name, when the database reports one.
    pub name: Option<String>,
    /// Local columns in order.
    pub columns: Vec<String>,
    /// The referenced table's schema or database.
    pub foreign_schema: String,
    /// The referenced table name.
    pub foreign_table: String,
    /// Referenced columns in the same order as the local columns.
    pub foreign_columns: Vec<String>,
    /// The action taken when the referenced key changes.
    pub on_update: String,
    /// The action taken when the referenced row is deleted.
    pub on_delete: String,
}

/// Detailed metadata about one table.
#[derive(Clone, Debug, Serialize)]
pub struct TableInspection {
    /// Summary metadata about the table.
    pub table: TableSummary,
    /// Optional metadata supported by this driver.
    pub support: InspectionSupport,
    /// The table's columns.
    pub columns: Vec<InspectedColumn>,
    /// The table's indexes and primary key.
    pub indexes: Vec<InspectedIndex>,
    /// The table's foreign keys.
    pub foreign_keys: Vec<InspectedForeignKey>,
}

/// Dispatched by `db:monitor` when a database reaches its configured connection threshold.
#[derive(Clone, Debug, Serialize)]
pub struct DatabaseBusy {
    /// The configured connection name.
    pub connection_name: String,
    /// The observed database-server connection count.
    pub connections: u64,
}

impl AnyConnection {
    /// Inspect this database without returning application row data.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be reached, required metadata cannot be read, or
    /// an exact table or view count fails.
    pub async fn inspect_database(&self, options: DatabaseInspectionOptions) -> Result<DatabaseInspection> {
        self.ensure_existing_sqlite()?;
        let driver = self.driver();
        let support = support(driver);
        let platform = self.inspect_platform().await?;
        let tables = self.schema().tables().await?;
        let mut inspected = Vec::with_capacity(tables.len());
        for table in tables {
            let rows = if options.counts {
                Some(self.count_table(&table).await?)
            } else {
                None
            };
            inspected.push(inspected_table(table, rows));
        }

        let views = if options.views {
            let mut inspected = Vec::new();
            for view in self.schema().views().await? {
                let table = TableName::new(Some(view.schema.clone()), view.name.clone());
                inspected.push(InspectedView {
                    schema_qualified_name: table.to_string(),
                    view: view.name,
                    schema: view.schema,
                    rows: self.count_named_table(&table).await?,
                });
            }
            Some(inspected)
        } else {
            None
        };

        let types = if options.types {
            if support.user_defined_types {
                Some(
                    self.schema()
                        .types()
                        .await?
                        .into_iter()
                        .map(|kind| InspectedType {
                            name: kind.name,
                            schema: kind.schema,
                            kind: type_kind(kind.kind).to_owned(),
                        })
                        .collect(),
                )
            } else {
                Some(Vec::new())
            }
        } else {
            None
        };

        Ok(DatabaseInspection {
            platform,
            support,
            tables: inspected,
            views,
            types,
        })
    }

    /// Inspect one table. An unqualified name must identify exactly one visible table.
    ///
    /// # Errors
    ///
    /// Returns an error when the table is missing or ambiguous, the database cannot be reached, or
    /// its schema metadata cannot be read.
    pub async fn inspect_table(&self, name: &str) -> Result<TableInspection> {
        self.ensure_existing_sqlite()?;
        let tables = self.schema().tables().await?;
        let table = resolve_table(&tables, name)?;
        let qualified = TableName::new(Some(table.schema.clone()), table.name.clone());
        let columns = self
            .schema()
            .columns_for(qualified.clone())
            .await?
            .into_iter()
            .map(|column| InspectedColumn {
                name: column.name,
                type_name: column.type_name,
                nullable: column.nullable,
                default: column.default,
                auto_increment: column.auto_increment,
                comment: column.comment,
            })
            .collect::<Vec<_>>();
        let indexes = self
            .schema()
            .indexes_for(qualified.clone())
            .await?
            .into_iter()
            .map(|index| InspectedIndex {
                name: index.name,
                columns: index.columns,
                unique: index.unique,
                primary: index.primary,
            })
            .collect();
        let foreign_keys = self
            .schema()
            .foreign_keys_for(qualified)
            .await?
            .into_iter()
            .map(|key| InspectedForeignKey {
                name: key.name,
                columns: key.columns,
                foreign_schema: key.foreign_schema,
                foreign_table: key.foreign_table,
                foreign_columns: key.foreign_columns,
                on_update: action(key.on_update).to_owned(),
                on_delete: action(key.on_delete).to_owned(),
            })
            .collect();

        Ok(TableInspection {
            table: TableSummary {
                schema: table.schema.clone(),
                name: table.name.clone(),
                schema_qualified_name: TableName::new(Some(table.schema.clone()), table.name.clone()).to_string(),
                columns: columns.len(),
                size: table.size,
                comment: table.comment.clone(),
                collation: table.collation.clone(),
                engine: table.engine.clone(),
            },
            support: support(self.driver()),
            columns,
            indexes,
            foreign_keys,
        })
    }

    /// Return the database server's current connection count, or `None` for SQLite.
    ///
    /// # Errors
    ///
    /// Returns an error when the server cannot be reached or denies access to connection status.
    pub async fn open_connection_count(&self) -> Result<Option<u64>> {
        match self.driver() {
            Driver::Postgres => self
                .query("select count(*) from pg_stat_activity")
                .use_write_connection()
                .scalar::<i64>()
                .await?
                .map(to_u64)
                .transpose(),
            Driver::MySql | Driver::MariaDb => {
                let row = self
                    .query("show global status like 'Threads_connected'")
                    .use_write_connection()
                    .select_one()
                    .await?
                    .ok_or_else(|| crate::error::fail("database server returned no open connection count"))?;
                let count: String = row.try_get("Value")?;
                let count = count.parse().map_err(|_| {
                    crate::error::fail(format!(
                        "database server returned an invalid open connection count: {count}"
                    ))
                })?;
                Ok(Some(count))
            }
            Driver::Sqlite => Ok(None),
        }
    }

    async fn inspect_platform(&self) -> Result<PlatformInspection> {
        let version = self.server_version().await?;
        let (database, size) = match self.driver() {
            Driver::Postgres => {
                let row = self
                    .query("select current_database() as database, pg_database_size(current_database()) as size")
                    .use_write_connection()
                    .select_one()
                    .await?
                    .expect("a PostgreSQL metadata query returns one row");
                (row.try_get("database")?, row.try_get("size")?)
            }
            Driver::MySql | Driver::MariaDb => {
                let row = self
                    .query(
                        "select database() as `database`, \
                         (select cast(coalesce(sum(data_length + index_length), 0) as signed) \
                          from information_schema.tables where table_schema = database()) as `size`",
                    )
                    .use_write_connection()
                    .select_one()
                    .await?
                    .expect("a MySQL metadata query returns one row");
                (row.try_get("database")?, row.try_get("size")?)
            }
            Driver::Sqlite => {
                let row = self
                    .query(
                        "select 'main' as database, (select page_count from pragma_page_count) * \
                         (select page_size from pragma_page_size) as size",
                    )
                    .use_write_connection()
                    .select_one()
                    .await?
                    .expect("a SQLite metadata query returns one row");
                (row.try_get("database")?, row.try_get("size")?)
            }
        };
        Ok(PlatformInspection {
            connection: self.name().to_owned(),
            driver: self.driver().to_string(),
            version,
            database,
            size: Some(to_u64(size)?),
            open_connections: self.open_connection_count().await?,
        })
    }

    async fn count_table(&self, table: &Table) -> Result<u64> {
        self.count_named_table(&TableName::new(Some(table.schema.clone()), table.name.clone()))
            .await
    }

    async fn count_named_table(&self, table: &TableName) -> Result<u64> {
        let sql = AssertSqlSafe(format!("select count(*) from {}", table.quoted(self.driver())));
        let count = self
            .query(sql)
            .use_write_connection()
            .scalar::<i64>()
            .await?
            .unwrap_or(0);
        to_u64(count)
    }

    fn ensure_existing_sqlite(&self) -> Result<()> {
        if self.driver() != Driver::Sqlite {
            return Ok(());
        }
        #[cfg(feature = "database-sqlite")]
        {
            use super::Backend as _;
            use sqlx::ConnectOptions as _;

            let options = sqlx::Sqlite::options(&self.writer_source(), &self.base_path(), None)?;
            let path = options.get_filename();
            let memory = path == Path::new(":memory:") || options.to_url_lossy().as_str().contains("mode=memory");
            if !memory && !path.exists() {
                return Err(crate::error::fail(format!(
                    "SQLite database `{}` doesn't exist; create it before inspecting it",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

fn support(driver: Driver) -> InspectionSupport {
    InspectionSupport {
        database_size: true,
        open_connections: driver != Driver::Sqlite,
        table_sizes: driver != Driver::Sqlite,
        table_comments: driver != Driver::Sqlite,
        table_engines: matches!(driver, Driver::MySql | Driver::MariaDb),
        table_collations: matches!(driver, Driver::MySql | Driver::MariaDb),
        user_defined_types: driver == Driver::Postgres,
    }
}

fn inspected_table(table: Table, rows: Option<u64>) -> InspectedTable {
    InspectedTable {
        schema_qualified_name: TableName::new(Some(table.schema.clone()), table.name.clone()).to_string(),
        table: table.name,
        schema: table.schema,
        size: table.size,
        rows,
        engine: table.engine,
        collation: table.collation,
        comment: table.comment,
    }
}

fn resolve_table<'a>(tables: &'a [Table], requested: &str) -> Result<&'a Table> {
    if let Some(table) = tables
        .iter()
        .find(|table| format!("{}.{}", table.schema, table.name) == requested)
    {
        return Ok(table);
    }
    let matches: Vec<_> = tables.iter().filter(|table| table.name == requested).collect();
    match matches.as_slice() {
        [table] => Ok(*table),
        [] => Err(crate::error::fail(format!(
            "table `{requested}` doesn't exist; run `db:show` to list available tables"
        ))),
        tables => Err(crate::error::fail(format!(
            "table `{requested}` is ambiguous; use one of: {}",
            tables
                .iter()
                .map(|table| format!("{}.{}", table.schema, table.name))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn action(action: ReferentialAction) -> &'static str {
    match action {
        ReferentialAction::Cascade => "cascade",
        ReferentialAction::Restrict => "restrict",
        ReferentialAction::SetNull => "set null",
        ReferentialAction::SetDefault => "set default",
        ReferentialAction::NoAction => "no action",
    }
}

fn type_kind(kind: TypeKind) -> &'static str {
    match kind {
        TypeKind::Base => "base",
        TypeKind::Composite => "composite",
        TypeKind::Domain => "domain",
        TypeKind::Enum => "enum",
        TypeKind::Range => "range",
        TypeKind::Multirange => "multirange",
    }
}

fn to_u64(value: i64) -> Result<u64> {
    u64::try_from(value)
        .map_err(|_| crate::error::fail(format!("database reported a negative metadata value: {value}")))
}
