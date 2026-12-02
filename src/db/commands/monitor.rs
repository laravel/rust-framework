use crate::Result;
use crate::console::{Console, clap};
use crate::container::Inject;
use crate::db::{DatabaseBusy, DatabaseManager};

/// Monitor database server connection counts.
#[derive(clap::Parser)]
#[command(name = "db:monitor")]
pub(super) struct Monitor {
    /// Comma-separated database connection names. Uses the default when omitted.
    #[arg(long, value_name = "CONNECTIONS")]
    databases: Option<String>,
    /// Dispatch `DatabaseBusy` when this count is reached or exceeded.
    #[arg(long, value_name = "CONNECTIONS")]
    max: Option<u64>,
}

#[crate::console::command]
impl Monitor {
    async fn handle(self, manager: Inject<DatabaseManager>, console: &mut Console) -> Result<()> {
        let names = match self.databases {
            Some(databases) => {
                let names = databases
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                if names.is_empty() {
                    return Err(crate::error::fail(
                        "`--databases` must name at least one database connection",
                    ));
                }
                names
            }
            None => vec![manager.default_connection_name()],
        };

        let mut rows = Vec::with_capacity(names.len());
        for name in names {
            let connection = manager.connection(&name)?;
            let count = connection.open_connection_count().await?;
            let busy = count.is_some_and(|count| self.max.is_some_and(|max| count >= max));
            let status = match (count, busy) {
                (None, _) => "UNSUPPORTED",
                (_, true) => "ALERT",
                _ => "OK",
            };
            rows.push([
                name.clone(),
                count.map_or_else(|| "—".to_owned(), |count| count.to_string()),
                status.to_owned(),
            ]);
            if busy {
                crate::event::dispatch(DatabaseBusy {
                    connection_name: name,
                    connections: count.expect("a busy database has a connection count"),
                })
                .await?;
            }
        }
        console.table(["Database", "Connections", "Status"], rows);
        Ok(())
    }
}
