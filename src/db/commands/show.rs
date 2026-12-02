use crate::Result;
use crate::console::{Console, clap};
use crate::container::Inject;
use crate::db::{DatabaseInspection, DatabaseInspectionOptions, DatabaseManager};

use super::output::{bytes, optional};

/// Display information about a database.
#[derive(clap::Parser)]
#[command(name = "db:show")]
pub(super) struct Show {
    /// The database connection to inspect.
    #[arg(long, value_name = "CONNECTION")]
    database: Option<String>,
    /// Print the database information as JSON.
    #[arg(long)]
    json: bool,
    /// Count every table's rows exactly. This can be slow on large databases.
    #[arg(long)]
    counts: bool,
    /// Include views and their exact row counts. This can be slow on large databases.
    #[arg(long)]
    views: bool,
    /// Include user-defined database types where supported.
    #[arg(long)]
    types: bool,
}

#[crate::console::command]
impl Show {
    async fn handle(self, manager: Inject<DatabaseManager>, console: &mut Console) -> Result<()> {
        let connection = match self.database.as_deref() {
            Some(name) => manager.connection(name)?,
            None => manager.default_connection()?,
        };
        let report = connection
            .inspect_database(DatabaseInspectionOptions {
                counts: self.counts,
                views: self.views,
                types: self.types,
            })
            .await?;

        if self.json {
            console.line(serde_json::to_string(&report)?);
        } else {
            display(report, console);
        }
        Ok(())
    }
}

fn display(report: DatabaseInspection, console: &mut Console) {
    let platform = &report.platform;
    console.table(
        ["Database", "Value"],
        [
            ["Driver".to_owned(), format!("{} {}", platform.driver, platform.version)],
            ["Connection".to_owned(), platform.connection.clone()],
            ["Database".to_owned(), platform.database.clone()],
            ["Size".to_owned(), bytes(platform.size, report.support.database_size)],
            [
                "Open connections".to_owned(),
                platform
                    .open_connections
                    .map_or_else(|| "Not supported".to_owned(), |count| count.to_string()),
            ],
            ["Tables".to_owned(), report.tables.len().to_string()],
        ],
    );

    if !report.tables.is_empty() {
        let rows = report.tables.iter().map(|table| {
            [
                table.schema.clone(),
                table.table.clone(),
                bytes(table.size, report.support.table_sizes),
                table.rows.map_or_else(|| "—".to_owned(), |rows| rows.to_string()),
                optional(table.engine.as_deref(), report.support.table_engines),
                optional(table.comment.as_deref(), report.support.table_comments),
            ]
        });
        console.table(["Schema", "Table", "Size", "Rows", "Engine", "Comment"], rows);
    }

    if let Some(views) = report.views {
        if views.is_empty() {
            console.info("No database views found.");
        } else {
            console.table(
                ["Schema", "View", "Rows"],
                views
                    .into_iter()
                    .map(|view| [view.schema, view.view, view.rows.to_string()]),
            );
        }
    }

    if let Some(types) = report.types {
        if !report.support.user_defined_types {
            console.info("User-defined types are not supported by this database.");
        } else if types.is_empty() {
            console.info("No user-defined types found.");
        } else {
            console.table(
                ["Schema", "Type", "Kind"],
                types.into_iter().map(|kind| [kind.schema, kind.name, kind.kind]),
            );
        }
    }
}
