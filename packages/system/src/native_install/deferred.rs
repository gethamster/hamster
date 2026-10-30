//! Explicit tenant-local internal trust, without user enrollment or provider credentials.
use super::*;
fn secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
fn credential_keys(value: &Value, keys: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            for part in text.split("{credential:").skip(1) {
                if let Some((key, _)) = part.split_once('}') {
                    keys.insert(key.into());
                }
            }
        }
        Value::Array(values) => {
            for v in values {
                credential_keys(v, keys);
            }
        }
        Value::Object(values) => {
            for v in values.values() {
                credential_keys(v, keys);
            }
        }
        _ => {}
    }
}
fn insert(value: &mut Value, parts: &[&str]) -> Result<()> {
    let (head, rest) = parts.split_first().context("credential key missing")?;
    ensure!(
        !head.is_empty()
            && head
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || b"_-".contains(&v)),
        "invalid internal credential key"
    );
    if rest.is_empty() {
        if value.get(*head).is_none() {
            value[*head] = json!(secret());
        }
    } else {
        if value.get(*head).is_none() {
            value[*head] = json!({});
        }
        insert(&mut value[*head], rest)?;
    }
    Ok(())
}
pub(super) fn configure(
    catalog: &mut Catalog,
    state: &Path,
    config: &mut Value,
    scope: &str,
) -> Result<()> {
    paths::private_directory(&state.join("config"))?;
    // Admission uses an internal token file even when no projects or users are enrolled.
    let admission = paths::under(state, "config/registry-admission-token")?;
    if !admission.exists() {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&admission)?;
        writeln!(file, "{}", secret())?;
        file.sync_all()?;
    }
    let admission_metadata = fs::symlink_metadata(&admission)?;
    ensure!(
        admission_metadata.is_file() && (32..=4096).contains(&admission_metadata.len()),
        "retained admission credential is invalid"
    );
    // Remove local demonstration identities and grants before generating internal trust.
    for name in ["runs", "discovery"] {
        if let Some(service) = catalog.profile.services.get_mut(name) {
            for key in ["ADAM_LOCAL_MODE", "ADAM_LOCAL_SUBJECT", "ADAM_LOCAL_TOKEN"] {
                service.environment.remove(key);
            }
            for key in [
                "ADAM_RUNS_GRANTS_JSON",
                "ADAM_RUNS_PROJECT_REPOSITORIES_JSON",
                "ADAM_BROWSER_PREVIEW_ORIGINS_JSON",
            ] {
                service.environment.insert(key.into(), "[]".into());
            }
            service
                .environment
                .insert("ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON".into(), "{}".into());
        }
    }
    for service in catalog.profile.services.values_mut() {
        service
            .environment
            .insert("SYSTEM_SETUP_ONLY".into(), "1".into());
    }
    if let Some(agent) = catalog.profile.services.get_mut("agent") {
        let root = state.join("data/agent");
        agent.environment.extend(BTreeMap::from([
            ("SYSTEM_AGENT_STATE_DIR".into(), root.display().to_string()),
            (
                "SYSTEM_OBSERVATION_SPOOL".into(),
                root.join("observations").display().to_string(),
            ),
        ]));
    }
    for path in ["config/bridge.json", "config/git-proxy.json"] {
        let path = paths::under(state, path)?;
        if !path.exists() {
            write_json(&path, &json!({"projects":[]}))?;
        }
    }
    if let Some(bridge) = catalog.profile.services.get_mut("bridge") {
        bridge.environment.insert(
            "HORDE_BRIDGE_GIT_CONFIG".into(),
            state.join("config/git-proxy.json").display().to_string(),
        );
    }
    // The delivery daemon remains available, with no enrolled projects to admit jobs.
    for file in &mut catalog.files {
        if file.path == "config/native-release.json" {
            file.content = "{\"projects\":[]}".into();
        }
    }
    let raw = serde_json::to_value(&catalog)?;
    let mut keys = BTreeSet::new();
    credential_keys(&raw, &mut keys);
    let path = state.join("credentials.json");
    let mut credentials: Value = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        json!({})
    };
    for key in keys {
        insert(&mut credentials, &key.split('.').collect::<Vec<_>>())?;
    }
    write_json(&path, &credentials)?;
    let password_path = state.join("host-postgres-secret.json");
    let password: Value = if password_path.exists() {
        serde_json::from_slice(&fs::read(&password_path)?)?
    } else {
        let value = json!({"password":secret()});
        write_json(&password_path, &value)?;
        value
    };
    let password = password["password"]
        .as_str()
        .context("retained PostgreSQL secret missing")?;
    config["postgres"] = json!({"POSTGRES_PASSWORD":password});
    let host = &config["host"];
    let origin = host["public_origin"]
        .as_str()
        .context("tenant origin missing")?
        .to_owned();
    let installation = host["installation_id"]
        .as_str()
        .context("installation identity missing")?
        .to_owned();
    let postgres = catalog
        .profile
        .services
        .get("postgres")
        .and_then(|p| p.ports.get("http"))
        .context("PostgreSQL port missing")?;
    let parsed = url::Url::parse(&origin)?;
    let local_host = match parsed.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    let bind = if scope == "local" && local_host {
        if matches!(parsed.host(), Some(url::Host::Ipv6(_))) {
            "[::1]:8080"
        } else {
            "127.0.0.1:8080"
        }
    } else {
        "0.0.0.0:8080"
    };
    let mut local_settings: BTreeMap<String, String> = config
        .get("studio")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    if catalog.profile.services.contains_key("identity")
        && !crate::install::apps::local_auth::KEYS
            .iter()
            .any(|key| local_settings.contains_key(*key))
    {
        local_settings.insert(
            "SYSTEM_IDENTITY_CONFIG_FILE".into(),
            state
                .join("config/studio-identity/backend.json")
                .display()
                .to_string(),
        );
    }
    let local_auth =
        crate::install::apps::local_auth::configure(scope, state, &local_settings, &origin, bind)?;
    let mut studio = BTreeMap::from([
        (
            "DATABASE_URL".to_owned(),
            format!("postgres://system:{password}@127.0.0.1:{postgres}/studio"),
        ),
        ("FOUNDRY_BIND".into(), bind.into()),
        ("FOUNDRY_PUBLIC_ORIGIN".into(), origin),
        ("FOUNDRY_INSTALLATION".into(), installation),
        ("SYSTEM_SETUP_ONLY".into(), "1".into()),
    ]);
    studio.extend(local_auth);
    if let Some(apps) = &catalog.applications {
        let root = config["_host_artifacts"][&apps.studio_artifact]
            .as_str()
            .context("Studio artifact root missing")?;
        studio.insert(
            "FOUNDRY_WEB_DIR".into(),
            Path::new(root)
                .join(&apps.studio_path)
                .join("web")
                .display()
                .to_string(),
        );
    }
    let service = catalog
        .profile
        .services
        .get_mut("studio")
        .context("Studio missing")?;
    service.ports.insert("http".into(), 8080);
    service.environment.remove("FOUNDRY_LOCAL_AUTH");
    service.environment.remove("FOUNDRY_LOCAL_SETUP_TOKEN_FILE");
    service.environment.extend(studio);
    catalog.readiness.insert(
        "studio".into(),
        Readiness {
            tcp_port: None,
            http: Some("http://127.0.0.1:8080/health".into()),
        },
    );
    super::tiny::configure(catalog)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn catalog() -> Result<Catalog> {
        let artifact = json!({"archive":"service.tar.gz","sha256":"1".repeat(64),"bytes":1,"platform":{"os":"linux","architecture":"x86_64"},"sourceCommit":"2".repeat(40)});
        let service = json!({"artifact":"service","role":"service","executable":"bin/service","arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
        let mut services = serde_json::Map::new();
        for name in [
            "postgres",
            "studio",
            "agent",
            "runs",
            "discovery",
            "bridge",
            "rustfs",
        ] {
            services.insert(name.into(), service.clone());
        }
        services["postgres"]["ports"] = json!({"http":17432});
        services["runs"]["environment"] = json!({"ADAM_LOCAL_MODE":"loopback-compose","ADAM_LOCAL_SUBJECT":"local-operator","ADAM_LOCAL_TOKEN":"{credential:human}","ADAM_RUNS_AGENT_TOKEN":"{credential:agent}","ADAM_RUNS_GRANTS_JSON":"[{local-operator}]"});
        services["rustfs"]["environment"] = json!({"RUSTFS_ACCESS_KEY":"{credential:store-access}","RUSTFS_SECRET_KEY":"{credential:store-secret}","NESTED":"{credential:bridge.operator}"});
        Ok(serde_json::from_value(
            json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"test","artifacts":{"service":artifact},"services":services},"order":["postgres","studio","agent","runs","discovery","bridge","rustfs"]}),
        )?)
    }
    fn input(state: &Path) -> Value {
        let key = state.join("fixture-identity-key.json");
        write_json(&key, &json!({"fixture":true})).unwrap();
        json!({"host":{"enrollment":"deferred","installation_id":uuid::Uuid::new_v4().to_string(),"public_origin":"https://1h31c.tryhamster.dev"},"studio":{"STUDIO_ZITADEL_API_URL":"http://127.0.0.1:18883","STUDIO_OIDC_ISSUER":"https://1h31c.tryhamster.dev","STUDIO_OIDC_CLIENT_ID":"fixture-client","STUDIO_ZITADEL_ORG_ID":"fixture-org","STUDIO_ZITADEL_SERVICE_KEY_FILE":key,"STUDIO_IDENTITY_MODE":"hosted"}})
    }
    #[test]
    fn deferred_trust_is_private_unique_idempotent_and_has_no_fake_users() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let first_dir = tempfile::tempdir()?;
        let first = first_dir.path().canonicalize()?;
        let second_dir = tempfile::tempdir()?;
        let second = second_dir.path().canonicalize()?;
        let mut catalog = catalog()?;
        let mut config = input(&first);
        configure(&mut catalog, first.as_path(), &mut config, "foundry")?;
        assert!(
            first
                .as_path()
                .join("config/registry-admission-token")
                .is_file()
        );
        let credentials: Value =
            serde_json::from_slice(&fs::read(first.as_path().join("credentials.json"))?)?;
        assert!(credentials.get("human").is_none());
        assert_eq!(credentials["agent"].as_str().unwrap().len(), 64);
        assert_eq!(
            fs::metadata(first.as_path().join("credentials.json"))?
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let original = fs::read(first.as_path().join("host-postgres-secret.json"))?;
        configure(&mut catalog, first.as_path(), &mut config, "foundry")?;
        assert_eq!(
            credentials,
            serde_json::from_slice::<Value>(&fs::read(first.as_path().join("credentials.json"))?)?
        );
        assert_eq!(
            original,
            fs::read(first.as_path().join("host-postgres-secret.json"))?
        );
        configure(
            &mut catalog,
            second.as_path(),
            &mut input(&second),
            "foundry",
        )?;
        assert_ne!(
            credentials,
            serde_json::from_slice::<Value>(&fs::read(second.as_path().join("credentials.json"))?)?
        );
        let runs = &catalog.profile.services["runs"].environment;
        assert!(!runs.contains_key("ADAM_LOCAL_TOKEN"));
        assert!(!runs.contains_key("ADAM_LOCAL_SUBJECT"));
        assert_eq!(runs["ADAM_RUNS_GRANTS_JSON"], "[]");
        assert_eq!(catalog.profile.services["studio"].ports["http"], 8080);
        let studio = &catalog.profile.services["studio"].environment;
        assert_eq!(
            studio["FOUNDRY_PUBLIC_ORIGIN"],
            "https://1h31c.tryhamster.dev"
        );
        assert!(
            !studio
                .keys()
                .any(|k| k.contains("GOOGLE") || k.contains("BOOTSTRAP") || k.contains("MODEL"))
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(
                first.as_path().join("config/bridge.json")
            )?)?,
            json!({"projects":[]})
        );
        Ok(())
    }
    #[test]
    fn deferred_agent_paths_follow_each_tenant_without_enrollment() -> Result<()> {
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        let first = first.path().canonicalize()?;
        let second = second.path().canonicalize()?;
        let mut catalog = catalog()?;
        catalog
            .profile
            .services
            .get_mut("agent")
            .unwrap()
            .environment
            .insert(
                "LD_LIBRARY_PATH".into(),
                "retained-runtime-libraries".into(),
            );
        for state in [&first, &second] {
            configure(&mut catalog, state, &mut input(state), "foundry")?;
            let agent = &catalog.profile.services["agent"].environment;
            assert_eq!(
                agent,
                &BTreeMap::from([
                    (
                        "LD_LIBRARY_PATH".into(),
                        "retained-runtime-libraries".into()
                    ),
                    ("SYSTEM_SETUP_ONLY".into(), "1".into()),
                    (
                        "SYSTEM_AGENT_STATE_DIR".into(),
                        state.join("data/agent").display().to_string(),
                    ),
                    (
                        "SYSTEM_OBSERVATION_SPOOL".into(),
                        state.join("data/agent/observations").display().to_string(),
                    ),
                ])
            );
            assert!(!state.join("data/agent/applications").exists());
            assert!(!state.join("data/agent/observations").exists());
        }
        Ok(())
    }

    #[test]
    fn credential_keys_reject_paths_and_preserve_existing_values() -> Result<()> {
        let mut value = json!({"operator":"retained"});
        insert(&mut value, &["operator"])?;
        assert_eq!(value["operator"], "retained");
        assert!(insert(&mut value, &["../credential"]).is_err());
        Ok(())
    }
    #[test]
    fn deferred_identity_is_dedicated_in_local_and_hosted_modes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let mut catalog = catalog()?;
        let mut local = input(&root);
        local["host"]["public_origin"] = json!("http://localhost:8080");
        configure(&mut catalog, &root, &mut local, "local")?;
        let env = &catalog.profile.services["studio"].environment;
        assert_eq!(env["FOUNDRY_BIND"], "127.0.0.1:8080");
        assert_eq!(env["FOUNDRY_PUBLIC_ORIGIN"], "http://localhost:8080");
        assert!(!env.contains_key("FOUNDRY_LOCAL_AUTH"));
        let file = PathBuf::from(&env["STUDIO_ZITADEL_SERVICE_KEY_FILE"]);
        let original = fs::read(&file)?;
        configure(&mut catalog, &root, &mut local, "local")?;
        assert_eq!(fs::read(file)?, original);
        configure(&mut catalog, &root, &mut input(&root), "foundry")?;
        let env = &catalog.profile.services["studio"].environment;
        assert_eq!(env["FOUNDRY_BIND"], "0.0.0.0:8080");
        assert!(!env.contains_key("FOUNDRY_LOCAL_AUTH"));
        assert!(!env.contains_key("FOUNDRY_LOCAL_SETUP_TOKEN_FILE"));
        assert_eq!(env["STUDIO_OIDC_CLIENT_ID"], "fixture-client");
        Ok(())
    }

    #[test]
    fn legacy_local_auth_flag_cannot_disable_dedicated_identity() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let mut catalog = catalog()?;
        let mut local = input(&root);
        local["host"]["public_origin"] = json!("http://localhost:8080");
        local["studio"]["FOUNDRY_LOCAL_AUTH"] = json!("false");
        configure(&mut catalog, &root, &mut local, "local")?;
        assert!(
            !catalog.profile.services["studio"]
                .environment
                .contains_key("FOUNDRY_LOCAL_AUTH")
        );
        assert!(!root.join("config/studio-local-setup-token").exists());
        Ok(())
    }
}
