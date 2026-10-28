//! Decode every admitted gRPC message before crossing the tenant boundary.
use anyhow::{Context, bail, ensure};
use prost_reflect::{DescriptorPool, DynamicMessage, Value};

/// Maximum uncompressed request message, including individual stream chunks.
pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// Method and immutable sandbox target derived from the first protobuf message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    pub action: &'static str,
    pub sandbox_ref: String,
    pub method: String,
}
/// Per-call parser that prevents retargeting a bidirectional stream.
pub struct Policy {
    descriptor: prost_reflect::MessageDescriptor,
    operation: Option<Operation>,
    workspace: String,
    method: String,
}
impl Policy {
    /// Select an explicitly supported method. Unknown and administrative methods are rejected.
    pub fn new(method: &str, workspace: &str) -> anyhow::Result<Self> {
        ensure!(
            [
                "CreateSandbox",
                "GetSandbox",
                "DeleteSandbox",
                "StartSandbox",
                "StopSandbox",
                "ExecSandbox",
                "ExecSandboxInteractive",
                "ForwardTcp",
                "CreateSshSession"
            ]
            .contains(&method),
            "unsupported method"
        );
        let pool = DescriptorPool::decode(
            include_bytes!(concat!(env!("OUT_DIR"), "/openshell.bin")).as_ref(),
        )?;
        let service = pool
            .get_service_by_name("openshell.v1.OpenShell")
            .context("missing protocol service")?;
        let descriptor = service
            .methods()
            .find(|m| m.name() == method)
            .context("missing protocol method")?
            .input();
        Ok(Self {
            descriptor,
            operation: None,
            workspace: workspace.to_owned(),
            method: method.to_owned(),
        })
    }
    /// Validate one complete uncompressed protobuf message and retain its target.
    pub fn accept(&mut self, bytes: &[u8]) -> anyhow::Result<Operation> {
        ensure!(bytes.len() <= MAX_MESSAGE, "request message too large");
        let message = DynamicMessage::decode(self.descriptor.clone(), bytes)?;
        let first = self.operation.is_none();
        let target = match self.method.as_str() {
            "ExecSandboxInteractive" => {
                if first {
                    nested(&message, "start")?
                } else {
                    ensure!(
                        !message.has_field_by_name("start"),
                        "stream retargeting denied"
                    );
                    ensure!(
                        message.has_field_by_name("stdin") || message.has_field_by_name("resize"),
                        "invalid stream message"
                    );
                    return self.operation.clone().context("missing stream operation");
                }
            }
            "ForwardTcp" => {
                if first {
                    nested(&message, "init")?
                } else {
                    ensure!(
                        !message.has_field_by_name("init") && message.has_field_by_name("data"),
                        "stream retargeting denied"
                    );
                    return self.operation.clone().context("missing stream operation");
                }
            }
            _ => {
                ensure!(first, "multiple unary request messages");
                message
            }
        };
        let workspace = if self.method == "ForwardTcp" {
            text(&target, "workspace")?
        } else {
            text(&nested(&target, "workspace_scope")?, "workspace")?
        };
        ensure!(workspace == self.workspace, "workspace mismatch");
        let sandbox_ref = if [
            "CreateSandbox",
            "GetSandbox",
            "DeleteSandbox",
            "StartSandbox",
            "StopSandbox",
        ]
        .contains(&self.method.as_str())
        {
            text(&target, "name")?
        } else {
            text(&target, "sandbox")?
        };
        ensure!(
            !sandbox_ref.is_empty()
                && sandbox_ref.len() <= 128
                && sandbox_ref
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "explicit sandbox name required"
        );
        if self.method == "CreateSandbox" {
            ensure!(
                !target.has_field_by_name("service_exposures"),
                "direct service exposure denied"
            );
        }
        let action = match self.method.as_str() {
            "CreateSandbox" => "create",
            "GetSandbox" => "read",
            "DeleteSandbox" => "delete",
            _ => "execute",
        };
        let operation = Operation {
            action,
            sandbox_ref,
            method: self.method.clone(),
        };
        self.operation = Some(operation.clone());
        Ok(operation)
    }
}
fn nested(message: &DynamicMessage, name: &str) -> anyhow::Result<DynamicMessage> {
    match message.get_field_by_name(name).as_deref() {
        Some(Value::Message(value)) if message.has_field_by_name(name) => Ok(value.clone()),
        _ => bail!("missing target"),
    }
}
fn text(message: &DynamicMessage, name: &str) -> anyhow::Result<String> {
    match message.get_field_by_name(name).as_deref() {
        Some(Value::String(value)) => Ok(value.clone()),
        _ => bail!("missing target"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::openshell::{
        datamodel::v1::{WorkspaceSelector, workspace_selector},
        v1::*,
    };
    use prost::Message;
    fn scope(name: &str) -> Option<WorkspaceSelector> {
        Some(WorkspaceSelector {
            selection: Some(workspace_selector::Selection::Workspace(name.into())),
        })
    }
    #[test]
    fn tenant_cannot_retarget_workspace_or_use_admin_methods() {
        let bytes = GetSandboxRequest {
            workspace_scope: scope("other"),
            name: "sandbox".into(),
        }
        .encode_to_vec();
        assert!(
            Policy::new("GetSandbox", "mine")
                .expect("test fixture succeeds")
                .accept(&bytes)
                .is_err()
        );
        for method in [
            "ListSandboxes",
            "CreateWorkspace",
            "GetProviderCredentials",
            "GetSandboxConfig",
            "Health",
        ] {
            assert!(Policy::new(method, "mine").is_err(), "{method}");
        }
    }
    #[test]
    fn interactive_stream_cannot_replace_initial_target() {
        let start = ExecSandboxInput {
            payload: Some(exec_sandbox_input::Payload::Start(ExecSandboxRequest {
                workspace_scope: scope("mine"),
                sandbox: "sandbox".into(),
                ..Default::default()
            })),
        }
        .encode_to_vec();
        let data = ExecSandboxInput {
            payload: Some(exec_sandbox_input::Payload::Stdin(vec![1, 2])),
        }
        .encode_to_vec();
        let mut policy =
            Policy::new("ExecSandboxInteractive", "mine").expect("test fixture succeeds");
        assert_eq!(
            policy
                .accept(&start)
                .expect("test fixture succeeds")
                .sandbox_ref,
            "sandbox"
        );
        assert!(policy.accept(&data).is_ok());
        assert!(policy.accept(&start).is_err());
    }
    #[test]
    fn no_empty_or_all_workspace_fallback() {
        let request = GetSandboxRequest {
            name: "sandbox".into(),
            workspace_scope: None,
        };
        assert!(
            Policy::new("GetSandbox", "mine")
                .expect("test fixture succeeds")
                .accept(&request.encode_to_vec())
                .is_err()
        );
    }
}
