use super::{
    config::Config,
    rpc::{Ax, hex},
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
#[derive(Clone)]
pub struct AxBackend;
#[derive(Serialize, Deserialize)]
struct Seed {
    path: String,
    bytes: Vec<u8>,
}
struct Handle {
    remote: Arc<Remote>,
    session: Arc<dyn SandboxSession>,
    key: String,
    template: Option<String>,
}
impl AxBackend {
    fn template(config: &Config, key: &str) -> std::path::PathBuf {
        config
            .state
            .join("templates")
            .join(hex(&Sha256::digest(key.as_bytes())))
    }
}
impl SandboxBackend for AxBackend {
    fn name(&self) -> &str {
        "system-ax"
    }
    fn prewarm(
        &self,
        input: SandboxBackendPrewarmInput,
    ) -> BoxFuture<'_, Result<SandboxBackendPrewarmResult, BoxError>> {
        Box::pin(async move {
            if input.bootstrap.is_some() {
                return Err("AX authored template bootstrap hooks are not configured for the System native profile".into());
            }
            let config = Config::from_env()?;
            let path = Self::template(&config, &input.template_key);
            let seeds: Vec<Seed> = input
                .seed_files
                .into_iter()
                .map(|file| Seed {
                    path: file.path,
                    bytes: file.content.to_vec(),
                })
                .collect();
            let bytes = serde_json::to_vec(&seeds)?;
            if path.exists() {
                let old = fs::read(&path)?;
                if old != bytes {
                    return Err("AX template contents changed for an immutable key".into());
                }
                return Ok(SandboxBackendPrewarmResult { reused: true });
            }
            let parent = path.parent().ok_or("AX template parent unavailable")?;
            fs::create_dir_all(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            let temporary = parent.join(format!(".template-{}", uuid::Uuid::new_v4()));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            let linked = fs::hard_link(&temporary, &path);
            let _ = fs::remove_file(&temporary);
            match linked {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if fs::read(&path)? != bytes {
                        return Err("AX template contents changed for an immutable key".into());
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
            let config = Config::from_env()?;
            let seeds: Vec<Seed> = if let Some(key) = &input.template_key {
                let path = Self::template(&config, key);
                if !path.is_file() {
                    return Err(Box::new(adam::SandboxTemplateNotProvisionedError {
                        backend_name: self.name().into(),
                        template_key: key.clone(),
                    }) as BoxError);
                }
                serde_json::from_slice(&fs::read(path)?)?
            } else {
                vec![]
            };
            let actor = Ax::new(config, &input.session_key);
            if let Some(previous) = &input.existing_metadata
                && (previous.get("actor") != Some(&json!(actor.name))
                    || previous.get("image") != Some(&json!(actor.config.image))
                    || previous.get("atespace") != Some(&json!(actor.config.atespace))
                    || previous.get("template") != Some(&json!(input.template_key)))
            {
                return Err(Box::new(adam::SandboxSessionStateIncompatibleError {
                    backend_name: self.name().into(),
                }) as BoxError);
            }
            actor.ensure().await?;
            let remote = Arc::new(Remote::new(actor)?);
            let session = adam_sandbox::build_sandbox_session(remote.clone());
            let marker = "/workspace/.system-template-ready";
            let expected = hex(&Sha256::digest(serde_json::to_vec(&seeds)?));
            match session
                .read_text_file(adam::SandboxReadTextFileOptions {
                    path: marker.into(),
                    ..Default::default()
                })
                .await?
            {
                Some(actual) if actual == expected => {}
                Some(_) => {
                    return Err(
                        "AX workspace template marker differs from immutable template".into(),
                    );
                }
                None => {
                    for seed in seeds {
                        session
                            .write_binary_file(&seed.path, seed.bytes.into())
                            .await?;
                    }
                    session.write_text_file(marker, expected.clone()).await?;
                }
            }
            Ok(Box::new(Handle {
                remote,
                session,
                key: input.session_key,
                template: input.template_key,
            }) as Box<dyn SandboxBackendHandle>)
        })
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
            if let Some(options) = options
                && options
                    .get("networkPolicy")
                    .is_some_and(|policy| policy != "deny-all")
            {
                return Err("AX sandbox cannot widen deny-all network policy".into());
            }
            Ok(self.session.clone())
        })
    }
    fn capture_state(&self) -> BoxFuture<'_, Result<SandboxBackendSessionState, BoxError>> {
        Box::pin(async move {
            Ok(SandboxBackendSessionState{backend_name:"system-ax".into(),session_key:self.key.clone(),metadata:json!({"actor":self.remote.actor.name,"atespace":self.remote.actor.config.atespace,"image":self.remote.actor.config.image,"template":self.template}).as_object().ok_or("AX state metadata invalid")?.clone()})
        })
    }
    fn delete(&self, _options: SandboxDeleteOptions) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            self.remote.actor.delete().await?;
            Ok(())
        })
    }
    fn stop(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            self.remote.actor.suspend().await?;
            Ok(())
        })
    }
    fn shutdown(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        self.stop()
    }
}
