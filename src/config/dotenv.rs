//! `.env` files, read with dotenvy's grammar wherever Laravel Omega reads
//! one: when the application starts, and when `key:generate` rewrites it.

use std::io;
use std::path::Path;

/// The variables a `.env` file's contents set, in order, as dotenvy reads
/// them: quotes, `export` prefixes and a leading byte order mark included.
pub(crate) fn parse(contents: &str) -> Result<Vec<(String, String)>, dotenvy::Error> {
    // dotenvy only skips the byte order mark when loading, not when iterating...
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);

    dotenvy::from_read_iter(contents.as_bytes()).collect()
}

/// The value the contents give a variable: its first assignment, which is
/// the one dotenvy loads.
pub(crate) fn value<'a>(vars: &'a [(String, String)], key: &str) -> Option<&'a str> {
    vars.iter()
        .find_map(|(name, value)| (name == key).then_some(value.as_str()))
}

/// Whether a line, on its own, assigns the variable.
pub(crate) fn assigns(line: &str, key: &str) -> bool {
    matches!(parse(line).as_deref(), Ok([(name, _)]) if name == key)
}

/// A `.env` file, read whole.
pub(crate) struct DotEnv {
    pub(crate) contents: String,
    /// The variables it sets, in order.
    pub(crate) vars: Vec<(String, String)>,
}

/// Read a `.env` file whole, or `None` for a missing file, which is fine.
pub(crate) fn read(path: &Path) -> Result<Option<DotEnv>, String> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("`{}` can't be read: {error}", path.display())),
    };

    let vars = parse(&contents).map_err(|error| format!("`{}` is invalid: {error}", path.display()))?;
    Ok(Some(DotEnv { contents, vars }))
}

/// Load a `.env` file's contents, already [read](read) without a mistake,
/// into the process's environment, without replacing variables that are
/// already set.
///
/// It's dotenvy's `set_var`, which Rust 2024 marks `unsafe`: C code may read
/// the environment unlocked from another thread. So it's only done while
/// the process has one, from `Application::run`, before the runtime starts.
pub(crate) fn export(contents: &str) {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let _ = dotenvy::from_read(contents.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_dotenvy_accepts() {
        let vars = parse("\u{feff}APP_NAME=Laravel\nexport APP_KEY=one\n  APP_KEY = two\n# APP_KEY=three\n").unwrap();

        assert_eq!(value(&vars, "APP_NAME"), Some("Laravel"));
        assert_eq!(value(&vars, "APP_KEY"), Some("one"));
    }

    #[test]
    fn lines_assign_variables_however_theyre_written() {
        for line in [
            "APP_KEY=",
            "export APP_KEY=base64:x",
            "APP_KEY = \"x\"",
            "\u{feff}APP_KEY=x",
        ] {
            assert!(assigns(line, "APP_KEY"), "{line}");
        }
        for line in ["# APP_KEY=x", "APP_KEYS=x", "APP_NAME=APP_KEY", ""] {
            assert!(!assigns(line, "APP_KEY"), "{line}");
        }
    }

    #[test]
    fn files_with_mistakes_are_errors() {
        let path = std::env::temp_dir().join(format!("laravel-dotenv-{}", std::process::id()));
        std::fs::write(&path, "LARAVEL_DOTENV_TEST_NAME=Laravel\nAPP URL=http://example.com\n").unwrap();

        let read = read(&path);
        let _ = std::fs::remove_file(&path);

        assert!(matches!(read, Err(message) if message.contains("is invalid")));
    }

    #[test]
    fn missing_files_are_fine() {
        assert!(matches!(read(Path::new("/nonexistent/.env")), Ok(None)));
    }

    #[test]
    fn mistakes_are_errors() {
        assert!(parse("APP_NAME=Laravel\nAPP URL=http://example.com\nAPP_ENV=local\n").is_err());
    }
}
