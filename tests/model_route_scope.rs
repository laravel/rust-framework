use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, Builder};
use laravel::http::{Middleware, Next, Request, Response};
use laravel::model::{BelongsTo, HasMany, create, model};
use laravel::prelude::*;
use laravel::routing::RouteModel;
use laravel::testing::prelude::*;

#[model]
pub struct Project {
    pub id: i64,
    pub team_id: i64,
    pub name: String,
    #[has_many]
    pub notes: HasMany<Note>,
}

#[model(route_scope = "Self::in_current_team")]
pub struct Note {
    pub id: i64,
    pub project_id: i64,
    pub team_id: i64,
    pub title: String,
    #[belongs_to]
    pub project: BelongsTo<Project>,
}

impl Note {
    async fn in_current_team(query: Builder<Self>) -> laravel::Result<Builder<Self>> {
        let team: i64 = laravel::context::get("team").or_abort(404)?;

        Ok(query.filter(Note::team_id.eq(team)))
    }
}

/// Puts the team named by the `x-team` header in the request's context, as an application's
/// middleware would put the current team there.
struct CurrentTeam;

impl Middleware for CurrentTeam {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if let Some(team) = request.header("x-team") {
            laravel::context::add("team", team.parse::<i64>().unwrap());
        }

        Ok(next.run(request).await)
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
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.middleware(CurrentTeam).group(|route| {
                    route.get("/notes/{note}", |note: Note| async move { note.title });
                    route
                        .get(
                            "/projects/{project}/notes/{note}",
                            |note: Note| async move { note.title },
                        )
                        .scope_bindings();
                    route.get("/lookup/{note}", |request: Request| async move {
                        let note: Note = request.model("note").await?;

                        Ok::<_, laravel::Error>(note.title)
                    });
                });
            });
        })
        .create()
}

async fn seed() -> laravel::Result<()> {
    db::default_connection()?
        .schema()
        .create("projects", |table| {
            table.id();
            table.big_integer("team_id");
            table.string("name");
        })
        .await?;
    db::default_connection()?
        .schema()
        .create("notes", |table| {
            table.id();
            table.big_integer("project_id");
            table.big_integer("team_id");
            table.string("title");
        })
        .await?;

    create!(Project {
        team_id: 1,
        name: "Alpha"
    })
    .await?;
    create!(Note {
        project_id: 1,
        team_id: 1,
        title: "First team's note"
    })
    .await?;
    create!(Note {
        project_id: 1,
        team_id: 2,
        title: "Second team's note"
    })
    .await?;

    Ok(())
}

#[tokio::test]
async fn a_route_finds_only_the_models_its_scope_allows() -> laravel::Result<()> {
    let app = app();
    app.scope(seed).await?;

    app.get("/api/notes/1")
        .header("x-team", "1")
        .await
        .assert_ok()
        .assert_see("First team's note");
    app.get("/api/notes/2").header("x-team", "1").await.assert_not_found();
    app.get("/api/notes/2")
        .header("x-team", "2")
        .await
        .assert_ok()
        .assert_see("Second team's note");

    Ok(())
}

#[tokio::test]
async fn a_scope_can_refuse_a_request_it_has_no_context_for() -> laravel::Result<()> {
    let app = app();
    app.scope(seed).await?;

    app.get("/api/notes/1").await.assert_not_found();

    Ok(())
}

#[tokio::test]
async fn a_scope_applies_with_scoped_bindings_and_request_model() -> laravel::Result<()> {
    let app = app();
    app.scope(seed).await?;

    app.get("/api/projects/1/notes/1")
        .header("x-team", "1")
        .await
        .assert_ok();
    app.get("/api/projects/1/notes/2")
        .header("x-team", "1")
        .await
        .assert_not_found();
    app.get("/api/lookup/1").header("x-team", "1").await.assert_ok();
    app.get("/api/lookup/1").header("x-team", "2").await.assert_not_found();

    Ok(())
}

#[tokio::test]
async fn a_scope_applies_to_finding_by_the_route_key() -> laravel::Result<()> {
    let app = app();
    app.scope(seed).await?;

    app.scope(async || {
        laravel::context::add("team", 1);

        assert!(<Note as RouteModel>::find(1).await?.is_some());
        assert!(<Note as RouteModel>::find(2).await?.is_none());

        Ok::<_, laravel::Error>(())
    })
    .await
}
