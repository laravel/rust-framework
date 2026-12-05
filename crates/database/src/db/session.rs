use crate::config::database::{Endpoint, Source, TargetSessionAttrs};
use crate::{Result, error};

use super::Driver;

/// Resolve once per host, before SQLx parses the URL (it ignores target_session_attrs).
pub(super) fn resolve(
    source: &Source,
    endpoint: Option<&Endpoint>,
    driver: Driver,
) -> Result<(Source, TargetSessionAttrs)> {
    let mut source = source.clone();
    let mut from_url = None;
    if let Source::Url(text) = &source
        && let Some((_, query)) = text.split_once('?')
    {
        let pairs: Vec<_> = url::form_urlencoded::parse(query.split('#').next().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
        if let Some((_, value)) = pairs.iter().rev().find(|(key, _)| key == "target_session_attrs") {
            from_url = Some(match value.as_str() {
                "any" => TargetSessionAttrs::Any,
                "read-write" => TargetSessionAttrs::ReadWrite,
                _ => {
                    return Err(error::fail(
                        "unsupported target_session_attrs: expected `any` or `read-write`",
                    ));
                }
            });
            let mut parsed = url::Url::parse(text).map_err(|_| error::fail("invalid database URL"))?;
            parsed
                .query_pairs_mut()
                .clear()
                .extend_pairs(pairs.iter().filter(|(key, _)| key != "target_session_attrs"));
            source = Source::Url(parsed.into());
        }
    }
    let attrs = endpoint
        .and_then(|endpoint| endpoint.target_session_attrs)
        .or(from_url)
        .unwrap_or_default();
    if attrs == TargetSessionAttrs::ReadWrite && driver != Driver::Postgres {
        return Err(error::fail("target_session_attrs=read-write requires PostgreSQL"));
    }
    Ok((source, attrs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_overrides_url_and_url_uses_its_last_value() {
        let source = Source::Url("postgres://u:p@host/db?sslmode=require&target_session_attrs=invalid&target_session_attrs=read-write&application_name=writer".into());
        let (clean, attrs) = resolve(&source, None, Driver::Postgres).unwrap();
        assert_eq!(attrs, TargetSessionAttrs::ReadWrite);
        let Source::Url(clean) = clean else {
            panic!("a URL stays a URL")
        };
        let clean = url::Url::parse(&clean).unwrap();
        assert_eq!(clean.username(), "u");
        assert_eq!(clean.password(), Some("p"));
        assert_eq!(clean.path(), "/db");
        assert_eq!(
            clean.query_pairs().collect::<Vec<_>>(),
            [
                ("sslmode".into(), "require".into()),
                ("application_name".into(), "writer".into())
            ]
        );
        let endpoint = Endpoint::default().target_session_attrs(TargetSessionAttrs::Any);
        assert_eq!(
            resolve(&source, Some(&endpoint), Driver::Postgres).unwrap().1,
            TargetSessionAttrs::Any
        );
    }

    #[test]
    fn defaults_and_native_options_do_not_require_a_probe() {
        let source = Source::Url("sqlite::memory:".into());
        assert_eq!(
            resolve(&source, None, Driver::Sqlite).unwrap().1,
            TargetSessionAttrs::Any
        );
        let endpoint = Endpoint::default().target_session_attrs(TargetSessionAttrs::ReadWrite);
        assert!(resolve(&source, Some(&endpoint), Driver::Sqlite).is_err());
        #[cfg(feature = "database-postgres")]
        {
            let source = Source::Postgres(sqlx::postgres::PgConnectOptions::new());
            assert_eq!(
                resolve(&source, Some(&endpoint), Driver::Postgres).unwrap().1,
                TargetSessionAttrs::ReadWrite
            );
        }
    }

    #[test]
    fn unsupported_modes_do_not_expose_credentials_or_get_silently_overridden() {
        for value in ["primary", "standby", "read-only", "prefer-standby", "", "typo"] {
            let source = Source::Url(format!("postgres://user:secret@host/db?target_session_attrs={value}"));
            let endpoint = Endpoint::default().target_session_attrs(TargetSessionAttrs::Any);
            let error = resolve(&source, Some(&endpoint), Driver::Postgres).unwrap_err();
            assert!(!format!("{error:?}").contains("secret"));
        }
    }
}
