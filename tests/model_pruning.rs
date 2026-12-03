use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::db::{self, Builder};
use laravel::event::Event;
use laravel::model::{
    Deleted, Hooks, MassPrunable, ModelsPruned, Prunable, PrunableModels, create, model, select_prunable,
};
use laravel::str::{Ulid, Uuid};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

#[model(prunable, soft_deletes, hooks)]
pub struct Expired {
    pub id: i64,
    pub expired: bool,
    pub blocked: bool,
    pub deleted_at: Option<Timestamp>,
}

impl Prunable for Expired {
    fn prunable() -> Builder<Self> {
        Self::query().filter(Self::expired.eq(true))
    }

    async fn pruning(&self) -> laravel::Result<()> {
        laravel::resolve::<Trace>().await?.push(format!("pruning:{}", self.id));
        laravel::abort_if(self.blocked, 409)
    }
}

impl Hooks for Expired {
    async fn deleting(&self) -> laravel::Result<()> {
        laravel::resolve::<Trace>().await?.push(format!("deleting:{}", self.id));
        laravel::abort_if(self.id == 6, 409)
    }
}

#[model(mass_prunable, table = "mass_expired", soft_deletes, hooks)]
pub struct MassExpired {
    pub id: String,
    pub expired: bool,
    pub deleted_at: Option<Timestamp>,
}

impl MassPrunable for MassExpired {
    fn prunable() -> Builder<Self> {
        Self::query().filter(Self::expired.eq(true)).limit(2)
    }
}

impl Hooks for MassExpired {
    async fn deleting(&self) -> laravel::Result<()> {
        panic!("mass pruning must not call model hooks")
    }
}

#[derive(Default)]
struct Trace(Mutex<Vec<String>>, AtomicBool);

impl Trace {
    fn push(&self, value: String) {
        self.0.lock().unwrap().push(value);
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

fn app(connection: ConnectionConfig) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .with_services(|app| {
            app.instance(Trace::default());
            app.discover(env!("CARGO_CRATE_NAME"));
            app.discover(env!("CARGO_CRATE_NAME"));
        })
        .with_events(|events, _| {
            events.listen(|event: Event<Deleted<Expired>>, trace: Inject<Trace>| async move {
                trace.push(format!("deleted:{}", event.model.id));
                laravel::abort_if(event.model.id == 7, 503)
            });
            events.listen(|event: Event<Deleted<MassExpired>>| async move {
                assert!(event.model.id.is_empty(), "mass pruning must not dispatch model events");
            });
            events.listen(|event: Event<ModelsPruned>, trace: Inject<Trace>| async move {
                trace.push(format!("batch:{}", event.count));
                laravel::abort_if(trace.1.load(Ordering::Relaxed), 503)
            });
        })
        .create()
}

async fn tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("expireds", |table| {
            table.id();
            table.boolean("expired");
            table.boolean("blocked");
            table.soft_deletes();
        })
        .await?;
    connection
        .schema()
        .create("mass_expired", |table| {
            table.string("id").primary();
            table.boolean("expired");
            table.soft_deletes();
        })
        .await?;
    Ok::<(), laravel::Error>(())
}

async fn individual_pruning_continues_after_failure_and_force_deletes(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        tables().await?;
        for id in 1..=5 {
            let row = create!(Expired {
                id,
                expired: id != 5,
                blocked: id == 2
            })
            .await?;
            if id == 3 {
                row.delete().await?;
            }
        }
        laravel::resolve::<Trace>().await?.take();
        let report = Expired::prune_all(2).await?;
        assert_eq!((report.pruned, report.failed), (3, 1));
        assert_eq!(Expired::query().with_trashed().pluck(Expired::id).await?, vec![2, 5]);
        assert_eq!(
            laravel::resolve::<Trace>().await?.take(),
            [
                "pruning:1",
                "deleting:1",
                "deleted:1",
                "pruning:2",
                "batch:1",
                "pruning:3",
                "deleting:3",
                "deleted:3",
                "pruning:4",
                "deleting:4",
                "deleted:4",
                "batch:3",
            ]
        );
        Ok::<(), laravel::Error>(())
    })
    .await
}

async fn mass_pruning_batches_string_keys_without_model_events(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        tables().await?;
        for id in ["a", "b", "c", "d", "e"] {
            create!(MassExpired { id, expired: id != "e" }).await?;
        }
        MassExpired::query().filter(MassExpired::id.eq("b")).delete().await?;
        let queries = std::sync::Arc::new(Mutex::new(Vec::new()));
        db::default_connection()?.listen({
            let queries = queries.clone();
            move |query| queries.lock().unwrap().push(query.sql.clone())
        });
        let report = MassExpired::prune_all(3).await?;
        assert_eq!((report.pruned, report.failed), (4, 0));
        let statements = queries.lock().unwrap().clone();
        assert_eq!(statements.len(), 3);
        assert!(
            statements
                .iter()
                .all(|sql| sql.trim_start().to_ascii_lowercase().starts_with("delete"))
        );
        assert_eq!(laravel::resolve::<Trace>().await?.take(), ["batch:2", "batch:4"]);
        assert_eq!(MassExpired::query().with_trashed().pluck(MassExpired::id).await?, ["e"]);
        assert_eq!(MassExpired::prune_all(1).await?.pruned, 0);
        assert!(laravel::resolve::<Trace>().await?.take().is_empty());
        assert!(MassExpired::prune_all(0).await.is_err());
        for id in ["f", "g", "h"] {
            create!(MassExpired { id, expired: true }).await?;
        }
        assert_eq!(StringExpired::prune_all(2).await?.pruned, 3);
        Ok::<(), laravel::Error>(())
    })
    .await
}

async fn command_pretend_selection_and_argument_validation(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        tables().await?;
        create!(Expired {
            expired: true,
            blocked: false
        })
        .await?;
        Ok::<(), laravel::Error>(())
    })
    .await?;
    app.command("model:prune --model Expired --pretend --chunk 1")
        .await
        .assert_successful()
        .assert_error_output_contains("1 rows would be pruned");
    app.command("model:prune --model Expired,Expired --model Expired --pretend")
        .await
        .assert_successful();
    app.scope(async || {
        assert_eq!(Expired::query().count().await?, 1);
        assert!(laravel::resolve::<Trace>().await?.take().is_empty());
        Ok::<(), laravel::Error>(())
    })
    .await?;
    app.command("model:prune --model Unknown").await.assert_exit_code(1);
    app.command("model:prune --chunk 0").await.assert_exit_code(2);
    app.command("model:prune --model Expired --except MassExpired")
        .await
        .assert_exit_code(2);
    app.command("model:prune --model Expired").await.assert_successful();
    app.scope(async || {
        assert_eq!(Expired::query().count().await?, 0);
        create!(Expired {
            expired: true,
            blocked: true
        })
        .await?;
        Ok::<(), laravel::Error>(())
    })
    .await?;
    app.command("model:prune --model Expired")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("0 rows pruned; 1 failed");
    Ok(())
}

crate::support::on_each_database! {
    individual_pruning_continues_after_failure_and_force_deletes => "prune_individual",
    mass_pruning_batches_string_keys_without_model_events => "prune_mass",
    command_pretend_selection_and_argument_validation => "prune_command",
    failures_preserve_progress => "prune_failures",
    batch_event_failure_stops_after_committed_batch => "prune_event_failure",
    batch_boundaries_and_empty_runs => "prune_boundaries",
    joined_policies_count_and_delete_distinct_keys => "prune_joins",
    uuid_ulid_and_retention_cutoff => "prune_typed_keys",
    fatal_mass_delete_keeps_previous_batches => "prune_mass_failure",
}

async fn failures_preserve_progress(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        tables().await?;
        let connection = db::default_connection()?;
        connection
            .schema()
            .create("references", |table| {
                table.id();
                table.foreign_id("expired_id").references("expireds");
            })
            .await?;
        for id in 6..=9 {
            create!(Expired {
                id,
                expired: true,
                blocked: false
            })
            .await?;
        }
        db::table("references").insert([db::values! { expired_id: 8 }]).await?;
        let result = Expired::prune_all(2).await?;
        assert_eq!((result.pruned, result.failed), (2, 3));
        assert_eq!(Expired::query().pluck(Expired::id).await?, [6, 8]);
        assert_eq!(
            laravel::resolve::<Trace>().await?.take(),
            [
                "pruning:6",
                "deleting:6",
                "pruning:7",
                "deleting:7",
                "deleted:7",
                "batch:1",
                "pruning:8",
                "deleting:8",
                "pruning:9",
                "deleting:9",
                "deleted:9",
                "batch:2",
            ]
        );
        Ok(())
    })
    .await
}

async fn batch_event_failure_stops_after_committed_batch(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        tables().await?;
        for id in ["a", "b", "c"] {
            create!(MassExpired { id, expired: true }).await?;
        }
        laravel::resolve::<Trace>().await?.1.store(true, Ordering::Relaxed);
        assert!(MassExpired::prune_all(1).await.is_err());
        assert_eq!(MassExpired::query().pluck(MassExpired::id).await?, ["b", "c"]);
        Ok(())
    })
    .await
}

async fn batch_boundaries_and_empty_runs(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        tables().await?;
        for size in [1, 2, 3, 10] {
            assert_eq!(Expired::prune_all(size).await?.pruned, 0);
            assert!(laravel::resolve::<Trace>().await?.take().is_empty());
            for id in 1..=4 {
                create!(Expired {
                    id,
                    expired: true,
                    blocked: false
                })
                .await?;
            }
            let report = Expired::prune_all(size).await?;
            assert_eq!((report.pruned, report.failed), (4, 0));
            let trace = laravel::resolve::<Trace>().await?.take();
            assert_eq!(
                trace.iter().filter(|e| e.starts_with("batch:")).count(),
                4_usize.div_ceil(size)
            );
        }
        Ok(())
    })
    .await
}

#[model(prunable, table = "expireds")]
pub struct JoinedExpired {
    pub id: i64,
    pub expired: bool,
}
impl Prunable for JoinedExpired {
    fn prunable() -> Builder<Self> {
        Self::query()
            .filter(Self::expired.eq(true))
            .join("matches", db::col("matches.owner").eq(Self::id))
            .order_by(Self::id.desc())
            .limit(2)
    }
}

#[model(mass_prunable, table = "expireds")]
pub struct MassJoinedExpired {
    pub id: i64,
    pub expired: bool,
}
impl MassPrunable for MassJoinedExpired {
    fn prunable() -> Builder<Self> {
        Self::query()
            .filter(Self::expired.eq(true))
            .join("matches", db::col("matches.owner").eq(Self::id))
            .order_by(Self::id.desc())
            .limit(2)
    }
}

async fn joined_policies_count_and_delete_distinct_keys(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        tables().await?;
        db::default_connection()?
            .schema()
            .create("matches", |table| {
                table.big_integer("owner");
            })
            .await?;
        for id in 1..=4 {
            create!(Expired {
                id,
                expired: id < 4,
                blocked: false
            })
            .await?;
            db::table("matches")
                .insert([db::values! { owner: id }, db::values! { owner: id }])
                .await?;
        }
        let registry = laravel::resolve::<PrunableModels>().await?;
        let selected = select_prunable(&registry, &["JoinedExpired".into()], &[])?;
        assert_eq!((selected[0].count)().await?, 3);
        assert_eq!(JoinedExpired::prune_all(2).await?.pruned, 3);
        for id in 1..=3 {
            create!(Expired {
                id,
                expired: true,
                blocked: false
            })
            .await?;
        }
        assert_eq!(MassJoinedExpired::prune_all(2).await?.pruned, 3);
        assert_eq!(Expired::query().pluck(Expired::id).await?, [4]);
        Ok(())
    })
    .await
}

#[model(prunable, table = "uuid_expired")]
pub struct UuidExpired {
    pub id: Uuid,
    pub expires_at: Timestamp,
}
impl Prunable for UuidExpired {
    fn prunable() -> Builder<Self> {
        Self::query().filter(Self::expires_at.lt(laravel::now().timestamp()))
    }
}
#[model(prunable, table = "ulid_expired")]
pub struct UlidExpired {
    pub id: Ulid,
}
impl Prunable for UlidExpired {
    fn prunable() -> Builder<Self> {
        Self::query()
    }
}

async fn uuid_ulid_and_retention_cutoff(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        let connection = db::default_connection()?;
        connection
            .schema()
            .create("uuid_expired", |table| {
                table.uuid("id").primary();
                table.timestamp("expires_at");
            })
            .await?;
        connection
            .schema()
            .create("ulid_expired", |table| {
                table.ulid("id").primary();
            })
            .await?;
        let past: Timestamp = "2000-01-01T00:00:00Z".parse()?;
        let future: Timestamp = "2100-01-01T00:00:00Z".parse()?;
        for _ in 0..3 {
            create!(UuidExpired { expires_at: past }).await?;
            create!(UlidExpired {}).await?;
        }
        create!(UuidExpired { expires_at: future }).await?;
        assert_eq!(UuidExpired::prune_all(2).await?.pruned, 3);
        assert_eq!(UlidExpired::prune_all(2).await?.pruned, 3);
        assert_eq!(UuidExpired::query().count().await?, 1);
        Ok(())
    })
    .await
}

async fn fatal_mass_delete_keeps_previous_batches(app: Application) -> laravel::Result<()> {
    app.scope(async || {
        tables().await?;
        db::default_connection()?
            .schema()
            .create("mass_refs", |table| {
                table.string("owner");
                table.foreign(["owner"]).references("mass_expired", ["id"]);
            })
            .await?;
        for id in ["a", "b", "c"] {
            create!(MassExpired { id, expired: true }).await?;
        }
        db::table("mass_refs").insert([db::values! { owner: "b" }]).await?;
        assert!(MassExpired::prune_all(1).await.is_err());
        assert_eq!(MassExpired::query().pluck(MassExpired::id).await?, ["b", "c"]);
        assert_eq!(laravel::resolve::<Trace>().await?.take(), ["batch:1"]);
        Ok(())
    })
    .await
}

mod first {
    use super::*;
    #[model(prunable, table = "expireds")]
    pub struct Duplicate {
        pub id: i64,
    }
    impl Prunable for Duplicate {
        fn prunable() -> Builder<Self> {
            Self::query()
        }
    }
}
mod second {
    use super::*;
    #[model(prunable, table = "expireds")]
    pub struct Duplicate {
        pub id: i64,
    }
    impl Prunable for Duplicate {
        fn prunable() -> Builder<Self> {
            Self::query()
        }
    }
}

#[tokio::test]
async fn discovery_is_isolated_and_selectors_are_validated_before_database_access() -> laravel::Result<()> {
    let mut registry = PrunableModels::default();
    assert!(select_prunable(&registry, &[], &[])?.is_empty());
    registry
        .discover(env!("CARGO_CRATE_NAME"))
        .discover(env!("CARGO_CRATE_NAME"));
    let all = select_prunable(&registry, &[], &[])?;
    assert!(all.windows(2).all(|pair| (pair[0].path)() < (pair[1].path)()));
    let path = std::any::type_name::<first::Duplicate>().to_owned();
    assert_eq!(select_prunable(&registry, &[path.clone(), path.clone()], &[])?.len(), 1);
    assert_eq!(select_prunable(&registry, &[], &[path])?.len(), all.len() - 1);
    assert!(
        select_prunable(&registry, &["Duplicate".into()], &[])
            .unwrap_err()
            .to_string()
            .contains("ambiguous")
    );
    assert!(select_prunable(&registry, &[], &["Unknown".into()]).is_err());
    assert!(select_prunable(&PrunableModels::default(), &[], &[])?.is_empty());
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create();
    app.command("model:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("No prunable models");
    app.command("model:prune --model Expired").await.assert_exit_code(1);
    let discovered = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(|app| {
            app.discover(env!("CARGO_CRATE_NAME"));
        })
        .create();
    discovered
        .command("model:prune --model Expired,Unknown")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("unknown prunable model");
    discovered
        .command("model:prune --model Duplicate")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("ambiguous prunable model");
    let excluded = all.iter().map(|model| (model.path)()).collect::<Vec<_>>().join(",");
    discovered
        .command(&format!("model:prune --except {excluded}"))
        .await
        .assert_successful();
    Ok(())
}

#[model(table = "expireds")]
pub struct InvalidPolicy {
    pub id: i64,
}

#[model(table = "mass_expired")]
pub struct StringExpired {
    pub id: String,
}
impl Prunable for StringExpired {
    fn prunable() -> Builder<Self> {
        Self::query().filter(db::col("expired").eq(true))
    }
}

#[model(table = "expireds")]
pub struct InvalidGroup {
    pub id: i64,
}
impl Prunable for InvalidGroup {
    fn prunable() -> Builder<Self> {
        Self::query().group_by([Self::id])
    }
}
#[model(table = "expireds")]
pub struct InvalidHaving {
    pub id: i64,
}
impl Prunable for InvalidHaving {
    fn prunable() -> Builder<Self> {
        Self::query().having(Self::id.expr().count().gt(0))
    }
}
#[model(table = "expireds")]
pub struct InvalidUnion {
    pub id: i64,
}
impl Prunable for InvalidUnion {
    fn prunable() -> Builder<Self> {
        db::union([Self::query(), Self::query()])
    }
}
impl Prunable for InvalidPolicy {
    fn prunable() -> Builder<Self> {
        Self::query().offset(1)
    }
}

#[tokio::test]
async fn incompatible_policy_is_rejected_without_opening_a_connection() -> laravel::Result<()> {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
        .scope(async || {
            let error = InvalidPolicy::prune_all(1).await.unwrap_err();
            assert!(error.to_string().contains("offsets"));
            assert!(
                InvalidGroup::prune_all(1)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("grouping")
            );
            assert!(
                InvalidHaving::prune_all(1)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("having")
            );
            assert!(
                InvalidUnion::prune_all(1)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("unions")
            );
            assert!(
                InvalidPolicy::prune_all(0)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("greater than zero")
            );
            Ok(())
        })
        .await
}

#[model(prunable, table = "retained", connection = "retention")]
pub struct NamedExpired {
    pub id: i64,
}
impl Prunable for NamedExpired {
    fn prunable() -> Builder<Self> {
        Self::query()
    }
}
#[model(mass_prunable, table = "retained")]
pub struct PolicyConnection {
    pub id: i64,
}
impl MassPrunable for PolicyConnection {
    fn prunable() -> Builder<Self> {
        Self::query().connection("retention")
    }
}

#[tokio::test]
async fn named_models_and_policy_connections_read_from_the_writer() -> laravel::Result<()> {
    use laravel::config::database::Endpoint;
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            // The reader has no table. Every pruning read must use the writer.
            connection.read = Some(Endpoint::new("sqlite::memory:"));
            connection.sticky = false;
            config.database.default = "missing_default".into();
            config.database.add_connection("retention", connection);
        })
        .create();
    app.scope(async || {
        let connection = db::connection("retention")?;
        connection
            .schema()
            .create("retained", |table| {
                table.id();
            })
            .await?;
        create!(NamedExpired { id: 1 }).await?;
        assert_eq!(NamedExpired::prune_all(1).await?.pruned, 1);
        create!(NamedExpired { id: 2 }).await?;
        assert_eq!(PolicyConnection::prune_all(1).await?.pruned, 1);
        Ok(())
    })
    .await
}
