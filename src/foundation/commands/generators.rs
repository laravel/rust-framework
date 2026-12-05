use std::io::{self, ErrorKind, Write};
use std::path::Path;

use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};

use crate::console::{Commands, Console};
use crate::str::Str;
use crate::{ErrorContext as _, Result};

mod application;
#[cfg(feature = "database")]
mod database;
mod http;

pub(super) fn register(commands: &mut Commands) {
    application::register(commands);
    http::register(commands);
    #[cfg(feature = "database")]
    database::register(commands);
}

#[derive(Clone)]
struct Name(String);

impl Name {
    fn module(&self) -> &str {
        &self.0
    }

    fn type_name(&self) -> String {
        let name = self.0.studly();
        if name == "Self" {
            return "Self_".to_owned();
        }
        name
    }
}

fn parse_name(value: &str) -> std::result::Result<Name, &'static str> {
    if !value.starts_with(|c: char| c.is_ascii_alphabetic())
        || !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("a module name must start with a letter and contain only ASCII letters, digits, or underscores");
    }

    let name = value.snake();
    // Rust 2024 strict and reserved keywords that can result from `snake`.
    const KEYWORDS: &[&str] = &[
        "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate", "do", "dyn",
        "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "macro",
        "match", "mod", "move", "mut", "override", "priv", "pub", "ref", "return", "self", "static", "struct", "super",
        "trait", "true", "try", "type", "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
    ];
    if KEYWORDS.contains(&name.as_str()) {
        return Err("a module name cannot be a Rust keyword");
    }
    Ok(Name(name))
}

fn write(console: &mut Console, directory: &str, stem: &str, kind: &str, contents: &str) -> Result<()> {
    let path = format!("{directory}/{stem}.rs");
    write_source(&crate::config().app.base_path, directory, stem, contents)
        .with_context(|| format!("failed to write `{path}`"))?;
    console.success(format!("{kind} created at `{path}`."));
    Ok(())
}

fn write_source(base_path: &Path, directory: &str, stem: &str, contents: &str) -> io::Result<()> {
    let root = Dir::open_ambient_dir(base_path, ambient_authority())?;
    root.create_dir_all(directory)?;
    let directory = root.open_dir(directory)?;

    // Rust also looks for a module at `<name>/mod.rs` and rejects having both forms.
    let module = format!("{stem}/mod.rs");
    match directory.symlink_metadata(&module) {
        Ok(_) => {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                format!("module `{module}` already exists"),
            ));
        }
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
        Err(error) => return Err(error),
    }

    let path = format!("{stem}.rs");
    let mut file = directory.open_with(&path, OpenOptions::new().write(true).create_new(true))?;
    if let Err(error) = file.write_all(contents.as_bytes()) {
        drop(file);
        let _ = directory.remove_file(&path);
        return Err(error);
    }
    Ok(())
}
