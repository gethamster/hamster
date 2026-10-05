//! Register source and execution through their owning service APIs.
use super::{PreparedInstall, archive, core};
use crate::{Client, Manifest, Operation};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Seek, Write},
    path::Path,
    process::Stdio,
};
use uuid::Uuid;
pub(super) const GIT_IDENTITY_SCRIPT: &str = r#"git -C "$1" config --local --get user.name >/dev/null 2>&1 || git -C "$1" config user.name 'System Delivery'; git -C "$1" config --local --get user.email >/dev/null 2>&1 || git -C "$1" config user.email 'system-delivery@localhost';"#;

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
    register_projects(p, &projects)?;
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
        if scope == "foundry" && !p.options.state.join("system-seed.json").exists() {
            let commit = crate::acceptance::source::git(&repository, &["rev-parse", "HEAD"], None)?;
            archive::private_write(
                &p.options.state.join("system-seed.json"),
                &serde_json::to_vec_pretty(
                    &json!({"project_id":projects[0].1,"seed_commit":commit,"upstream":p.manifest["bootstrapSources"]["foundry"]}),
                )?,
            )?;
        }
        let directory = workspace_directory(p, slug);
        let remote = format!("http://deliver-bridge:8090/git/{slug}");
        let script = [
            r#"set -eu; IFS= read -r credential; if [ -d "$1/.git" ]; then [ "$(git -C "$1" remote get-url origin)" = "$2" ]; else GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.extraHeader GIT_CONFIG_VALUE_0="Authorization: Bearer $credential" git clone "$2" "$1" >&2; fi; "#,
            GIT_IDENTITY_SCRIPT,
            r#"git -C "$1" rev-parse HEAD"#,
        ].join(" ");
        let mut input = tempfile::tempfile()?;
        let token = credentials["git_proxy"][slug]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing workspace Git credential"))?;
        ensure!(
            token.bytes().all(|c| c.is_ascii_graphic()),
            "invalid workspace Git credential"
        );
        writeln!(input, "{token}")?;
        input.rewind()?;
        core::compose_stdin(
            p,
            &[
                "exec", "-T", "deliver", "sh", "-c", &script, "--", &directory, &remote,
            ],
            Stdio::from(input),
        )?;
    }
    super::accounts::configure(p, &projects)?;
    super::preview::configure(p)?;
    let manifest = setup_manifest(p, &credentials, &projects)?;
    Client::new(&manifest)?.apply(&manifest)?;
    Ok(())
}
fn workspace_directory(p: &PreparedInstall, slug: &str) -> String {
    if super::container::enabled(p) {
        p.options
            .state
            .join("workspaces")
            .join(slug)
            .to_string_lossy()
            .into_owned()
    } else {
        format!("/workspace/{slug}")
    }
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
                Uuid::new_v5(
                    &Uuid::NAMESPACE_URL,
                    format!("https://horde.sh/installations/{scope}/projects/{slug}").as_bytes(),
                )
                .to_string(),
            )
        })
        .collect()
}
fn setup_manifest(
    p: &PreparedInstall,
    credentials: &Value,
    projects: &[(String, String)],
) -> Result<Manifest> {
    let scope = &p.options.scope;
    let base = if scope == "local" { 17400 } else { 17300 };
    let base = base + u32::from(p.options.port_offset);
    let execution = projects
        .iter()
        .map(|(slug, id)| {
            let token = credentials["git_proxy"][slug]
                .as_str()
                .filter(|token| token.len() >= 32)
                .ok_or_else(|| anyhow::anyhow!("missing scoped execution Git credential"))?;
            Ok(json!({"id":id,"slug":slug,"git_proxy_token":token}))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut operations = vec![
        Operation {
            key: "workspaces".into(),
            kind: "workspace".into(),
            payload: json!({"projects":projects.iter().map(|(slug,id)|json!({"id":id,"slug":slug})).collect::<Vec<_>>()}),
        },
        Operation {
            key: "execution".into(),
            kind: "execution-profile".into(),
            payload: json!({"scope":scope,"projects":execution}),
        },
        Operation {
            key: "storage".into(),
            kind: "storage".into(),
            payload: read_json(&p.options.state.join("config/storage-policy.json"))?,
        },
    ];
    let preview = read_json(&p.options.state.join("config/preview-pipeline.json"))?;
    if preview["projects"]
        .as_array()
        .is_some_and(|projects| !projects.is_empty())
    {
        operations.push(Operation {
            key: "preview-pipeline".into(),
            kind: "preview-pipeline".into(),
            payload: preview,
        });
    }
    Ok(Manifest {
        installation_id: if p.options.port_offset == 0 {
            format!("hamster-{scope}")
        } else {
            format!("hamster-{scope}-install-{}", p.options.port_offset)
        },
        endpoint: format!("http://127.0.0.1:{}", base + 7),
        token_file: p.options.state.join("config/delivery-admin-token"),
        operations,
    })
}
fn read_json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(super) fn call(p: &PreparedInstall, method: &str, payload: &Value) -> Result<Value> {
    let output = core::compose(
        p,
        &[
            "exec",
            "-T",
            "deliver",
            "/usr/local/bin/horde-local",
            "--data-dir",
            "/data/horde",
            "call",
            method,
            &payload.to_string(),
        ],
    )?;
    Ok(serde_json::from_str(&output)?)
}
fn register_projects(p: &PreparedInstall, projects: &[(String, String)]) -> Result<()> {
    register_projects_with(&p.options.scope, projects, |method, payload| {
        call(p, method, payload)
    })
}
pub(crate) fn register_projects_with(
    scope: &str,
    projects: &[(String, String)],
    mut invoke: impl FnMut(&str, &Value) -> Result<Value>,
) -> Result<()> {
    let existing = invoke("project_list", &json!({}))?;
    let existing = existing
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid Delivery project list"))?;
    for (slug, id) in projects {
        if let Some(project) = existing.iter().find(|project| project["id"] == *id) {
            ensure!(
                project["slug"] == *slug && project["tenant_id"] == scope,
                "existing canonical Delivery project binding differs"
            );
        } else {
            invoke(
                "project_create",
                &json!({"id":id,"slug":slug,"name":slug,"tenant_id":scope,"concurrency":1,"isolation":"native"}),
            )?;
        }
        invoke(
            "project_runtime_grant",
            &json!({"project":id,"runtime":"local"}),
        )?;
    }
    Ok(())
}
pub(super) fn private_file_operation(
    p: &PreparedInstall,
    arguments: &[&str],
    content: &[u8],
) -> Result<()> {
    let mut input = tempfile::tempfile()?;
    input.write_all(content)?;
    input.rewind()?;
    let script = r#"set -eu; umask 077; file=$(mktemp); trap 'rm -f "$file"' EXIT; cat > "$file"; /usr/local/bin/horde-local --data-dir /data/horde "$@" "$file""#;
    let mut args = vec!["exec", "-T", "deliver", "sh", "-c", script, "--"];
    args.extend_from_slice(arguments);
    core::compose_stdin(p, &args, Stdio::from(input))?;
    Ok(())
}
