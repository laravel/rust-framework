use crate::Result;
use crate::console::ConsoleInternals as _;
use crate::console::{Console, clap};
use crate::container::Inject;
use crate::db::{DatabaseManager, TableInspection};

use super::output::{bytes, optional};

/// Display information about a database table.
#[derive(clap::Parser)]
#[command(name = "db:table")]
pub(super) struct Table {
    /// The table to inspect, optionally qualified by its schema.
    table: Option<String>,
    /// The database connection to inspect.
    #[arg(long, value_name = "CONNECTION")]
    database: Option<String>,
    /// Print the table information as JSON.
    #[arg(long)]
    json: bool,
}

#[crate::console::command]
impl Table {
    async fn handle(self, manager: Inject<DatabaseManager>, console: &mut Console) -> Result<()> {
        let connection = match self.database.as_deref() {
            Some(name) => manager.connection(name)?,
            None => manager.default_connection()?,
        };
        let table = match self.table {
            Some(table) => table,
            None if self.json || console.no_interaction || (!console.is_interactive() && !console.is_captured()) => {
                return Err(crate::error::fail(
                    "a table name is required in JSON or non-interactive mode; run `db:show` to list tables",
                ));
            }
            None => {
                let tables = connection.schema().tables().await?;
                if tables.is_empty() {
                    return Err(crate::error::fail("the database has no tables to inspect"));
                }
                let names = tables
                    .into_iter()
                    .map(|table| format!("{}.{}", table.schema, table.name))
                    .collect::<Vec<_>>();
                console
                    .choice("Which table would you like to inspect?", names)
                    .searchable()
                    .await?
            }
        };
        let report = connection.inspect_table(&table).await?;
        if self.json {
            console.line(serde_json::to_string(&report)?);
        } else {
            display(report, console);
        }
        Ok(())
    }
}

fn display(report: TableInspection, console: &mut Console) {
    let table = &report.table;
    console.table(
        ["Table", "Value"],
        [
            ["Name".to_owned(), table.schema_qualified_name.clone()],
            ["Columns".to_owned(), table.columns.to_string()],
            ["Size".to_owned(), bytes(table.size, report.support.table_sizes)],
            [
                "Engine".to_owned(),
                optional(table.engine.as_deref(), report.support.table_engines),
            ],
            [
                "Collation".to_owned(),
                optional(table.collation.as_deref(), report.support.table_collations),
            ],
            [
                "Comment".to_owned(),
                optional(table.comment.as_deref(), report.support.table_comments),
            ],
        ],
    );

    if !report.columns.is_empty() {
        console.table(
            ["Column", "Type", "Nullable", "Default", "Auto increment", "Comment"],
            report.columns.into_iter().map(|column| {
                [
                    column.name,
                    column.type_name,
                    if column.nullable { "yes" } else { "no" }.to_owned(),
                    column.default.unwrap_or_else(|| "—".to_owned()),
                    if column.auto_increment { "yes" } else { "no" }.to_owned(),
                    optional(column.comment.as_deref(), report.support.table_comments),
                ]
            }),
        );
    }

    if !report.indexes.is_empty() {
        console.table(
            ["Index", "Columns", "Unique", "Primary"],
            report.indexes.into_iter().map(|index| {
                [
                    index.name,
                    index.columns.join(", "),
                    if index.unique { "yes" } else { "no" }.to_owned(),
                    if index.primary { "yes" } else { "no" }.to_owned(),
                ]
            }),
        );
    }

    if !report.foreign_keys.is_empty() {
        console.table(
            ["Foreign key", "Columns", "References", "On update", "On delete"],
            report.foreign_keys.into_iter().map(|key| {
                [
                    key.name.unwrap_or_else(|| "—".to_owned()),
                    key.columns.join(", "),
                    format!(
                        "{}.{} ({})",
                        key.foreign_schema,
                        key.foreign_table,
                        key.foreign_columns.join(", ")
                    ),
                    key.on_update,
                    key.on_delete,
                ]
            }),
        );
    }
}
