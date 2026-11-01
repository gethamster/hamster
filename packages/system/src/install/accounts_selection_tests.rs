use super::*;
const SELECTED: &str = "11111111-2222-4333-8444-555555555555";

fn selected(root: &Path) -> (PreparedInstall, Fake) {
    let p = candidate(root);
    fs::write(
        p.options.config.as_ref().unwrap(),
        json!({"SYSTEM_DELIVERY_ACCOUNT_ID":SELECTED}).to_string(),
    )
    .unwrap();
    let recipe = ProviderRecipe::select(
        &p.manifest["applications"]["agent"]["standalone"]["execution"],
        &Default::default(),
    )
    .unwrap();
    let config = provider_configuration(SELECTED, &recipe, &recipe.model)
        .replace("providers.tuara", "providers.studio-tuara-argon")
        .replace("provider = \"tuara\"", "provider = \"studio-tuara-argon\"");
    let backend = Fake {
        existing: vec![
            json!({"id":SELECTED,"owner_project":"owner","name":"operator-existing-tuara","provider":"tuara","auth_mode":"api","base_url":"https://tuara.com/router/v1","state":"active","authenticated":1,"credential_version":2,"expires_at":null}),
        ],
        configuration: Some(config),
        ..Default::default()
    };
    (p, backend)
}

#[test]
fn explicitly_selected_existing_account_and_named_profile_are_reused_without_effects() {
    let directory = tempfile::tempdir().unwrap();
    let (p, mut backend) = selected(directory.path());
    backend.configuration.as_mut().unwrap().push_str("\n[executors.simulated]\nprovider = \"simulated\"\n[providers.simulated]\nkind = \"simulated\"\n[automatic_delivery]\nenabled = false\n[fallbacks]\nworker = \"native\"\n");
    let before = backend.configuration.clone();
    configure_with(&p, &projects(), &backend).unwrap();
    configure_with(&p, &projects(), &backend).unwrap();
    assert_eq!(backend.configuration, before);
    assert!(backend.writes.borrow().is_empty());
    assert_eq!(
        backend
            .calls
            .borrow()
            .iter()
            .map(|(method, payload)| (method.as_str(), payload["project"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        vec![
            ("account_list", "owner"),
            ("account_list", "child"),
            ("account_list", "owner"),
            ("account_list", "child")
        ]
    );
}

#[test]
fn selected_account_identity_grants_and_profile_mismatches_hold_without_effects() {
    for case in [
        "missing",
        "duplicate",
        "owner",
        "provider",
        "auth_mode",
        "endpoint",
        "inactive",
        "unauthenticated",
        "unprovisioned",
        "expired",
        "grant",
        "missing-profile",
        "model",
        "role-account",
        "role-model",
        "typed-account",
        "typed-model",
        "typed-provider",
        "typed-provider-account",
        "typed-fallbacks",
        "program",
        "extra-body",
        "stream",
        "codex-override",
        "fallback",
        "fallback-cycle",
        "malformed",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let (p, mut backend) = selected(directory.path());
        match case {
            "missing" => backend.existing.clear(),
            "duplicate" => backend.existing.push(backend.existing[0].clone()),
            "owner" => backend.existing[0]["owner_project"] = json!("another-owner"),
            "provider" => backend.existing[0]["provider"] = json!("codex"),
            "auth_mode" => backend.existing[0]["auth_mode"] = json!("login"),
            "endpoint" => backend.existing[0]["base_url"] = json!("https://other.example/v1"),
            "inactive" => backend.existing[0]["state"] = json!("disabled"),
            "unauthenticated" => backend.existing[0]["authenticated"] = json!(0),
            "unprovisioned" => backend.existing[0]["credential_version"] = json!(0),
            "expired" => backend.existing[0]["expires_at"] = json!(1),
            "grant" => backend.ungranted = Some("child".into()),
            "missing-profile" => backend.configuration = None,
            "model" => {
                backend.configuration = backend
                    .configuration
                    .map(|c| c.replace("google/gemini-4-argon", "google/other"))
            }
            "role-account" => {
                backend.configuration = backend.configuration.map(|c| {
                    let mut config: toml::Value = c.parse().unwrap();
                    config["executors"]["worker"]["account"] = "another-account".into();
                    toml::to_string(&config).unwrap()
                });
            }
            "role-model" => {
                backend.configuration = backend.configuration.map(|c| {
                    c.replace(
                        "[executors.worker]\n",
                        "[executors.worker]\nmodel = \"another-model\"\n",
                    )
                })
            }
            "typed-account"
            | "typed-model"
            | "typed-provider"
            | "typed-provider-account"
            | "typed-fallbacks" => {
                backend.configuration = backend.configuration.map(|c| {
                    let mut config: toml::Value = c.parse().unwrap();
                    match case {
                        "typed-account" => config["executors"]["worker"]["account"] = 42.into(),
                        "typed-model" => {
                            config["executors"]["worker"]
                                .as_table_mut()
                                .unwrap()
                                .insert("model".into(), false.into());
                        }
                        "typed-provider" => config["executors"]["worker"]["provider"] = 42.into(),
                        "typed-provider-account" => {
                            config["providers"]["studio-tuara-argon"]["account"] = 42.into()
                        }
                        _ => {
                            config
                                .as_table_mut()
                                .unwrap()
                                .insert("fallbacks".into(), 42.into());
                        }
                    }
                    toml::to_string(&config).unwrap()
                });
            }
            "program" => {
                backend.configuration = backend.configuration.map(|c| {
                    c.replace(
                        "kind = \"tuara\"",
                        "kind = \"tuara\"\nprogram = \"foreign-command\"",
                    )
                })
            }
            "extra-body" => {
                backend.configuration = backend.configuration.map(|c| {
                    c.replace(
                        "stream = false",
                        "stream = false\nextra_body = { model = \"another-model\" }",
                    )
                })
            }
            "stream" => {
                backend.configuration = backend
                    .configuration
                    .map(|c| c.replace("stream = false", "stream = true"))
            }
            "codex-override" => {
                backend.configuration = backend.configuration.map(|c| {
                    c.replace(
                        "[executors.codex]\nprovider = \"studio-tuara-argon\"",
                        "[executors.codex]\nprovider = \"codex\"",
                    )
                })
            }
            "fallback" => backend.configuration.as_mut().unwrap().push_str(
                "\n[fallbacks]\nworker = \"foreign\"\n[executors.foreign]\nprovider = \"codex\"\n",
            ),
            "fallback-cycle" => backend
                .configuration
                .as_mut()
                .unwrap()
                .push_str("\n[fallbacks]\nworker = \"native\"\nnative = \"worker\"\n"),
            _ => backend.configuration = Some("invalid!".into()),
        }
        assert!(configure_with(&p, &projects(), &backend).is_err(), "{case}");
        assert!(backend.writes.borrow().is_empty(), "{case}");
        assert!(
            backend
                .calls
                .borrow()
                .iter()
                .all(|(method, _)| method == "account_list"),
            "{case}"
        );
    }
}

#[test]
fn invalid_selector_or_wrong_provider_fails_before_inventory() {
    for (provider, id) in [("tuara", "not-an-id"), ("chatgpt", SELECTED), ("tuara", "")] {
        let directory = tempfile::tempdir().unwrap();
        let (mut p, backend) = selected(directory.path());
        p.manifest["applications"]["agent"]["standalone"]["execution"]["modelProvider"] =
            json!(provider);
        fs::write(
            p.options.config.as_ref().unwrap(),
            json!({"SYSTEM_DELIVERY_ACCOUNT_ID":id}).to_string(),
        )
        .unwrap();
        assert!(configure_with(&p, &projects(), &backend).is_err());
        assert!(backend.calls.borrow().is_empty());
        assert!(backend.writes.borrow().is_empty());
    }
}

#[test]
fn restart_reuses_retained_selection_without_the_original_private_input() {
    let directory = tempfile::tempdir().unwrap();
    let (mut p, backend) = selected(directory.path());
    configure_with(&p, &projects(), &backend).unwrap();
    let path = directory
        .path()
        .join("config/delivery-account-selection.json");
    let before = fs::read(&path).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!String::from_utf8_lossy(&before).contains("synthetic-tuara-key"));
    p.options.config = None;
    configure_with(&p, &projects(), &backend).unwrap();
    assert_eq!(fs::read(path).unwrap(), before);
    assert!(backend.writes.borrow().is_empty());
    assert!(
        backend
            .calls
            .borrow()
            .iter()
            .all(|(method, _)| method == "account_list")
    );
}

#[test]
fn publication_interruptions_reconcile_without_remote_mutations_or_new_binding() {
    for phase in ["before", "after"] {
        let directory = tempfile::tempdir().unwrap();
        let (mut p, backend) = selected(directory.path());
        super::super::selection::fail_at(phase);
        assert!(configure_with(&p, &projects(), &backend).is_err());
        let path = directory
            .path()
            .join("config/delivery-account-selection.json");
        assert_eq!(path.exists(), phase == "after");
        let previous = fs::read(&path).ok();
        if phase == "after" {
            p.options.config = None;
        }
        configure_with(&p, &projects(), &backend).unwrap();
        if let Some(previous) = previous {
            assert_eq!(fs::read(&path).unwrap(), previous);
        }
        assert!(backend.writes.borrow().is_empty());
        assert!(
            backend
                .calls
                .borrow()
                .iter()
                .all(|(method, _)| method == "account_list")
        );
    }
}

#[test]
fn retained_selection_corruption_identity_changes_and_aliases_never_fall_back() {
    for case in [
        "corrupt",
        "duplicate",
        "scope",
        "owner",
        "provider",
        "endpoint",
        "schema",
        "selector",
        "model",
        "package",
        "permissions",
        "symlink",
        "hardlink",
        "new-grant",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let (mut p, mut backend) = selected(directory.path());
        configure_with(&p, &projects(), &backend).unwrap();
        let path = directory
            .path()
            .join("config/delivery-account-selection.json");
        let mut row: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        match case {
            "scope" => row["scope"] = json!("another"),
            "owner" => row["owner"] = json!("another"),
            "provider" => row["provider"] = json!("codex"),
            "endpoint" => row["baseUrl"] = json!("https://foreign.example/v1"),
            "schema" => row["schemaVersion"] = json!(2),
            "selector" => fs::write(
                p.options.config.as_ref().unwrap(),
                json!({"SYSTEM_DELIVERY_ACCOUNT_ID":"aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"})
                    .to_string(),
            )
            .unwrap(),
            "model" => fs::write(
                p.options.config.as_ref().unwrap(),
                json!({"SYSTEM_DELIVERY_MODEL":"google/another-model"}).to_string(),
            )
            .unwrap(),
            "package" => {
                p.manifest["applications"]["agent"]["standalone"]["execution"]["modelId"] =
                    json!("google/new-package-model")
            }
            "new-grant" => backend.ungranted = Some("child".into()),
            _ => {}
        }
        fs::write(&path, row.to_string()).unwrap();
        match case {
            "corrupt" => fs::write(&path, "{invalid").unwrap(),
            "duplicate" => fs::write(
                &path,
                format!(
                    "{{\"schemaVersion\":1,{}",
                    row.to_string().trim_start_matches('{')
                ),
            )
            .unwrap(),
            "permissions" => fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap(),
            "symlink" => {
                fs::rename(&path, directory.path().join("original.json")).unwrap();
                std::os::unix::fs::symlink("../original.json", &path).unwrap();
            }
            "hardlink" => fs::hard_link(&path, directory.path().join("alias.json")).unwrap(),
            _ => {}
        }
        backend.calls.borrow_mut().clear();
        assert!(configure_with(&p, &projects(), &backend).is_err(), "{case}");
        assert!(
            backend
                .calls
                .borrow()
                .iter()
                .all(|(method, _)| method == "account_list"),
            "{case}"
        );
        assert!(backend.writes.borrow().is_empty(), "{case}");
    }
}

#[test]
fn retained_model_override_survives_restart_and_current_project_grants_are_rechecked() {
    let directory = tempfile::tempdir().unwrap();
    let (mut p, mut backend) = selected(directory.path());
    fs::write(p.options.config.as_ref().unwrap(), json!({"SYSTEM_DELIVERY_ACCOUNT_ID":SELECTED,"SYSTEM_DELIVERY_MODEL":"google/exact-override"}).to_string()).unwrap();
    backend.configuration = backend
        .configuration
        .map(|c| c.replace("google/gemini-4-argon", "google/exact-override"));
    configure_with(&p, &projects()[..1], &backend).unwrap();
    p.options.config = None;
    configure_with(&p, &projects(), &backend).unwrap();
    backend.ungranted = Some("child".into());
    assert!(configure_with(&p, &projects(), &backend).is_err());
    assert!(backend.writes.borrow().is_empty());
}
