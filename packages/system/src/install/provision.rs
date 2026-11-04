//! Register canonical project source through the owning Git service.
use super::{PreparedInstall, archive};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::fs;

pub fn reconcile(p: &PreparedInstall) -> Result<()> {
    super::container::configure_release(p)?;
    let scope = &p.options.scope;
    let credentials: Value =
        serde_json::from_slice(&fs::read(p.options.state.join("credentials.json"))?)?;
    let base = if scope == "local" { 17400 } else { 17300 };
    let base = base + u32::from(p.options.port_offset);
    let token = credentials["git_operator"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing Git operator credential"))?;
    crate::git_setup::register_at(scope, token, &format!("http://127.0.0.1:{}", base + 5))?;
    let projects = projects(scope);
    let repositories = p.options.state.join("repositories");
    archive::private_directory(&repositories)?;
    for (slug, _) in &projects {
        let repository = repositories.join(slug);
        if !repository.join(".git").is_dir() {
            let examples = p.resources_root.join("examples/local-projects");
            let source = if scope == "local" {
                examples.join(slug)
            } else {
                p.release_root.join("bootstrap-source")
            };
            ensure!(
                source.is_dir(),
                "selected distribution is missing the canonical source for project {slug}"
            );
            let recipe = if scope == "local" {
                examples.join("build.Dockerfile")
            } else {
                source.join("Dockerfile")
            };
            crate::acceptance::source::seed_repository(&repository, &source, &recipe)?;
        }
        let remote = format!("http://127.0.0.1:{}/{scope}/{slug}.git", base + 5);
        let refs = crate::acceptance::source::git(
            &repository,
            &["ls-remote", &remote, "refs/heads/main"],
            Some(token),
        )?;
        if refs.is_empty() {
            crate::acceptance::source::git(&repository, &["push", &remote, "main"], Some(token))?;
        }
        if scope == "standalone" && !p.options.state.join("system-seed.json").exists() {
            let commit = crate::acceptance::source::git(&repository, &["rev-parse", "HEAD"], None)?;
            archive::private_write(
                &p.options.state.join("system-seed.json"),
                &serde_json::to_vec_pretty(
                    &json!({"project_id":projects[0].1,"seed_commit":commit,"upstream":p.manifest["bootstrapSources"]["standalone"]}),
                )?,
            )?;
        }
    }
    Ok(())
}
pub(crate) fn projects(scope: &str) -> Vec<(String, String)> {
    let slugs: &[&str] = if scope == "local" {
        &["hello", "calculator", "notes"]
    } else {
        &["system"]
    };
    slugs
        .iter()
        .map(|slug| {
            (
                (*slug).into(),
                crate::component_catalog::project_id(scope, slug),
            )
        })
        .collect()
}
