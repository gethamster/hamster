use super::*;
use std::os::unix::fs::OpenOptionsExt;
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
/// Studio's platform telemetry settings, written by `render` rather than signed.
pub(super) const STUDIO_PLATFORM_TELEMETRY: [&str; 3] = [
    "SYSTEM_PLATFORM_TELEMETRY_RELEASE",
    "SYSTEM_PLATFORM_TELEMETRY_STATE_DIR",
    "SYSTEM_PLATFORM_TELEMETRY_KEY_FILE",
];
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
        crate::bootstrap::init::initialize_native_for_install(
            &options.scope,
            state,
            options.port_offset,
        )?;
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
        let mut environments = crate::install::apps::configure_native(&prepared)?;
        if !catalog.profile.services.contains_key("bridge")
            && let Some(studio) = environments["studio"].as_object_mut()
        {
            studio.remove("STUDIO_HORDE_URL");
        }
        if let Some(discovery) = catalog.profile.services.get_mut("discovery") {
            let execution =
                &applications.manifest["applications"]["agent"][&options.scope]["execution"];
            // Borrow the Agent's ChatGPT access only when it was supplied. Otherwise
            // Discovery retains its authored provider configuration.
            if execution["modelProvider"] == "chatgpt"
                && let Some(access) =
                    environments["agent"]["SYSTEM_AGENT_CHATGPT_ACCESS_FILE"].as_str()
            {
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
    if !deferred && catalog.applications.is_some() {
        super::our_git::wire(catalog)?;
    }
    if let Some(path) = config[crate::install::apps::service_identity::INPUT].as_str() {
        let environment = crate::install::apps::service_identity::environment(Path::new(path))?;
        let service = catalog
            .profile
            .services
            .get_mut("rustfs")
            .context("explicit RustFS identity binding requires the owning RustFS service")?;
        crate::install::apps::service_identity::merge(&mut service.environment, environment);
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
            .and_then(|service| service.environment.get("STUDIO_PUBLIC_ORIGIN"))
            .context("Studio identity origin missing")?
            .clone();
        let issuer = if let Some(origin) = public_issuer(&studio_origin)? {
            origin.to_owned()
        } else {
            // OpenShell accepts a plain-HTTP OIDC issuer only on a numeric loopback
            // address, so catalogs with local sandbox access name 127.0.0.1. An
            // existing identity keeps the issuer its tokens already carry.
            let template = issuer_template(&catalog.profile.services["identity"].arguments);
            let recorded = recorded_issuer(state);
            if let Some(reason) = issuer_hold(state, recorded.as_deref(), template) {
                bail!(reason);
            }
            let numeric = template.is_some_and(|issuer| issuer.starts_with(NUMERIC_ISSUER));
            let host = if numeric { "127.0.0.1" } else { "localhost" };
            recorded.unwrap_or_else(|| format!("http://{host}:{identity_port}"))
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
    if catalog.complete_system
        && let Some(studio) = catalog.profile.services.get_mut("studio")
    {
        let [release, state_dir, key_file] = STUDIO_PLATFORM_TELEMETRY;
        if let Some(version) = catalog
            .applications
            .as_ref()
            .and_then(|apps| apps.manifest["version"].as_str())
        {
            studio
                .environment
                .insert(release.into(), version.to_owned());
        }
        let directory = paths::under(state, crate::install::platform_telemetry::STATE)?;
        studio
            .environment
            .insert(state_dir.into(), directory.to_string_lossy().into_owned());
        if deferred {
            let key = paths::under(state, "config/platform-telemetry-write-key")?;
            studio
                .environment
                .insert(key_file.into(), key.to_string_lossy().into_owned());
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
            crate::bootstrap::init::initialize_native_for_install(
                &options.scope,
                state,
                options.port_offset,
            )?;
        }
        config["credentials"] = serde_json::from_slice(&fs::read(state.join("credentials.json"))?)?;
    }
    values(&mut value, catalog, state, &config)?;
    *catalog = serde_json::from_value(value)?;
    Ok(())
}
const NUMERIC_ISSUER: &str = "http://127.0.0.1:";

/// The identity issuer of an installation whose Studio origin is public: that origin.
/// A loopback origin keeps its signed (or already recorded) loopback issuer, so `None`.
pub(super) fn public_issuer(studio_origin: &str) -> Result<Option<&str>> {
    let parsed = url::Url::parse(studio_origin)?;
    let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    Ok((!loopback).then_some(studio_origin))
}

/// The signed `--issuer` value of the identity launcher, before substitution.
pub(super) fn issuer_template(arguments: &[String]) -> Option<&str> {
    arguments
        .windows(2)
        .find(|pair| pair[0] == "--issuer")
        .map(|pair| pair[1].as_str())
}

/// The issuer an existing identity already carries in its users' tokens.
pub(super) fn recorded_issuer(state: &Path) -> Option<String> {
    fs::read(state.join("config/studio-identity/installation.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|proof| proof["issuer"].as_str().map(str::to_owned))
}

/// The port of a recorded plain-HTTP `localhost` issuer.
fn localhost_issuer_port(recorded: &str) -> Option<u16> {
    url::Url::parse(recorded)
        .ok()
        .filter(|issuer| issuer.scheme() == "http" && issuer.host_str() == Some("localhost"))?
        .port()
}

fn issuer_remedy(state: &Path, port: u16) -> String {
    let state = state.display();
    format!(
        "Its sign-in service was set up at http://localhost:{port}, and local sandbox access \
         needs it at http://127.0.0.1:{port}; existing accounts cannot be moved automatically. \
         To use the current release, stop this installation with \
         `system stop --state-dir {state}`, then install into a new directory with \
         `system install --state-dir <new directory>`. This installation's data stays in {state}."
    )
}

/// Explain why an installation whose identity was created at `http://localhost`
/// cannot take a catalog with local sandbox access.
///
/// That catalog's OpenShell gateway accepts a plain-HTTP issuer only on a numeric
/// loopback address. Moving the issuer would change the identity's external domain
/// and every Studio account, invitation and administrator keyed by it, so the
/// installation keeps its current release instead.
pub(super) fn issuer_hold(
    state: &Path,
    recorded: Option<&str>,
    template: Option<&str>,
) -> Option<String> {
    template.filter(|issuer| issuer.starts_with(NUMERIC_ISSUER))?;
    let port = localhost_issuer_port(recorded?)?;
    Some(format!(
        "This installation stays on its current release. {}",
        issuer_remedy(state, port)
    ))
}

/// Explain why an installed catalog from before local sandbox access cannot move to
/// a release that provides it, which current Studio requires.
/// Unlike [`issuer_hold`], this needs only the installed catalog, so it also applies
/// where no target release is at hand.
pub(super) fn legacy_issuer_hold(
    state: &Path,
    recorded: Option<&str>,
    installed: &Catalog,
) -> Option<String> {
    let services = &installed.profile.services;
    if !services.contains_key("identity") || services.contains_key("sandbox-access") {
        return None;
    }
    let port = localhost_issuer_port(recorded?)?;
    Some(format!(
        "Studio in the current release requires local sandbox access, which this \
         installation's release predates, and the current release cannot be applied over \
         it. {}",
        issuer_remedy(state, port)
    ))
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

#[cfg(test)]
mod service_identity_projection_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn private_contract_configures_only_native_rustfs_human_oidc() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let state = temp.path().canonicalize()?;
        let write = |name: &str, value: &str| -> Result<PathBuf> {
            let path = state.join(name);
            fs::write(&path, value)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            Ok(path)
        };
        let secret = write("client-secret", "synthetic-native-client-secret")?;
        let contract=write("service-oidc.json",&json!({"issuer":"http://localhost:18883","project_id":"rustfs-only-project","client_id":"rustfs-only-client","client_secret_file":secret,"public_origin":"http://localhost:18882"}).to_string())?;
        let input = write(
            "input.json",
            &json!({crate::install::apps::service_identity::INPUT:contract}).to_string(),
        )?;
        let artifact = json!({"archive":"fixture.tar.gz","sha256":"a".repeat(64),"bytes":1,"sourceCommit":"b".repeat(40),"platform":{"os":"darwin","architecture":"arm64"}});
        let service = json!({"artifact":"fixture","role":"service","executable":"bin/fixture","arguments":[],"environment":{},"ports":{},"stateDirectories":[],"inheritEnvironment":[]});
        let mut value = json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"service-binding-fixture","artifacts":{"fixture":artifact},"services":{"rustfs":service,"studio":service}},"order":["rustfs","studio"],"files":[],"initialise":[],"readiness":{}});
        value["profile"]["services"]["rustfs"]["environment"] = json!({"RUSTFS_ACCESS_KEY":"existing-machine-access","RUSTFS_SECRET_KEY":"existing-machine-secret"});
        let mut catalog: Catalog = serde_json::from_value(value)?;
        let options = InstallOptions {
            track: None,
            scope: "standalone".into(),
            state: state.clone(),
            source: ReleaseSource::Directory(state.clone()),
            port_offset: 0,
            config: Some(input),
        };
        render(&mut catalog, &options, &state)?;
        let projected = &catalog.profile.services["rustfs"].environment;
        assert_eq!(projected["RUSTFS_ACCESS_KEY"], "existing-machine-access");
        assert_eq!(projected["RUSTFS_SECRET_KEY"], "existing-machine-secret");
        assert_eq!(
            projected["RUSTFS_IDENTITY_OPENID_CLIENT_SECRET"],
            "synthetic-native-client-secret"
        );
        assert_eq!(
            projected["RUSTFS_IDENTITY_OPENID_OTHER_AUDIENCES"],
            "rustfs-only-project"
        );
        assert!(catalog.profile.services["studio"].environment.is_empty());
        Ok(())
    }
}

#[cfg(test)]
mod bootstrap_offset_tests {
    use super::*;

    #[test]
    fn credential_bootstrap_uses_native_offset_and_preserves_it_on_reconfigure() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let state = temp.path().canonicalize()?;
        let fixture = json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"offset-fixture","artifacts":{},"services":{}},"order":[],"files":[{"path":"config/test-token","content":"{credential:git_operator}"}]});
        let options = InstallOptions {
            track: None,
            scope: "local".into(),
            state: state.clone(),
            source: ReleaseSource::Directory(state.clone()),
            port_offset: 1000,
            config: None,
        };
        let mut catalog: Catalog = serde_json::from_value(fixture.clone())?;
        render(&mut catalog, &options, &state)?;
        let marker: Value =
            serde_json::from_slice(&fs::read(state.join("bootstrap-offset.json"))?)?;
        assert_eq!(marker["portOffset"], 1000);
        let config = fs::read_to_string(state.join("config/discover.env"))?;
        assert!(config.contains("http://local.localhost:18400"));
        assert!(!config.contains("http://local.localhost:17400"));
        let credentials = fs::read(state.join("credentials.json"))?;
        write_json(
            &state.join("installation.json"),
            &json!({"schemaVersion":1,"profile":"native","scope":"local","portOffset":1000,"catalog":catalog}),
        )?;
        let mut repeated = serde_json::from_value(fixture.clone())?;
        render(&mut repeated, &options, &state)?;
        assert_eq!(fs::read(state.join("credentials.json"))?, credentials);
        assert_eq!(
            fs::read_to_string(state.join("config/discover.env"))?,
            config
        );
        // Native lifecycle validation derives the offset for historical receipts.
        let mut legacy: Value =
            serde_json::from_slice(&fs::read(state.join("installation.json"))?)?;
        legacy.as_object_mut().unwrap().remove("portOffset");
        write_json(&state.join("installation.json"), &legacy)?;
        render(
            &mut serde_json::from_value(fixture.clone())?,
            &options,
            &state,
        )?;
        let conflict = InstallOptions {
            port_offset: 2000,
            ..options
        };
        assert!(render(&mut serde_json::from_value(fixture)?, &conflict, &state).is_err());
        assert_eq!(fs::read(state.join("credentials.json"))?, credentials);
        Ok(())
    }
    #[test]
    fn application_bootstrap_binds_offset_before_loading_owned_packages() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let state = temp.path().canonicalize()?;
        let service = json!({"artifact":"missing","role":"service","executable":"bin/test","arguments":[],"environment":{},"stateDirectories":[],"inheritEnvironment":[],"ports":{"http":17405}});
        let mut catalog: Catalog = serde_json::from_value(json!({"schemaVersion":1,
            "profile":{"schemaVersion":1,"name":"offset-fixture","artifacts":{},"services":{"walgit":service,"bridge":service}},
            "order":["walgit","bridge"],"applications":{"studioArtifact":"missing","studioPath":"studio","agentArtifact":"missing","agentPath":"agent","manifest":{}}}))?;
        let options = InstallOptions {
            track: None,
            scope: "local".into(),
            state: state.clone(),
            source: ReleaseSource::Directory(state.clone()),
            port_offset: 2000,
            config: None,
        };
        let error = render(&mut catalog, &options, &state).unwrap_err();
        assert!(
            error.to_string().contains("application archive missing"),
            "{error:#}"
        );
        let marker: Value =
            serde_json::from_slice(&fs::read(state.join("bootstrap-offset.json"))?)?;
        assert_eq!(marker["portOffset"], 2000);
        assert!(
            fs::read_to_string(state.join("config/discover.env"))?
                .contains("http://local.localhost:19400")
        );
        Ok(())
    }
}
