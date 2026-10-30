use super::*;
use std::os::unix::fs::OpenOptionsExt;
pub(super) fn private_admission_token(state: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = paths::under(state, "config/registry-admission-token")?;
    if !path.exists() {
        return Ok(());
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "native admission token must be a regular file"
    );
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}
fn substitute(input: &str, catalog: &Catalog, state: &Path, config: &Value) -> Result<String> {
    let mut output = String::new();
    let mut rest = input;
    let tokens = regex::Regex::new(
        r"\{(?:state|artifact:[a-z0-9_-]+|config:[A-Za-z0-9_.-]+|secret:[a-z0-9_-]+|uuid:[a-z0-9_-]+|credential:[a-z0-9_.-]+|port:[a-z0-9_/-]+)\}",
    )?;
    while let Some(token) = tokens.find(rest) {
        let start = token.start();
        let end = token.end() - 1;
        output.push_str(&rest[..start]);
        let key = &rest[start + 1..end];
        let replacement = if key == "state" {
            Some(state.to_string_lossy().into_owned())
        } else if let Some(name) = key.strip_prefix("artifact:") {
            let artifact = catalog
                .profile
                .artifacts
                .get(name)
                .context("configuration artifact missing")?;
            Some(
                config["_host_artifacts"][name]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        state
                            .join("artifacts")
                            .join(&artifact.sha256)
                            .display()
                            .to_string()
                    }),
            )
        } else if let Some(key) = key.strip_prefix("secret:") {
            Some(
                config["generated"][key]
                    .as_str()
                    .context("generated native secret missing")?
                    .to_owned(),
            )
        } else if let Some(key) = key.strip_prefix("uuid:") {
            Some(
                config["generated"][key]
                    .as_str()
                    .context("generated native identity missing")?
                    .to_owned(),
            )
        } else if let Some(key) = key.strip_prefix("credential:") {
            let value = config["credentials"]
                .pointer(&format!("/{}", key.replace('.', "/")))
                .context("canonical credential missing")?;
            Some(
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
            )
        } else if let Some(key) = key.strip_prefix("config:") {
            let value = config
                .pointer(&format!("/{}", key.replace('.', "/")))
                .context("required native private configuration input missing")?;
            Some(
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
            )
        } else if let Some(key) = key.strip_prefix("port:") {
            if let Some((service, port)) = key.split_once('/') {
                Some(
                    catalog
                        .profile
                        .services
                        .get(service)
                        .and_then(|s| s.ports.get(port))
                        .context("configuration service port missing")?
                        .to_string(),
                )
            } else {
                None
            }
        } else {
            None
        };
        output.push_str(&replacement.unwrap_or_else(|| rest[start..=end].into()));
        rest = &rest[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}
fn values(value: &mut Value, catalog: &Catalog, state: &Path, config: &Value) -> Result<()> {
    match value {
        Value::String(text) => *text = substitute(text, catalog, state, config)?,
        Value::Array(values) => {
            for value in values {
                self::values(value, catalog, state, config)?;
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                self::values(value, catalog, state, config)?;
            }
        }
        _ => {}
    }
    Ok(())
}
pub(super) fn render(catalog: &mut Catalog, options: &InstallOptions, state: &Path) -> Result<()> {
    for service in catalog.profile.services.values_mut() {
        for port in service.ports.values_mut() {
            *port = port
                .checked_add(options.port_offset)
                .context("native port offset overflow")?;
        }
    }
    let mut config: Value = match &options.config {
        Some(path) => serde_json::from_slice(&fs::read(path)?)?,
        None => json!({}),
    };
    ensure!(
        config.is_object(),
        "native private configuration must be an object"
    );
    let deferred = config["host"]["enrollment"] == "deferred";
    if deferred {
        super::deferred::configure(catalog, state, &mut config, &options.scope)?;
    }
    if !deferred && catalog.applications.is_some() {
        crate::bootstrap::init::initialize(&options.scope, state)?;
        git_proxy(catalog, &options.scope, state)?;
    }
    if let Some(applications) = &catalog.applications
        && !deferred
    {
        fn root(
            catalog: &Catalog,
            state: &Path,
            artifact: &str,
            path: &str,
        ) -> Result<std::path::PathBuf> {
            let binding = catalog
                .profile
                .artifacts
                .get(artifact)
                .context("application archive missing")?;
            paths::under(
                &paths::under(state, &format!("artifacts/{}", binding.sha256))?,
                path,
            )
        }
        let prepared = crate::install::PreparedInstall {
            options: crate::install::InstallOptions {
                state: state.to_owned(),
                ..options.clone()
            },
            manifest: applications.manifest.clone(),
            release_root: state.join("catalog"),
            resources_root: state.join("catalog/resources"),
            studio_root: root(
                catalog,
                state,
                &applications.studio_artifact,
                &applications.studio_path,
            )?,
            agent_root: root(
                catalog,
                state,
                &applications.agent_artifact,
                &applications.agent_path,
            )?,
        };
        let environments = crate::install::apps::configure_native(&prepared)?;
        if let Some(discovery) = catalog.profile.services.get_mut("discovery") {
            let execution =
                &applications.manifest["applications"]["agent"][&options.scope]["execution"];
            if execution["modelProvider"] == "chatgpt" {
                let access = environments["agent"]["SYSTEM_AGENT_CHATGPT_ACCESS_FILE"]
                    .as_str()
                    .context("Discovery requires the selected explicit ChatGPT owner file")?;
                discovery
                    .environment
                    .insert("ADAM_MODEL_PROVIDER".into(), "chatgpt".into());
                discovery.environment.insert(
                    "ADAM_MODEL_ID".into(),
                    execution["modelId"]
                        .as_str()
                        .context("selected model identity missing")?
                        .into(),
                );
                discovery
                    .environment
                    .insert("ADAM_CHATGPT_ACCESS_FILE".into(), access.into());
            }
        }
        for name in ["studio", "agent", "postgres", "releases", "signals"] {
            config[name] = environments[name].clone();
            if let Some(service) = catalog.profile.services.get_mut(name) {
                for (key, value) in environments[name]
                    .as_object()
                    .context("application environment missing")?
                {
                    service.environment.insert(
                        key.clone(),
                        value
                            .as_str()
                            .context("invalid application environment")?
                            .into(),
                    );
                }
            }
        }
    }
    if let Some(identity) = catalog.profile.services.get("identity") {
        ensure!(
            identity.artifact == "zitadel",
            "dedicated native identity must use its verified provisioning launcher"
        );
        let identity_port = *identity
            .ports
            .get("http")
            .context("native identity port missing")?;
        let studio_origin = catalog
            .profile
            .services
            .get("studio")
            .and_then(|service| {
                service
                    .environment
                    .get("STUDIO_PUBLIC_ORIGIN")
                    .or_else(|| service.environment.get("FOUNDRY_PUBLIC_ORIGIN"))
            })
            .context("Studio identity origin missing")?
            .clone();
        let parsed = url::Url::parse(&studio_origin)?;
        let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        let issuer = if loopback {
            format!("http://localhost:{identity_port}")
        } else {
            studio_origin.clone()
        };
        let identity = catalog
            .profile
            .services
            .get_mut("identity")
            .context("identity service missing")?;
        for (flag, value) in [("--studio-origin", studio_origin), ("--issuer", issuer)] {
            let position = identity
                .arguments
                .iter()
                .position(|argument| argument == flag)
                .context("native identity bootstrap argument missing")?;
            *identity
                .arguments
                .get_mut(position + 1)
                .context("native identity bootstrap value missing")? = value;
        }
    }
    let mut value = serde_json::to_value(&catalog)?;
    let generated_path = paths::under(state, "native-generated.json")?;
    let mut generated: Value = if generated_path.exists() {
        serde_json::from_slice(&fs::read(&generated_path)?)?
    } else {
        json!({})
    };
    fn generate(value: &Value, generated: &mut Value) -> Result<()> {
        match value {
            Value::String(text) => {
                for token in text
                    .split('{')
                    .skip(1)
                    .filter_map(|s| s.split_once('}').map(|(token, _)| token))
                {
                    if let Some((kind, key)) = token.split_once(':')
                        && ["secret", "uuid"].contains(&kind)
                    {
                        ensure!(
                            !key.is_empty()
                                && key
                                    .bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'),
                            "invalid generated key"
                        );
                        if generated.get(key).is_none() {
                            let id = uuid::Uuid::new_v4();
                            generated[key] = if kind == "uuid" {
                                json!(id.to_string())
                            } else {
                                json!(format!("{}{}", id.simple(), uuid::Uuid::new_v4().simple()))
                            };
                        }
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    generate(value, generated)?
                }
            }
            Value::Object(values) => {
                for value in values.values() {
                    generate(value, generated)?
                }
            }
            _ => {}
        }
        Ok(())
    }
    generate(&value, &mut generated)?;
    write_json(&generated_path, &generated)?;
    config["generated"] = generated;
    if value.to_string().contains("{credential:") {
        if !deferred {
            crate::bootstrap::init::initialize(&options.scope, state)?;
        }
        config["credentials"] = serde_json::from_slice(&fs::read(state.join("credentials.json"))?)?;
    }
    private_admission_token(state)?;
    values(&mut value, catalog, state, &config)?;
    *catalog = serde_json::from_value(value)?;
    Ok(())
}
pub(super) fn write(catalog: &Catalog, state: &Path) -> Result<()> {
    for file in &catalog.files {
        let path = paths::under(state, &file.path)?;
        paths::private_directory(path.parent().context("configuration parent missing")?)?;
        if path.exists() && !file.overwrite {
            continue;
        }
        use std::io::Write;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        output.write_all(file.content.as_bytes())?;
    }
    Ok(())
}

pub(super) fn git_proxy(catalog: &mut Catalog, scope: &str, state: &Path) -> Result<()> {
    let Some(bridge) = catalog.profile.services.get("bridge") else {
        return Ok(());
    };
    if bridge.environment.contains_key("HORDE_BRIDGE_GIT_CONFIG") {
        return Ok(());
    }
    let port = catalog
        .profile
        .services
        .get("walgit")
        .and_then(|service| service.ports.get("http"))
        .context("native Git proxy WALGIT port missing")?;
    let source = paths::under(state, "config/git-proxy.json")?;
    let mut config: Value = serde_json::from_slice(&fs::read(source)?)?;
    let projects = crate::install::provision::projects(scope);
    for route in config["projects"]
        .as_array_mut()
        .context("Git proxy projects missing")?
    {
        let Some(slug) = route["project_id"].as_str() else {
            continue;
        };
        let original = format!("http://walgit:8080/{scope}/{slug}.git");
        if projects.iter().any(|(project, _)| project == slug)
            && route["upstream_url"].as_str() == Some(&original)
        {
            route["upstream_url"] = json!(format!("http://127.0.0.1:{port}/{scope}/{slug}.git"));
        }
    }
    let target = paths::under(state, "config/native-git-proxy.json")?;
    write_json(&target, &config)?;
    catalog
        .profile
        .services
        .get_mut("bridge")
        .context("Bridge missing")?
        .environment
        .insert(
            "HORDE_BRIDGE_GIT_CONFIG".into(),
            target.to_string_lossy().into_owned(),
        );
    Ok(())
}
