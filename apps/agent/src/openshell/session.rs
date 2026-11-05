use super::{
    config::{Config, Context, confined_path},
    network_profile::Profile,
    rpc::Rpc,
    wire,
};
use adam::{
    BoxError, BoxFuture, BoxStream, InternalSandboxSession, SandboxNetworkPolicy, SandboxProcess,
    SandboxRemovePathOptions, SandboxSpawnOptions,
};
use anyhow::{Result, ensure};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, OnceCell};

#[path = "session_admission.rs"]
mod admission;
#[path = "session_network.rs"]
mod network_control;

const MAX_OUTPUT: usize = 64 * 1024 * 1024;
const WORKSPACE_HELPER: &str = "/usr/local/bin/kata-workspace";
const WORKSPACE_PROTOCOL: &[u8] = b"openshell-kata-workspace/1\n";

pub struct Remote {
    pub config: Arc<Config>,
    pub name: String,
    expected_id: Option<String>,
    rpc: OnceCell<Rpc>,
    live_id: OnceCell<String>,
    helper_ready: OnceCell<()>,
    admission: tokio::sync::Mutex<admission::State>,
    initial_network: OnceCell<Profile>,
    admitted_network: OnceCell<Profile>,
    network: Arc<tokio::sync::RwLock<Option<Profile>>>,
    pub(super) promotion: Arc<super::promotion::State>,
    pub(super) create_operation: Option<String>,
}
impl Remote {
    pub fn new(config: Arc<Config>, name: String, expected_id: Option<String>) -> Self {
        Self {
            config,
            name,
            expected_id,
            rpc: OnceCell::new(),
            live_id: OnceCell::new(),
            helper_ready: OnceCell::new(),
            admission: tokio::sync::Mutex::new(admission::State::default()),
            initial_network: OnceCell::new(),
            admitted_network: OnceCell::new(),
            network: Arc::new(tokio::sync::RwLock::new(None)),
            promotion: Arc::default(),
            create_operation: None,
        }
    }
    pub(super) fn active(&self) -> &Self {
        self.promotion
            .active
            .get()
            .map(AsRef::as_ref)
            .unwrap_or(self)
    }
    pub(super) fn rpc(&self) -> Result<&Rpc> {
        self.rpc
            .get()
            .ok_or_else(|| anyhow::anyhow!("OpenShell session has not been authorized"))
    }
    pub fn identity(&self) -> Result<&Context> {
        Ok(&self.rpc()?.context)
    }
    pub async fn id(&self) -> Result<&str> {
        self.live_id
            .get()
            .map(String::as_str)
            .ok_or_else(|| anyhow::anyhow!("OpenShell session has not been admitted"))
    }
    fn command(&self, options: SandboxSpawnOptions, id: &str) -> Result<wire::Exec> {
        ensure!(
            !options.cmd.is_empty() && options.cmd.len() <= 4096,
            "invalid OpenShell command"
        );
        let mut command = vec![options.cmd];
        command.extend(options.args);
        Ok(wire::Exec {
            sandbox: self.name.clone(),
            command: vec![
                WORKSPACE_HELPER.into(),
                "run".into(),
                id.into(),
                serde_json::to_string(&command)?,
            ],
            workdir: confined_path(options.cwd.as_deref().unwrap_or("/sandbox"))?,
            environment: options.env.into_iter().collect(),
            execution_timeout: options.timeout_ms.map(|ms| wire::Duration {
                seconds: (ms / 1000) as i64,
                nanos: ((ms % 1000) * 1_000_000) as i32,
            }),
            stdin: options.stdin.unwrap_or_default().to_vec(),
            no_login_shell: true,
            request_id: id.into(),
            workspace_scope: self.rpc()?.scope(),
        })
    }
    pub(super) async fn verify_helper(&self) -> Result<()> {
        let rpc = self.rpc()?;
        let request = wire::Exec {
            sandbox: self.name.clone(),
            command: vec![WORKSPACE_HELPER.into(), "protocol".into()],
            workdir: "/sandbox".into(),
            no_login_shell: true,
            workspace_scope: rpc.scope(),
            request_id: uuid::Uuid::new_v4().to_string(),
            execution_timeout: Some(wire::Duration {
                seconds: 10,
                nanos: 0,
            }),
            ..Default::default()
        };
        tokio::time::timeout(Duration::from_secs(15), async {
            let (sender, mut events) = rpc.exec(request).await?;
            drop(sender);
            let mut identity = Vec::new();
            while let Some(event) = events.message().await.map_err(|status| {
                anyhow::anyhow!(
                    "OpenShell guest workspace helper check returned {}",
                    status.code()
                )
            })? {
                match event.payload {
                    Some(wire::event::Payload::Stdout(bytes)) => {
                        ensure!(
                            identity.len() + bytes.data.len() <= 64,
                            "OpenShell guest workspace helper returned an invalid protocol"
                        );
                        identity.extend(bytes.data);
                    }
                    Some(wire::event::Payload::Exit(exit)) => {
                        ensure!(
                            exit.exit_code == 0 && identity == WORKSPACE_PROTOCOL,
                            "OpenShell guest workspace helper is unavailable or incompatible"
                        );
                        return Ok(());
                    }
                    _ => {}
                }
            }
            anyhow::bail!("OpenShell guest workspace helper returned no exit status")
        })
        .await
        .map_err(|_| anyhow::anyhow!("OpenShell guest workspace helper check timed out"))?
    }
    async fn start(&self, options: SandboxSpawnOptions) -> Result<Process> {
        let _operation = self.promotion.gate.read().await;
        if let Some(active) = self.promotion.active.get() {
            return Box::pin(active.start(options)).await;
        }
        ensure!(
            !options
                .abort
                .as_ref()
                .is_some_and(|token| token.is_cancelled()),
            "OpenShell command cancelled"
        );
        let network = self.network.read().await;
        ensure!(
            network.is_some(),
            "OpenShell network admission is unavailable"
        );
        self.ready(
            network
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("network admission missing"))?,
        )
        .await?;
        super::promotion::thaw_pending(&self.config, &self.name, self.id().await?, self.rpc()?)
            .await?;
        // This checks the guest API version for compatibility, not isolation.
        self.helper_ready
            .get_or_try_init(|| self.verify_helper())
            .await?;
        ensure!(
            !options
                .abort
                .as_ref()
                .is_some_and(|token| token.is_cancelled()),
            "OpenShell command cancelled"
        );
        let id = uuid::Uuid::new_v4().to_string();
        let request = self.command(options.clone(), &id)?;
        let rpc = self.rpc()?.clone();
        let (sender, mut stream) = rpc.exec(request).await?;
        let output = Arc::new(Output::default());
        let shared = output.clone();
        let promotion = super::promotion::Source {
            config: self.config.clone(),
            rpc: rpc.clone(),
            name: self.name.clone(),
            id: self.id().await?.to_owned(),
            initial: self.initial_network_intent()?.clone(),
            requested: self.network.clone(),
            state: self.promotion.clone(),
        };
        let command_id = id.clone();
        let pump = tokio::spawn(async move {
            let result: Result<()> = async {
                while let Some(event) = stream.message().await.map_err(|status| {
                    anyhow::anyhow!(
                        "OpenShell execution stream returned {}: {}",
                        status.code(),
                        status.message().chars().take(300).collect::<String>()
                    )
                })? {
                    if let Some(wire::event::Payload::Exit(exit)) = &event.payload
                        && exit.exit_code == 125
                    {
                        let notice = match promotion.request(&command_id).await {
                            Ok(true) => Some("\nSandbox moved to the Docker runtime. The interrupted command was not replayed.\n".to_owned()),
                            Ok(false) => None,
                            Err(error) => Some(format!("\nDocker sandbox move is pending: {error}. The command was not replayed.\n")),
                        };
                        if let Some(notice) = notice {
                            shared.state.lock().expect("OpenShell output lock poisoned").stderr.extend(notice.as_bytes());
                        }
                    }
                    let mut state = shared.state.lock().expect("OpenShell output lock poisoned");
                    match event.payload {
                        Some(wire::event::Payload::Stdout(data)) => {
                            ensure!(
                                state.stdout.len() + data.data.len() <= MAX_OUTPUT,
                                "OpenShell stdout limit exceeded"
                            );
                            state.stdout.extend(data.data);
                        }
                        Some(wire::event::Payload::Stderr(data)) => {
                            ensure!(
                                state.stderr.len() + data.data.len() <= MAX_OUTPUT,
                                "OpenShell stderr limit exceeded"
                            );
                            state.stderr.extend(data.data);
                        }
                        Some(wire::event::Payload::Exit(exit)) => state.exit = Some(exit.exit_code),
                        None => {}
                    }
                    drop(state);
                    shared.changed.notify_waiters();
                }
                ensure!(
                    shared
                        .state
                        .lock()
                        .expect("OpenShell output lock poisoned")
                        .exit
                        .is_some(),
                    "OpenShell stream ended without an exit status"
                );
                Ok(())
            }
            .await;
            if let Err(error) = result {
                shared
                    .state
                    .lock()
                    .expect("OpenShell output lock poisoned")
                    .error = Some(error.to_string());
            }
            shared.changed.notify_waiters();
        });
        let watcher = options.abort.map(|token| {
            let rpc = rpc.clone();
            let id = id.clone();
            let name = self.name.clone();
            let output = output.clone();
            tokio::spawn(async move {
                token.cancelled().await;
                if kill(&rpc, &name, &id).await.is_err() {
                    output
                        .state
                        .lock()
                        .expect("OpenShell output lock poisoned")
                        .error =
                        Some("OpenShell process cancellation could not be confirmed".into());
                    output.changed.notify_waiters();
                }
            })
        });
        Ok(Process {
            rpc,
            name: self.name.clone(),
            id,
            output,
            sender: Mutex::new(Some(sender)),
            pump,
            watcher,
        })
    }
}
#[derive(Default)]
struct Output {
    state: Mutex<OutputState>,
    changed: Notify,
}
#[derive(Default)]
struct OutputState {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit: Option<i32>,
    error: Option<String>,
}
struct Process {
    rpc: Rpc,
    name: String,
    id: String,
    output: Arc<Output>,
    sender: Mutex<Option<tokio::sync::mpsc::Sender<wire::Input>>>,
    pump: tokio::task::JoinHandle<()>,
    watcher: Option<tokio::task::JoinHandle<()>>,
}
impl Drop for Process {
    fn drop(&mut self) {
        self.pump.abort();
        if let Some(watcher) = &self.watcher {
            watcher.abort();
        }
    }
}
impl Process {
    fn output(&self, stderr: bool) -> BoxStream<'_, Result<Bytes, BoxError>> {
        let output = self.output.clone();
        Box::pin(futures::stream::try_unfold(
            (output, 0usize),
            move |(output, offset)| async move {
                loop {
                    let changed = output.changed.notified();
                    let result = {
                        let state = output.state.lock().expect("OpenShell output lock poisoned");
                        let bytes = if stderr { &state.stderr } else { &state.stdout };
                        if offset < bytes.len() {
                            let end = bytes.len().min(offset + 65536);
                            Some(Ok(Some((Bytes::copy_from_slice(&bytes[offset..end]), end))))
                        } else if let Some(error) = &state.error {
                            Some(Err(error.clone()))
                        } else if state.exit.is_some() {
                            Some(Ok(None))
                        } else {
                            None
                        }
                    };
                    match result {
                        Some(Ok(Some((bytes, next)))) => {
                            drop(changed);
                            return Ok(Some((bytes, (output, next))));
                        }
                        Some(Ok(None)) => return Ok(None),
                        Some(Err(error)) => return Err(BoxError::from(error)),
                        None => changed.await,
                    }
                }
            },
        ))
    }
}
impl SandboxProcess for Process {
    fn stdout(&self) -> BoxStream<'_, Result<Bytes, BoxError>> {
        self.output(false)
    }
    fn stderr(&self) -> BoxStream<'_, Result<Bytes, BoxError>> {
        self.output(true)
    }
    fn write_stdin(&self, bytes: Bytes) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            let sender = self
                .sender
                .lock()
                .expect("OpenShell stdin lock poisoned")
                .clone()
                .ok_or("OpenShell stdin is closed")?;
            for chunk in bytes.chunks(65536) {
                if sender
                    .send(wire::Input {
                        payload: Some(wire::input::Payload::Stdin(chunk.to_vec())),
                    })
                    .await
                    .is_err()
                {
                    let detail =
                        match tokio::time::timeout(Duration::from_secs(5), self.wait()).await {
                            Ok(Err(error)) => error.to_string(),
                            Ok(Ok(exit)) => {
                                let state = self
                                    .output
                                    .state
                                    .lock()
                                    .expect("OpenShell output lock poisoned");
                                let stderr = String::from_utf8_lossy(&state.stderr);
                                format!(
                                    "process exited {exit}: {}",
                                    stderr.chars().take(1024).collect::<String>()
                                )
                            }
                            Err(_) => "no terminal response within five seconds".into(),
                        };
                    return Err(format!("OpenShell stdin stream closed: {detail}").into());
                }
            }
            Ok(())
        })
    }
    fn close_stdin(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            self.sender
                .lock()
                .expect("OpenShell stdin lock poisoned")
                .take();
            Ok(())
        })
    }
    fn wait(&self) -> BoxFuture<'_, Result<i32, BoxError>> {
        Box::pin(async move {
            loop {
                let changed = self.output.changed.notified();
                {
                    let state = self
                        .output
                        .state
                        .lock()
                        .expect("OpenShell output lock poisoned");
                    if let Some(error) = &state.error {
                        return Err(error.clone().into());
                    }
                    if let Some(exit) = state.exit {
                        return Ok(exit);
                    }
                }
                changed.await;
            }
        })
    }
    fn kill(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            kill(&self.rpc, &self.name, &self.id)
                .await
                .map_err(Into::into)
        })
    }
}
async fn kill(rpc: &Rpc, name: &str, id: &str) -> Result<()> {
    let request = wire::Exec {
        sandbox: name.into(),
        command: vec![WORKSPACE_HELPER.into(), "kill".into(), id.into()],
        workdir: "/sandbox".into(),
        no_login_shell: true,
        workspace_scope: rpc.scope(),
        request_id: uuid::Uuid::new_v4().to_string(),
        execution_timeout: Some(wire::Duration {
            seconds: 10,
            nanos: 0,
        }),
        ..Default::default()
    };
    let (sender, mut events) = rpc.exec(request).await?;
    drop(sender);
    let result = tokio::time::timeout(Duration::from_secs(15), async move {
        let mut diagnostic = Vec::new();
        while let Some(event) = events.message().await? {
            match event.payload {
                Some(wire::event::Payload::Stderr(data)) => {
                    ensure!(
                        diagnostic.len() + data.data.len() <= 4096,
                        "OpenShell cancellation diagnostic exceeded its limit"
                    );
                    diagnostic.extend(data.data);
                }
                Some(wire::event::Payload::Exit(exit)) => {
                    return Ok::<_, anyhow::Error>((exit.exit_code, diagnostic));
                }
                _ => {}
            }
        }
        anyhow::bail!("OpenShell cancellation has no exit status")
    })
    .await
    .map_err(|_| anyhow::anyhow!("OpenShell cancellation timed out"))??;
    ensure!(
        result.0 == 0,
        "OpenShell cancellation rejected the process identity: {}",
        String::from_utf8_lossy(&result.1).trim()
    );
    Ok(())
}
impl InternalSandboxSession for Remote {
    fn id(&self) -> &str {
        &self.name
    }
    fn resolve_path(&self, path: &str) -> String {
        if path.starts_with('/') {
            path.into()
        } else {
            format!("/sandbox/{path}")
        }
    }
    fn spawn(
        &self,
        options: SandboxSpawnOptions,
    ) -> BoxFuture<'_, Result<Box<dyn SandboxProcess>, BoxError>> {
        Box::pin(async move {
            Ok(Box::new(self.active().start(options).await?) as Box<dyn SandboxProcess>)
        })
    }
    fn read_file(
        &self,
        path: &str,
    ) -> BoxFuture<'_, Result<Option<BoxStream<'static, Result<Bytes, BoxError>>>, BoxError>> {
        let path = confined_path(path);
        Box::pin(async move {
            let process = self
                .active()
                .start(SandboxSpawnOptions {
                    cmd: WORKSPACE_HELPER.into(),
                    args: vec!["read".into(), path?],
                    ..Default::default()
                })
                .await?;
            process.close_stdin().await?;
            let bytes = process
                .stdout()
                .try_fold(Vec::new(), |mut result, bytes| async move {
                    if result.len() + bytes.len() > MAX_OUTPUT {
                        return Err(BoxError::from("OpenShell file limit exceeded"));
                    }
                    result.extend_from_slice(&bytes);
                    Ok(result)
                })
                .await?;
            match process.wait().await? {
                66 => Ok(None),
                0 => Ok(Some(
                    Box::pin(futures::stream::once(async move { Ok(Bytes::from(bytes)) }))
                        as BoxStream<'static, Result<Bytes, BoxError>>,
                )),
                _ => Err("OpenShell file read failed".into()),
            }
        })
    }
    fn write_file(
        &self,
        path: &str,
        mut data: BoxStream<'static, Result<Bytes, BoxError>>,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        let path = confined_path(path);
        Box::pin(async move {
            let process = self
                .active()
                .start(SandboxSpawnOptions {
                    cmd: WORKSPACE_HELPER.into(),
                    args: vec!["write".into(), path?],
                    ..Default::default()
                })
                .await?;
            use sha2::{Digest, Sha256};
            let mut total = 0usize;
            let mut digest = Sha256::new();
            while let Some(bytes) = data.next().await {
                let bytes = match bytes {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        let _ = process.close_stdin().await;
                        let _ = process.kill().await;
                        return Err(error);
                    }
                };
                total = total
                    .checked_add(bytes.len())
                    .ok_or("OpenShell file limit exceeded")?;
                if total > MAX_OUTPUT {
                    let _ = process.close_stdin().await;
                    let _ = process.kill().await;
                    return Err("OpenShell file limit exceeded".into());
                }
                for chunk in bytes.chunks(65536) {
                    digest.update(chunk);
                    process
                        .write_stdin(Bytes::copy_from_slice(&(chunk.len() as u32).to_be_bytes()))
                        .await?;
                    process.write_stdin(Bytes::copy_from_slice(chunk)).await?;
                }
            }
            process
                .write_stdin(Bytes::from_static(&[0, 0, 0, 0]))
                .await?;
            process
                .write_stdin(Bytes::copy_from_slice(&digest.finalize()))
                .await?;
            process.close_stdin().await?;
            if process.wait().await? != 0 {
                return Err(BoxError::from("OpenShell file write failed"));
            }
            Ok(())
        })
    }
    fn remove_path(
        &self,
        options: SandboxRemovePathOptions,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            let path = confined_path(&options.path)?;
            if path == "/sandbox" {
                return Err(BoxError::from("cannot remove sandbox workspace root"));
            }
            let process = self
                .active()
                .start(SandboxSpawnOptions {
                    cmd: WORKSPACE_HELPER.into(),
                    args: vec![
                        "remove".into(),
                        path,
                        options.recursive.to_string(),
                        options.force.to_string(),
                    ],
                    abort: options.abort,
                    ..Default::default()
                })
                .await?;
            process.close_stdin().await?;
            if process.wait().await? != 0 {
                return Err(BoxError::from("OpenShell file removal failed"));
            }
            Ok(())
        })
    }
    fn set_network_policy(
        &self,
        policy: SandboxNetworkPolicy,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            let _operation = self.promotion.gate.read().await;
            self.active()
                .replace_network(super::network::from_sdk(
                    &policy,
                    Some(self.active().initial_network_intent()?),
                )?)
                .await
                .map_err(Into::into)
        })
    }
}

#[cfg(test)]
#[path = "session_admission_tests.rs"]
mod admission_tests;
