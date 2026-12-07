//! Looks up a PostgreSQL password in libpq's password file (`~/.pgpass` or `PGPASSFILE`).

use std::path::{Path, PathBuf};

use crate::config::database::PostgresOptions;

pub(crate) fn password(options: &PostgresOptions, env: &impl Fn(&str) -> Option<String>) -> Option<String> {
    let host = if options.socket.is_some() {
        "localhost"
    } else {
        options.host.as_str()
    };
    let entry = Entry {
        host,
        port: &options.port.to_string(),
        database: options.database.as_deref().unwrap_or_default(),
        username: &options.username,
    };

    env("PGPASSFILE")
        .map(PathBuf::from)
        .and_then(|path| read(&path, &entry))
        .or_else(|| read(&default_file(env)?, &entry))
}

struct Entry<'a> {
    host: &'a str,
    port: &'a str,
    database: &'a str,
    username: &'a str,
}

#[cfg(not(windows))]
fn default_file(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env("HOME").map(|home| Path::new(&home).join(".pgpass"))
}

#[cfg(windows)]
fn default_file(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env("APPDATA").map(|data| Path::new(&data).join("postgresql").join("pgpass.conf"))
}

fn read(path: &Path, entry: &Entry<'_>) -> Option<String> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "can't read the PostgreSQL password file");
            return None;
        }
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = std::fs::metadata(path).ok()?.permissions().mode();
        if mode & 0o077 != 0 {
            tracing::warn!(
                path = %path.display(),
                "ignoring the PostgreSQL password file: other users can read it, run `chmod 0600` on it",
            );
            return None;
        }
    }

    find(&contents, entry)
}

fn find(contents: &str, entry: &Entry<'_>) -> Option<String> {
    contents.lines().find_map(|line| {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let [host, port, database, username, password] = fields(line)?;
        [
            (host, entry.host),
            (port, entry.port),
            (database, entry.database),
            (username, entry.username),
        ]
        .iter()
        .all(|(field, value)| field == "*" || field == value)
        .then_some(password)
    })
}

/// Splits a line on unescaped colons, where `\:` and `\\` stand for `:` and `\`.
fn fields(line: &str) -> Option<[String; 5]> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(char) = chars.next() {
        match char {
            '\\' => fields.last_mut()?.extend(chars.next()),
            ':' if fields.len() < 5 => fields.push(String::new()),
            char => fields.last_mut()?.push(char),
        }
    }
    fields.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: Entry<'static> = Entry {
        host: "db.internal",
        port: "5432",
        database: "app",
        username: "app",
    };

    #[test]
    fn the_first_matching_line_gives_the_password() {
        let contents = "# comment\nother:5432:app:app:wrong\n*:5432:app:app:first\ndb.internal:*:*:*:second\n";
        assert_eq!(find(contents, &ENTRY).as_deref(), Some("first"));
    }

    #[test]
    fn escaped_colons_and_backslashes_are_unescaped() {
        let contents = "db.internal:5432:app:app:p\\:a\\\\ss:word\n";
        assert_eq!(find(contents, &ENTRY).as_deref(), Some("p:a\\ss:word"));
    }

    #[test]
    fn lines_with_too_few_fields_or_no_match_give_nothing() {
        assert_eq!(find("db.internal:5432:app:app\n", &ENTRY), None);
        assert_eq!(find("db.internal:5433:app:app:secret\n", &ENTRY), None);
        assert_eq!(find("", &ENTRY), None);
    }
}
