//! Operator-pinned OpenShell policies for owner-placed thread and team sandboxes.
//!
//! The lifecycle owner and the private sandbox-access proxy read the same
//! OpenShell policy file and encode it identically. Access admits an owner
//! placement only when its native policy equals one the operator pinned, so a
//! tenant can never choose its own filesystem, process or egress rules.
//! Unknown or unsupported policy keys are rejected rather than ignored.

pub mod standard_runtime;

use anyhow::{Context, Result, ensure};
use prost::Message;
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

/// Maximum policy file size, checked before parsing.
pub const MAX_POLICY_BYTES: usize = 64 * 1024;

/// `openshell.sandbox.v1.SandboxPolicy`, restricted to the authored subset.
#[derive(Clone, PartialEq, Message)]
pub struct SandboxPolicy {
    #[prost(uint32, tag = "1")]
    pub version: u32,
    #[prost(message, optional, tag = "2")]
    pub filesystem: Option<FilesystemPolicy>,
    #[prost(message, optional, tag = "3")]
    pub landlock: Option<LandlockPolicy>,
    #[prost(message, optional, tag = "4")]
    pub process: Option<ProcessPolicy>,
    #[prost(btree_map = "string, message", tag = "5")]
    pub network_policies: BTreeMap<String, NetworkPolicyRule>,
}
#[derive(Clone, PartialEq, Message)]
pub struct FilesystemPolicy {
    #[prost(bool, tag = "1")]
    pub include_workdir: bool,
    #[prost(string, repeated, tag = "2")]
    pub read_only: Vec<String>,
    #[prost(string, repeated, tag = "3")]
    pub read_write: Vec<String>,
}
#[derive(Clone, PartialEq, Message)]
pub struct LandlockPolicy {
    #[prost(string, tag = "1")]
    pub compatibility: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct ProcessPolicy {
    #[prost(string, tag = "1")]
    pub run_as_user: String,
    #[prost(string, tag = "2")]
    pub run_as_group: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct NetworkPolicyRule {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, repeated, tag = "2")]
    pub endpoints: Vec<NetworkEndpoint>,
    #[prost(message, repeated, tag = "3")]
    pub binaries: Vec<NetworkBinary>,
}
#[derive(Clone, PartialEq, Message)]
pub struct NetworkEndpoint {
    #[prost(string, tag = "1")]
    pub host: String,
    #[prost(uint32, tag = "2")]
    pub port: u32,
    #[prost(string, tag = "3")]
    pub protocol: String,
    /// `NetworkTlsMode`: 0 inspect when configured, 1 skip.
    #[prost(int32, tag = "4")]
    pub tls: i32,
    /// `NetworkEnforcementMode`: 1 enforce, 2 audit.
    #[prost(int32, tag = "5")]
    pub enforcement: i32,
    /// `NetworkAccessPreset`: 1 read-only, 2 read-write, 3 full.
    #[prost(int32, tag = "6")]
    pub access: i32,
    #[prost(string, repeated, tag = "8")]
    pub allowed_ips: Vec<String>,
    #[prost(uint32, repeated, tag = "9")]
    pub ports: Vec<u32>,
    /// Requests refused although `access` allows them. A refusal wins over every rule
    /// that allows the request, a credential provider's too.
    #[prost(message, repeated, tag = "10")]
    pub deny_rules: Vec<DenyRule>,
    /// Keep `%2F` in request paths instead of rejecting it (npm scoped packages).
    #[prost(bool, tag = "11")]
    pub allow_encoded_slash: bool,
    /// Do not scan this credentialed endpoint's bodies and websocket messages for
    /// OpenShell's reserved reference syntax (a model conversation is free text).
    #[prost(bool, tag = "25")]
    pub allow_uninspected_credentials: bool,
}
#[derive(Clone, PartialEq, Message)]
pub struct DenyRule {
    #[prost(string, tag = "1")]
    pub method: String,
    #[prost(string, tag = "2")]
    pub path: String,
}
#[derive(Clone, PartialEq, Message)]
pub struct NetworkBinary {
    #[prost(string, tag = "1")]
    pub path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    #[serde(default)]
    filesystem_policy: Option<FileFilesystem>,
    #[serde(default)]
    landlock: Option<FileLandlock>,
    #[serde(default)]
    process: Option<FileProcess>,
    #[serde(default)]
    network_policies: BTreeMap<String, FileRule>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileFilesystem {
    #[serde(default)]
    include_workdir: bool,
    #[serde(default)]
    read_only: Vec<String>,
    #[serde(default)]
    read_write: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileLandlock {
    compatibility: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileProcess {
    #[serde(default)]
    run_as_user: String,
    #[serde(default)]
    run_as_group: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRule {
    name: String,
    #[serde(default)]
    binaries: Vec<FileBinary>,
    endpoints: Vec<FileEndpoint>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileBinary {
    path: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileEndpoint {
    host: String,
    #[serde(default)]
    port: u32,
    #[serde(default)]
    ports: Vec<u32>,
    #[serde(default)]
    protocol: String,
    #[serde(default)]
    tls: Option<String>,
    #[serde(default)]
    enforcement: Option<String>,
    #[serde(default)]
    access: Option<String>,
    #[serde(default)]
    allowed_ips: Vec<String>,
    #[serde(default)]
    allow_encoded_slash: bool,
    #[serde(default)]
    allow_uninspected_credentials: bool,
    #[serde(default)]
    deny_rules: Vec<FileDenyRule>,
}
/// The methods a refusal can name, as OpenShell knows them.
const DENY_METHODS: [&str; 8] = [
    "*", "GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS",
];
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileDenyRule {
    method: String,
    path: String,
}

fn named(value: Option<&str>, names: &[(&str, i32)], what: &str) -> Result<i32> {
    match value {
        None => Ok(0),
        Some(value) => names
            .iter()
            .find(|(name, _)| *name == value)
            .map(|(_, number)| *number)
            .with_context(|| format!("unsupported {what} {value:?}")),
    }
}

impl SandboxPolicy {
    /// Parse an OpenShell policy file (YAML) into its native protobuf form.
    pub fn parse(text: &str) -> Result<Self> {
        ensure!(text.len() <= MAX_POLICY_BYTES, "policy file too large");
        let file: File = serde_yaml::from_str(text).context("invalid OpenShell policy")?;
        ensure!(file.version == 1, "unsupported OpenShell policy version");
        let mut network_policies = BTreeMap::new();
        for (key, rule) in file.network_policies {
            ensure!(!rule.endpoints.is_empty(), "rule {key} requires endpoints");
            let mut endpoints = Vec::new();
            for endpoint in rule.endpoints {
                ensure!(
                    !endpoint.host.is_empty() && (endpoint.port == 0) != endpoint.ports.is_empty(),
                    "rule {key} needs one host and exactly one of port or ports"
                );
                // OpenShell lets the request through when one of these is wrong.
                ensure!(
                    endpoint.deny_rules.is_empty()
                        || endpoint.protocol == "rest"
                            && endpoint.tls.is_none()
                            && endpoint.access.is_some()
                            && endpoint.enforcement.as_deref() == Some("enforce"),
                    "rule {key}: deny_rules need protocol rest, inspected tls, an access and enforcement enforce"
                );
                for deny in &endpoint.deny_rules {
                    ensure!(
                        DENY_METHODS.contains(&&*deny.method) && deny.path.starts_with('/'),
                        "rule {key}: unsupported deny rule {:?} {:?}",
                        deny.method,
                        deny.path
                    );
                }
                endpoints.push(NetworkEndpoint {
                    host: endpoint.host,
                    port: endpoint.port,
                    protocol: endpoint.protocol,
                    tls: named(endpoint.tls.as_deref(), &[("skip", 1)], "tls mode")?,
                    enforcement: named(
                        endpoint.enforcement.as_deref(),
                        &[("enforce", 1), ("audit", 2)],
                        "enforcement",
                    )?,
                    access: named(
                        endpoint.access.as_deref(),
                        &[("read-only", 1), ("read-write", 2), ("full", 3)],
                        "access preset",
                    )?,
                    allowed_ips: endpoint.allowed_ips,
                    ports: endpoint.ports,
                    allow_encoded_slash: endpoint.allow_encoded_slash,
                    allow_uninspected_credentials: endpoint.allow_uninspected_credentials,
                    deny_rules: endpoint
                        .deny_rules
                        .into_iter()
                        .map(|rule| DenyRule {
                            method: rule.method,
                            path: rule.path,
                        })
                        .collect(),
                });
            }
            network_policies.insert(
                key,
                NetworkPolicyRule {
                    name: rule.name,
                    endpoints,
                    binaries: rule
                        .binaries
                        .into_iter()
                        .map(|binary| NetworkBinary { path: binary.path })
                        .collect(),
                },
            );
        }
        Ok(Self {
            version: file.version,
            filesystem: file.filesystem_policy.map(|fs| FilesystemPolicy {
                include_workdir: fs.include_workdir,
                read_only: fs.read_only,
                read_write: fs.read_write,
            }),
            landlock: file.landlock.map(|landlock| LandlockPolicy {
                compatibility: landlock.compatibility,
            }),
            process: file.process.map(|process| ProcessPolicy {
                run_as_user: process.run_as_user,
                run_as_group: process.run_as_group,
            }),
            network_policies,
        })
    }

    /// Read a bounded policy file from an absolute operator path.
    pub fn load(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "policy path must be absolute");
        let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        ensure!(bytes.len() <= MAX_POLICY_BYTES, "policy file too large");
        Self::parse(std::str::from_utf8(&bytes).context("policy file must be UTF-8")?)
    }

    /// Deterministic protobuf encoding (maps are ordered by key).
    pub fn canonical(&self) -> Vec<u8> {
        self.encode_to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREAD: &str = r#"
version: 1
filesystem_policy:
  include_workdir: true
  read_only: [/usr]
  read_write: [/tmp]
landlock:
  compatibility: hard_requirement
network_policies:
  claude_code:
    name: claude_code
    binaries:
      - path: /usr/local/bin/claude
    endpoints:
      - host: api.anthropic.com
        port: 443
        protocol: rest
        access: read-write
        enforcement: enforce
  codex:
    name: codex
    binaries:
      - path: /usr/local/bin/codex
    endpoints:
      - host: chatgpt.com
        port: 443
        tls: skip
"#;

    #[test]
    fn authored_policies_encode_deterministically() {
        let policy = SandboxPolicy::parse(THREAD).unwrap();
        let rule = &policy.network_policies["claude_code"];
        assert_eq!(rule.endpoints[0].access, 2);
        assert_eq!(rule.endpoints[0].enforcement, 1);
        assert_eq!(policy.network_policies["codex"].endpoints[0].tls, 1);
        assert_eq!(
            policy.canonical(),
            SandboxPolicy::parse(THREAD).unwrap().canonical()
        );
        let decoded = SandboxPolicy::decode(policy.canonical().as_slice()).unwrap();
        assert_eq!(decoded, policy);
    }

    #[test]
    fn unsupported_policy_keys_fail_closed() {
        for text in [
            "version: 2\n",
            "version: 1\nnetwork_middlewares: {}\n",
            "version: 1\nnetwork_policies:\n  a:\n    name: a\n    endpoints:\n      - host: x\n        port: 1\n        rules: []\n",
            "version: 1\nnetwork_policies:\n  a:\n    name: a\n    endpoints:\n      - host: x\n        port: 1\n        tls: terminate\n",
            "version: 1\nnetwork_policies:\n  a:\n    name: a\n    endpoints: []\n",
        ] {
            assert!(SandboxPolicy::parse(text).is_err(), "{text}");
        }
    }

    /// npm and Yarn request a scoped package's metadata as `/@scope%2fname`;
    /// OpenShell's L7 proxy rejects `%2F` unless the endpoint allows it.
    #[test]
    fn shipped_thread_policy_keeps_encoded_slash_only_for_npm_registries() {
        let policy = SandboxPolicy::parse(include_str!(
            "../../../../studio/server/examples/thread-minion/policy.yaml"
        ))
        .unwrap();
        let allowed: Vec<_> = policy
            .network_policies
            .values()
            .flat_map(|rule| &rule.endpoints)
            .filter(|endpoint| endpoint.allow_encoded_slash)
            .map(|endpoint| endpoint.host.as_str())
            .collect();
        assert_eq!(allowed, ["registry.npmjs.org", "registry.yarnpkg.com"]);
    }

    /// pnpm's wrapper runs its native binary from the package root
    /// (`…/pnpm/<version>/pnpm-native`, the path the thread image's build checks),
    /// as a child of node; a `bin/` glob matches nothing.
    #[test]
    fn shipped_thread_policy_names_where_npm_clients_run() {
        let policy = SandboxPolicy::parse(include_str!(
            "../../../../studio/server/examples/thread-minion/policy.yaml"
        ))
        .unwrap();
        let binaries: Vec<_> = policy.network_policies["npm_registry"]
            .binaries
            .iter()
            .map(|binary| binary.path.as_str())
            .collect();
        assert!(binaries.contains(&"/usr/local/bin/node"));
        assert!(binaries.contains(&"/sandbox/.corepack/v1/pnpm/*/pnpm-native"));
        assert!(
            !binaries
                .iter()
                .any(|path| path.ends_with("/bin/pnpm-native"))
        );
    }

    /// A model conversation can hold OpenShell's reserved reference text (an agent
    /// reads source that names it). OpenShell then refuses the request, or closes
    /// the websocket, unless every rule for the host opts out, so these rules must
    /// match the fixed-host provider recipes. No other shipped endpoint opts out.
    #[test]
    fn shipped_policies_do_not_scan_model_conversations_for_references() {
        for (policy, hosts) in [
            (
                include_str!("../../../../studio/server/examples/thread-minion/policy.yaml"),
                &[
                    "api.anthropic.com",
                    "api2.cursor.sh",
                    "chatgpt.com",
                    "openrouter.ai",
                    "tuara.com",
                ][..],
            ),
            (
                include_str!("../../../../studio/server/examples/team-workspace/policy.yaml"),
                &["openrouter.ai", "tuara.com"][..],
            ),
        ] {
            let policy = SandboxPolicy::parse(policy).unwrap();
            let mut unscanned: Vec<_> = policy
                .network_policies
                .values()
                .flat_map(|rule| &rule.endpoints)
                .filter(|endpoint| endpoint.allow_uninspected_credentials)
                .map(|endpoint| {
                    // Still an inspected REST endpoint: only the content scan is off.
                    assert_eq!((endpoint.protocol.as_str(), endpoint.tls), ("rest", 0));
                    endpoint.host.as_str()
                })
                .collect();
            unscanned.sort_unstable();
            assert_eq!(unscanned, hosts);
        }
    }

    /// A release can bring this reader before any policy uses refusals: a policy without them
    /// must reach OpenShell as the same bytes as before, or its hash would change.
    #[test]
    fn a_policy_without_refusals_encodes_as_before_and_one_with_them_is_read() {
        let hex = |policy: &SandboxPolicy| {
            let bytes = policy.canonical();
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        assert_eq!(
            hex(&SandboxPolicy::parse(THREAD).unwrap()),
            "0801120e080112042f7573721a042f746d701a120a10686172645f726571756972656d65\
         6e742a570a0b636c617564655f636f646512480a0b636c617564655f636f646512200a11\
         6170692e616e7468726f7069632e636f6d10bb031a0472657374280130021a170a152f75\
         73722f6c6f63616c2f62696e2f636c617564652a3c0a05636f64657812330a05636f6465\
         7812120a0b636861746770742e636f6d10bb0320011a160a142f7573722f6c6f63616c2f\
         62696e2f636f646578"
        );
        let refusing = THREAD.replacen(
            "        enforcement: enforce\n",
            "        enforcement: enforce\n        deny_rules:\n          - method: \"*\"\n            path: /a\n",
            1,
        );
        let policy = SandboxPolicy::parse(&refusing).unwrap();
        let rules = &policy.network_policies["claude_code"].endpoints[0].deny_rules;
        assert_eq!((&*rules[0].method, &*rules[0].path), ("*", "/a"));
        // OpenShell's endpoint field 10, holding the method as field 1 and the path as field 2.
        assert!(hex(&policy).contains("52070a012a12022f61"));
    }

    /// OpenShell only warns about most of these and lets the request through.
    #[test]
    fn a_policy_with_a_refusal_that_would_not_work_is_refused_as_a_whole() {
        let policy = |endpoint: &str, rule: &str| {
            format!(
                "version: 1\nnetwork_policies:\n  a:\n    name: a\n    endpoints:\n      - {{host: a.example, port: 443, {endpoint}, deny_rules: [{rule}]}}\n"
            )
        };
        let works = "protocol: rest, access: full, enforcement: enforce";
        let rule = r#"{method: "*", path: /a}"#;
        SandboxPolicy::parse(&policy(works, rule)).unwrap();
        for (endpoint, rule) in [
            ("access: full, enforcement: enforce", rule),
            ("protocol: tcp, access: full, enforcement: enforce", rule),
            ("protocol: rest, enforcement: enforce", rule),
            ("protocol: rest, access: full", rule),
            ("protocol: rest, access: full, enforcement: audit", rule),
            (
                "protocol: rest, access: full, enforcement: enforce, tls: skip",
                rule,
            ),
            (works, "{method: GTE, path: /a}"),
            (works, "{method: '', path: /a}"),
            (works, "{method: GET, path: a}"),
            (works, "{method: GET, path: ''}"),
            (works, "{method: GET}"),
            (works, "{path: /a}"),
            (works, "{method: GET, path: /a, query: a}"),
            (works, "GET /a"),
        ] {
            let text = policy(endpoint, rule);
            assert!(SandboxPolicy::parse(&text).is_err(), "{text}");
        }
    }
}
