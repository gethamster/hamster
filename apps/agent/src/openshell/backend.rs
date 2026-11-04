use super::{
    config::{Config, Context},
    session::Remote,
};
use adam::{
    BoxError, BoxFuture, SandboxBackend, SandboxBackendCreateInput, SandboxBackendHandle,
    SandboxBackendPrewarmInput, SandboxBackendPrewarmResult, SandboxBackendSessionState,
    SandboxDeleteOptions, SandboxSession,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    sync::Arc,
};

/// Tenant-scoped OpenShell backend. Remote creation waits for verified session identity.
#[derive(Clone, Debug)]
pub struct OpenShellBackend;
#[derive(Clone, Serialize, Deserialize)]
struct Seed {
    path: String,
    bytes: Vec<u8>,
}
struct Handle {
    remote: Arc<Remote>,
    session: Arc<dyn SandboxSession>,
    key: String,
    template: Option<String>,
    seeds: Vec<Seed>,
}
fn hash(value: impl AsRef<[u8]>) -> String {
    Sha256::digest(value)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn sandbox_name(workspace: &str, session_key: &str) -> String {
    // OpenShell v0.1.6 limits routed names to 19 bytes. Full authenticated
    // workspace/conversation/UUID checks still guard adoption and operations.
    format!("s{}", &hash(format!("{workspace}/{session_key}"))[..18])
}
fn template_path(config: &Config, key: &str) -> std::path::PathBuf {
    config.state.join("templates").join(hash(key))
}
impl SandboxBackend for OpenShellBackend {
    fn name(&self) -> &str {
        "system-openshell"
    }
    fn prewarm(
        &self,
        input: SandboxBackendPrewarmInput,
    ) -> BoxFuture<'_, Result<SandboxBackendPrewarmResult, BoxError>> {
        Box::pin(async move {
            if input.bootstrap.is_some() {
                return Err("OpenShell authored bootstrap callbacks are not supported; use immutable seed files".into());
            }
            let config = Config::from_env()?;
            let path = template_path(&config, &input.template_key);
            let mut total = 0usize;
            let seeds: Vec<Seed> = input
                .seed_files
                .into_iter()
                .map(|seed| {
                    total = total
                        .checked_add(seed.content.len())
                        .ok_or("OpenShell seed byte limit exceeded")?;
                    if total > 64 * 1024 * 1024 {
                        return Err("OpenShell seed byte limit exceeded");
                    }
                    super::config::confined_path(&seed.path)
                        .map_err(|_| "invalid OpenShell seed path")?;
                    Ok(Seed {
                        path: seed.path,
                        bytes: seed.content.to_vec(),
                    })
                })
                .collect::<Result<_, &str>>()?;
            let bytes = serde_json::to_vec(&seeds)?;
            if path.exists() {
                if fs::read(&path)? != bytes {
                    return Err("immutable OpenShell template changed".into());
                }
                return Ok(SandboxBackendPrewarmResult { reused: true });
            }
            let parent = path.parent().ok_or("OpenShell template parent missing")?;
            fs::create_dir_all(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            let temporary = parent.join(format!(".{}", uuid::Uuid::new_v4()));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            let linked = fs::hard_link(&temporary, &path);
            fs::remove_file(&temporary)?;
            match linked {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if fs::read(&path)? != bytes {
                        return Err("immutable OpenShell template changed".into());
                    }
                }
                Err(error) => return Err(Box::new(error) as BoxError),
            }
            Ok(SandboxBackendPrewarmResult { reused: false })
        })
    }
    fn create(
        &self,
        input: SandboxBackendCreateInput,
    ) -> BoxFuture<'_, Result<Box<dyn SandboxBackendHandle>, BoxError>> {
        Box::pin(async move {
            let mut selected = Config::from_env()?;
            let origin = sandbox_name(&selected.workspace, &input.session_key);
            let mut previous = input.existing_metadata.clone();
            if let Some(previous) = &mut previous {
                super::promotion::restore(&selected, &origin, previous)?;
            }
            if let Some(previous) = &previous {
                let runtime: super::runtime::Runtime = previous
                    .get("runtime")
                    .map(|value| serde_json::from_value(value.clone()))
                    .transpose()?
                    .unwrap_or_default();
                selected = selected.for_runtime(runtime)?;
            }
            let config = Arc::new(selected);
            let name = previous
                .as_ref()
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(&origin)
                .to_owned();
            if name != origin {
                if !(previous
                    .as_ref()
                    .and_then(|p| p.get("origin_name"))
                    .and_then(Value::as_str)
                    == Some(origin.as_str())
                    && config.runtime == super::runtime::Runtime::Docker)
                {
                    return Err(BoxError::from("sandbox origin changed"));
                }
            }
            let mut expected_id = None;
            let mut restored_identity = None;
            if let Some(previous) = &previous {
                for (field, expected) in [
                    ("name", json!(name)),
                    ("workspace", json!(config.workspace)),
                    ("image", json!(config.image)),
                    ("template", json!(input.template_key)),
                    ("workload_template", json!(config.workload_template)),
                    ("template_version", json!(config.template_version)),
                ] {
                    if previous.get(field) != Some(&expected) {
                        return Err(Box::new(adam::SandboxSessionStateIncompatibleError {
                            backend_name: self.name().into(),
                        }) as BoxError);
                    }
                }
                let (intent, requested) = super::network::restore_metadata(
                    &Value::Object(previous.clone()),
                    config.network_profile.as_ref(),
                )?;
                restored_identity = Some((
                    Context::parse(
                        &json!({"networkPolicy":"deny-all","identity":previous.get("identity").ok_or("persisted OpenShell identity is missing")?}),
                    )?,
                    intent,
                    requested,
                ));
                expected_id = Some(
                    previous
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                        .ok_or("invalid persisted OpenShell sandbox identity")?
                        .to_owned(),
                );
            }
            let seeds = match &input.template_key {
                Some(key) => {
                    let path = template_path(&config, key);
                    if !path.is_file() {
                        return Err(Box::new(adam::SandboxTemplateNotProvisionedError {
                            backend_name: self.name().into(),
                            template_key: key.clone(),
                        }) as BoxError);
                    }
                    serde_json::from_slice(&fs::read(path)?)?
                }
                None => Vec::new(),
            };
            let remote = Arc::new(Remote::new(config, name, expected_id));
            let session = adam_sandbox::build_sandbox_session(remote.clone());
            let handle = Handle {
                remote,
                session,
                key: input.session_key,
                template: input.template_key,
                seeds,
            };
            if let Some((identity, intent, network)) = restored_identity {
                handle.initialize_network(identity, intent, network).await?;
            }
            Ok(Box::new(handle) as Box<dyn SandboxBackendHandle>)
        })
    }
}
impl Handle {
    async fn initialize(
        &self,
        context: Context,
        network: super::network_profile::Profile,
    ) -> Result<(), BoxError> {
        self.initialize_network(context, network.clone(), network)
            .await
    }
    async fn initialize_network(
        &self,
        context: Context,
        intent: super::network_profile::Profile,
        network: super::network_profile::Profile,
    ) -> Result<(), BoxError> {
        self.remote
            .active()
            .admit_restored_network(context, intent, network)
            .await?;
        let seeded: Result<(), BoxError> = async {
            let marker = "/sandbox/.system-template-ready";
            let expected = hash(serde_json::to_vec(&self.seeds)?);
            match self
                .session
                .read_text_file(adam::SandboxReadTextFileOptions {
                    path: marker.into(),
                    ..Default::default()
                })
                .await?
            {
                Some(actual) if actual == expected => {}
                Some(_) => return Err("OpenShell seed template marker mismatch".into()),
                None => {
                    for seed in &self.seeds {
                        self.session
                            .write_binary_file(&seed.path, seed.bytes.clone().into())
                            .await?;
                    }
                    self.session.write_text_file(marker, expected).await?;
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = seeded {
            return match self.remote.compensate_newly_created().await {
                Ok(_) => Err(error),
                Err(cleanup) => {
                    Err(format!("{error}; OpenShell cleanup unverified: {cleanup}").into())
                }
            };
        }
        self.remote.commit_initialization().await?;
        Ok(())
    }
}
impl SandboxBackendHandle for Handle {
    fn session(&self) -> Arc<dyn SandboxSession> {
        self.session.clone()
    }
    fn use_session(
        &self,
        options: Option<Value>,
    ) -> BoxFuture<'_, Result<Arc<dyn SandboxSession>, BoxError>> {
        Box::pin(async move {
            let options = options.ok_or("authenticated OpenShell session options required")?;
            let context = Context::parse(&options)?;
            let network =
                super::network::select(&options, self.remote.config.network_profile.as_ref())?;
            self.initialize(context, network).await?;
            Ok(self.session.clone())
        })
    }
    fn capture_state(&self) -> BoxFuture<'_, Result<SandboxBackendSessionState, BoxError>> {
        Box::pin(async move {
            let remote = self.remote.active();
            let network = remote.current_network().await?;
            let intent = remote.initial_network_intent()?;
            Ok(SandboxBackendSessionState {backend_name:"system-openshell".into(),session_key:self.key.clone(),metadata:json!({"origin_name":sandbox_name(&remote.config.workspace,&self.key),"runtime":remote.config.runtime,"name":remote.name,"id":remote.id().await?,"workspace":remote.config.workspace,"image":remote.config.image,"template":self.template,"workload_template":remote.config.workload_template,"template_version":remote.config.template_version,"identity":remote.identity()?,"network_profile_sha256":remote.config.network_profile.as_ref().map(|profile|profile.digest()).transpose()?,"initial_network_intent":intent,"initial_network_intent_sha256":intent.digest()?,"requested_network_sha256":network.digest()?,"requested_network":network}).as_object().ok_or("OpenShell state invalid")?.clone()})
        })
    }
    fn delete(&self, options: SandboxDeleteOptions) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            if options.abort.is_some_and(|abort| abort.is_cancelled()) {
                return Err("OpenShell delete cancelled".into());
            }
            let current = self.remote.active();
            let id = current.id().await.ok().map(str::to_owned);
            current.delete().await?;
            if let Some(id) = id {
                super::promotion::cleanup_source(
                    &current.config,
                    &sandbox_name(&current.config.workspace, &self.key),
                    &id,
                    current.identity()?,
                )
                .await?;
            }
            Ok(())
        })
    }
    fn stop(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move { self.remote.active().stop().await.map_err(Into::into) })
    }
    fn shutdown(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        self.stop()
    }
}

#[cfg(test)]
pub(super) fn test_handle(remote: Arc<Remote>) -> Box<dyn SandboxBackendHandle> {
    Box::new(Handle {
        session: adam_sandbox::build_sandbox_session(remote.clone()),
        remote,
        key: "admission-fixture".into(),
        template: None,
        seeds: Vec::new(),
    })
}

#[cfg(test)]
mod name_tests {
    #[test]
    fn canonical_names_fit_pinned_gateway_routes_with_72_digest_bits() {
        let name = super::sandbox_name("local-dogfood", "session/with:arbitrary-input");
        assert_eq!(
            name.len(),
            19,
            "OpenShell v0.1.6 routable names are limited to 19 bytes"
        );
        let digest = name.strip_prefix('s').expect("System sandbox prefix");
        assert_eq!(digest.len(), 18, "retain at least 72 SHA-256 digest bits");
        assert!(
            digest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
        assert_eq!(
            name,
            super::sandbox_name("local-dogfood", "session/with:arbitrary-input")
        );
        assert_ne!(
            name,
            super::sandbox_name("other-workspace", "session/with:arbitrary-input")
        );
        assert_ne!(name, super::sandbox_name("local-dogfood", "other-session"));
    }
}
