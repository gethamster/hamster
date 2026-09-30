use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::Path};
use system_setup::{Manifest, Operation};
use uuid::Uuid;

// Read only installer-owned inputs. Delivery owns its database, configuration,
// account homes, and all mutations behind the setup API.
fn read_json(path: &Path) -> Result<Value> {
    let file = File::open(path).map_err(|_| anyhow::anyhow!("setup input is unavailable"))?;
    let mut bytes = Vec::new();
    file.take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("cannot read setup input"))?;
    if bytes.len() > 1_048_576 {
        bail!("setup input exceeds size limit");
    }
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid setup input JSON"))
}

fn projects(scope: &str) -> Result<Vec<(&'static str, String)>> {
    let slugs: &[&str] = match scope {
        "local" => &["hello", "calculator", "notes"],
        "foundry" => &["system"],
        _ => bail!("scope must be foundry or local"),
    };
    Ok(slugs
        .iter()
        .map(|slug| {
            let name = format!("https://horde.sh/installations/{scope}/projects/{slug}");
            (
                *slug,
                Uuid::new_v5(&Uuid::NAMESPACE_URL, name.as_bytes()).to_string(),
            )
        })
        .collect())
}

fn operation(key: &str, kind: &str, payload: Value) -> Operation {
    Operation {
        key: key.into(),
        kind: kind.into(),
        payload,
    }
}

pub fn manifest_for(scope: &str, state: &Path, selected: &str) -> Result<Manifest> {
    let projects = projects(scope)?;
    if ![
        "all",
        "execution",
        "workspaces",
        "storage",
        "account-pool",
        "preview-pipeline",
        "operational-observations",
    ]
    .contains(&selected)
    {
        bail!("unknown local setup operation");
    }
    let state = state
        .canonicalize()
        .map_err(|_| anyhow::anyhow!("setup state directory is unavailable"))?;
    let credentials = read_json(&state.join("credentials.json"))?;
    if credentials["scope"].as_str() != Some(scope) {
        bail!("state directory belongs to another scope");
    }
    let mut operations = Vec::new();
    if selected == "all" || selected == "workspaces" {
        operations.push(operation(
            "workspaces",
            "workspace",
            json!({"projects":projects.iter()
            .map(|(slug,id)| json!({"id":id,"slug":slug})).collect::<Vec<_>>()}),
        ));
    }
    if selected == "all" || selected == "execution" {
        let entries = projects
            .iter()
            .map(|(slug, id)| {
                let token = credentials["git_proxy"][slug]
                    .as_str()
                    .filter(|t| t.len() >= 32 && t.bytes().all(|c| c.is_ascii_graphic()))
                    .ok_or_else(|| anyhow::anyhow!("missing or invalid scoped Git credential"))?;
                Ok(json!({"id":id,"slug":slug,"git_proxy_token":token}))
            })
            .collect::<Result<Vec<_>>>()?;
        operations.push(operation(
            "execution",
            "execution-profile",
            json!({"scope":scope,"projects":entries}),
        ));
    }
    if selected == "all" || selected == "storage" {
        operations.push(operation(
            "storage",
            "storage",
            read_json(&state.join("config/storage-policy.json"))?,
        ));
    }
    if selected == "account-pool" {
        operations.push(operation(
            "account-pool",
            "account-pool",
            json!({"scope":scope,
            "projects":projects.iter().map(|(_,id)|id).collect::<Vec<_>>()}),
        ));
    }
    if selected == "preview-pipeline" {
        let policy = read_json(&state.join("config/preview-pipeline.json"))?;
        if policy["scope"].as_str() != Some(scope) {
            bail!("preview pipeline policy belongs to another scope");
        }
        operations.push(operation("preview-pipeline", "preview-pipeline", policy));
    }
    if selected == "operational-observations" {
        let policy = read_json(&state.join("config/operational-observations.json"))?;
        if policy["scope"].as_str() != Some(scope) || policy["schema_version"] != 1 {
            bail!("operational observation policy belongs to another scope/version");
        }
        let sources = policy["projects"]
            .as_array()
            .filter(|items| !items.is_empty() && items.len() <= projects.len())
            .ok_or_else(|| anyhow::anyhow!("invalid operational observation projects"))?;
        let mut configured = std::collections::HashSet::new();
        for source in sources {
            let id = source["project_id"]
                .as_str()
                .filter(|id| projects.iter().any(|(_, owned)| owned == id))
                .filter(|id| configured.insert((*id).to_owned()))
                .ok_or_else(|| anyhow::anyhow!("invalid operational observation project scope"))?;
            if source["tenant_id"].as_str() != Some(scope)
                || source["telemetry_project_id"] != "system-operations"
                || source["diagnostic_thread_id"] != format!("{scope}-operations")
                || source["endpoint"] != "http://signals:8080/v1/observations"
                || source["token_file"] != "/run/system/telemetry/token"
            {
                bail!("invalid installation operational observation boundary");
            }
            operations.push(operation(
                &format!("operational-observations:{id}"),
                "operational-observations",
                source.clone(),
            ));
        }
    }
    let manifest = Manifest {
        installation_id: format!("hamster-{scope}"),
        endpoint: format!(
            "http://127.0.0.1:{}",
            if scope == "local" { 17407 } else { 17307 }
        ),
        token_file: state.join("config/delivery-admin-token"),
        operations,
    };
    manifest.validate()?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{fs, path::PathBuf};
    use uuid::Uuid;

    struct State(PathBuf);
    impl State {
        fn new(scope: &str) -> Self {
            let path = std::env::temp_dir().join(format!("system-local-{}", Uuid::new_v4()));
            fs::create_dir_all(path.join("config")).unwrap();
            let slugs = if scope == "local" {
                vec!["hello", "calculator", "notes"]
            } else {
                vec!["system"]
            };
            let tokens: serde_json::Map<String, Value> = slugs
                .into_iter()
                .map(|s| (s.into(), json!("private-test-token-never-log-this-123456")))
                .collect();
            fs::write(
                path.join("credentials.json"),
                serde_json::to_vec(&json!({"scope":scope,"git_proxy":tokens})).unwrap(),
            )
            .unwrap();
            fs::write(
                path.join("config/storage-policy.json"),
                r#"{"min_free_bytes":4096}"#,
            )
            .unwrap();
            Self(path)
        }
    }
    impl Drop for State {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn operational_observations_are_explicit_and_scope_bound() {
        let state = State::new("foundry");
        fs::write(
            state.0.join("config/operational-observations.json"),
            r#"{"schema_version":1,"scope":"foundry","projects":[{"schema_version":1,"project_id":"cf138992-6bec-59f7-bbe8-8218a9ed3312","enabled":false,"tenant_id":"foundry","telemetry_project_id":"system-operations","diagnostic_thread_id":"foundry-operations","endpoint":"http://signals:8080/v1/observations","token_file":"/run/system/telemetry/token","start_cursor":0}]}"#,
        ).unwrap();
        let manifest = manifest_for("foundry", &state.0, "operational-observations").unwrap();
        assert_eq!(manifest.operations.len(), 1);
        assert_eq!(manifest.operations[0].kind, "operational-observations");
        assert_eq!(manifest.operations[0].payload["tenant_id"], "foundry");
        assert!(
            manifest_for("foundry", &state.0, "all")
                .unwrap()
                .operations
                .iter()
                .all(|op| op.kind != "operational-observations")
        );
        assert!(manifest_for("local", &state.0, "operational-observations").is_err());
        fs::write(
            state.0.join("config/operational-observations.json"),
            r#"{"tenant_id":"local"}"#,
        )
        .unwrap();
        assert!(manifest_for("foundry", &state.0, "operational-observations").is_err());
    }

    #[test]
    fn preview_pipeline_is_explicit_and_has_its_own_component_operation() {
        let state = State::new("local");
        fs::write(
            state.0.join("config/preview-pipeline.json"),
            r#"{"schema_version":1,"scope":"local","projects":[]}"#,
        )
        .unwrap();
        let manifest = manifest_for("local", &state.0, "preview-pipeline").unwrap();
        assert_eq!(manifest.operations.len(), 1);
        assert_eq!(manifest.operations[0].kind, "preview-pipeline");
        assert_eq!(manifest.operations[0].payload["scope"], "local");
        assert!(
            manifest_for("local", &state.0, "all")
                .unwrap()
                .operations
                .iter()
                .all(|op| op.kind != "preview-pipeline")
        );
    }

    #[test]
    fn default_setup_preserves_project_identity_and_excludes_account_pool() {
        let state = State::new("local");
        let value = manifest_for("local", &state.0, "all").unwrap();
        assert_eq!(value.endpoint, "http://127.0.0.1:17407");
        assert_eq!(
            value
                .operations
                .iter()
                .map(|o| o.kind.as_str())
                .collect::<Vec<_>>(),
            ["workspace", "execution-profile", "storage"]
        );
        let projects = value.operations[0].payload["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 3);
        assert_eq!(
            projects[0]["id"],
            Uuid::new_v5(
                &Uuid::NAMESPACE_URL,
                b"https://horde.sh/installations/local/projects/hello"
            )
            .to_string()
        );
        assert_eq!(
            value.token_file,
            state
                .0
                .canonicalize()
                .unwrap()
                .join("config/delivery-admin-token")
        );
        value.validate().unwrap();
    }

    #[test]
    fn account_pool_is_explicit_and_scope_bound() {
        let state = State::new("foundry");
        let value = manifest_for("foundry", &state.0, "account-pool").unwrap();
        assert_eq!(value.endpoint, "http://127.0.0.1:17307");
        assert_eq!(value.operations.len(), 1);
        assert_eq!(value.operations[0].payload["scope"], "foundry");
        assert!(manifest_for("local", &state.0, "all").is_err());
        assert!(manifest_for("production", &state.0, "all").is_err());
    }

    #[test]
    fn unrelated_settings_are_not_required_for_filtered_operations() {
        let state = State::new("local");
        fs::remove_file(state.0.join("config/storage-policy.json")).unwrap();
        fs::write(state.0.join("credentials.json"), r#"{"scope":"local"}"#).unwrap();
        assert!(manifest_for("local", &state.0, "workspaces").is_ok());
        assert!(manifest_for("local", &state.0, "execution").is_err());
        assert!(manifest_for("local", &state.0, "storage").is_err());
        assert!(manifest_for("local", &state.0, "shell").is_err());
    }

    #[test]
    fn malformed_private_input_is_not_echoed() {
        let state = State::new("local");
        let secret = "sensitive-value-that-must-not-be-printed";
        fs::write(state.0.join("credentials.json"), secret).unwrap();
        let error = manifest_for("local", &state.0, "all")
            .err()
            .unwrap()
            .to_string();
        assert!(!error.contains(secret));
    }
}
