//! The `make:model`, `make:middleware`, and `make:seeder` generators.

use std::path::Path;

use laravel::Application;
use laravel::config::Env;
use laravel::testing::MakesConsoleRequests;
#[cfg(feature = "database")]
use laravel::time::Timestamp;

use crate::support::TempDir;

fn application(root: &Path) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
        .create()
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

fn files(root: &Path) -> Vec<String> {
    fn walk(root: &Path, directory: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                found.push(path.strip_prefix(root).unwrap().to_str().unwrap().to_owned());
            }
        }
    }
    let mut found = Vec::new();
    walk(root, root, &mut found);
    found.sort();
    found
}

#[tokio::test]
async fn make_middleware_writes_a_snake_case_function() {
    let root = TempDir::new("make-middleware");
    let app = application(&root);

    app.command("make:middleware EnsureTokenIsValid")
        .await
        .assert_successful()
        .assert_error_output_contains("Middleware created at `src/http/middleware/ensure_token_is_valid.rs`.")
        .assert_output_contains("pub mod ensure_token_is_valid;")
        .assert_output_contains("middleware.append(ensure_token_is_valid::ensure_token_is_valid)");
    assert_eq!(
        read(&root, "src/http/middleware/ensure_token_is_valid.rs"),
        "use laravel::http::{Next, middleware};
use laravel::prelude::*;

#[middleware]
pub async fn ensure_token_is_valid(request: Request, next: Next) -> Response {
    next.run(request).await
}
"
    );
}

#[cfg(feature = "database")]
#[tokio::test]
async fn make_model_writes_the_model_and_optionally_its_migration() {
    let root = TempDir::new("make-model");
    let app = application(&root);
    app.travel_to("2026-10-27T14:30:05Z".parse::<Timestamp>().unwrap());

    app.command("make:model BlogPost")
        .await
        .assert_successful()
        .assert_error_output_contains("Model created at `src/models/blog_post.rs`.")
        .assert_output_contains("mod blog_post; pub use blog_post::{BlogPost, BlogPostFactory};");
    assert_eq!(
        read(&root, "src/models/blog_post.rs"),
        "use laravel::model::{Faker, IntoCreate, create, factory, model};
use laravel::time::Timestamp;

#[model]
pub struct BlogPost {
    pub id: u64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[factory(BlogPost)]
pub struct BlogPostFactory;

impl BlogPostFactory {
    fn definition(_fake: &mut Faker) -> impl IntoCreate<BlogPost> {
        create!(BlogPost {})
    }
}
"
    );
    assert_eq!(files(&root), ["src/models/blog_post.rs"]);

    app.command("make:model Category -m")
        .await
        .assert_successful()
        .assert_error_output_contains(
            "Migration created at `database/migrations/2026_10_27_143005_create_categories_table.rs`.",
        );
    assert_eq!(
        read(
            &root,
            "database/migrations/2026_10_27_143005_create_categories_table.rs"
        ),
        "use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create(\"categories\", |table| {
            table.id();
            table.timestamps();
        })
        .await
}
"
    );
}

#[cfg(feature = "database")]
#[tokio::test]
async fn make_seeder_writes_a_seeder_function() {
    let root = TempDir::new("make-seeder");
    let app = application(&root);

    app.command("make:seeder Roles")
        .await
        .assert_successful()
        .assert_error_output_contains("Seeder created at `database/seeders/roles.rs`.")
        .assert_output_contains("mod roles; pub use roles::roles;");
    assert_eq!(
        read(&root, "database/seeders/roles.rs"),
        "use laravel::db::seeder;

#[seeder]
pub async fn roles() -> laravel::Result<()> {
    Ok(())
}
"
    );
}

#[tokio::test]
async fn generators_refuse_to_overwrite_unless_forced() {
    let root = TempDir::with_files("make-force", &[("src/http/middleware/auth.rs", "// edited")]);
    let app = application(&root);

    app.command("make:middleware Auth")
        .await
        .assert_failed()
        .assert_error_output_contains("failed to write `src/http/middleware/auth.rs`");
    assert_eq!(read(&root, "src/http/middleware/auth.rs"), "// edited");

    app.command("make:middleware auth --force").await.assert_successful();
    assert!(read(&root, "src/http/middleware/auth.rs").contains("pub async fn auth("));

    // A `auth/mod.rs` module would clash with `auth.rs`.
    let root = TempDir::with_files("make-module-dir", &[("src/http/middleware/auth/mod.rs", "")]);
    application(&root)
        .command("make:middleware auth --force")
        .await
        .assert_failed()
        .assert_error_output_contains("failed to write `src/http/middleware/auth.rs`");
    assert!(!root.join("src/http/middleware/auth.rs").exists());
}

#[cfg(all(unix, feature = "database"))]
#[tokio::test]
async fn force_does_not_write_through_a_symlink() {
    let root = TempDir::with_files("make-symlink", &[("target.txt", "keep")]);
    std::fs::create_dir_all(root.join("database/seeders")).unwrap();
    std::os::unix::fs::symlink(root.join("target.txt"), root.join("database/seeders/roles.rs")).unwrap();

    application(&root)
        .command("make:seeder roles --force")
        .await
        .assert_failed();
    assert_eq!(read(&root, "target.txt"), "keep");
}

#[tokio::test]
async fn generators_reject_invalid_names_without_writing_files() {
    let root = TempDir::new("make-invalid");
    let app = application(&root);

    for (command, message) in [
        (
            "make:middleware ../evil",
            "can only have letters, digits, and underscores",
        ),
        ("make:middleware a/b", "can only have letters, digits, and underscores"),
        ("make:middleware 1st", "must start with a letter"),
        ("make:middleware _hidden", "must start with a letter"),
        ("make:middleware Type", "middleware name `Type` is a Rust keyword"),
        ("make:middleware Self", "is a Rust keyword"),
        ("make:middleware Async", "is a Rust keyword"),
        #[cfg(feature = "database")]
        (
            "make:model ../Post -m",
            "can only have letters, digits, and underscores",
        ),
        #[cfg(feature = "database")]
        ("make:model Mod -m", "model name `Mod` is a Rust keyword"),
        #[cfg(feature = "database")]
        ("make:seeder Match", "seeder name `Match` is a Rust keyword"),
        #[cfg(feature = "database")]
        ("make:seeder ''", "must start with a letter"),
    ] {
        app.command(command)
            .await
            .assert_failed()
            .assert_error_output_contains(message);
    }
    assert!(files(&root).is_empty(), "{:?}", files(&root));
}

#[cfg(feature = "database")]
#[tokio::test]
async fn make_model_with_a_migration_writes_nothing_when_the_name_is_invalid_or_taken() {
    let root = TempDir::with_files("make-model-taken", &[("src/models/post.rs", "// edited")]);
    let app = application(&root);

    app.command("make:model Post -m").await.assert_failed();
    assert_eq!(files(&root), ["src/models/post.rs"]);
}

#[tokio::test]
async fn generators_document_their_arguments() {
    let app = application(&TempDir::new("make-help"));

    app.command("make:middleware --help")
        .await
        .assert_successful()
        .assert_output_contains("Create a middleware")
        .assert_output_contains("--force");
    #[cfg(feature = "database")]
    app.command("make:model --help")
        .await
        .assert_successful()
        .assert_output_contains("-m, --migration")
        .assert_output_contains("-f, --force");
}

/// Generate every file into a copy of the skeleton app and compile it.
#[cfg(feature = "database")]
#[tokio::test]
#[ignore = "copies ~/workspace/rust-app (set LARAVEL_TEST_SKELETON) and runs a full `cargo check --all-targets`, which takes minutes"]
async fn generated_files_compile_in_the_skeleton_app() {
    let skeleton = std::env::var("LARAVEL_TEST_SKELETON").expect("LARAVEL_TEST_SKELETON points at the skeleton app");
    let framework = env!("CARGO_MANIFEST_DIR");
    let root = TempDir::new("make-compile");
    let copy = Command::new("cp")
        .args(["-r", "--no-target-directory"])
        .arg(&skeleton)
        .arg(&*root)
        .status()
        .unwrap();
    assert!(copy.success());
    let _ = std::fs::remove_dir_all(root.join("target"));
    let _ = std::fs::remove_dir_all(root.join("node_modules"));
    let _ = std::fs::remove_dir_all(root.join(".git"));

    let manifest = read(&root, "Cargo.toml");
    assert!(manifest.contains("laravel-rust = { version = \"0.1\""));
    let manifest = manifest.replace(
        "laravel-rust = { version = \"0.1\"",
        &format!("laravel-rust = {{ path = {framework:?}"),
    );
    // The copy is its own workspace, not a member of the framework's.
    std::fs::write(root.join("Cargo.toml"), format!("{manifest}\n[workspace]\n")).unwrap();

    let app = application(&root);
    for command in [
        "make:model Post -m",
        "make:model BlogPost",
        "make:middleware EnsureTokenIsValid",
        "make:seeder Posts",
    ] {
        app.command(command).await.assert_successful();
    }

    append(
        &root,
        "src/models/mod.rs",
        "\nmod post;\nmod blog_post;\npub use post::{Post, PostFactory};\npub use blog_post::{BlogPost, BlogPostFactory};\n",
    );
    append(
        &root,
        "src/http/middleware/mod.rs",
        "\npub mod ensure_token_is_valid;\n",
    );
    append(
        &root,
        "database/seeders/mod.rs",
        "\nmod posts;\npub use posts::posts;\n",
    );

    let check = Command::new("cargo")
        .args(["check", "--all-targets"])
        .current_dir(&root)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(check.status.success(), "{stderr}");
    assert!(!stderr.contains("warning:"), "{stderr}");
}

#[cfg(feature = "database")]
use std::process::Command;

#[cfg(feature = "database")]
fn append(root: &Path, path: &str, contents: &str) {
    let mut existing = read(root, path);
    existing.push_str(contents);
    std::fs::write(root.join(path), existing).unwrap();
}
