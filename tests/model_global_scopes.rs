use std::sync::{Arc, Mutex};

use futures_util::TryStreamExt;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, Condition, col};
use laravel::model::{BelongsTo, GlobalScope, HasMany, HasOne, create, model, row, update};
use laravel::testing::prelude::*;

tokio::task_local! {
    static TENANT: i64;
}

#[model]
pub struct User {
    pub id: i64,
    pub name: String,
    #[has_many]
    pub projects: HasMany<Project>,
    #[has_one(latest_of_many)]
    pub latest_project: HasOne<Option<Project>>,
}

#[model(global_scope)]
pub struct Project {
    pub id: i64,
    pub tenant_id: i64,
    pub user_id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    #[belongs_to]
    pub user: BelongsTo<User>,
    #[has_many(foreign_key = "parent_id")]
    pub children: HasMany<Project>,
}

impl GlobalScope for Project {
    fn global_scope() -> laravel::Result<Condition> {
        let tenant = TENANT.try_with(|tenant| *tenant);
        Ok(Project::tenant_id.eq(tenant.map_err(|_| laravel::abort_with(403, "No tenant"))?))
    }
}

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .create()
}

/// Taylor's projects are Alpha and its child Beta in tenant 1, and Alpha's child Gamma and Delta
/// in tenant 2. Abigail's only project, Epsilon, is in tenant 2.
async fn create_tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("users", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("projects", |table| {
            table.id();
            table.big_integer("tenant_id");
            table.big_integer("user_id");
            table.big_integer("parent_id").nullable();
            table.string("name");
        })
        .await?;
    User::insert(row!([User { name: "Taylor" }, User { name: "Abigail" }])).await?;
    let project = |tenant_id, user_id, parent_id, name: &str| {
        row!(Project {
            tenant_id,
            user_id,
            parent_id,
            name
        })
    };
    Project::insert([
        project(1, 1, None, "Alpha"),
        project(1, 1, Some(1), "Beta"),
        project(2, 1, Some(1), "Gamma"),
        project(2, 1, None, "Delta"),
        project(2, 2, None, "Epsilon"),
    ])
    .await?;

    Ok(())
}

fn statements() -> Arc<Mutex<Vec<String>>> {
    let statements = Arc::new(Mutex::new(Vec::new()));
    db::listen({
        let statements = Arc::clone(&statements);
        move |query| statements.lock().unwrap().push(query.sql.clone())
    });
    statements
}

fn names(projects: &[Project]) -> Vec<&str> {
    projects.iter().map(|project| project.name.as_str()).collect()
}

async fn all_names() -> laravel::Result<Vec<String>> {
    let projects = Project::query().without_global_scope().order_by(Project::id);
    projects.pluck(Project::name).await
}

macro_rules! assert_forbidden {
    ($($query:expr),* $(,)?) => {
        $(assert!($query.await.is_err_and(|error| error.status() == 403), stringify!($query));)*
    };
}

#[tokio::test]
async fn every_query_of_the_model_applies_its_global_scope() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            TENANT
                .scope(1, async {
                    assert_eq!(names(&Project::query().get().await?), ["Alpha", "Beta"]);
                    assert_eq!(names(&Project::all().await?), ["Alpha", "Beta"]);
                    assert_eq!(Project::query().count().await?, 2);
                    assert!(Project::find(3).await?.is_none());
                    assert_eq!(Project::find_or_fail(3).await.unwrap_err().status(), 404);
                    assert_eq!(names(&Project::find_many([2, 3]).await?), ["Beta"]);
                    assert!(Project::first_where(Project::name.eq("Gamma")).await?.is_none());
                    Ok::<_, laravel::Error>(())
                })
                .await?;

            let gamma = TENANT.scope(2, async { Project::find_or_fail(3).await }).await?;
            assert_eq!(gamma.name, "Gamma");
            assert_eq!(User::all().await?.len(), 2);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn relations_apply_the_related_models_global_scope() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            TENANT
                .scope(1, async {
                    let taylor = User::find_or_fail(1).await?;
                    assert_eq!(names(&taylor.projects().get().await?), ["Alpha", "Beta"]);

                    let users = User::query()
                        .with(User::projects)
                        .with_count(User::projects)
                        .with_exists(User::projects)
                        .order_by(User::id)
                        .get()
                        .await?;
                    assert_eq!(names(&users[0].projects), ["Alpha", "Beta"]);
                    assert_eq!(users[0].projects.count(), 2);
                    assert!(users[1].projects.is_empty());
                    assert!(!users[1].projects.exists());

                    let owners = User::query().has(User::projects).get().await?;
                    assert_eq!(owners.len(), 1);
                    assert_eq!(owners[0].name, "Taylor");
                    Ok::<_, laravel::Error>(())
                })
                .await
        })
        .await
}

#[tokio::test]
async fn a_scoped_self_relation_and_a_join_stay_unambiguous() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            let statements = statements();
            TENANT
                .scope(1, async {
                    let parents = Project::query()
                        .has(Project::children)
                        .with_count(Project::children)
                        .get()
                        .await?;
                    assert_eq!(names(&parents), ["Alpha"]);
                    assert_eq!(parents[0].children.count(), 1);

                    let parent = col("parents.id").eq(Project::parent_id);
                    let children = Project::query().join("projects as parents", parent).get().await?;
                    assert_eq!(names(&children), ["Beta"]);
                    Ok::<_, laravel::Error>(())
                })
                .await?;

            // Each subquery reads the table under an alias, and its scope must name the alias.
            let statements = statements.lock().unwrap();
            assert_eq!(statements[0].matches("`projects`.`tenant_id` = ?").count(), 1);
            assert_eq!(statements[0].matches("`.`tenant_id` = ?").count(), 2);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn without_global_scope_removes_the_scope_from_one_query() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            assert_eq!(all_names().await?, ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"]);

            let taylor = User::find_or_fail(1).await?;
            assert_eq!(taylor.projects().without_global_scope().count().await?, 4);
            let projects = User::projects.query(|projects| projects.without_global_scope());
            let users = User::query().with(projects).order_by(User::id).get().await?;
            assert_eq!(users[0].projects.len(), 4);
            assert_eq!(names(&users[1].projects), ["Epsilon"]);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_failing_global_scope_fails_the_query_and_sends_no_statement() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            let statements = statements();
            let joined = || Project::query().join("users", col("users.id").eq(Project::user_id));
            let users = || User::query().join("projects", col("projects.user_id").eq(User::id));
            assert_forbidden![
                Project::query().get(),
                Project::query().first(),
                Project::find(1),
                Project::query().count(),
                Project::query().exists(),
                Project::query().paginate(2),
                Project::query().order_by(Project::id).chunk(2).try_next(),
                Project::query().pluck(Project::name),
                Project::query().update().name("Lost"),
                Project::query().delete(),
                User::query().has(User::projects).get(),
                // Each of the next four asks the database for the column names of a `*`.
                joined().chunk_by_id(2).try_next(),
                joined().distinct().count(),
                db::union([Project::query(), Project::query()]).count(),
                users().has(User::projects).distinct().count(),
            ];
            assert_eq!(*statements.lock().unwrap(), Vec::<String>::new());

            // The users have no scope, so their query runs before the load of their projects fails.
            assert_eq!(
                User::query().with(User::projects).get().await.unwrap_err().status(),
                403
            );
            assert_eq!(*statements.lock().unwrap(), ["select `users`.* from `users`"]);

            assert_eq!(Project::query().without_global_scope().count().await?, 5);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn the_global_scope_runs_when_the_query_is_created() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            let outside = Project::query();
            assert_eq!(TENANT.scope(1, outside.get()).await.unwrap_err().status(), 403);

            let inside = TENANT.sync_scope(1, Project::query);
            assert_eq!(names(&inside.get().await?), ["Alpha", "Beta"]);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn an_eager_load_without_the_scope_picks_one_of_many_among_every_row() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            let latest = User::latest_project.query(|projects| projects.without_global_scope());
            let users = User::query().with(latest).order_by(User::id).get().await?;
            assert_eq!(users[0].latest_project.as_ref().unwrap().name, "Delta");

            let users = TENANT
                .sync_scope(1, || {
                    let users = User::query().has(User::latest_project);
                    users.with(User::latest_project).with_count(User::latest_project).get()
                })
                .await?;
            assert_eq!(users.len(), 1);
            assert_eq!(users[0].latest_project.as_ref().unwrap().name, "Beta");
            assert_eq!(users[0].latest_project.count(), 1);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_relation_query_that_removes_the_scope_still_picks_one_of_many_inside_it() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            let taylor = User::find_or_fail(1).await?;
            let latest = TENANT.sync_scope(1, || taylor.latest_project().without_global_scope());
            assert_eq!(latest.first().await?.unwrap().name, "Beta");

            let latest = taylor.latest_project().without_global_scope();
            assert_eq!(latest.first().await.unwrap_err().status(), 403);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn query_writes_apply_the_global_scope() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            TENANT
                .scope(1, async {
                    assert!(Project::query().truncate().await.is_err());
                    assert_eq!(Project::query().update().name("Ours").await?, 2);
                    assert_eq!(Project::destroy([1, 3]).await?, 1);

                    let draft = || {
                        create!(Project {
                            tenant_id: 1,
                            user_id: 1,
                            ..
                        })
                    };
                    let gamma = Project::first_or_create(Project::name.eq("Gamma"), draft()).await?;
                    assert_eq!(gamma.id, 6);
                    let delta = Project::update_or_create(Project::name.eq("Delta"), draft()).await?;
                    assert_eq!(delta.id, 7);

                    assert_eq!(Project::query().delete().await?, 3);
                    Ok::<_, laravel::Error>(())
                })
                .await?;

            assert_eq!(all_names().await?, ["Gamma", "Delta", "Epsilon"]);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_models_own_writes_and_reloads_skip_the_global_scope() -> laravel::Result<()> {
    app()
        .scope(async || {
            create_tables().await?;
            let mut zeta = create!(Project {
                tenant_id: 3,
                user_id: 1,
                name: "Zeta"
            })
            .await?;
            assert_eq!(zeta.fresh().await?.unwrap().name, "Zeta");
            update!(zeta { name: "Eta" }).await?;
            zeta.refresh().await?;
            assert_eq!(zeta.name, "Eta");

            let theta = row!(Project {
                id: zeta.id,
                tenant_id: 3,
                user_id: 1,
                name: "Theta"
            });
            Project::upsert([theta], [Project::id], [Project::name]).await?;
            assert_eq!(all_names().await?.last().unwrap(), "Theta");
            zeta.delete().await?;
            assert_eq!(all_names().await?.len(), 5);
            Ok(())
        })
        .await
}
