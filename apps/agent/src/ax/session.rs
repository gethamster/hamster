use super::{
    config::{Command, Output},
    rpc::Ax,
};
use adam::{
    BoxError, BoxFuture, BoxStream, InternalSandboxSession, SandboxNetworkPolicy, SandboxProcess,
    SandboxRemovePathOptions, SandboxSpawnOptions,
};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone)]
pub struct Remote {
    pub actor: Ax,
    pub client: reqwest::Client,
}
impl Remote {
    pub fn new(actor: Ax) -> Result<Self, BoxError> {
        Ok(Self {
            actor,
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .build()?,
        })
    }
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(
                method,
                format!("{}{}", self.actor.config.router.trim_end_matches('/'), path),
            )
            .header(
                "ate-target-actor",
                format!("{}/{}", self.actor.config.atespace, self.actor.name),
            )
            .bearer_auth(&self.actor.token)
    }
    pub async fn json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, BoxError> {
        let mut request = self.request(method.clone(), path);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let retry = if method == reqwest::Method::POST && path == "/processes" {
            request.try_clone()
        } else {
            None
        };
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => match retry {
                Some(request) => request.send().await?,
                None => return Err(Box::new(error)),
            },
        };
        if !response.status().is_success() {
            return Err(format!("AX sandbox returned {}", response.status()).into());
        }
        Ok(response.json().await?)
    }
    async fn write(&self, path: &str, bytes: Bytes) -> Result<(), BoxError> {
        let response = self
            .request(reqwest::Method::PUT, "/files")
            .query(&[("path", path)])
            .body(bytes)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(format!("AX sandbox file write returned {}", response.status()).into());
        }
        Ok(())
    }
}
impl InternalSandboxSession for Remote {
    fn id(&self) -> &str {
        &self.actor.name
    }
    fn resolve_path(&self, path: &str) -> String {
        if path.starts_with('/') {
            path.into()
        } else {
            format!("/workspace/{path}")
        }
    }
    fn spawn(
        &self,
        options: SandboxSpawnOptions,
    ) -> BoxFuture<'_, Result<Box<dyn SandboxProcess>, BoxError>> {
        Box::pin(async move {
            if options
                .abort
                .as_ref()
                .is_some_and(|abort| abort.is_cancelled())
            {
                return Err("AX command cancelled".into());
            }
            let abort = options.abort.clone();
            let id = uuid::Uuid::new_v4().to_string();
            let command = Command {
                cmd: options.cmd,
                args: options.args,
                cwd: options.cwd,
                env: options.env,
                stdin: options.stdin.map(|bytes| bytes.to_vec()),
                timeout_ms: options.timeout_ms,
            };
            self.json(
                reqwest::Method::POST,
                "/processes",
                Some(json!({"id":id,"command":command})),
            )
            .await?;
            let watcher = if let Some(abort) = abort {
                let remote = self.clone();
                let process_id = id.clone();
                Some(tokio::spawn(async move {
                    abort.cancelled().await;
                    let _ = remote
                        .json(
                            reqwest::Method::DELETE,
                            &format!("/processes/{process_id}"),
                            None,
                        )
                        .await;
                }))
            } else {
                None
            };
            Ok(Box::new(Process {
                remote: self.clone(),
                id,
                watcher,
            }) as Box<dyn SandboxProcess>)
        })
    }
    fn read_file(
        &self,
        path: &str,
    ) -> BoxFuture<'_, Result<Option<BoxStream<'static, Result<Bytes, BoxError>>>, BoxError>> {
        let path = path.to_owned();
        Box::pin(async move {
            let response = self
                .request(reqwest::Method::GET, "/files")
                .query(&[("path", path)])
                .send()
                .await?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if !response.status().is_success() {
                return Err(format!("AX sandbox file read returned {}", response.status()).into());
            }
            Ok(Some(Box::pin(
                response
                    .bytes_stream()
                    .map_err(|error| Box::new(error) as BoxError),
            )
                as BoxStream<'static, Result<Bytes, BoxError>>))
        })
    }
    fn write_file(
        &self,
        path: &str,
        mut data: BoxStream<'static, Result<Bytes, BoxError>>,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        let path = path.to_owned();
        Box::pin(async move {
            let mut bytes = Vec::new();
            while let Some(chunk) = data.next().await {
                let chunk = chunk?;
                if bytes.len() + chunk.len() > 64 * 1024 * 1024 {
                    return Err("AX file exceeds64MiB".into());
                }
                bytes.extend_from_slice(&chunk);
            }
            self.write(&path, Bytes::from(bytes)).await
        })
    }
    fn remove_path(
        &self,
        options: SandboxRemovePathOptions,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            self.json(reqwest::Method::DELETE,"/files",Some(json!({"path":self.resolve_path(&options.path),"force":options.force,"recursive":options.recursive}))).await?;
            Ok(())
        })
    }
    fn set_network_policy(
        &self,
        policy: SandboxNetworkPolicy,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            if policy != SandboxNetworkPolicy::DENY_ALL {
                return Err("cloud native sandboxes require deny-all egress".into());
            }
            // Reattach validates the immutable gateway specification before executing any operation.
            Ok(())
        })
    }
}
struct Process {
    remote: Remote,
    id: String,
    watcher: Option<tokio::task::JoinHandle<()>>,
}
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(watcher) = &self.watcher {
            watcher.abort();
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let remote = self.remote.clone();
            let path = self.path("release");
            runtime.spawn(async move {
                let _ = remote.json(reqwest::Method::DELETE, &path, None).await;
            });
        }
    }
}
impl Process {
    fn path(&self, suffix: &str) -> String {
        format!("/processes/{}/{suffix}", self.id)
    }
    fn output(&self, kind: &str) -> BoxStream<'_, Result<Bytes, BoxError>> {
        let remote = self.remote.clone();
        let path = self.path(kind);
        Box::pin(futures::stream::try_unfold(
            (remote, path, 0usize, false),
            |(remote, path, offset, done)| async move {
                if done {
                    return Ok(None);
                }
                let value = remote
                    .json(
                        reqwest::Method::GET,
                        &format!("{path}?offset={offset}"),
                        None,
                    )
                    .await?;
                let output: Output = serde_json::from_value(value)?;
                if output.data.is_empty() && !output.done {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                let length = output.data.len();
                Ok(Some((
                    Bytes::from(output.data),
                    (remote, path, offset + length, output.done),
                )))
            },
        ))
    }
}
impl SandboxProcess for Process {
    fn stdout(&self) -> BoxStream<'_, Result<Bytes, BoxError>> {
        self.output("stdout")
    }
    fn stderr(&self) -> BoxStream<'_, Result<Bytes, BoxError>> {
        self.output("stderr")
    }
    fn write_stdin(&self, bytes: Bytes) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            self.remote
                .json(
                    reqwest::Method::PUT,
                    &self.path("stdin"),
                    Some(json!({"data":bytes.to_vec()})),
                )
                .await?;
            Ok(())
        })
    }
    fn close_stdin(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            self.remote
                .json(reqwest::Method::DELETE, &self.path("stdin"), None)
                .await?;
            Ok(())
        })
    }
    fn wait(&self) -> BoxFuture<'_, Result<i32, BoxError>> {
        Box::pin(async move {
            loop {
                let value = self
                    .remote
                    .json(reqwest::Method::GET, &self.path("wait"), None)
                    .await?;
                if let Some(code) = value["exitCode"].as_i64() {
                    return Ok(i32::try_from(code)?);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    }
    fn kill(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            self.remote
                .json(
                    reqwest::Method::DELETE,
                    &format!("/processes/{}", self.id),
                    None,
                )
                .await?;
            Ok(())
        })
    }
}
