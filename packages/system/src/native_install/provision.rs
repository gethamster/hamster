//! Reconcile canonical source and execution through the native component owners.
use super::*;
use crate::install::{PreparedInstall, accounts, provision};
use std::{io::Write, process::Command};
struct Delivery<'a> {
    catalog: &'a Catalog,
    state: &'a Path,
}
impl Delivery<'_> {
    fn service(&self) -> Result<&str> {
        ["horde", "delivery"]
            .into_iter()
            .find(|name| self.catalog.profile.services.contains_key(*name))
            .context("native Delivery service missing")
    }
    fn command(&self, args: &[&str]) -> Result<Command> {
        let name = self.service()?;
        let mut profile = self.catalog.profile.clone();
        let service = profile
            .services
            .get_mut(name)
            .context("native Delivery missing")?;
        let index = service
            .arguments
            .iter()
            .position(|arg| arg == "--data-dir")
            .context("native Delivery data root missing")?;
        let root = service
            .arguments
            .get(index + 1)
            .context("native Delivery data root missing")?
            .clone();
        service.arguments = vec!["--data-dir".into(), root];
        service
            .arguments
            .extend(args.iter().map(|arg| (*arg).into()));
        native_profile::launch::command(&profile, name, self.state)
    }
    fn data_root(&self) -> Result<PathBuf> {
        let service = &self.catalog.profile.services[self.service()?];
        let index = service
            .arguments
            .iter()
            .position(|arg| arg == "--data-dir")
            .context("Delivery data root missing")?;
        let root = PathBuf::from(
            service
                .arguments
                .get(index + 1)
                .context("Delivery data root missing")?,
        );
        ensure!(
            root.starts_with(self.state),
            "Delivery data must stay in private native state"
        );
        Ok(root)
    }
}
impl accounts::Backend for Delivery<'_> {
    fn call(&self, method: &str, payload: &Value) -> Result<Value> {
        let output = self
            .command(&["call", method, &payload.to_string()])?
            .output()?;
        ensure!(
            output.status.success(),
            "native Delivery {method} request failed"
        );
        serde_json::from_slice(&output.stdout).context("invalid native Delivery response")
    }
    fn private_file(&self, arguments: &[&str], content: &[u8]) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(self.state)?;
        file.write_all(content)?;
        let mut args = arguments.to_vec();
        args.push(
            file.path()
                .to_str()
                .context("private credential path encoding")?,
        );
        let output = self.command(&args)?.output()?;
        ensure!(
            output.status.success(),
            "native Delivery private credential/configuration request failed"
        );
        Ok(())
    }
    fn configuration(&self, project: &str) -> Result<Option<String>> {
        let path = paths::under(
            &self.data_root()?,
            &format!("projects/{project}/config.toml"),
        )?;
        if path.exists() {
            Ok(Some(fs::read_to_string(path)?))
        } else {
            Ok(None)
        }
    }
}
fn prepared(catalog: &Catalog, options: &InstallOptions) -> Result<PreparedInstall> {
    let applications = catalog
        .applications
        .as_ref()
        .context("native application identities missing")?;
    fn root(c: &Catalog, state: &Path, key: &str, path: &str) -> Result<PathBuf> {
        let artifact = c
            .profile
            .artifacts
            .get(key)
            .context("application archive missing")?;
        paths::under(
            &paths::under(state, &format!("artifacts/{}", artifact.sha256))?,
            path,
        )
    }
    Ok(PreparedInstall {
        options: options.clone(),
        manifest: applications.manifest.clone(),
        release_root: options.state.join("catalog"),
        resources_root: options.state.join("resources"),
        studio_root: root(
            catalog,
            &options.state,
            &applications.studio_artifact,
            &applications.studio_path,
        )?,
        agent_root: root(
            catalog,
            &options.state,
            &applications.agent_artifact,
            &applications.agent_path,
        )?,
    })
}
pub(super) fn reconcile(catalog: &Catalog, options: &InstallOptions) -> Result<()> {
    if catalog.applications.is_none() {
        return Ok(());
    }
    use accounts::Backend;
    let state = &options.state;
    let p = prepared(catalog, options)?;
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
    let delivery = Delivery { catalog, state };
    let projects = provision::projects(&options.scope);
    provision::register_projects_with(&options.scope, &projects, |method, payload| {
        delivery.call(method, payload)
    })?;
    let sources = crate::resources::examples()?;
    for (slug, id) in &projects {
        let repository = paths::under(state, &format!("repositories/{slug}"))?;
        if !repository.join(".git").is_dir() {
            if options.scope == "local" {
                crate::acceptance::source::seed_repository(
                    &repository,
                    &sources.path().join(slug),
                    &sources.path().join("build.Dockerfile"),
                )?;
            } else {
                let artifact = catalog
                    .source_artifact
                    .as_ref()
                    .and_then(|name| catalog.profile.artifacts.get(name))
                    .context("Foundry native source archive missing")?;
                let root = paths::under(state, &format!("artifacts/{}", artifact.sha256))?;
                let source = if let Some(path) = &catalog.source_path {
                    paths::under(&root, path)?
                } else {
                    root
                };
                crate::acceptance::source::seed_repository(
                    &repository,
                    &source,
                    &source.join("Dockerfile"),
                )?;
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
        let workspace = paths::under(state, &format!("workspaces/{slug}"))?;
        paths::private_directory(workspace.parent().context("workspace parent missing")?)?;
        let bridge_port = catalog
            .profile
            .services
            .get("bridge")
            .and_then(|service| service.ports.get("http"))
            .context("native bridge port missing")?;
        let origin = format!("http://127.0.0.1:{bridge_port}/git/{slug}");
        let credential = credentials["git_proxy"][slug]
            .as_str()
            .context("scoped workspace Git credential missing")?;
        if !workspace.join(".git").is_dir() {
            crate::acceptance::source::git(
                state,
                &[
                    "clone",
                    &origin,
                    workspace.to_str().context("workspace path encoding")?,
                ],
                Some(credential),
            )?;
        }
        ensure!(
            crate::acceptance::source::git(&workspace, &["remote", "get-url", "origin"], None)?
                == origin,
            "native project workspace origin differs from its owning bridge"
        );
        for (key, value) in [
            ("user.name", "System Delivery"),
            ("user.email", "system-delivery@localhost"),
        ] {
            let output = Command::new("git")
                .arg("-C")
                .arg(&workspace)
                .args(["config", "--local", "--get", key])
                .output()?;
            if output.status.code() == Some(1) {
                crate::acceptance::source::git(
                    &workspace,
                    &["config", "--local", key, value],
                    None,
                )?;
            } else {
                ensure!(
                    output.status.success(),
                    "cannot inspect native committer identity"
                );
            }
        }
        delivery.call("project_repo_add", &json!({"project":id,"path":workspace}))?;
    }
    accounts::configure_with(&p, &projects, &delivery)?;
    setup(catalog, options, &credentials, &projects)?;
    Ok(())
}

fn setup(
    catalog: &Catalog,
    options: &InstallOptions,
    credentials: &Value,
    projects: &[(String, String)],
) -> Result<()> {
    use crate::{Client, Manifest, Operation};
    let service = catalog
        .profile
        .services
        .get("horde-setup")
        .context("native Delivery setup service missing")?;
    let port = service
        .ports
        .get("http")
        .context("native setup port missing")?;
    let context = setup_context(
        catalog,
        Delivery {
            catalog,
            state: &options.state,
        }
        .service()?,
    )?;
    let execution = projects
        .iter()
        .map(|(slug, id)| {
            let token = credentials["git_proxy"][slug]
                .as_str()
                .filter(|token| token.len() >= 32)
                .context("execution Git credential missing")?;
            Ok(json!({"id":id,"slug":slug,"git_proxy_token":token}))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut operations = vec![
        Operation {
            key: format!("workspaces-{context}"),
            kind: "workspace".into(),
            payload: json!({"projects":projects.iter().map(|(slug,id)| json!({"id":id,"slug":slug})).collect::<Vec<_>>()}),
        },
        Operation {
            key: format!("execution-{context}"),
            kind: "execution-profile".into(),
            payload: json!({"scope":options.scope,"projects":execution}),
        },
    ];
    if let Some(policy) = &catalog.preview_pipeline {
        ensure!(
            policy["scope"] == options.scope,
            "native preview scope differs"
        );
        operations.push(preview_operation(&context, policy));
    }
    let manifest = Manifest {
        installation_id: format!("hamster-{}-native-{}", options.scope, options.port_offset),
        endpoint: format!("http://127.0.0.1:{port}"),
        token_file: paths::under(&options.state, "config/delivery-admin-token")?,
        operations,
    };
    Client::new(&manifest)?.apply(&manifest)?;
    Ok(())
}

pub(super) fn setup_context(catalog: &Catalog, delivery: &str) -> Result<String> {
    use sha2::{Digest, Sha256};
    let service = catalog
        .profile
        .services
        .get(delivery)
        .context("native Delivery service missing")?;
    let artifact = catalog
        .profile
        .artifacts
        .get(&service.artifact)
        .context("native Delivery archive missing")?;
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(
            service,
            artifact,
            catalog.profile.artifacts.get("system-helper")
        ))?)
    ))
}

pub(super) fn preview_operation(context: &str, policy: &Value) -> crate::Operation {
    crate::Operation {
        key: format!("preview-pipeline-{context}"),
        kind: "preview-pipeline".into(),
        payload: policy.clone(),
    }
}
