use super::{
    config::{Config, Context, confined_path},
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

const MAX_OUTPUT: usize = 64 * 1024 * 1024;
const CONTROL: &str = r#"import json,os,subprocess,sys
root='/sandbox/.system-processes';os.makedirs(root,mode=0o700,exist_ok=True)
path=root+'/'+sys.argv[1]+'.json'
p=subprocess.Popen(json.loads(sys.argv[2]),start_new_session=True)
try:
 start=open('/proc/'+str(p.pid)+'/stat').read().rsplit(')',1)[1].split()[19]
 with open(path,'x') as f: json.dump({'pid':p.pid,'start':start},f)
 result=p.wait();sys.exit(result if result>=0 else 128-result)
finally:
 try: os.unlink(path)
 except FileNotFoundError: pass
"#;
const KILL: &str = r#"import json,os,signal,sys
path='/sandbox/.system-processes/'+sys.argv[1]+'.json'
try:
 with open(path) as f: p=json.load(f)
 current=open('/proc/'+str(p['pid'])+'/stat').read().rsplit(')',1)[1].split()[19]
 if current!=p['start'] or os.getpgid(p['pid'])!=p['pid']: sys.exit(1)
 os.killpg(p['pid'],signal.SIGKILL)
except (FileNotFoundError,ProcessLookupError): pass
"#;
const PATH_PARENT: &str = r#"import os,stat,sys
# Resolve each directory relative to a pinned descriptor without following links.
def parent(path,create=False):
 if not path.startswith('/sandbox/'):raise ValueError('workspace path required')
 parts=path[len('/sandbox/'):].split('/')
 if any(p in ('','.','..') for p in parts):raise ValueError('invalid path component')
 fd=os.open('/sandbox',os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW)
 try:
  for part in parts[:-1]:
   if create:
    try:os.mkdir(part,mode=0o700,dir_fd=fd)
    except FileExistsError:pass
   nxt=os.open(part,os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW,dir_fd=fd)
   os.close(fd);fd=nxt
  return fd,parts[-1]
 except:
  os.close(fd);raise
"#;
const READ: &str = r#"try:
 directory,name=parent(sys.argv[1])
 try:
  fd=os.open(name,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK,dir_fd=directory)
  with os.fdopen(fd,'rb') as f:
   if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):raise ValueError('regular file required')
   while True:
    b=f.read(65536)
    if not b:break
    sys.stdout.buffer.write(b)
 finally:os.close(directory)
except FileNotFoundError:sys.exit(66)
"#;
const WRITE: &str = r#"import hashlib,struct,uuid
def exact(n):
 b=bytearray()
 while len(b)<n:
  part=sys.stdin.buffer.read(n-len(b))
  if not part:raise ValueError('incomplete upload')
  b.extend(part)
 return bytes(b)
directory,name=parent(sys.argv[1],True)
tmp='.system-upload-'+str(uuid.uuid4())
try:
 fd=os.open(tmp,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o600,dir_fd=directory)
 with os.fdopen(fd,'wb') as f:
  total=0;digest=hashlib.sha256()
  while True:
   size=struct.unpack('!I',exact(4))[0]
   if size==0:break
   total+=size
   if size>65536 or total>67108864:raise ValueError('file limit')
   b=exact(size);digest.update(b);f.write(b)
  if exact(32)!=digest.digest():raise ValueError('upload digest mismatch')
  if sys.stdin.buffer.read(1):raise ValueError('unexpected upload data')
  f.flush();os.fsync(f.fileno())
 os.replace(tmp,name,src_dir_fd=directory,dst_dir_fd=directory)
 os.fsync(directory)
finally:
 try:os.unlink(tmp,dir_fd=directory)
 except FileNotFoundError:pass
 os.close(directory)
"#;
const REMOVE: &str = r#"import shutil
try:
 directory,name=parent(sys.argv[1])
 try:
  mode=os.stat(name,dir_fd=directory,follow_symlinks=False).st_mode
  if stat.S_ISDIR(mode):
   if sys.argv[2]=='true':shutil.rmtree(name,dir_fd=directory)
   else:os.rmdir(name,dir_fd=directory)
  else:os.unlink(name,dir_fd=directory)
 finally:os.close(directory)
except FileNotFoundError:
 if sys.argv[3]!='true':raise
"#;

pub struct Remote {
    pub config: Arc<Config>,
    pub name: String,
    expected_id: Option<String>,
    rpc: OnceCell<Rpc>,
    live_id: OnceCell<String>,
}
impl Remote {
    pub fn new(config: Arc<Config>, name: String, expected_id: Option<String>) -> Self {
        Self {
            config,
            name,
            expected_id,
            rpc: OnceCell::new(),
            live_id: OnceCell::new(),
        }
    }
    pub async fn admit(&self, context: Context) -> Result<()> {
        let rpc = self
            .rpc
            .get_or_try_init(|| async {
                let mut rpc = Rpc::connect(self.config.clone(), context.clone()).await?;
                let sandbox = match rpc.find(&self.name).await? {
                    Some(sandbox) => sandbox,
                    None => {
                        ensure!(
                            self.expected_id.is_none(),
                            "persisted OpenShell sandbox no longer exists"
                        );
                        let response: wire::SandboxResponse = rpc
                            .unary(
                                "/openshell.v1.OpenShell/CreateSandbox",
                                wire::Create {
                                    spec: Some(wire::Spec {
                                        template: None,
                                        policy: Some(wire::VmPolicy { version: 1 }),
                                    }),
                                    name: self.name.clone(),
                                    labels: [(
                                        "system.horde.sh/conversation".into(),
                                        context.conversation_id.clone(),
                                    )]
                                    .into(),
                                    workload_template: self.config.workload_template.clone(),
                                    workspace_scope: rpc.scope(),
                                    request_id: stable_request(&self.name),
                                },
                                &stable_request(&self.name),
                            )
                            .await?;
                        response
                            .sandbox
                            .ok_or_else(|| anyhow::anyhow!("OpenShell creation omitted sandbox"))?
                    }
                };
                let id = rpc.verify(&sandbox, &self.name, self.expected_id.as_deref())?;
                if sandbox
                    .status
                    .as_ref()
                    .is_some_and(|status| matches!(status.phase, 7 | 12))
                {
                    let _: wire::SandboxResponse = rpc
                        .unary(
                            "/openshell.v1.OpenShell/StartSandbox",
                            wire::Lifecycle {
                                name: self.name.clone(),
                                workspace_scope: rpc.scope(),
                                request_id: uuid::Uuid::new_v4().to_string(),
                            },
                            &uuid::Uuid::new_v4().to_string(),
                        )
                        .await?;
                }
                let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
                loop {
                    let observed = rpc.find(&self.name).await?.ok_or_else(|| {
                        anyhow::anyhow!("OpenShell sandbox disappeared during admission")
                    })?;
                    rpc.verify(&observed, &self.name, Some(&id))?;
                    let phase = observed.status.as_ref().map(|s| s.phase).unwrap_or(0);
                    if phase == 2 {
                        break;
                    }
                    ensure!(
                        !matches!(phase, 3 | 4 | 9),
                        "OpenShell sandbox failed admission"
                    );
                    ensure!(
                        tokio::time::Instant::now() < deadline,
                        "OpenShell sandbox readiness deadline exceeded"
                    );
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                rpc.sandbox_id = Some(id.clone());
                self.live_id
                    .set(id)
                    .map_err(|_| anyhow::anyhow!("OpenShell identity already set"))?;
                Ok::<_, anyhow::Error>(rpc)
            })
            .await?;
        ensure!(
            rpc.context == context,
            "OpenShell handle cannot change its authenticated owner"
        );
        Ok(())
    }
    fn rpc(&self) -> Result<&Rpc> {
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
    pub async fn stop(&self) -> Result<()> {
        if let Some(rpc) = self.rpc.get() {
            let observed = rpc
                .find(&self.name)
                .await?
                .ok_or_else(|| anyhow::anyhow!("OpenShell sandbox missing before stop"))?;
            rpc.verify(&observed, &self.name, Some(self.id().await?))?;
            let operation = uuid::Uuid::new_v4().to_string();
            let _: wire::SandboxResponse = rpc
                .unary(
                    "/openshell.v1.OpenShell/StopSandbox",
                    wire::Lifecycle {
                        name: self.name.clone(),
                        workspace_scope: rpc.scope(),
                        request_id: operation.clone(),
                    },
                    &operation,
                )
                .await?;
        }
        Ok(())
    }
    pub async fn delete(&self) -> Result<()> {
        if let Some(rpc) = self.rpc.get() {
            if let Some(observed) = rpc.find(&self.name).await? {
                rpc.verify(&observed, &self.name, Some(self.id().await?))?;
            }
            let operation = uuid::Uuid::new_v4().to_string();
            let result: wire::Deleted = rpc
                .unary(
                    "/openshell.v1.OpenShell/DeleteSandbox",
                    wire::Delete {
                        name: self.name.clone(),
                        workspace_scope: rpc.scope(),
                        allow_missing: true,
                        request_id: operation.clone(),
                    },
                    &operation,
                )
                .await?;
            ensure!(
                result.sandbox_id.is_empty() || result.sandbox_id == self.id().await?,
                "OpenShell deletion identity mismatch"
            );
        }
        Ok(())
    }
    async fn ready(&self) -> Result<()> {
        let rpc = self.rpc()?;
        let id = self.id().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        let mut started = false;
        loop {
            let sandbox = rpc
                .find(&self.name)
                .await?
                .ok_or_else(|| anyhow::anyhow!("OpenShell sandbox is absent"))?;
            rpc.verify(&sandbox, &self.name, Some(id))?;
            let phase = sandbox
                .status
                .as_ref()
                .map(|status| status.phase)
                .unwrap_or(0);
            if phase == 2 {
                return Ok(());
            }
            if matches!(phase, 7 | 12) && !started {
                let operation = uuid::Uuid::new_v4().to_string();
                let _: wire::SandboxResponse = rpc
                    .unary(
                        "/openshell.v1.OpenShell/StartSandbox",
                        wire::Lifecycle {
                            name: self.name.clone(),
                            workspace_scope: rpc.scope(),
                            request_id: operation.clone(),
                        },
                        &operation,
                    )
                    .await?;
                started = true;
            }
            ensure!(
                !matches!(phase, 3 | 4 | 9),
                "OpenShell sandbox cannot resume"
            );
            ensure!(
                tokio::time::Instant::now() < deadline,
                "OpenShell sandbox resume deadline exceeded"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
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
                "python3".into(),
                "-c".into(),
                CONTROL.into(),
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
    async fn start(&self, options: SandboxSpawnOptions) -> Result<Process> {
        ensure!(
            !options
                .abort
                .as_ref()
                .is_some_and(|token| token.is_cancelled()),
            "OpenShell command cancelled"
        );
        self.ready().await?;
        let id = uuid::Uuid::new_v4().to_string();
        let request = self.command(options.clone(), &id)?;
        let rpc = self.rpc()?.clone();
        let (sender, mut stream) = rpc.exec(request).await?;
        let output = Arc::new(Output::default());
        let shared = output.clone();
        let pump = tokio::spawn(async move {
            let result: Result<()> = async {
                while let Some(event) = stream.message().await.map_err(|status| {
                    anyhow::anyhow!("OpenShell execution stream returned {}", status.code())
                })? {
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
fn stable_request(name: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(name.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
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
                sender
                    .send(wire::Input {
                        payload: Some(wire::input::Payload::Stdin(chunk.to_vec())),
                    })
                    .await
                    .map_err(|_| "OpenShell stdin stream closed")?;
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
        command: vec!["python3".into(), "-c".into(), KILL.into(), id.into()],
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
        while let Some(event) = events.message().await? {
            if let Some(wire::event::Payload::Exit(exit)) = event.payload {
                return Ok::<_, anyhow::Error>(exit.exit_code);
            }
        }
        anyhow::bail!("OpenShell cancellation has no exit status")
    })
    .await
    .map_err(|_| anyhow::anyhow!("OpenShell cancellation timed out"))??;
    ensure!(
        result == 0,
        "OpenShell cancellation rejected the process identity"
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
        Box::pin(async move { Ok(Box::new(self.start(options).await?) as Box<dyn SandboxProcess>) })
    }
    fn read_file(
        &self,
        path: &str,
    ) -> BoxFuture<'_, Result<Option<BoxStream<'static, Result<Bytes, BoxError>>>, BoxError>> {
        let path = confined_path(path);
        Box::pin(async move {
            let process = self
                .start(SandboxSpawnOptions {
                    cmd: "python3".into(),
                    args: vec!["-c".into(), format!("{PATH_PARENT}{READ}"), path?],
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
                .start(SandboxSpawnOptions {
                    cmd: "python3".into(),
                    args: vec!["-c".into(), format!("{PATH_PARENT}{WRITE}"), path?],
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
                .start(SandboxSpawnOptions {
                    cmd: "python3".into(),
                    args: vec![
                        "-c".into(),
                        format!("{PATH_PARENT}{REMOVE}"),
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
            if policy != SandboxNetworkPolicy::DENY_ALL {
                return Err(BoxError::from(
                    "OpenShell cannot widen the approved network profile",
                ));
            }
            let rpc = self.rpc()?;
            let sandbox = rpc
                .find(&self.name)
                .await?
                .ok_or("OpenShell sandbox disappeared")?;
            rpc.verify(&sandbox, &self.name, Some(self.id().await?))?;
            Ok(())
        })
    }
}
