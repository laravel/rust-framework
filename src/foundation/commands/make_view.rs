use std::fs::{self, OpenOptions};
use std::io::Write;

use crate::Result;
use crate::console::{Commands, Console, clap};

const STUB: &str = r#"<!DOCTYPE html>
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

pub(super) fn register(commands: &mut Commands) {
    commands.add::<MakeView>();
}

/// Create a view.
#[derive(clap::Parser)]
#[command(name = "make:view")]
struct MakeView {
    /// The view's name, such as `posts.create`.
    name: String,
    /// Create the view even if the view already exists.
    #[arg(short, long)]
    force: bool,
}

#[crate::console::command]
impl MakeView {
    async fn handle(self, console: &mut Console) -> Result<()> {
        let path = view_path(&self.name)?;
        let file = crate::config().app.resource_path("views").join(&path);
        let display = format!("resources/views/{path}");
        let force = self.force;
        let write = || {
            fs::create_dir_all(file.parent().expect("the path has a directory"))?;
            let mut options = OpenOptions::new();
            options.write(true);
            if force {
                options.create(true).truncate(true);
            } else {
                options.create_new(true);
            }
            options.open(&file)?.write_all(STUB.as_bytes())
        };
        use crate::ErrorContext as _;

        write().with_context(|| format!("failed to write `{display}`"))?;
        console.success(format!("View created at `{display}`."));
        Ok(())
    }
}

/// The view's path relative to `resources/views`, from a dot-separated name.
fn view_path(name: &str) -> Result<String> {
    let name = name.strip_suffix(".html").unwrap_or(name);
    let parts: Vec<&str> = name.split('.').collect();
    let valid = parts
        .iter()
        .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));

    if !valid {
        return Err(crate::error::fail(format!(
            "view name `{name}` can only have letters, digits, underscores, hyphens, and dots"
        )));
    }

    Ok(format!("{}.html", parts.join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_written_as_nested_html_files() {
        assert_eq!(view_path("posts.create").unwrap(), "posts/create.html");
        assert_eq!(view_path("posts.create.html").unwrap(), "posts/create.html");
    }

    #[test]
    fn names_cant_leave_the_views_directory() {
        for name in [
            "",
            "../posts",
            "posts/create",
            "posts..create",
            ".posts.create",
            "posts\\create",
        ] {
            assert!(view_path(name).is_err(), "{name}");
        }
    }
}
