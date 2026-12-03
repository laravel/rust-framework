#![cfg(feature = "minijinja")]

use laravel::Application;
use laravel::config::Env;
use laravel::testing::MakesConsoleRequests;

use crate::support::TempDir;

const VIEW: &str = r#"<!DOCTYPE html>
<html lang="en">
    <head>
        <meta charset="utf-8">
        <meta name="viewport" content="width=device-width, initial-scale=1">
        <title>{{ app_name }}</title>
    </head>
    <body>
        <h1>{{ app_name }}</h1>
    </body>
</html>
"#;

fn app(root: &TempDir) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
        .create()
}

#[tokio::test]
async fn make_view_writes_a_template_at_the_dotted_path() -> laravel::Result<()> {
    let root = TempDir::new("make-view");
    let app = app(&root);

    app.command("make:view posts.create")
        .await
        .assert_successful()
        .assert_error_output_contains("View created at `resources/views/posts/create.html`.");

    assert_eq!(
        std::fs::read_to_string(root.join("resources/views/posts/create.html"))?,
        VIEW
    );
    Ok(())
}

#[tokio::test]
async fn make_view_leaves_an_existing_view_alone() -> laravel::Result<()> {
    let root = TempDir::with_files(
        "make-view-existing",
        &[("resources/views/posts/create.html", "<!-- edited -->")],
    );
    let app = app(&root);

    app.command("make:view posts.create")
        .await
        .assert_failed()
        .assert_error_output_contains("failed to write `resources/views/posts/create.html`");

    assert_eq!(
        std::fs::read_to_string(root.join("resources/views/posts/create.html"))?,
        "<!-- edited -->"
    );
    Ok(())
}

#[rstest::rstest]
#[case::long("--force")]
#[case::short("-f")]
#[tokio::test]
async fn make_view_replaces_an_existing_view_with_force(#[case] flag: &str) -> laravel::Result<()> {
    let root = TempDir::with_files(
        "make-view-force",
        &[("resources/views/posts/create.html", "<!-- edited -->")],
    );
    let app = app(&root);

    app.command_args(["make:view", "posts.create", flag])
        .await
        .assert_successful()
        .assert_error_output_contains("View created at `resources/views/posts/create.html`.");

    assert_eq!(
        std::fs::read_to_string(root.join("resources/views/posts/create.html"))?,
        VIEW
    );
    Ok(())
}

#[rstest::rstest]
#[case::parent("../posts")]
#[case::slash("posts/create")]
#[case::empty_part("posts..create")]
#[case::hidden(".posts.create")]
#[case::empty("")]
#[tokio::test]
async fn make_view_rejects_names_that_arent_dot_notation(#[case] name: &str) -> laravel::Result<()> {
    let root = TempDir::new("make-view-invalid");
    let app = app(&root);

    app.command_args(["make:view", name])
        .await
        .assert_failed()
        .assert_error_output_contains("can only have letters, digits, underscores, hyphens, and dots");

    Ok(())
}
