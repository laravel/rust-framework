use jiff::Timestamp;
use uuid::Uuid;

use super::{Batch, BatchId, BatchSpec, Created, Ended, Options, Reached};
use crate::db::sqlx::AssertSqlSafe;
use crate::db::{AnyConnection, AnyQuery, AnyRow, AnyTransaction};
use crate::queue::payload::unix_now;
use crate::queue::{JobId, QueueManager};
use crate::{Error, Result};

/// How many jobs' rows one statement inserts or updates, within every database's limit on
/// placeholders.
const CHUNK: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prune {
    Finished,
    Unfinished,
    Cancelled,
}

pub(crate) struct Store {
    connection: AnyConnection,
    table: String,
    jobs_table: String,
}

impl Store {
    pub(crate) fn open(manager: &QueueManager) -> Result<Self> {
        let database = manager.database()?;
        let config = &manager.batches;

        Ok(Self {
            connection: match &config.connection {
                Some(name) => database.connection(name)?,
                None => database.default_connection()?,
            },
            table: config.table.clone(),
            jobs_table: config.jobs_table.clone(),
        })
    }

    fn sql(&self, template: &str) -> AssertSqlSafe<String> {
        AssertSqlSafe(crate::db::template::render(
            self.connection.driver(),
            template,
            &[("batches", &self.table), ("jobs", &self.jobs_table)],
        ))
    }

    fn query(&self, template: &str) -> AnyQuery<'static> {
        self.connection.query(self.sql(template))
    }

    pub(crate) async fn create(&self, batch: &BatchSpec) -> Result<Created> {
        let exists = self
            .query("SELECT 1 FROM {batches} WHERE id = ?")
            .bind(batch.id.to_string())
            .use_write_connection()
            .select_one()
            .await?;
        if exists.is_some() {
            return Ok(Created::Already);
        }

        let members = batch.member_ids();
        let options = serde_json::to_string(&batch.options)
            .map_err(|error| Error::msg(500, format!("the batch couldn't be encoded: {error}")))?;
        let now = unix_now();
        let finished_at = members.is_empty().then_some(now);
        let total = count(members.len());
        self.connection
            .transaction(async |tx| {
                tx.query(self.sql(
                    "INSERT INTO {batches} (id, name, total_jobs, pending_jobs, failed_jobs, options, created_at, \
                     cancelled_at, finished_at) VALUES (?, ?, ?, ?, 0, ?, ?, NULL, ?)",
                ))
                .bind(batch.id.to_string())
                .bind(batch.name.as_deref())
                .bind(total)
                .bind(total)
                .bind(options.as_str())
                .bind(now)
                .bind(finished_at)
                .insert()
                .await?;
                self.insert_members(tx, batch.id, &members).await
            })
            .await?;

        if !members.is_empty() {
            return Ok(Created::Pending);
        }

        Ok(Created::Empty(Box::new(Reached {
            then: true,
            catch: false,
            finally: true,
            cancelled: false,
            options: batch.options.clone(),
        })))
    }

    pub(crate) async fn add(&self, id: BatchId, members: &[Uuid]) -> Result<Options> {
        self.connection
            .transaction(async |tx| {
                let added = count(members.len());
                let updated = tx
                    .query(self.sql(
                        "UPDATE {batches} SET total_jobs = total_jobs + ?, pending_jobs = pending_jobs + ? WHERE id = ?",
                    ))
                    .bind(added)
                    .bind(added)
                    .bind(id.to_string())
                    .update()
                    .await?;
                if updated == 0 {
                    return Err(Error::msg(500, format!("the batch `{id}` doesn't exist")));
                }
                self.insert_members(tx, id, members).await?;

                let options: Option<String> = tx
                    .query(self.sql("SELECT options FROM {batches} WHERE id = ?"))
                    .bind(id.to_string())
                    .scalar()
                    .await?;
                decode_options(options.as_deref().unwrap_or("{}"))
            })
            .await
    }

    async fn insert_members(&self, tx: &mut AnyTransaction<'_>, id: BatchId, members: &[Uuid]) -> Result<()> {
        for chunk in members.chunks(CHUNK) {
            let values = vec!["(?, ?, 'pending')"; chunk.len()].join(", ");
            let mut query = tx.query(self.sql(&format!(
                "INSERT INTO {{jobs}} (batch_id, job_id, status) VALUES {values}"
            )));
            for member in chunk {
                query = query.bind(id.to_string()).bind(member.to_string());
            }
            query.insert().await?;
        }

        Ok(())
    }

    pub(crate) async fn record(
        &self,
        id: BatchId,
        member: Uuid,
        ended: Ended,
        rest: &[Uuid],
        joined: &[Uuid],
    ) -> Result<Option<Reached>> {
        self.connection
            .transaction(async |tx| {
                let batch = id.to_string();
                let member = member.to_string();
                let mut changed = self.set_status(tx, &batch, &member, "pending", ended).await?;
                let retried = ended == Ended::Succeeded
                    && changed == 0
                    && self.set_status(tx, &batch, &member, "failed", ended).await? > 0;
                let (skipped, revived) = match ended {
                    Ended::Failed | Ended::Skipped => (self.move_all(tx, &batch, rest, "pending", "skipped").await?, 0),
                    Ended::Succeeded if retried => (0, self.move_all(tx, &batch, rest, "skipped", "pending").await?),
                    Ended::Succeeded => (0, 0),
                };
                if retried {
                    changed = 1;
                }
                if changed == 0 && skipped == 0 {
                    return Ok(None);
                }
                let joined = if ended == Ended::Succeeded { joined } else { &[] };
                self.insert_members(tx, id, joined).await?;

                let failed_by = match (ended, retried) {
                    (Ended::Failed, _) => count_u64(changed),
                    (Ended::Succeeded, true) => -1,
                    _ => 0,
                };
                let pending_by = match ended {
                    Ended::Failed => 0,
                    Ended::Succeeded | Ended::Skipped => count_u64(changed),
                } + count_u64(skipped)
                    - count_u64(revived)
                    - count(joined.len());
                tx.query(self.sql(
                    "UPDATE {batches} SET total_jobs = total_jobs + ?, pending_jobs = pending_jobs - ?, \
                     failed_jobs = failed_jobs + ? WHERE id = ?",
                ))
                .bind(count(joined.len()))
                .bind(pending_by)
                .bind(failed_by)
                .bind(batch.as_str())
                .update()
                .await?;

                let Some(row) = tx
                    .query(self.sql(
                        "SELECT pending_jobs, failed_jobs, cancelled_at, finished_at, options FROM {batches} WHERE id = ?",
                    ))
                    .bind(batch.as_str())
                    .select_one()
                    .await?
                else {
                    return Ok(None);
                };
                let (pending, failed): (i64, i64) = (row.try_get(0_usize)?, row.try_get(1_usize)?);
                let (was_pending, was_failed) = (pending + pending_by, failed - failed_by);
                let mut cancelled = row.try_get::<Option<i64>>(2_usize)?.is_some();
                let finished = row.try_get::<Option<i64>>(3_usize)?.is_some();
                let options = decode_options(&row.try_get::<String>(4_usize)?)?;
                let now = unix_now();

                let failed_now = ended == Ended::Failed && changed > 0;
                if failed_now && !options.allow_failures && !cancelled {
                    tx.query(self.sql("UPDATE {batches} SET cancelled_at = ? WHERE id = ?"))
                        .bind(now)
                        .bind(batch.as_str())
                        .update()
                        .await?;
                    cancelled = true;
                }
                let finally = was_pending - was_failed > 0 && pending - failed == 0;
                if finally && !finished {
                    tx.query(self.sql("UPDATE {batches} SET finished_at = ? WHERE id = ?"))
                        .bind(now)
                        .bind(batch.as_str())
                        .update()
                        .await?;
                }

                Ok(Some(Reached {
                    then: !cancelled && was_pending > 0 && pending == 0,
                    catch: failed_now && was_failed == 0,
                    finally: finally && !finished,
                    cancelled,
                    options,
                }))
            })
            .await
    }

    async fn move_all(
        &self,
        tx: &mut AnyTransaction<'_>,
        batch: &str,
        members: &[Uuid],
        from: &str,
        to: &str,
    ) -> Result<u64> {
        let mut moved = 0;
        for chunk in members.chunks(CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let mut query = tx
                .query(self.sql(&format!(
                    "UPDATE {{jobs}} SET status = ? WHERE batch_id = ? AND status = ? AND job_id IN ({placeholders})"
                )))
                .bind(to)
                .bind(batch)
                .bind(from);
            for job in chunk {
                query = query.bind(job.to_string());
            }
            moved += query.update().await?;
        }

        Ok(moved)
    }

    async fn set_status(
        &self,
        tx: &mut AnyTransaction<'_>,
        batch: &str,
        member: &str,
        from: &str,
        to: Ended,
    ) -> Result<u64> {
        tx.query(self.sql("UPDATE {jobs} SET status = ? WHERE batch_id = ? AND job_id = ? AND status = ?"))
            .bind(match to {
                Ended::Succeeded => "succeeded",
                Ended::Failed => "failed",
                Ended::Skipped => "skipped",
            })
            .bind(batch)
            .bind(member)
            .bind(from)
            .update()
            .await
    }

    pub(crate) async fn cancel(&self, id: BatchId) -> Result<()> {
        self.query("UPDATE {batches} SET cancelled_at = ? WHERE id = ? AND cancelled_at IS NULL")
            .bind(unix_now())
            .bind(id.to_string())
            .update()
            .await?;

        Ok(())
    }

    pub(crate) async fn failed_jobs(&self, id: BatchId) -> Result<Vec<JobId>> {
        let rows = self
            .query("SELECT job_id FROM {jobs} WHERE batch_id = ? AND status = 'failed' ORDER BY job_id")
            .bind(id.to_string())
            .use_write_connection()
            .select()
            .await?;

        rows.iter()
            .map(|row| {
                let job: String = row.try_get(0_usize)?;
                job.parse().map_err(|error| {
                    Error::msg(500, format!("the batch `{id}` has an invalid job ID `{job}`: {error}"))
                })
            })
            .collect()
    }

    pub(crate) async fn prune(&self, prune: Prune, before: i64) -> Result<u64> {
        let selected = match prune {
            Prune::Finished => "finished_at IS NOT NULL AND finished_at < ?",
            Prune::Unfinished => "finished_at IS NULL AND created_at < ?",
            Prune::Cancelled => "cancelled_at IS NOT NULL AND created_at < ?",
        };
        let mut deleted = 0;
        loop {
            let rows = self
                .query(&format!(
                    "SELECT id FROM {{batches}} WHERE {selected} ORDER BY id LIMIT {CHUNK}"
                ))
                .bind(before)
                .use_write_connection()
                .select()
                .await?;
            let ids = rows
                .iter()
                .map(|row| row.try_get::<String>(0_usize))
                .collect::<Result<Vec<_>, _>>()?;
            if ids.is_empty() {
                return Ok(deleted);
            }

            let placeholders = vec!["?"; ids.len()].join(", ");
            deleted += self
                .connection
                .transaction(async |tx| {
                    let mut deleted = 0;
                    for (table, column) in [("jobs", "batch_id"), ("batches", "id")] {
                        let mut query =
                            tx.query(self.sql(&format!("DELETE FROM {{{table}}} WHERE {column} IN ({placeholders})")));
                        for id in &ids {
                            query = query.bind(id.as_str());
                        }
                        deleted = query.delete().await?;
                    }

                    Ok(deleted)
                })
                .await?;
        }
    }

    pub(crate) async fn find(&self, id: BatchId) -> Result<Option<Batch>> {
        let row = self
            .query(
                "SELECT name, total_jobs, pending_jobs, failed_jobs, created_at, cancelled_at, finished_at \
                 FROM {batches} WHERE id = ?",
            )
            .bind(id.to_string())
            .use_write_connection()
            .select_one()
            .await?;

        row.map(|row| batch(id, &row)).transpose()
    }
}

fn batch(id: BatchId, row: &AnyRow) -> Result<Batch> {
    let unsigned = |index: usize| row.try_get::<i64>(index).map(|value| u64::try_from(value).unwrap_or(0));
    let time = |seconds: i64| {
        Timestamp::from_second(seconds)
            .map_err(|error| Error::msg(500, format!("the batch `{id}` has an invalid time: {error}")))
    };

    Ok(Batch::new(
        id,
        row.try_get(0_usize)?,
        (unsigned(1)?, unsigned(2)?, unsigned(3)?),
        time(row.try_get(4_usize)?)?,
        row.try_get::<Option<i64>>(5_usize)?.map(time).transpose()?,
        row.try_get::<Option<i64>>(6_usize)?.map(time).transpose()?,
    ))
}

fn decode_options(options: &str) -> Result<Options> {
    serde_json::from_str(options)
        .map_err(|error| Error::msg(500, format!("a batch's options couldn't be read: {error}")))
}

fn count(len: usize) -> i64 {
    i64::try_from(len).unwrap_or(i64::MAX)
}

fn count_u64(rows: u64) -> i64 {
    i64::try_from(rows).unwrap_or(i64::MAX)
}
