//! Agent Skills served via `rmcp`'s `SkillCatalog` (`io.modelcontextprotocol/skills`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use http::request::Parts;
use rmcp::handler::server::skill_catalog::SkillCatalog;
use rmcp::model::{GetSkillResult, ReadResourceDirectoryResult, ReadResourceResult, Resource as RmcpResource, Skill};

use super::extract::{Extracts, allowed};
use super::primitives::When;
use crate::Result;

/// A skill directory registered with [`Server::skills`](super::Server::skills) or
/// [`Server::skill`](super::Server::skill).
#[derive(Clone)]
pub struct SkillEntry {
    directory: PathBuf,
    single: bool,
    when: Option<When>,
}

impl std::fmt::Debug for SkillEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillEntry")
            .field("directory", &self.directory)
            .field("single", &self.single)
            .finish_non_exhaustive()
    }
}

impl SkillEntry {
    pub(crate) fn new(directory: PathBuf, single: bool) -> Self {
        Self {
            directory,
            single,
            when: None,
        }
    }

    /// Serves these skills only when `condition` returns `true`.
    pub fn when<T, F: Extracts<T, bool>>(&mut self, condition: F) -> &mut Self {
        self.when = Some(Arc::new(move |parts| condition.__call(parts)));
        self
    }
}

struct Loaded {
    catalog: Arc<SkillCatalog>,
    prefix: Option<String>,
    when: Option<When>,
    reload_on_request: bool,
}

impl Loaded {
    fn serves(&self, uri: &str) -> bool {
        self.prefix.as_deref().is_none_or(|prefix| uri.starts_with(prefix))
    }

    async fn refresh(&self) {
        if !self.reload_on_request {
            return;
        }
        let catalog = Arc::clone(&self.catalog);
        if let Ok(Err(error)) = tokio::task::spawn_blocking(move || catalog.reload()).await {
            crate::foundation::telemetry::logging(&error, || {
                tracing::debug!(%error, "failed to reload MCP skill catalog");
            });
        }
    }
}

#[derive(Default)]
pub(crate) struct Skills(Vec<Loaded>);

impl Skills {
    pub(crate) fn load(
        entries: &[SkillEntry],
        resources: &Path,
        debug: bool,
    ) -> std::result::Result<Self, Vec<String>> {
        let mut problems = Vec::new();
        let mut loaded = Vec::new();

        for entry in entries {
            let directory = resources.join(&entry.directory);
            let (root, prefix) = if entry.single {
                let Some(name) = directory.file_name().and_then(|n| n.to_str()) else {
                    problems.push(format!("`{}` isn't a skill directory", directory.display()));
                    continue;
                };
                if !directory.join("SKILL.md").is_file() {
                    problems.push(format!("`{}` has no `SKILL.md`", directory.display()));
                    continue;
                }
                (
                    directory.parent().unwrap_or(&directory).to_owned(),
                    Some(format!("skill://{name}/")),
                )
            } else {
                (directory.clone(), None)
            };

            let catalog = match SkillCatalog::from_dir(&root) {
                Ok(catalog) => Arc::new(catalog),
                Err(error) => {
                    problems.push(format!(
                        "the skills in `{}` can't be read: {error}",
                        directory.display()
                    ));
                    continue;
                }
            };
            if let Some(prefix) = &prefix {
                let expected = format!("{prefix}SKILL.md");
                if !catalog.skills().iter().any(|skill| skill.uri == expected) {
                    problems.push(format!(
                        "the skill `{expected}` in `{}` didn't load",
                        directory.display()
                    ));
                }
            } else if directory.join("SKILL.md").is_file() {
                problems.push(format!(
                    "`{}` is a skill itself: register it with `server.skill(..)`",
                    directory.display()
                ));
            }
            loaded.push(Loaded {
                catalog,
                prefix,
                when: entry.when.clone(),
                reload_on_request: debug,
            });
        }

        let mut uris: Vec<String> = loaded
            .iter()
            .flat_map(|item| {
                item.catalog
                    .skills()
                    .into_iter()
                    .map(|skill| skill.uri)
                    .filter(|uri| item.serves(uri))
            })
            .collect();
        uris.sort();
        for pair in uris.windows(2) {
            if pair[0] == pair[1] {
                problems.push(format!("two skills of the server are at `{}`", pair[0]));
            }
        }

        if problems.is_empty() {
            Ok(Self(loaded))
        } else {
            Err(problems)
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    async fn visible(&self, parts: &Parts) -> Result<Vec<&Loaded>> {
        let mut visible = Vec::new();
        for item in &self.0 {
            if allowed(item.when.as_ref(), parts).await? {
                item.refresh().await;
                visible.push(item);
            }
        }
        Ok(visible)
    }

    pub(crate) async fn list(&self, parts: &Parts) -> Result<Vec<Skill>> {
        let mut skills = Vec::new();
        for item in self.visible(parts).await? {
            skills.extend(item.catalog.skills().into_iter().filter(|s| item.serves(&s.uri)));
        }
        Ok(skills)
    }

    pub(crate) async fn get(&self, parts: &Parts, uri: &str) -> Result<Option<GetSkillResult>> {
        for item in self.visible(parts).await? {
            if item.serves(uri)
                && let Ok(result) = item.catalog.get_skill(uri)
            {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    pub(crate) async fn resources(&self, parts: &Parts) -> Result<Vec<RmcpResource>> {
        let mut resources = Vec::new();
        for item in self.visible(parts).await? {
            resources.extend(item.catalog.resources().into_iter().filter(|r| item.serves(&r.uri)));
        }
        Ok(resources)
    }

    pub(crate) async fn read(&self, parts: &Parts, uri: &str) -> Result<Option<ReadResourceResult>> {
        for item in self.visible(parts).await? {
            if item.serves(uri)
                && let Some(result) = item.catalog.read_resource(uri)
            {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    pub(crate) async fn directory(&self, parts: &Parts, uri: &str) -> Result<Option<ReadResourceDirectoryResult>> {
        for item in self.visible(parts).await? {
            if item.serves(uri)
                && let Ok(result) = item.catalog.read_resource_directory(uri)
            {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.0
            .iter()
            .flat_map(|item| {
                item.catalog
                    .skills()
                    .into_iter()
                    .filter(|s| item.serves(&s.uri))
                    .map(|s| s.name().to_owned())
            })
            .collect()
    }
}
