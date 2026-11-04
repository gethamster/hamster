use super::*;
use std::{cell::RefCell, os::unix::fs::PermissionsExt, path::Path};

#[derive(Default)]
struct Fake {
    calls: RefCell<Vec<(String, Value)>>,
    writes: RefCell<Vec<(Vec<String>, Value)>>,
    existing: Vec<Value>,
    configuration: Option<String>,
    ungranted: Option<String>,
}
impl Backend for Fake {
    fn call(&self, method: &str, payload: &Value) -> Result<Value> {
        self.calls
            .borrow_mut()
            .push((method.into(), payload.clone()));
        Ok(match method {
            "account_list" if self.ungranted.as_deref() == payload["project"].as_str() => {
                json!({"accounts":[]})
            }
            "account_list" => json!({"accounts":self.existing}),
            "account_create" => {
                json!({"id":"tuara-account","owner_project":"owner","name":payload["name"],"provider":payload["provider"],"auth_mode":payload["auth_mode"],"base_url":payload["base_url"],"credential_version":0})
            }
            "account_grant" => json!({}),
            _ => anyhow::bail!("unexpected method"),
        })
    }
    fn private_file(&self, arguments: &[&str], content: &[u8]) -> Result<()> {
        let value = serde_json::from_slice(content)
            .unwrap_or_else(|_| json!(String::from_utf8(content.to_vec()).unwrap()));
        self.writes
            .borrow_mut()
            .push((arguments.iter().map(|arg| (*arg).into()).collect(), value));
        Ok(())
    }
    fn configuration(&self, _project: &str) -> Result<Option<String>> {
        Ok(self.configuration.clone())
    }
}
fn candidate(root: &Path) -> PreparedInstall {
    let canonical = root.canonicalize().unwrap();
    let root = canonical.as_path();
    let config = root.join("input.json");
    fs::write(&config, b"{}").unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    fs::create_dir(root.join("apps")).unwrap();
    fs::write(
        root.join("apps/runtime.json"),
        serde_json::to_vec(&json!({"native_env":{
        "TUARA_API_KEY":"synthetic-tuara-key","OPENAI_API_KEY":"unrelated-openai-key"}}))
        .unwrap(),
    )
    .unwrap();
    PreparedInstall {
        options: super::super::InstallOptions {
            track: None,
            scope: "standalone".into(),
            state: root.into(),
            source: super::super::ReleaseSource::Directory(root.into()),
            port_offset: 0,
            config: Some(config),
        },
        manifest: json!({"applications":{"agent":{"standalone":{"execution":{"modelProvider":"tuara","modelId":"google/gemini-4-argon"}}}}}),
        release_root: root.into(),
        studio_root: root.into(),
        agent_root: root.into(),
        resources_root: root.into(),
    }
}
fn projects() -> Vec<(String, String)> {
    vec![
        ("system".into(), "owner".into()),
        ("hello".into(), "child".into()),
    ]
}

#[path = "accounts_selection_tests.rs"]
mod selection;

#[test]
fn missing_model_access_does_not_create_or_modify_delivery_accounts() {
    let directory = tempfile::tempdir().unwrap();
    let p = candidate(directory.path());
    fs::write(
        p.options.state.join("apps/runtime.json"),
        br#"{"native_env":{"SYSTEM_SETUP_ONLY":"1"}}"#,
    )
    .unwrap();
    let backend = Fake::default();
    configure_with(&p, &projects(), &backend).unwrap();
    assert!(backend.calls.borrow().is_empty());
    assert!(backend.writes.borrow().is_empty());
}

#[test]
fn provider_recipe_keeps_codex_defaults_and_separates_tuara_model_overrides() {
    for provider in ["chatgpt", "openai"] {
        let recipe =
            ProviderRecipe::select(&json!({"modelProvider":provider}), &Default::default())
                .unwrap();
        assert_eq!(recipe.kind, "codex");
        assert_eq!(recipe.model, "gpt-5.6-sol");
        assert_eq!(
            recipe.mode,
            if provider == "chatgpt" {
                "login"
            } else {
                "api"
            }
        );
    }
    let execution = json!({"modelProvider":"tuara","modelId":"google/gemini-4-argon"});
    let mut input = std::collections::BTreeMap::from([(
        "SYSTEM_DELIVERY_CODEX_MODEL".into(),
        "gpt-6-astra".into(),
    )]);
    assert_eq!(
        ProviderRecipe::select(&execution, &input).unwrap().model,
        "google/gemini-4-argon"
    );
    input.insert(
        "SYSTEM_DELIVERY_MODEL".into(),
        "google/another-exact-model".into(),
    );
    assert_eq!(
        ProviderRecipe::select(&execution, &input).unwrap().model,
        "google/another-exact-model"
    );
    input.insert("SYSTEM_DELIVERY_MODEL".into(), "https://host/model".into());
    assert!(ProviderRecipe::select(&execution, &input).is_err());
    assert!(
        ProviderRecipe::select(&json!({"modelProvider":"unknown"}), &Default::default()).is_err()
    );
}

#[test]
fn tuara_enrollment_uses_owning_api_account_and_routes_every_coding_role() {
    let directory = tempfile::tempdir().unwrap();
    let p = candidate(directory.path());
    let backend = Fake {
        existing: vec![
            json!({"id":"old-codex","name":"system-install-codex","credential_version":1}),
        ],
        ..Default::default()
    };
    configure_with(&p, &projects(), &backend).unwrap();
    let calls = backend.calls.borrow();
    let created = &calls
        .iter()
        .find(|(name, _)| name == "account_create")
        .unwrap()
        .1;
    assert_eq!(
        created,
        &json!({"project":"owner","name":"system-install-tuara","provider":"tuara","auth_mode":"api","base_url":"https://tuara.com/router/v1","concurrency":1})
    );
    let writes = backend.writes.borrow();
    assert_eq!(
        writes[0].0,
        [
            "--project",
            "owner",
            "account",
            "credential-set",
            "tuara-account"
        ]
    );
    assert_eq!(
        writes[0].1,
        json!({"kind":"api_key","secret":"synthetic-tuara-key","metadata":{}})
    );
    for (_, value) in &writes[1..] {
        let config = value.as_str().unwrap();
        assert!(config.contains("[providers.tuara]\nkind = \"tuara\""));
        assert!(config.contains("model = \"google/gemini-4-argon\""));
        assert!(config.contains("api_key_env = \"TUARA_API_KEY\""));
        assert!(config.contains("stream = false"));
        assert!(!config.contains("[providers.codex]"));
        assert_eq!(config.matches("provider = \"tuara\"").count(), 5);
        assert_eq!(config.matches("account = \"tuara-account\"").count(), 6);
    }
    assert!(
        calls
            .iter()
            .any(|(method, payload)| method == "account_grant"
                && payload["account"] == "tuara-account"
                && payload["project"] == "child")
    );
}

#[test]
fn tuara_enrollment_rejects_same_name_account_with_another_endpoint() {
    let directory = tempfile::tempdir().unwrap();
    let p = candidate(directory.path());
    let backend = Fake {
        existing: vec![
            json!({"id":"wrong","owner_project":"owner","name":"system-install-tuara","provider":"tuara","auth_mode":"api","base_url":"https://another.example/v1","credential_version":1}),
        ],
        ..Default::default()
    };
    assert!(configure_with(&p, &projects(), &backend).is_err());
    assert!(backend.writes.borrow().is_empty());
}

#[test]
fn tuara_enrollment_holds_operator_profiles_instead_of_retaining_a_codex_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let p = candidate(directory.path());
    let backend = Fake {
        configuration: Some("[providers.codex]\nkind=\"codex\"\n# operator-owned".into()),
        ..Default::default()
    };
    assert!(configure_with(&p, &projects(), &backend).is_err());
    assert!(
        backend
            .writes
            .borrow()
            .iter()
            .all(|(args, _)| !args.iter().any(|arg| arg == "configure"))
    );
}

#[test]
fn generated_tuara_profile_moves_forward_to_the_canonical_key_name() {
    let recipe = ProviderRecipe::select(
        &json!({"modelProvider":"tuara","modelId":"google/gemini-4-argon"}),
        &Default::default(),
    )
    .unwrap();
    let current = provider_configuration("account", &recipe, &recipe.model);
    let old = current.replace("TUARA_API_KEY", "STUDIO_TUARA_API_KEY");
    assert_eq!(
        configuration_update_from(Some(&old), &current, &current),
        Some(current.as_str())
    );
    let customized = format!("{old}# custom operator profile\n");
    assert!(configuration_update_from(Some(&customized), &current, &current).is_none());
}
