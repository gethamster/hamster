//! Wire-compatible subset of NVIDIA OpenShell v0.1.6 public protobuf messages.
//! Field numbers match the pinned upstream protocol; unknown fields are ignored.
use prost::Message;
use std::collections::HashMap;
#[path = "wire_network.rs"]
mod network;
pub use network::*;
#[derive(Clone, PartialEq, Message)]
pub struct Workspace {
    #[prost(string, tag = "1")]
    pub workspace: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Meta {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(map = "string,string", tag = "4")]
    pub labels: HashMap<String, String>,
    #[prost(uint64, tag = "5")]
    pub resource_version: u64,
    #[prost(string, tag = "7")]
    pub workspace: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Template {
    #[prost(string, tag = "1")]
    pub image: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Spec {
    #[prost(message, optional, tag = "6")]
    pub template: Option<Template>,
    #[prost(message, optional, tag = "7")]
    pub policy: Option<VmPolicy>,
    #[prost(string, repeated, tag = "12")]
    pub command: Vec<String>,
    #[prost(bool, tag = "13")]
    pub tty: bool,
}
#[derive(Clone, PartialEq, Message)]
pub struct Status {
    #[prost(int32, tag = "6")]
    pub phase: i32,
    #[prost(uint32, tag = "7")]
    pub current_policy_version: u32,
}
#[derive(Clone, PartialEq, Message)]
pub struct Provenance {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub resource_version: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Sandbox {
    #[prost(message, optional, tag = "1")]
    pub metadata: Option<Meta>,
    #[prost(message, optional, tag = "2")]
    pub spec: Option<Spec>,
    #[prost(message, optional, tag = "3")]
    pub status: Option<Status>,
    #[prost(message, optional, tag = "20")]
    pub provenance: Option<Provenance>,
}
#[derive(Clone, PartialEq, Message)]
pub struct SandboxResponse {
    #[prost(message, optional, tag = "1")]
    pub sandbox: Option<Sandbox>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Create {
    #[prost(message, optional, tag = "1")]
    pub spec: Option<Spec>,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(map = "string,string", tag = "3")]
    pub labels: HashMap<String, String>,
    #[prost(string, tag = "6")]
    pub workload_template: String,
    #[prost(message, optional, tag = "7")]
    pub workspace_scope: Option<Workspace>,
    #[prost(string, tag = "8")]
    pub request_id: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Get {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub workspace_scope: Option<Workspace>,
}
#[derive(Clone, PartialEq, Message)]
pub struct UpdatePolicy {
    #[prost(string, tag = "1")]
    pub sandbox: String,
    #[prost(message, optional, tag = "2")]
    pub policy: Option<VmPolicy>,
    #[prost(uint64, tag = "8")]
    pub expected_resource_version: u64,
    #[prost(message, optional, tag = "10")]
    pub workspace_scope: Option<Workspace>,
    #[prost(string, tag = "11")]
    pub request_id: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct UpdatedPolicy {
    #[prost(uint32, tag = "1")]
    pub version: u32,
    #[prost(string, tag = "2")]
    pub policy_hash: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct PolicyStatusRequest {
    #[prost(string, tag = "1")]
    pub sandbox: String,
    #[prost(uint32, tag = "2")]
    pub version: u32,
    #[prost(message, optional, tag = "4")]
    pub workspace_scope: Option<Workspace>,
}
#[derive(Clone, PartialEq, Message)]
pub struct PolicyRevision {
    #[prost(uint32, tag = "1")]
    pub version: u32,
    #[prost(string, tag = "2")]
    pub policy_hash: String,
    #[prost(int32, tag = "3")]
    pub status: i32,
    #[prost(message, optional, tag = "7")]
    pub policy: Option<VmPolicy>,
}
#[derive(Clone, PartialEq, Message)]
pub struct PolicyStatus {
    #[prost(message, optional, tag = "1")]
    pub revision: Option<PolicyRevision>,
    #[prost(uint32, tag = "2")]
    pub active_version: u32,
}
#[derive(Clone, PartialEq, Message)]
pub struct Lifecycle {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub workspace_scope: Option<Workspace>,
    #[prost(string, tag = "3")]
    pub request_id: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Delete {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub workspace_scope: Option<Workspace>,
    #[prost(bool, tag = "3")]
    pub allow_missing: bool,
    #[prost(string, tag = "4")]
    pub request_id: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Deleted {
    #[prost(int32, tag = "2")]
    pub outcome: i32,
    #[prost(string, tag = "3")]
    pub sandbox_id: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Duration {
    #[prost(int64, tag = "1")]
    pub seconds: i64,
    #[prost(int32, tag = "2")]
    pub nanos: i32,
}
#[derive(Clone, PartialEq, Message)]
pub struct Exec {
    #[prost(string, tag = "1")]
    pub sandbox: String,
    #[prost(string, repeated, tag = "2")]
    pub command: Vec<String>,
    #[prost(string, tag = "3")]
    pub workdir: String,
    #[prost(map = "string,string", tag = "4")]
    pub environment: HashMap<String, String>,
    #[prost(message, optional, tag = "105")]
    pub execution_timeout: Option<Duration>,
    #[prost(bytes = "vec", tag = "6")]
    pub stdin: Vec<u8>,
    #[prost(bool, tag = "10")]
    pub no_login_shell: bool,
    #[prost(string, tag = "11")]
    pub request_id: String,
    #[prost(message, optional, tag = "12")]
    pub workspace_scope: Option<Workspace>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Input {
    #[prost(oneof = "input::Payload", tags = "1,2")]
    pub payload: Option<input::Payload>,
}
pub mod input {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Payload {
        #[prost(message, tag = "1")]
        Start(super::Exec),
        #[prost(bytes, tag = "2")]
        Stdin(Vec<u8>),
    }
}
#[derive(Clone, PartialEq, Message)]
pub struct Bytes {
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Exit {
    #[prost(int32, tag = "1")]
    pub exit_code: i32,
}
#[derive(Clone, PartialEq, Message)]
pub struct Event {
    #[prost(oneof = "event::Payload", tags = "1,2,3")]
    pub payload: Option<event::Payload>,
}
pub mod event {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Payload {
        #[prost(message, tag = "1")]
        Stdout(super::Bytes),
        #[prost(message, tag = "2")]
        Stderr(super::Bytes),
        #[prost(message, tag = "3")]
        Exit(super::Exit),
    }
}
#[derive(Clone, PartialEq, Message)]
pub struct TcpTarget {
    #[prost(string, tag = "1")]
    pub host: String,
    #[prost(uint32, tag = "2")]
    pub port: u32,
}
#[derive(Clone, PartialEq, Message)]
pub struct ForwardInit {
    #[prost(string, tag = "1")]
    pub sandbox: String,
    #[prost(string, tag = "3")]
    pub workspace: String,
    #[prost(message, optional, tag = "6")]
    pub tcp: Option<TcpTarget>,
}
#[derive(Clone, PartialEq, Message)]
pub struct ForwardFrame {
    #[prost(oneof = "forward::Payload", tags = "1,2,50001")]
    pub payload: Option<forward::Payload>,
}
pub mod forward {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Payload {
        #[prost(message, tag = "1")]
        Init(super::ForwardInit),
        #[prost(bytes, tag = "2")]
        Data(Vec<u8>),
        /// A newer token for the open stream (`system_identity::STREAM_RENEWAL_FIELD`).
        /// Not an OpenShell field: sandbox access consumes the frame, and only a sandbox
        /// access that offered renewal in its response headers is sent one.
        #[prost(string, tag = "50001")]
        Renew(String),
    }
}
