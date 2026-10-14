//! SQL for the framework's own tables, such as the database cache and session drivers.

use std::fmt::Write;

use super::sqlx::AssertSqlSafe;
use super::{AnyConnection, AnyQuery, Driver};

/// Prepare SQL written with `{name}` identifiers and `?` placeholders for the connection's
/// driver. Each name is replaced by its quoted identifier, and placeholders are numbered on
/// PostgreSQL. Identifiers must already be checked with [`is_identifier_path`].
pub(crate) fn prepare(connection: &AnyConnection, template: &str, identifiers: &[(&str, &str)]) -> AnyQuery<'static> {
    let driver = connection.driver();
    let quote = |identifier: &str| {
        identifier
            .split('.')
            .map(|part| match driver {
                Driver::MySql => format!("`{part}`"),
                _ => format!("\"{part}\""),
            })
            .collect::<Vec<_>>()
            .join(".")
    };

    let mut sql = template.to_owned();
    for (name, identifier) in identifiers {
        sql = sql.replace(&format!("{{{name}}}"), &quote(identifier));
    }
    if driver == Driver::Postgres {
        sql = numbered_placeholders(&sql);
    }

    connection.query(AssertSqlSafe(sql))
}

/// Whether a table name is safe to quote into SQL: identifiers, optionally schema-qualified.
pub(crate) fn is_identifier_path(table: &str) -> bool {
    let is_identifier = |part: &str| {
        part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };

    table.split('.').count() <= 2 && table.split('.').all(is_identifier)
}

/// Rewrite `?` placeholders as PostgreSQL's `$1`, `$2`, ...
fn numbered_placeholders(sql: &str) -> String {
    let mut numbered = String::with_capacity(sql.len() + 8);
    let mut count = 0;
    for c in sql.chars() {
        if c == '?' {
            count += 1;
            let _ = write!(numbered, "${count}");
        } else {
            numbered.push(c);
        }
    }

    numbered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_identifiers_optionally_qualified_by_a_schema() {
        assert!(is_identifier_path("cache"));
        assert!(is_identifier_path("_cache_2"));
        assert!(is_identifier_path("app.cache"));
        assert!(!is_identifier_path(""));
        assert!(!is_identifier_path("2cache"));
        assert!(!is_identifier_path("cache entries"));
        assert!(!is_identifier_path("a.b.c"));
        assert!(!is_identifier_path("cache\"; DROP TABLE users; --"));
        assert!(!is_identifier_path("app."));
    }

    #[test]
    fn postgres_placeholders_are_numbered() {
        assert_eq!(
            numbered_placeholders("WHERE key = ? AND expiration <= ?"),
            "WHERE key = $1 AND expiration <= $2"
        );
    }
}
