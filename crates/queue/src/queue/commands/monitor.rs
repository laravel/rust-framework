use crate::console::ConsoleInternals as _;
use crate::queue::QueueManagerInternals as _;

use comfy_table::Cell;
use serde::Serialize;

use crate::Result;
use crate::console::theme::Tone;
use crate::console::{Commands, Console, clap};
use crate::container::Inject;
use crate::queue::events::QueueBusy;
use crate::queue::{QueueManager, QueueSizes};

pub(super) fn register(commands: &mut Commands) {
    commands.add::<Monitor>();
}

/// Monitor the size of queues.
#[derive(clap::Parser)]
#[command(name = "queue:monitor")]
struct Monitor {
    /// The queues to monitor, as `connection:queue` or a queue on the default connection, such as
    /// `redis:emails,default`.
    #[arg(required = true, value_delimiter = ',', value_name = "QUEUES")]
    queues: Vec<String>,
    /// Dispatch `QueueBusy` for each queue with at least this many jobs.
    #[arg(long, default_value_t = 1000, value_name = "COUNT", value_parser = clap::value_parser!(u64).range(1..))]
    max: u64,
    /// Print the sizes as JSON.
    #[arg(long)]
    json: bool,
}

#[crate::console::command]
impl Monitor {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> Result<()> {
        let mut queues = Vec::with_capacity(self.queues.len());
        for argument in &self.queues {
            let (connection, queue) = match argument.split_once(':') {
                Some((connection, queue)) => (Some(connection), queue),
                None => (None, argument.as_str()),
            };
            let (connection, queue) = manager.route(connection, Some(queue).filter(|queue| !queue.is_empty()))?;
            let sizes = manager.sizes(&connection, &queue).await?;
            queues.push((connection, queue, sizes));
        }
        let busy = |sizes: &QueueSizes| sizes.total() >= self.max;

        if self.json {
            let listing: Vec<_> = queues
                .iter()
                .map(|(connection, queue, sizes)| {
                    JsonListing::new(connection, queue, *sizes, sizes.as_ref().is_some_and(busy))
                })
                .collect();
            console.line(serde_json::to_string(&listing)?);
        } else {
            let colors = console.stdout_colors();
            console.listing(
                vec![
                    "Queue",
                    "Jobs",
                    "Pending",
                    "Delayed",
                    "Reserved",
                    "Oldest pending (UTC)",
                    "Status",
                ],
                queues.iter().map(|(connection, queue, sizes)| {
                    let mut row = vec![Cell::new(format!("{connection}:{queue}"))];
                    match sizes {
                        Some(counts) => {
                            let (status, tone) = if busy(counts) {
                                ("busy", Tone::Warning)
                            } else {
                                ("ok", Tone::Success)
                            };
                            row.extend([
                                Cell::new(counts.total()),
                                Cell::new(counts.pending),
                                Cell::new(counts.delayed),
                                Cell::new(counts.reserved),
                                Cell::new(
                                    counts
                                        .oldest_pending
                                        .map_or(String::new(), |at| at.strftime("%Y-%m-%d %H:%M:%S").to_string()),
                                ),
                                Cell::new(status).fg(tone.table(colors)),
                            ]);
                        }
                        None => row.extend(["", "", "", "", "", ""].map(Cell::new)),
                    }
                    row
                }),
            );
        }

        for (connection, queue, sizes) in queues {
            if let Some(counts) = sizes
                && busy(&counts)
            {
                crate::event::dispatch(QueueBusy {
                    connection,
                    queue,
                    size: counts.total(),
                })
                .await?;
            }
        }
        Ok(())
    }
}

/// A queue as `--json` prints it, with the keys and statuses of Laravel Classic's `queue:monitor`.
#[derive(Serialize)]
struct JsonListing<'a> {
    connection: &'a str,
    queue: &'a str,
    size: Option<u64>,
    pending: Option<u64>,
    delayed: Option<u64>,
    reserved: Option<u64>,
    oldest_pending: Option<i64>,
    status: &'static str,
}

impl<'a> JsonListing<'a> {
    fn new(connection: &'a str, queue: &'a str, sizes: Option<QueueSizes>, busy: bool) -> Self {
        Self {
            connection,
            queue,
            size: sizes.map(|sizes| sizes.total()),
            pending: sizes.map(|sizes| sizes.pending),
            delayed: sizes.map(|sizes| sizes.delayed),
            reserved: sizes.map(|sizes| sizes.reserved),
            oldest_pending: sizes.and_then(|sizes| sizes.oldest_pending).map(|at| at.as_second()),
            status: if busy { "ALERT" } else { "OK" },
        }
    }
}
