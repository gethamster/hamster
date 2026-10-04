// Copyright 2026 Google LLC
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at https://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.
//! Wire-compatible AX subset from google/ax d8ed0fe38bceb7842d3c47817d53d16ccdfcb601.
//! Field numbering matches Horde's Apache-2.0 proto/ax.proto; opaque workspace fields are bytes.
use prost::Message;
#[derive(Clone, PartialEq, Message)]
pub struct Meta {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub atespace: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Task {
    #[prost(string, tag = "1")]
    pub api_version: String,
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(message, optional, tag = "3")]
    pub metadata: Option<Meta>,
    #[prost(message, optional, tag = "4")]
    pub spec: Option<TaskSpec>,
    #[prost(message, optional, tag = "5")]
    pub status: Option<TaskStatus>,
}
#[derive(Clone, PartialEq, Message)]
pub struct TaskSpec {
    #[prost(bool, tag = "2")]
    pub suspend: bool,
    #[prost(string, tag = "3")]
    pub image: String,
    #[prost(string, repeated, tag = "4")]
    pub command: Vec<String>,
    #[prost(message, repeated, tag = "5")]
    pub env: Vec<Env>,
    #[prost(message, optional, tag = "6")]
    pub resources: Option<Resources>,
    #[prost(message, repeated, tag = "7")]
    pub workspaces: Vec<WorkspaceRef>,
    #[prost(message, optional, tag = "8")]
    pub gateway: Option<GatewayRef>,
    #[prost(bool, tag = "10")]
    pub debug: bool,
}
#[derive(Clone, PartialEq, Message)]
pub struct Env {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub value: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Resources {
    #[prost(message, optional, tag = "1")]
    pub requests: Option<ResourceList>,
    #[prost(message, optional, tag = "2")]
    pub limits: Option<ResourceList>,
}
#[derive(Clone, PartialEq, Message)]
pub struct ResourceList {
    #[prost(string, tag = "1")]
    pub cpu: String,
    #[prost(string, tag = "2")]
    pub memory: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct WorkspaceRef {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub path: String,
    #[prost(string, tag = "3")]
    pub goal: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct GatewayRef {
    #[prost(string, tag = "1")]
    pub name: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct TaskStatus {
    #[prost(string, tag = "1")]
    pub phase: String,
    #[prost(string, tag = "2")]
    pub id: String,
    #[prost(string, tag = "3")]
    pub actor: String,
    #[prost(string, tag = "4")]
    pub worker_ip: String,
    #[prost(message, repeated, tag = "7")]
    pub conditions: Vec<Condition>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Condition {
    #[prost(string, tag = "1")]
    pub kind: String,
    #[prost(string, tag = "2")]
    pub status: String,
    #[prost(string, tag = "4")]
    pub reason: String,
    #[prost(string, tag = "5")]
    pub message: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Gateway {
    #[prost(string, tag = "1")]
    pub api_version: String,
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(message, optional, tag = "3")]
    pub metadata: Option<Meta>,
    #[prost(message, optional, tag = "4")]
    pub spec: Option<GatewaySpec>,
}
#[derive(Clone, PartialEq, Message)]
pub struct GatewaySpec {
    #[prost(message, repeated, tag = "1")]
    pub listeners: Vec<Listener>,
    #[prost(message, optional, tag = "2")]
    pub egress: Option<Egress>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Listener {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(int32, tag = "2")]
    pub port: i32,
    #[prost(string, tag = "3")]
    pub protocol: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct Egress {
    #[prost(message, optional, tag = "1")]
    pub allowlist: Option<Allowlist>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Allowlist {
    #[prost(message, repeated, tag = "1")]
    pub hosts: Vec<HostRule>,
}
#[derive(Clone, PartialEq, Message)]
pub struct HostRule {
    #[prost(string, tag = "1")]
    pub host: String,
    #[prost(int32, tag = "2")]
    pub port: i32,
}
#[derive(Clone, PartialEq, Message)]
pub struct Workspace {
    #[prost(string, tag = "1")]
    pub api_version: String,
    #[prost(string, tag = "2")]
    pub kind: String,
    #[prost(message, optional, tag = "3")]
    pub metadata: Option<Meta>,
    #[prost(message, optional, tag = "4")]
    pub spec: Option<WorkspaceSpec>,
}
#[derive(Clone, PartialEq, Message)]
pub struct WorkspaceSpec {
    #[prost(bytes = "vec", repeated, tag = "1")]
    pub git: Vec<Vec<u8>>,
    #[prost(bytes = "vec", tag = "2")]
    pub mcp: Vec<u8>,
    #[prost(bytes = "vec", tag = "3")]
    pub skills: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Name {
    #[prost(string, tag = "1")]
    pub atespace: String,
    #[prost(string, tag = "2")]
    pub name: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct UpdateTask {
    #[prost(message, optional, tag = "1")]
    pub task: Option<Task>,
}
#[derive(Clone, PartialEq, Message)]
pub struct UpdateGateway {
    #[prost(message, optional, tag = "1")]
    pub gateway: Option<Gateway>,
}
#[derive(Clone, PartialEq, Message)]
pub struct UpdateWorkspace {
    #[prost(message, optional, tag = "1")]
    pub workspace: Option<Workspace>,
}
#[derive(Clone, PartialEq, Message)]
pub struct Empty {}
