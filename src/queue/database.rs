use std::sync::Arc;
use std::time::Duration;

use super::payload::unix_now;
use super::{Driver, JobId, LEASE, QueueSizes, Reservation, ReservedJob};
use crate::config::queue::{DatabaseFailedJobs, DatabaseQueue};
use crate::db::{AnyConnection, AnyQuery, AnyRow, DatabaseManager};
use crate::error::Result;

const LEASE_SECONDS: i64 = LEASE.as_secs().cast_signed();

/// How many jobs one `INSERT` adds at most, which keeps its bound values under every database's limit.
const BULK_ROWS: usize = 500;

const CANDIDATES: i64 = 5;

pub(crate) struct Jobs {
    database: Arc<DatabaseManager>,
    connection: Option<String>,
    table: String,
}

impl Jobs {
    pub(crate) fn new(database: Arc<DatabaseManager>, config: &DatabaseQueue) -> Self {
        Self {
            database,
            connection: config.connection.clone(),
            table: config.table.clone(),
        }
    }

    fn connection(&self) -> Result<AnyConnection> {
        connection(&self.database, self.connection.as_deref())
    }
}

impl Driver for Jobs {
    type Job = Reserved;

    async fn push(&self, queue: &str, payload: String, delay: Duration) -> Result<()> {
        let now = unix_now();

        Table::new(self.connection()?, &self.table)
            .query(
                "INSERT INTO {table} ({queue}, {payload}, {attempts}, {reserved_at}, {available_at}, {created_at}) \
                 VALUES (?, ?, 0, NULL, ?, ?)",
            )
            .bind(queue)
            .bind(payload)
            .bind(now.saturating_add(seconds(delay)))
            .bind(now)
            .insert()
            .await?;

        Ok(())
    }

    async fn reserve(&self, queues: &[String]) -> Result<Option<Reserved>> {
        let table = Table::new(self.connection()?, &self.table);
        for queue in queues {
            if let Some(job) = table.reserve(queue).await? {
                return Ok(Some(job));
            }
        }

        Ok(None)
    }

    async fn clear(&self, queue: &str) -> Result<u64> {
        Table::new(self.connection()?, &self.table)
            .query("DELETE FROM {table} WHERE {queue} = ?")
            .bind(queue)
            .delete()
            .await
    }

    async fn bulk(&self, queue: &str, payloads: Vec<String>) -> Result<()> {
        let table = Table::new(self.connection()?, &self.table);
        let now = unix_now();
        let mut payloads = payloads.into_iter().peekable();
        while payloads.peek().is_some() {
            let rows: Vec<_> = payloads.by_ref().take(BULK_ROWS).collect();
            let values = vec!["(?, ?, 0, NULL, ?, ?)"; rows.len()].join(", ");
            let mut insert = table.query(&format!(
                "INSERT INTO {{table}} ({{queue}}, {{payload}}, {{attempts}}, {{reserved_at}}, {{available_at}}, {{created_at}}) \
                 VALUES {values}"
            ));
            for payload in rows {
                insert = insert.bind(queue).bind(payload).bind(now).bind(now);
            }
            insert.insert().await?;
        }

        Ok(())
    }

    async fn sizes(&self, queue: &str) -> Result<Option<QueueSizes>> {
        let table = Table::new(self.connection()?, &self.table);
        let now = unix_now();
        let lapsed = now - LEASE_SECONDS;
        let counts = table
            .query(
                "SELECT \
                 COUNT(CASE WHEN ({reserved_at} IS NULL AND {available_at} <= ?) OR {reserved_at} <= ? THEN 1 END), \
                 COUNT(CASE WHEN {reserved_at} IS NULL AND {available_at} > ? THEN 1 END), \
                 COUNT(CASE WHEN {reserved_at} > ? THEN 1 END) \
                 FROM {table} WHERE {queue} = ?",
            )
            .bind(now)
            .bind(lapsed)
            .bind(now)
            .bind(lapsed)
            .bind(queue)
            .use_write_connection()
            .select()
            .await?;
        let Some(counts) = counts.first() else {
            return Ok(Some(QueueSizes::default()));
        };
        let oldest = table
            .query(
                "SELECT {created_at} FROM {table} \
                 WHERE {queue} = ? AND (({reserved_at} IS NULL AND {available_at} <= ?) OR {reserved_at} <= ?) \
                 ORDER BY {id} LIMIT 1",
            )
            .bind(queue)
            .bind(now)
            .bind(lapsed)
            .use_write_connection()
            .scalar::<i64>()
            .await?;

        Ok(Some(QueueSizes {
            pending: int(counts, 0)?.cast_unsigned(),
            delayed: int(counts, 1)?.cast_unsigned(),
            reserved: int(counts, 2)?.cast_unsigned(),
            oldest_pending: oldest.and_then(|seconds| jiff::Timestamp::from_second(seconds).ok()),
            approximate: false,
        }))
    }
}

#[derive(Clone)]
struct Table {
    connection: AnyConnection,
    table: Arc<str>,
}

impl Table {
    fn new(connection: AnyConnection, table: &str) -> Self {
        Self {
            connection,
            table: table.into(),
        }
    }

    fn query(&self, template: &str) -> AnyQuery<'static> {
        crate::db::template::prepare(
            &self.connection,
            template,
            &[
                ("table", &*self.table),
                ("id", "id"),
                ("queue", "queue"),
                ("payload", "payload"),
                ("attempts", "attempts"),
                ("reserved_at", "reserved_at"),
                ("available_at", "available_at"),
                ("created_at", "created_at"),
            ],
        )
    }

    async fn reserve(&self, queue: &str) -> Result<Option<Reserved>> {
        loop {
            let now = unix_now();
            let candidates = self
                .query(
                    "SELECT {id}, {attempts} FROM {table} \
                     WHERE {queue} = ? AND (({reserved_at} IS NULL AND {available_at} <= ?) OR {reserved_at} <= ?) \
                     ORDER BY {id} LIMIT ?",
                )
                .bind(queue)
                .bind(now)
                .bind(now - LEASE_SECONDS)
                .bind(CANDIDATES)
                .use_write_connection()
                .select()
                .await?;
            if candidates.is_empty() {
                return Ok(None);
            }

            for candidate in &candidates {
                let (id, attempts) = (int(candidate, 0)?, int(candidate, 1)?);
                if let Some(reserved) = self.claim(id, attempts, now).await? {
                    return Ok(Some(reserved));
                }
            }
        }
    }

    async fn claim(&self, id: i64, attempts: i64, now: i64) -> Result<Option<Reserved>> {
        let claimed = self
            .query(
                "UPDATE {table} SET {attempts} = {attempts} + 1, {reserved_at} = ? \
                 WHERE {id} = ? AND {attempts} = ? \
                 AND (({reserved_at} IS NULL AND {available_at} <= ?) OR {reserved_at} <= ?)",
            )
            .bind(now)
            .bind(id)
            .bind(attempts)
            .bind(now)
            .bind(now - LEASE_SECONDS)
            .update()
            .await?;
        if claimed == 0 {
            return Ok(None);
        }

        let row = self
            .query("SELECT {queue}, {payload} FROM {table} WHERE {id} = ? AND {attempts} = ?")
            .bind(id)
            .bind(attempts + 1)
            .use_write_connection()
            .select_one()
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };

        Ok(Some(Reserved {
            table: self.clone(),
            id,
            queue: row.try_get(0_usize)?,
            payload: row.try_get(1_usize)?,
            attempts: count(attempts + 1),
        }))
    }
}

pub(crate) struct Reserved {
    table: Table,
    id: i64,
    queue: String,
    payload: String,
    attempts: u32,
}

impl ReservedJob for Reserved {
    fn queue(&self) -> &str {
        &self.queue
    }

    fn payload(&self) -> &str {
        &self.payload
    }

    fn attempts(&self) -> u32 {
        self.attempts
    }

    async fn renew(&self) -> Result<Reservation> {
        let renewed = self
            .table
            .query(
                "UPDATE {table} SET {reserved_at} = ? \
                 WHERE {id} = ? AND {attempts} = ? AND {reserved_at} IS NOT NULL",
            )
            .bind(unix_now())
            .bind(self.id)
            .bind(i64::from(self.attempts))
            .update()
            .await?;

        Ok(Reservation::held_if(renewed > 0))
    }

    async fn delete(&self) -> Result<Reservation> {
        let deleted = self
            .table
            .query("DELETE FROM {table} WHERE {id} = ? AND {attempts} = ?")
            .bind(self.id)
            .bind(i64::from(self.attempts))
            .delete()
            .await?;

        Ok(Reservation::held_if(deleted > 0))
    }

    async fn release(&self, delay: Duration) -> Result<Reservation> {
        let released = self
            .table
            .query(
                "UPDATE {table} SET {reserved_at} = NULL, {available_at} = ? \
                 WHERE {id} = ? AND {attempts} = ?",
            )
            .bind(unix_now().saturating_add(seconds(delay)))
            .bind(self.id)
            .bind(i64::from(self.attempts))
            .update()
            .await?;

        Ok(Reservation::held_if(released > 0))
    }
}

#[derive(Debug)]
pub(crate) struct FailedJob {
    pub(crate) id: JobId,
    pub(crate) connection: String,
    pub(crate) queue: String,
    pub(crate) payload: String,
    pub(crate) error: String,
    pub(crate) failed_at: i64,
}

pub(crate) struct Failed {
    connection: AnyConnection,
    table: String,
}

impl Failed {
    pub(crate) fn new(database: &DatabaseManager, config: &DatabaseFailedJobs) -> Result<Self> {
        Ok(Self {
            connection: connection(database, config.connection.as_deref())?,
            table: config.table.clone(),
        })
    }

    fn query(&self, template: &str) -> AnyQuery<'static> {
        crate::db::template::prepare(
            &self.connection,
            template,
            &[
                ("table", &*self.table),
                ("id", "id"),
                ("job_id", "job_id"),
                ("connection", "connection"),
                ("queue", "queue"),
                ("payload", "payload"),
                ("error", "error"),
                ("failed_at", "failed_at"),
            ],
        )
    }

    const COLUMNS: &str = "{job_id}, {connection}, {queue}, {payload}, {error}, {failed_at}";

    pub(crate) async fn record(&self, job: &FailedJob) -> Result<()> {
        self.forget(job.id).await?;
        self.query(&format!(
            "INSERT INTO {{table}} ({}) VALUES (?, ?, ?, ?, ?, ?)",
            Self::COLUMNS
        ))
        .bind(job.id.to_string())
        .bind(job.connection.as_str())
        .bind(job.queue.as_str())
        .bind(job.payload.as_str())
        .bind(job.error.as_str())
        .bind(job.failed_at)
        .insert()
        .await?;

        Ok(())
    }

    pub(crate) async fn all(&self) -> Result<Vec<FailedJob>> {
        let rows = self
            .query(&format!("SELECT {} FROM {{table}} ORDER BY {{id}} DESC", Self::COLUMNS))
            .select()
            .await?;

        rows.iter().map(failed_job).collect()
    }

    pub(crate) async fn find(&self, id: JobId) -> Result<Option<FailedJob>> {
        let row = self
            .query(&format!("SELECT {} FROM {{table}} WHERE {{job_id}} = ?", Self::COLUMNS))
            .bind(id.to_string())
            .use_write_connection()
            .select_one()
            .await?;

        row.as_ref().map(failed_job).transpose()
    }

    pub(crate) async fn forget(&self, id: JobId) -> Result<bool> {
        let deleted = self
            .query("DELETE FROM {table} WHERE {job_id} = ?")
            .bind(id.to_string())
            .delete()
            .await?;

        Ok(deleted > 0)
    }

    pub(crate) async fn flush(&self, before: Option<i64>) -> Result<u64> {
        match before {
            Some(before) => {
                self.query("DELETE FROM {table} WHERE {failed_at} < ?")
                    .bind(before)
                    .delete()
                    .await
            }
            None => self.query("DELETE FROM {table}").delete().await,
        }
    }
}

fn failed_job(row: &AnyRow) -> Result<FailedJob> {
    let id: String = row.try_get(0_usize)?;

    Ok(FailedJob {
        id: id
            .parse()
            .map_err(|error| crate::Error::msg(500, format!("the failed job ID `{id}` isn't a job ID: {error}")))?,
        connection: row.try_get(1_usize)?,
        queue: row.try_get(2_usize)?,
        payload: row.try_get(3_usize)?,
        error: row.try_get(4_usize)?,
        failed_at: int(row, 5)?,
    })
}

fn connection(database: &DatabaseManager, name: Option<&str>) -> Result<AnyConnection> {
    name.map_or_else(|| database.default_connection(), |name| database.connection(name))
}

pub(super) fn is_valid_table(table: &str) -> bool {
    crate::db::template::is_identifier_path(table)
}

fn int(row: &AnyRow, index: usize) -> Result<i64> {
    row.try_get::<i64>(index)
}

fn count(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

fn seconds(delay: Duration) -> i64 {
    let seconds = delay.as_secs().saturating_add(u64::from(delay.subsec_nanos() > 0));

    i64::try_from(seconds).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_round_partial_seconds_up() {
        assert_eq!(seconds(Duration::ZERO), 0);
        assert_eq!(seconds(Duration::from_millis(1)), 1);
        assert_eq!(seconds(Duration::from_secs(90)), 90);
        assert_eq!(seconds(Duration::from_millis(90_500)), 91);
    }

    #[cfg(feature = "database-sqlite")]
    #[tokio::test]
    async fn a_renewal_landing_after_a_release_leaves_the_job_released() {
        use crate::config::database::{ConnectionConfig, Database};

        let directory = std::env::temp_dir().join(format!("omega-queue-renew-{}", JobId::generate().unwrap()));
        std::fs::create_dir_all(&directory).unwrap();
        let mut config = Database {
            default: "sqlite".into(),
            ..Database::default()
        };
        let url = format!("sqlite://{}?mode=rwc", directory.join("queue.sqlite").display());
        config.add_connection("sqlite", ConnectionConfig::new(url));
        let database = Arc::new(DatabaseManager::new(&config, &directory));
        database
            .default_connection()
            .unwrap()
            .query(
                "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue VARCHAR(255) NOT NULL, \
                 payload TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, reserved_at BIGINT, \
                 available_at BIGINT NOT NULL, created_at BIGINT NOT NULL)",
            )
            .statement()
            .await
            .unwrap();
        let jobs = Jobs::new(database, &DatabaseQueue::new());
        let queues = ["default".to_owned()];

        jobs.push("default", "{}".into(), Duration::ZERO).await.unwrap();
        let reserved = jobs.reserve(&queues).await.unwrap().unwrap();
        assert_eq!(
            reserved.release(Duration::from_secs(600)).await.unwrap(),
            Reservation::Held
        );

        assert_eq!(
            reserved.renew().await.unwrap(),
            Reservation::Lost,
            "a released job has no reservation to renew"
        );
        let sizes = jobs.sizes("default").await.unwrap().unwrap();
        assert_eq!((sizes.reserved, sizes.delayed), (0, 1), "{sizes:?}");

        std::fs::remove_dir_all(directory).unwrap();
    }
}
