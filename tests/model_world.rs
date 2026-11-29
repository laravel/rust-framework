use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::model::{
    BelongsTo, BelongsToMany, Faker, HasMany, IntoCreate, create, factory, join_row, joined, model, world,
};
use laravel::testing::prelude::*;

#[model]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub verified: bool,
}

#[model]
pub struct Team {
    pub id: i64,
    pub owner_id: i64,
    pub name: String,
    #[belongs_to]
    pub owner: BelongsTo<User>,
    #[belongs_to_many]
    pub members: BelongsToMany<User, Membership>,
    #[has_many]
    pub projects: HasMany<Project>,
}

#[join_row(table = "team_user")]
pub struct Membership {
    pub role: String,
}

#[model]
pub struct Project {
    pub id: i64,
    pub team_id: i64,
    pub name: String,
    #[belongs_to]
    pub team: BelongsTo<Team>,
    #[belongs_to_many]
    pub tags: BelongsToMany<Tag>,
    #[has_many]
    pub tasks: HasMany<Task>,
}

#[model]
pub struct Tag {
    pub id: i64,
    pub name: String,
}

#[model]
pub struct Task {
    pub id: i64,
    pub project_id: i64,
    pub assignee_id: Option<i64>,
    pub title: String,
    pub done: bool,
    #[belongs_to]
    pub project: BelongsTo<Project>,
    #[belongs_to]
    pub assignee: BelongsTo<Option<User>>,
    #[has_many]
    pub comments: HasMany<Comment>,
}

#[model]
pub struct Comment {
    pub id: i64,
    pub task_id: i64,
    pub user_id: i64,
    pub body: String,
    #[belongs_to]
    pub task: BelongsTo<Task>,
    #[belongs_to]
    pub user: BelongsTo<User>,
}

#[factory(User)]
pub struct UserFactory;

impl UserFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<User> {
        create!(User {
            name: fake.name(),
            email: fake.unique().email(),
            verified: true
        })
    }

    pub fn unverified(self) -> Self {
        self.state(|user, _| user.verified(false))
    }
}

#[factory(Team)]
pub struct TeamFactory;

impl TeamFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<Team> {
        create!(Team {
            name: fake.company(),
            owner: User::factory()
        })
    }
}

#[factory(Project)]
pub struct ProjectFactory;

impl ProjectFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<Project> {
        create!(Project {
            name: fake.sentence(),
            team: Team::factory()
        })
    }
}

#[factory(Tag)]
pub struct TagFactory;

impl TagFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<Tag> {
        create!(Tag {
            name: fake.unique().word()
        })
    }
}

#[factory(Task)]
pub struct TaskFactory;

impl TaskFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<Task> {
        create!(Task {
            title: fake.sentence(),
            done: false,
            project: Project::factory()
        })
    }

    pub fn done(self) -> Self {
        self.state(|task, _| task.done(true))
    }
}

#[factory(Comment)]
pub struct CommentFactory;

impl CommentFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<Comment> {
        create!(Comment {
            body: fake.sentence(),
            task: Task::factory(),
            user: User::factory()
        })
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

async fn migrate() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    connection
        .schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email").unique();
            table.boolean("verified");
        })
        .await?;
    connection
        .schema()
        .create("teams", |table| {
            table.id();
            table.big_integer("owner_id");
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("team_user", |table| {
            table.big_integer("team_id");
            table.big_integer("user_id");
            table.string("role");
        })
        .await?;
    connection
        .schema()
        .create("projects", |table| {
            table.id();
            table.big_integer("team_id");
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("tags", |table| {
            table.id();
            table.string("name").unique();
        })
        .await?;
    connection
        .schema()
        .create("project_tag", |table| {
            table.big_integer("project_id");
            table.big_integer("tag_id");
        })
        .await?;
    connection
        .schema()
        .create("tasks", |table| {
            table.id();
            table.big_integer("project_id");
            table.big_integer("assignee_id").nullable();
            table.string("title");
            table.boolean("done");
        })
        .await?;
    connection
        .schema()
        .create("comments", |table| {
            table.id();
            table.big_integer("task_id");
            table.big_integer("user_id");
            table.text("body");
        })
        .await
}

async fn count(table: &str) -> laravel::Result<u64> {
    db::table(table).count().await
}

#[tokio::test]
async fn a_world_creates_a_graph_from_bindings_repeats_and_recycled_parents() -> laravel::Result<()> {
    app()
        .scope(async || {
            migrate().await?;

            let world = world! {
                let tags = [Tag { .. }; 8];

                let taylor = User { name: "Taylor Otwell", email: "taylor@laravel.com" };
                let abigail = User::factory().unverified() { name: "Abigail" };
                let users = [User { .. }; 20];

                [Team {
                    owner: taylor,
                    members: [
                        (taylor, joined!(Membership { role: "owner" })),
                        (abigail, joined!(Membership { role: "member" })),
                        (fake.pick_many(&users, 3..=6), joined!(Membership { role: "member" })),
                    ],
                    projects: [Project {
                        tags: [fake.pick_many(&tags, 0..=3)],
                        tasks: [Task {
                            title: format!("Task {}", index + 1),
                            assignee: fake.pick(&users),
                            comments: [Comment { .. }; 0..=4],
                        }; 5..=12],
                    }; 2..=4],
                }; 3];
            }
            .await?;

            assert_eq!(
                (world.taylor.name.as_str(), world.taylor.verified),
                ("Taylor Otwell", true)
            );
            assert_eq!(
                (world.abigail.name.as_str(), world.abigail.verified),
                ("Abigail", false)
            );
            assert_eq!(world.users.len(), 20);
            assert_eq!(world.tags.len(), 8);

            // The comments' authors and the teams' owners come from the bound users, so no
            // factory definition created a user of its own...
            assert_eq!(count("users").await?, 22);
            assert_eq!(count("tags").await?, 8);
            assert_eq!(count("teams").await?, 3);

            for team in Team::all().await? {
                assert_eq!(team.owner_id, world.taylor.id);
                let roles = db::table("team_user").filter(db::col("team_id").eq(team.id));
                assert_eq!(roles.clone().filter(db::col("role").eq("owner")).count().await?, 1);
                assert!((4..=7).contains(&roles.filter(db::col("role").eq("member")).count().await?));

                let projects = team.projects().get().await?;
                assert!((2..=4).contains(&projects.len()));
                for project in projects {
                    assert!(project.tags().count().await? <= 3);

                    let tasks = project.tasks().get().await?;
                    assert!((5..=12).contains(&tasks.len()));
                    let titles: Vec<String> = tasks.iter().map(|task| task.title.clone()).collect();
                    let expected: Vec<String> = (1..=tasks.len()).map(|number| format!("Task {number}")).collect();
                    assert_eq!(titles, expected, "each project numbers its own tasks");

                    for task in tasks {
                        let assignee = task.assignee_id.expect("every task has an assignee");
                        assert!(world.users.iter().any(|user| user.id == assignee));
                        assert!(task.comments().count().await? <= 4);
                    }
                }
            }

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_world_creates_only_the_rows_a_test_names_and_their_parents() -> laravel::Result<()> {
    app()
        .scope(async || {
            migrate().await?;

            let world = world! {
                let alice = User { .. };
                let task = Task { assignee: alice, done: true };
                [Comment { task }; 3];
            }
            .await?;

            assert_eq!(world.task.assignee_id, Some(world.alice.id));
            assert!(world.task.done);
            assert_eq!(count("projects").await?, 1);
            assert_eq!(count("teams").await?, 1);

            // The team's owner and the comments' author are recycled from `alice`...
            assert_eq!(count("users").await?, 1);
            let comments = Comment::all().await?;
            assert_eq!(comments.len(), 3);
            assert!(
                comments
                    .iter()
                    .all(|comment| comment.user_id == world.alice.id && comment.task_id == world.task.id)
            );

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_parent_literal_creates_a_new_row_instead_of_a_recycled_one() -> laravel::Result<()> {
    app()
        .scope(async || {
            migrate().await?;

            let world = world! {
                let alice = User { .. };
                let team = Team { owner: User { name: "Bo" } };
            }
            .await?;

            assert_ne!(world.team.owner_id, world.alice.id);
            assert_eq!(
                User::find(world.team.owner_id).await?.map(|owner| owner.name),
                Some("Bo".into())
            );
            assert_eq!(count("users").await?, 2);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn nested_literals_start_from_factory_states() -> laravel::Result<()> {
    app()
        .scope(async || {
            migrate().await?;

            let world = world! {
                let project = Project {
                    tasks: [Task::factory().done() { title: format!("Done {index}") }; 2],
                };
            }
            .await?;

            let tasks = world.project.tasks().get().await?;
            assert_eq!(
                tasks
                    .iter()
                    .map(|task| (task.title.as_str(), task.done))
                    .collect::<Vec<_>>(),
                [("Done 0", true), ("Done 1", true)]
            );

            Ok(())
        })
        .await
}

#[tokio::test]
async fn pick_many_attaches_distinct_rows_and_stops_at_the_items_it_has() -> laravel::Result<()> {
    app()
        .scope(async || {
            migrate().await?;

            let world = world! {
                let tags = [Tag { .. }; 3];
                let project = Project { tags: [fake.pick_many(&tags, 5..=6)] };
            }
            .await?;

            let mut attached: Vec<i64> = world.project.tags().get().await?.iter().map(|tag| tag.id).collect();
            attached.sort_unstable();
            let mut expected: Vec<i64> = world.tags.iter().map(|tag| tag.id).collect();
            expected.sort_unstable();
            assert_eq!(attached, expected);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn insert_writes_rows_with_the_bound_parents() -> laravel::Result<()> {
    app()
        .scope(async || {
            migrate().await?;

            let world = world! {
                let alice = User { .. };
                let task = Task { .. };
                insert [Comment { task, body: format!("Comment {index}") }; 500];
            }
            .await?;

            let comments = Comment::all().await?;
            assert_eq!(comments.len(), 500);
            assert!(
                comments
                    .iter()
                    .all(|comment| comment.user_id == world.alice.id && comment.task_id == world.task.id)
            );
            assert_eq!(
                comments.iter().filter(|comment| comment.body == "Comment 499").count(),
                1
            );

            Ok(())
        })
        .await
}

#[tokio::test]
async fn a_failing_statement_rolls_back_the_whole_world() -> laravel::Result<()> {
    app()
        .scope(async || {
            migrate().await?;

            let result = world! {
                User { email: "taylor@laravel.com" };
                [Tag { .. }; 3];
                User { email: "taylor@laravel.com" };
            }
            .await;

            assert!(result.is_err(), "the second user breaks the unique email index");
            assert_eq!(count("users").await?, 0);
            assert_eq!(count("tags").await?, 0);

            Ok(())
        })
        .await
}
