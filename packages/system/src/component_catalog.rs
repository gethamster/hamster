//! Nonsecret, compiled catalog. Presence and planning eligibility confer no
//! execution, publication, browser, or release authority.
pub(crate) mod wire;
use crate::{Manifest, Operation};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};
use uuid::Uuid;

const PACKAGED: &str = include_str!("../../../distribution/catalogs/component-catalog.v1.json");
const LEGACY: &str = include_str!("../../../distribution/catalogs/legacy-bindings.v1.json");
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    pub owner: String,
    pub name: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Walgit {
    pub namespace: String,
    pub name: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub scope: String,
    pub slug: String,
    pub id: String,
    pub name: String,
    pub component: Option<String>,
    pub owning_repository: Owner,
    pub source_subdirectory: String,
    pub repository_slug: String,
    pub walgit: Walgit,
    pub role: String,
    pub task_mode: String,
    pub operator_eligible: bool,
    pub automatic_eligible: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub schema_version: u32,
    pub entries: Vec<Entry>,
}
/// Resolves persisted catalog identities before deriving IDs for new projects.
pub fn project_id(scope: &str, slug: &str) -> String {
    static IDENTITIES: LazyLock<HashMap<(String, String), String>> = LazyLock::new(|| {
        let catalog: Catalog = serde_json::from_str(PACKAGED).expect("compiled component catalog");
        catalog
            .entries
            .into_iter()
            .map(|entry| ((entry.scope, entry.slug), entry.id))
            .collect()
    });
    if let Some(id) = IDENTITIES.get(&(scope.to_owned(), slug.to_owned())) {
        return id.clone();
    }
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("https://horde.sh/installations/{scope}/projects/{slug}").as_bytes(),
    )
    .to_string()
}
impl Catalog {
    /// Validation tooling only; component commands always use `packaged()`.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let catalog: Self = serde_json::from_value(wire::strict_json(bytes)?)
            .map_err(|_| anyhow::anyhow!("invalid component catalog"))?;
        catalog.validate()?;
        Ok(catalog)
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 || !(4..=100).contains(&self.entries.len()) {
            bail!("invalid catalog version or size");
        }
        let (mut ids, mut slugs, mut repos, mut walgit) = (
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
        );
        for e in &self.entries {
            if !["local", "standalone"].contains(&e.scope.as_str())
                || !wire::slug(&e.slug)
                || e.id != project_id(&e.scope, &e.slug)
                || !wire::slug(&e.repository_slug)
                || !wire::slug(&e.owning_repository.owner)
                || !wire::slug(&e.owning_repository.name)
                || !wire::slug(&e.walgit.namespace)
                || !wire::slug(&e.walgit.name)
                || !e.name.is_ascii()
                || e.name.trim().is_empty()
                || e.name.len() > 256
                || e.name.chars().any(char::is_control)
                || e.component.as_ref().is_some_and(|s| {
                    !["discover", "deliver", "signals", "system"].contains(&s.as_str())
                })
                || e.source_subdirectory.len() > 256
                || (!e.source_subdirectory.is_empty()
                    && !e.source_subdirectory.split('/').all(wire::slug))
                || e.automatic_eligible
                || !matches!(
                    (e.role.as_str(), e.task_mode.as_str()),
                    ("legacy", "browser-run") | ("owning", "bootstrap-planning")
                )
                || (e.role == "owning" && (e.scope != "standalone" || e.component.is_none()))
                || !ids.insert(&e.id)
                || !slugs.insert((&e.scope, &e.slug))
                || !repos.insert((&e.scope, &e.repository_slug))
                || !walgit.insert((&e.walgit.namespace, &e.walgit.name))
            {
                bail!("invalid or conflicting catalog identity");
            }
        }
        // Append-only compatibility is checked against an independent compiled
        // legacy baseline, not merely uniqueness in the proposed document.
        let prior: Self = serde_json::from_str(LEGACY)?;
        for e in prior.entries {
            if !self.entries.contains(&e) {
                bail!("legacy catalog binding changed");
            }
        }
        Ok(())
    }
}
pub fn packaged() -> Result<Catalog> {
    Catalog::parse(PACKAGED.as_bytes())
}

pub fn manifest_for(scope: &str, state: &Path, selected: &[String]) -> Result<Manifest> {
    if scope != "standalone" || selected.is_empty() {
        bail!("component setup requires standalone and explicit owning slugs");
    }
    let catalog = packaged()?;
    let mut unique = HashSet::new();
    let mut entries = Vec::new();
    for slug in selected {
        if !unique.insert(slug) {
            bail!("duplicate component selection");
        }
        let e = catalog
            .entries
            .iter()
            .find(|e| {
                e.scope == scope && &e.slug == slug && e.role == "owning" && e.operator_eligible
            })
            .ok_or_else(|| {
                anyhow::anyhow!("component selection is not an eligible owning entry")
            })?;
        entries.push(e);
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    let key = format!(
        "project-registration:v1:standalone:{}",
        entries
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>()
            .join(":")
    );
    let registration = wire::Registration {
        schema_version: 1,
        scope: scope.into(),
        projects: entries
            .iter()
            .map(|e| wire::Project {
                id: e.id.clone(),
                slug: e.slug.clone(),
                name: e.name.clone(),
                tenant_id: scope.into(),
                concurrency: 1,
                isolation: "native".into(),
                repository_slug: e.repository_slug.clone(),
                runtime: "local".into(),
            })
            .collect(),
    };
    let state = state
        .canonicalize()
        .map_err(|_| anyhow::anyhow!("setup state directory is unavailable"))?;
    if !state.is_dir() {
        bail!("setup state directory is unavailable");
    }
    let manifest = Manifest {
        installation_id: "hamster-standalone".into(),
        endpoint: "http://127.0.0.1:17307".into(),
        token_file: state.join("config/delivery-admin-token"),
        operations: vec![Operation {
            key,
            kind: "project-registration".into(),
            payload: serde_json::to_value(registration)?,
        }],
    };
    manifest.validate()?;
    Ok(manifest)
}
