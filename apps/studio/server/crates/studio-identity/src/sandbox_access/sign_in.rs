//! Studio's short-lived provider sign-in sandboxes (`ps-<12 hex>`).
//!
//! Sandbox access admits these four calls from Studio only for `ps-` names and
//! only from the operator-pinned `provider-sign-in` template with exactly its
//! policy, and asks Studio to authorize each one. The member's credential leaves
//! the sandbox through an exec; it never enters one.
use super::*;
use futures::StreamExt;
use tokio::sync::mpsc;

/// The template sandbox access pins for Studio's sign-in placements.
pub const SIGN_IN_TEMPLATE: &str = "provider-sign-in";

#[derive(Clone, PartialEq, Message)]
struct SignInSpec {
    /// The canonical `openshell.sandbox.v1.SandboxPolicy`, already encoded: a
    /// length-delimited message field and a bytes field share one wire form.
    #[prost(bytes = "vec", tag = "7")]
    policy: Vec<u8>,
    #[prost(string, repeated, tag = "12")]
    command: Vec<String>,
}
#[derive(Clone, PartialEq, Message)]
struct CreateSandbox {
    #[prost(message, optional, tag = "1")]
    spec: Option<SignInSpec>,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(string, tag = "6")]
    workload_template: String,
    #[prost(message, optional, tag = "7")]
    workspace_scope: Option<WorkspaceSelector>,
    #[prost(string, tag = "8")]
    request_id: String,
}
#[derive(Clone, PartialEq, Message)]
struct GetSandbox {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(message, optional, tag = "2")]
    workspace_scope: Option<WorkspaceSelector>,
}
#[derive(Clone, PartialEq, Message)]
struct DeleteSandbox {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(message, optional, tag = "2")]
    workspace_scope: Option<WorkspaceSelector>,
    #[prost(bool, tag = "3")]
    allow_missing: bool,
    #[prost(string, tag = "4")]
    request_id: String,
}
#[derive(Clone, PartialEq, Message)]
struct SandboxMeta {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    name: String,
}
#[derive(Clone, PartialEq, Message)]
struct SandboxStatus {
    #[prost(int32, tag = "6")]
    phase: i32,
}
#[derive(Clone, PartialEq, Message)]
struct Sandbox {
    #[prost(message, optional, tag = "1")]
    metadata: Option<SandboxMeta>,
    #[prost(message, optional, tag = "3")]
    status: Option<SandboxStatus>,
}
#[derive(Clone, PartialEq, Message)]
struct SandboxResponse {
    #[prost(message, optional, tag = "1")]
    sandbox: Option<Sandbox>,
}
#[derive(Clone, PartialEq, Message)]
struct Exec {
    #[prost(string, tag = "1")]
    sandbox: String,
    #[prost(string, repeated, tag = "2")]
    command: Vec<String>,
    #[prost(btree_map = "string, string", tag = "4")]
    environment: std::collections::BTreeMap<String, String>,
    #[prost(bool, tag = "7")]
    tty: bool,
    #[prost(uint32, tag = "8")]
    cols: u32,
    #[prost(uint32, tag = "9")]
    rows: u32,
    #[prost(bool, tag = "10")]
    no_login_shell: bool,
    #[prost(string, tag = "11")]
    request_id: String,
    #[prost(message, optional, tag = "12")]
    workspace_scope: Option<WorkspaceSelector>,
}
#[derive(Clone, PartialEq, Message)]
struct ExecInput {
    #[prost(oneof = "exec_input::Payload", tags = "1, 2")]
    payload: Option<exec_input::Payload>,
}
mod exec_input {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub(super) enum Payload {
        #[prost(message, tag = "1")]
        Start(super::Exec),
        #[prost(bytes, tag = "2")]
        Stdin(Vec<u8>),
    }
}
#[derive(Clone, PartialEq, Message)]
struct Chunk {
    #[prost(bytes = "vec", tag = "1")]
    data: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
struct ExitStatus {
    #[prost(int32, tag = "1")]
    exit_code: i32,
}
#[derive(Clone, PartialEq, Message)]
struct ExecEvent {
    #[prost(oneof = "exec_event::Payload", tags = "1, 2, 3")]
    payload: Option<exec_event::Payload>,
}
mod exec_event {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub(super) enum Payload {
        #[prost(message, tag = "1")]
        Stdout(super::Chunk),
        #[prost(message, tag = "2")]
        Stderr(super::Chunk),
        #[prost(message, tag = "3")]
        Exit(super::ExitStatus),
    }
}

/// `SANDBOX_PHASE_*` values a sign-in waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInPhase {
    Ready,
    Failed,
    Other,
}

/// A placed sign-in sandbox's identity and phase.
#[derive(Clone, Debug)]
pub struct SignInSandbox {
    pub id: String,
    pub phase: SignInPhase,
}

/// One program to run in a sign-in sandbox.
pub struct SignInCommand {
    pub command: Vec<String>,
    pub environment: std::collections::BTreeMap<String, String>,
    /// A terminal, sized so the client never wraps a line.
    pub tty: bool,
}

/// What the program printed, then how it ended.
#[derive(Debug)]
pub enum SignInOutput {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exit(i32),
}

/// The open program: its input, and its output until it exits or the stream ends.
pub struct SignInExec {
    pub input: mpsc::Sender<Vec<u8>>,
    pub output: futures::stream::BoxStream<'static, Result<SignInOutput, Error>>,
}

impl SandboxAccess {
    /// A request carrying Studio's fresh token and the member's context.
    async fn sign_in_request<B>(
        &self,
        body: B,
        member: Uuid,
        organization: Uuid,
        operation: Uuid,
        sandbox_id: Option<&str>,
    ) -> Result<Request<B>, Error> {
        let identity = system_identity::ServiceClient::load(&self.identity_file)
            .map_err(|_| Error::NotConfigured)?;
        // A freshly loaded client has no cached token: an interactive exec gets no
        // renewal, so it lasts as long as this token, up to 300 seconds.
        let bearer = identity.bearer().await.map_err(|_| Error::Unavailable)?;
        let mut request = Request::new(body);
        let mut headers = vec![
            ("authorization", format!("Bearer {bearer}")),
            ("x-studio-actor-id", member.to_string()),
            ("x-studio-organization-id", organization.to_string()),
            ("x-studio-conversation-id", organization.to_string()),
            ("x-studio-operation-id", operation.to_string()),
        ];
        if let Some(id) = sandbox_id {
            headers.push(("x-openshell-sandbox-id", id.to_owned()));
        }
        for (name, value) in headers {
            let mut value: tonic::metadata::MetadataValue<_> =
                value.parse().map_err(|_| Error::Unavailable)?;
            value.set_sensitive(true);
            request.metadata_mut().insert(name, value);
        }
        Ok(request)
    }

    async fn sign_in_unary<B, T>(
        &self,
        method: &'static str,
        request: Request<B>,
    ) -> Result<T, Error>
    where
        B: Message + Default + Clone + Send + Sync + 'static,
        T: Message + Default + Send + Sync + 'static,
    {
        let mut client = Grpc::new(self.channel().await?);
        client.ready().await.map_err(|_| Error::Unavailable)?;
        client
            .unary(
                request,
                http::uri::PathAndQuery::from_static(method),
                ProstCodec::<B, T>::default(),
            )
            .await
            .map(tonic::Response::into_inner)
            .map_err(|status| Error::Status(status.code()))
    }

    /// Creates `name` from the pinned sign-in template with exactly its canonical
    /// `policy`. `request_id` makes a retry of the same attempt one creation.
    /// Returns the sandbox's immutable id.
    pub async fn create_sign_in_sandbox(
        &self,
        name: &str,
        policy: Vec<u8>,
        command: Vec<String>,
        request_id: Uuid,
        member: Uuid,
        organization: Uuid,
    ) -> Result<String, Error> {
        let body = CreateSandbox {
            spec: Some(SignInSpec { policy, command }),
            name: name.into(),
            workload_template: SIGN_IN_TEMPLATE.into(),
            workspace_scope: self.scope(),
            request_id: request_id.to_string(),
        };
        let request = self
            .sign_in_request(body, member, organization, request_id, None)
            .await?;
        let created: SandboxResponse = self
            .sign_in_unary("/openshell.v1.OpenShell/CreateSandbox", request)
            .await?;
        created
            .sandbox
            .and_then(|sandbox| sandbox.metadata)
            .filter(|meta| meta.name == name && !meta.id.is_empty())
            .map(|meta| meta.id)
            .ok_or(Error::Decode)
    }

    /// The sign-in sandbox `name`, or `None` once it is gone.
    pub async fn sign_in_sandbox(
        &self,
        name: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<Option<SignInSandbox>, Error> {
        let request = self
            .sign_in_request(
                GetSandbox {
                    name: name.into(),
                    workspace_scope: self.scope(),
                },
                member,
                organization,
                Uuid::new_v4(),
                None,
            )
            .await?;
        let found: SandboxResponse = match self
            .sign_in_unary("/openshell.v1.OpenShell/GetSandbox", request)
            .await
        {
            Err(Error::Status(tonic::Code::NotFound)) => return Ok(None),
            other => other?,
        };
        let sandbox = found.sandbox.ok_or(Error::Decode)?;
        let id = sandbox
            .metadata
            .filter(|meta| meta.name == name && !meta.id.is_empty())
            .map(|meta| meta.id)
            .ok_or(Error::Decode)?;
        let phase = match sandbox.status.unwrap_or_default().phase {
            2 => SignInPhase::Ready,
            // Error, deleting, stopping, stopped or completed: it will not become ready.
            3 | 4 | 6 | 7 | 9 => SignInPhase::Failed,
            _ => SignInPhase::Other,
        };
        Ok(Some(SignInSandbox { id, phase }))
    }

    /// Deletes the sign-in sandbox `name` whose id is `id`; a missing one is deleted.
    pub async fn delete_sign_in_sandbox(
        &self,
        name: &str,
        id: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        let operation = Uuid::new_v4();
        let request = self
            .sign_in_request(
                DeleteSandbox {
                    name: name.into(),
                    workspace_scope: self.scope(),
                    allow_missing: true,
                    request_id: operation.to_string(),
                },
                member,
                organization,
                operation,
                Some(id),
            )
            .await?;
        match self
            .sign_in_unary::<_, Ignored>("/openshell.v1.OpenShell/DeleteSandbox", request)
            .await
        {
            Ok(_) | Err(Error::Status(tonic::Code::NotFound)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Runs `command` in the ready sign-in sandbox `name` (id `id`) with a
    /// bidirectional stream: the returned sender types into it.
    pub async fn exec_sign_in(
        &self,
        name: &str,
        id: &str,
        command: SignInCommand,
        member: Uuid,
        organization: Uuid,
    ) -> Result<SignInExec, Error> {
        let operation = Uuid::new_v4();
        let start = ExecInput {
            payload: Some(exec_input::Payload::Start(Exec {
                sandbox: name.into(),
                command: command.command,
                environment: command.environment,
                tty: command.tty,
                // A wide terminal keeps the client's links on one line.
                cols: if command.tty { 4096 } else { 0 },
                rows: if command.tty { 100 } else { 0 },
                no_login_shell: true,
                request_id: operation.to_string(),
                workspace_scope: self.scope(),
            })),
        };
        let (input, typed) = mpsc::channel::<Vec<u8>>(8);
        let typed = futures::stream::unfold(typed, |mut typed| async move {
            typed.recv().await.map(|bytes| {
                (
                    ExecInput {
                        payload: Some(exec_input::Payload::Stdin(bytes)),
                    },
                    typed,
                )
            })
        });
        let stream = futures::stream::once(async move { start }).chain(typed);
        let request = self
            .sign_in_request(stream, member, organization, operation, Some(id))
            .await?;
        // A stream outlives any per-request timeout, so it gets its own connection
        // with only a connect timeout.
        let mut endpoint = Endpoint::from_shared(self.endpoint.clone())
            .map_err(|_| Error::NotConfigured)?
            .connect_timeout(Duration::from_secs(5));
        if self.endpoint.starts_with("https://") {
            let mut tls = ClientTlsConfig::new().with_webpki_roots();
            if let Some(path) = &self.ca_file {
                let pem = tokio::fs::read(path)
                    .await
                    .map_err(|_| Error::NotConfigured)?;
                tls = tls.ca_certificate(Certificate::from_pem(pem));
            }
            endpoint = endpoint.tls_config(tls).map_err(|_| Error::NotConfigured)?;
        }
        let channel = endpoint.connect().await.map_err(|_| Error::Unavailable)?;
        let mut client = Grpc::new(channel).max_decoding_message_size(4 * 1024 * 1024);
        client.ready().await.map_err(|_| Error::Unavailable)?;
        let response = tokio::time::timeout(
            Duration::from_secs(30),
            client.streaming(
                request,
                http::uri::PathAndQuery::from_static(
                    "/openshell.v1.OpenShell/ExecSandboxInteractive",
                ),
                ProstCodec::<ExecInput, ExecEvent>::default(),
            ),
        )
        .await
        .map_err(|_| Error::Unavailable)?
        .map_err(|status| Error::Status(status.code()))?;
        let output = response
            .into_inner()
            .filter_map(|event| async move {
                match event {
                    Err(status) => Some(Err(Error::Status(status.code()))),
                    Ok(ExecEvent { payload }) => match payload? {
                        exec_event::Payload::Stdout(chunk) => {
                            Some(Ok(SignInOutput::Stdout(chunk.data)))
                        }
                        exec_event::Payload::Stderr(chunk) => {
                            Some(Ok(SignInOutput::Stderr(chunk.data)))
                        }
                        exec_event::Payload::Exit(exit) => {
                            Some(Ok(SignInOutput::Exit(exit.exit_code)))
                        }
                    },
                }
            })
            .boxed();
        Ok(SignInExec { input, output })
    }
}
