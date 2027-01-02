use std::any::TypeId;

use serde_json::{Map, Value, json};

use crate::routing::{Group, RouteInfo, RouteInfoInternals, ScopeRequirement, SecurityScheme};
use crate::session::StartSession;
use crate::{Error, Result};

#[derive(Default)]
pub(super) struct Security {
    pub schemes: Map<String, Value>,
}

impl Security {
    pub fn requirements(&mut self, route: &RouteInfo, authenticated: bool, tokens_enabled: bool) -> Result<Vec<Value>> {
        let guards = route.security();
        let default = default_schemes(route, tokens_enabled);
        let required = authenticated || !route.scopes().is_empty();

        if guards.is_empty() {
            return if required {
                default
                    .into_iter()
                    .map(|scheme| Ok(json!({ (self.register(&scheme)?): [] })))
                    .collect()
            } else {
                Ok(Vec::new())
            };
        }

        // Each OpenAPI object requires all its schemes. Separate objects are alternatives...
        let mut options = vec![json!({})];
        for guard in guards {
            let mut next = Vec::new();
            let expanded = guard.alternatives.iter().flat_map(|scheme| match scheme {
                SecurityScheme::Default => default.clone(),
                other => vec![*other],
            });
            for scheme in expanded {
                let name = self.register(&scheme)?;
                for option in &options {
                    let mut combined = option.clone();
                    combined[name] = json!([]);
                    if !next.contains(&combined) {
                        next.push(combined);
                    }
                }
            }
            if guard.optional {
                next.extend(options);
            }
            options = next;
        }
        if required {
            options.retain(|option| option.as_object().is_some_and(|o| !o.is_empty()));
        }

        Ok(options)
    }

    fn register(&mut self, scheme: &SecurityScheme) -> Result<&'static str> {
        let (name, definition) = match *scheme {
            SecurityScheme::Bearer { name } => (name, json!({"type": "http", "scheme": "bearer"})),
            SecurityScheme::ApiKey { name, header } => {
                (name, json!({"type": "apiKey", "in": "header", "name": header}))
            }
            SecurityScheme::Session => (
                "session",
                json!({"type": "apiKey", "in": "cookie", "name": crate::config().session.cookie}),
            ),
            SecurityScheme::Unknown(guard) => {
                return Err(Error::msg(format!(
                    "describe the `{guard}` request guard with `#[laravel::security]`"
                )));
            }
            SecurityScheme::Default => unreachable!("default security is expanded before registration"),
        };
        if self.schemes.entry(name).or_insert(definition.clone()) != &definition {
            return Err(Error::msg(format!("multiple security schemes use the name `{name}`")));
        }

        Ok(name)
    }
}

fn default_schemes(route: &RouteInfo, tokens_enabled: bool) -> Vec<SecurityScheme> {
    let has_session = route.middleware_ids().contains(&TypeId::of::<StartSession>());
    let accepts_tokens = tokens_enabled && !has_session && matches!(route.group(), Some(Group::Api) | None);
    let accepts_session = has_session || route.stateful_api();

    match (accepts_tokens, accepts_session) {
        (true, true) => vec![SecurityScheme::Bearer { name: "bearer" }, SecurityScheme::Session],
        (true, false) => vec![SecurityScheme::Bearer { name: "bearer" }],
        (false, _) => vec![SecurityScheme::Session],
    }
}

pub(super) fn scope_notes(scopes: &[ScopeRequirement]) -> Option<String> {
    let notes: Vec<_> = scopes
        .iter()
        .filter_map(|requirement| {
            let (all, names) = match requirement {
                ScopeRequirement::All(names) => (true, names),
                ScopeRequirement::Any(names) => (false, names),
            };
            if names.is_empty() {
                return None;
            }
            let list = names
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            Some(match (all, names.len()) {
                (_, 1) => format!("Requires token scope: {list}."),
                (true, _) => format!("Requires token scopes: {list}."),
                (false, _) => format!("Requires one of these token scopes: {list}."),
            })
        })
        .collect();
    (!notes.is_empty()).then(|| notes.join("\n\n"))
}
