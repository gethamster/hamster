//! Reconcile canonical project source through the native Git service.
use super::*;
use crate::install::provision;
pub(super) fn reconcile(catalog: &Catalog, options: &InstallOptions) -> Result<()> {
    if catalog.applications.is_none() {
        return Ok(());
    }
    let state = &options.state;
    let credentials: Value =
        serde_json::from_slice(&fs::read(paths::under(state, "credentials.json")?)?)?;
    let port = *catalog
        .profile
        .services
        .get("walgit")
        .and_then(|s| s.ports.get("http"))
        .context("WALGIT native HTTP port missing")?;
    let token = credentials["git_operator"]
        .as_str()
        .context("Git operator credential missing")?;
    crate::git_setup::register_at(&options.scope, token, &format!("http://127.0.0.1:{port}"))?;
    let sources = crate::resources::examples()?;
    for (slug, _) in &provision::projects(&options.scope) {
        let repository = paths::under(state, &format!("repositories/{slug}"))?;
        if !repository.join(".git").is_dir() {
            if options.scope == "local" {
                crate::acceptance::source::seed_native_repository(
                    &repository,
                    &sources.path().join(slug),
                )?;
            } else {
                let artifact = catalog
                    .source_artifact
                    .as_ref()
                    .and_then(|name| catalog.profile.artifacts.get(name))
                    .context("Studio native source archive missing")?;
                let root = paths::under(state, &format!("artifacts/{}", artifact.sha256))?;
                let source = if let Some(path) = &catalog.source_path {
                    paths::under(&root, path)?
                } else {
                    root
                };
                crate::acceptance::source::seed_native_repository(&repository, &source)?;
            }
        }
        let remote = format!("http://127.0.0.1:{port}/{}/{slug}.git", options.scope);
        let refs = crate::acceptance::source::git(
            &repository,
            &["ls-remote", &remote, "refs/heads/main"],
            Some(token),
        )?;
        if refs.is_empty() {
            crate::acceptance::source::git(&repository, &["push", &remote, "main"], Some(token))?;
        }
    }
    Ok(())
}
