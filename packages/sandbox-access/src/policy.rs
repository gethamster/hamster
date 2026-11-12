//! Decode every admitted gRPC message before crossing the tenant boundary.
use crate::{network_profile::Profile, store::Caller};
use anyhow::{Context, bail, ensure};
use prost_reflect::{DescriptorPool, DynamicMessage, Value};
mod library;
use std::collections::BTreeSet;

#[path = "policy_network.rs"]
mod network;
use network::validate_network_policy;

/// A VM backend cannot honor filesystem, process, or binary-specific base rules.
pub(crate) fn validate_owner_policy(
    bytes: &[u8],
    scope: system_provider_library::ExecutionScope,
    ceiling: Option<&Profile>,
) -> anyhow::Result<()> {
    if scope == system_provider_library::ExecutionScope::Sandbox {
        let pool = DescriptorPool::decode(
            include_bytes!(concat!(env!("OUT_DIR"), "/openshell.bin")).as_ref(),
        )?;
        let descriptor = pool
            .get_message_by_name("openshell.sandbox.v1.SandboxPolicy")
            .context("missing policy descriptor")?;
        let policy = DynamicMessage::decode(descriptor, bytes)?;
        validate_network_policy(&policy, ceiling)?;
    }
    Ok(())
}

/// Maximum uncompressed request message, including individual stream chunks.
pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// Method and immutable sandbox target derived from the first protobuf message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    pub action: &'static str,
    pub sandbox_ref: String,
    pub method: String,
    /// Scoped mutation replay identity, bound to the Studio-authorized operation.
    pub request_id: Option<String>,
    /// Canonical policy requested by a scoped network mutation.
    pub update_profile: Option<Profile>,
    /// Public configuration of an Our Git profile update, checked against Studio's enrollment.
    pub our_git_profile_config: Option<serde_json::Value>,
    /// Member subscription providers an owner placement attaches; Studio authorizes them.
    pub providers: Vec<String>,
    /// Operator-pinned template an owner placement creates its sandbox from.
    pub workload_template: Option<String>,
    /// The loopback port a ForwardTcp stream opens. Studio admits a member who did
    /// not start a thread only to a port its agent declared for a preview.
    pub forward_port: Option<u16>,
}
/// Per-call parser that prevents retargeting a bidirectional stream.
pub struct Policy {
    descriptor: prost_reflect::MessageDescriptor,
    pool: DescriptorPool,
    operation: Option<Operation>,
    workspace: String,
    method: String,
    network_profile: Option<Profile>,
    caller: Caller,
    owner: OwnerRules,
}

/// Operator-pinned placements and installation credentials for the lifecycle owner.
#[derive(Clone, Default)]
pub struct OwnerRules {
    pub runtime: crate::runtime::Runtime,
    pub provider_execution_scope: system_provider_library::ExecutionScope,
    pub policies: Vec<(String, Vec<u8>)>,
    pub installation_providers: BTreeSet<String>,
    /// The canonical policy of Studio's provider sign-in template, when configured.
    pub sign_in_policy: Option<Vec<u8>>,
}
impl OwnerRules {
    pub fn from_config(config: &crate::config::Config) -> Self {
        Self {
            runtime: config.selected_runtime,
            provider_execution_scope: config.provider_execution_scope,
            policies: config.owner_policies.clone(),
            installation_providers: config.owner_installation_providers.clone(),
            sign_in_policy: config.sign_in_policy.clone(),
        }
    }
}

const RUNTIME_METHODS: &[&str] = &[
    "CreateSandbox",
    "GetSandbox",
    "DeleteSandbox",
    "StartSandbox",
    "StopSandbox",
    "ExecSandbox",
    "ExecSandboxInteractive",
    "ForwardTcp",
    "CreateSshSession",
    "UpdateConfig",
    "GetSandboxPolicyStatus",
];
/// Whole thread and team environments: lifecycle, boot uploads and private ingress.
const OWNER_METHODS: &[&str] = &[
    "ListSandboxProviders",
    "GetSandboxProviderStatus",
    "AttachSandboxProvider",
    "DetachSandboxProvider",
    "CreateSandbox",
    "GetSandbox",
    "DeleteSandbox",
    "StartSandbox",
    "StopSandbox",
    "ExecSandbox",
    "ExecSandboxInteractive",
    "ForwardTcp",
];
/// Member coding subscriptions, written through the policy principal's admin authority.
const STUDIO_METHODS: &[&str] = &[
    "CreateProvider",
    "UpdateProvider",
    "DeleteProvider",
    "GetProviderProfile",
    "ImportProviderProfiles",
    "UpdateProviderProfiles",
    "DeleteProviderProfile",
    "ConfigureProviderRefresh",
    "DeleteProviderRefresh",
    "RotateProviderCredential",
    "GetProviderRefreshStatus",
];
/// Studio's short-lived provider sign-in sandboxes: `ps-` and 12 lowercase hex digits,
/// placed only from the operator-pinned `provider-sign-in` template.
pub const STUDIO_SIGN_IN_METHODS: &[&str] = &[
    "CreateSandbox",
    "GetSandbox",
    "DeleteSandbox",
    "ExecSandboxInteractive",
];
const SIGN_IN_PREFIX: &str = "ps-";
/// The exec start fields Studio's sign-in clients use.
const SIGN_IN_EXEC_FIELDS: &[&str] = &[
    "sandbox",
    "workspace_scope",
    "command",
    "environment",
    "tty",
    "cols",
    "rows",
    "no_login_shell",
    "request_id",
];
/// The environment Studio's sign-in clients run with.
const SIGN_IN_ENVIRONMENT: &[&str] = &["CLAUDE_CONFIG_DIR", "CODEX_HOME", "BROWSER", "TERM"];

/// Refuse a sign-in exec whose environment names any other variable.
fn sign_in_environment(start: &DynamicMessage) -> anyhow::Result<()> {
    match start.get_field_by_name("environment").as_deref() {
        Some(Value::Map(entries)) => {
            for key in entries.keys() {
                ensure!(
                    matches!(key, prost_reflect::MapKey::String(name) if SIGN_IN_ENVIRONMENT.contains(&name.as_str())),
                    "unsupported sign-in environment"
                );
            }
            Ok(())
        }
        _ => bail!("invalid sign-in environment"),
    }
}

/// A provider sign-in sandbox Studio places: `ps-` and 12 lowercase hex digits.
pub fn sign_in_sandbox(name: &str) -> bool {
    compact_named(name, SIGN_IN_PREFIX)
}

/// The only member credential shape Studio may broker.
const MEMBER_PROVIDER_PREFIX: &str = "claude-sub-";
const MEMBER_PROVIDER_TYPE: &str = "claude-subscription";
const MEMBER_PROVIDER_CREDENTIAL: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// A member subscription provider: `claude-sub-` and 12 lowercase hex digits.
pub fn member_provider(name: &str) -> bool {
    name.strip_prefix(MEMBER_PROVIDER_PREFIX).is_some_and(|id| {
        id.len() == 12
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// `<prefix>` and 12 lowercase hex digits.
fn compact_named(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|id| {
        id.len() == 12
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// A member's GitHub user token, or a project's installation token. Studio
/// authorizes which member or project each name belongs to.
pub fn github_provider(name: &str) -> bool {
    compact_named(name, system_github_authority::USER_PROVIDER_PREFIX)
        || compact_named(name, system_github_authority::REPO_PROVIDER_PREFIX)
}

/// Connection-scoped providers use the full operation UUID, without hyphens.
pub fn model_provider(name: &str) -> bool {
    ["openrouter-", "tuara-"].iter().any(|prefix| {
        name.strip_prefix(prefix).is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    })
}

fn credential_shape(name: &str) -> Option<(&'static str, &'static str)> {
    if member_provider(name) {
        return Some((MEMBER_PROVIDER_TYPE, MEMBER_PROVIDER_CREDENTIAL));
    }
    if compact_named(name, system_github_authority::USER_PROVIDER_PREFIX) {
        return Some((
            system_github_authority::USER_PROVIDER_TYPE,
            system_github_authority::USER_CREDENTIAL,
        ));
    }
    if compact_named(name, system_github_authority::REPO_PROVIDER_PREFIX) {
        return Some((
            system_github_authority::REPO_PROVIDER_TYPE,
            system_github_authority::REPO_CREDENTIAL,
        ));
    }
    if model_provider(name) {
        return if name.starts_with("openrouter-") {
            Some(("openrouter", "OPENROUTER_API_KEY"))
        } else {
            Some(("tuara", "TUARA_API_KEY"))
        };
    }
    None
}

impl Policy {
    /// Select an explicitly supported method. Unknown and administrative methods are rejected.
    pub fn new(method: &str, workspace: &str) -> anyhow::Result<Self> {
        Self::with_network_profile(method, workspace, None)
    }
    /// Bind network-changing calls to the immutable operator-selected ceiling.
    pub fn with_network_profile(
        method: &str,
        workspace: &str,
        profile: Option<&Profile>,
    ) -> anyhow::Result<Self> {
        Self::for_caller(
            method,
            workspace,
            Caller::Runtime,
            profile,
            OwnerRules::default(),
        )
    }
    /// Admit only the methods the caller's registered role may use.
    pub fn for_caller(
        method: &str,
        workspace: &str,
        caller: Caller,
        profile: Option<&Profile>,
        owner: OwnerRules,
    ) -> anyhow::Result<Self> {
        let allowed = match caller {
            Caller::Runtime => RUNTIME_METHODS,
            Caller::Owner => OWNER_METHODS,
            Caller::Studio => STUDIO_METHODS,
        };
        ensure!(
            allowed.contains(&method)
                || (caller == Caller::Studio && STUDIO_SIGN_IN_METHODS.contains(&method)),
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
            pool,
            operation: None,
            workspace: workspace.to_owned(),
            method: method.to_owned(),
            network_profile: profile.map(Profile::canonical).transpose()?,
            caller,
            owner,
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
        let studio_sandbox =
            self.caller == Caller::Studio && STUDIO_SIGN_IN_METHODS.contains(&self.method.as_str());
        if self.caller == Caller::Studio && !studio_sandbox {
            let github_refresh = self.method == "ConfigureProviderRefresh"
                && compact_named(
                    &text(&target, "provider")?,
                    system_github_authority::USER_PROVIDER_PREFIX,
                );
            if !github_refresh && let Some(operation) = self.accept_library(&target)? {
                return Ok(operation);
            }
            return self.accept_provider(&target);
        }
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
        // Sign-in sandboxes are Studio's alone, and Studio reaches no other sandbox.
        ensure!(
            studio_sandbox == sign_in_sandbox(&sandbox_ref),
            "sandbox name is not the caller's"
        );
        if studio_sandbox && self.method == "ExecSandboxInteractive" {
            closed(&target, SIGN_IN_EXEC_FIELDS)?;
            sign_in_environment(&target)?;
        }
        let mut providers = Vec::new();
        if self.caller == Caller::Owner
            && [
                "ListSandboxProviders",
                "GetSandboxProviderStatus",
                "AttachSandboxProvider",
                "DetachSandboxProvider",
            ]
            .contains(&self.method.as_str())
        {
            if self.method == "ListSandboxProviders" {
                closed(&target, &["sandbox", "workspace_scope", "page_size"])?;
            } else if self.method == "GetSandboxProviderStatus" {
                // This read returns installation evidence, never provider secrets.
                closed(&target, &["sandbox", "provider", "workspace_scope"])?;
            } else {
                closed(
                    &target,
                    &["sandbox", "provider", "workspace_scope", "request_id"],
                )?;
                let provider = text(&target, "provider")?;
                ensure!(
                    self.method == "DetachSandboxProvider"
                        || self.owner.provider_execution_scope
                            == system_provider_library::ExecutionScope::Process
                        || (!member_provider(&provider) && !model_provider(&provider)),
                    "legacy process-scoped provider must be reconnected for this backend"
                );
                if member_provider(&provider)
                    || github_provider(&provider)
                    || model_provider(&provider)
                    || system_provider_library::connection_id(&provider).is_some()
                {
                    providers.push(provider);
                } else {
                    ensure!(
                        self.owner.installation_providers.contains(&provider),
                        "provider is not attachable"
                    );
                }
            }
        }
        if self.method == "CreateSandbox" {
            ensure!(
                !target.has_field_by_name("service_exposures"),
                "direct service exposure denied"
            );
            let spec = nested(&target, "spec")?;
            if self.caller == Caller::Owner {
                providers = self.validate_placement(&target, &spec)?;
            } else if studio_sandbox {
                self.validate_sign_in_placement(&target, &spec)?;
            } else {
                network::validate_runtime_policy(
                    &nested(&spec, "policy")?,
                    self.network_profile.as_ref(),
                    self.owner.runtime,
                    false,
                )?;
            }
        }
        let update_profile = if self.method == "UpdateConfig" {
            network::validate_update(&target)?;
            Some(network::validate_runtime_policy(
                &nested(&target, "policy")?,
                self.network_profile.as_ref(),
                self.owner.runtime,
                false,
            )?)
        } else {
            None
        };
        if self.method == "GetSandboxPolicyStatus" {
            network::validate_status(&target)?;
        }
        let action = match self.method.as_str() {
            "CreateSandbox" => "create",
            "GetSandbox"
            | "GetSandboxPolicyStatus"
            | "ListSandboxProviders"
            | "GetSandboxProviderStatus" => "read",
            "AttachSandboxProvider" => "attach_provider",
            "DetachSandboxProvider" => "detach_provider",
            "DeleteSandbox" => "delete",
            _ => "execute",
        };
        let operation = Operation {
            action,
            sandbox_ref,
            method: self.method.clone(),
            request_id: if self.method == "UpdateConfig" {
                Some(text(&target, "request_id")?)
            } else {
                None
            },
            update_profile,
            our_git_profile_config: None,
            providers,
            workload_template: (self.method == "CreateSandbox"
                && matches!(self.caller, Caller::Owner | Caller::Studio))
            .then(|| text(&target, "workload_template"))
            .transpose()?,
            forward_port: if self.method == "ForwardTcp" && target.has_field_by_name("tcp") {
                match nested(&target, "tcp")?.get_field_by_name("port").as_deref() {
                    Some(Value::U32(port)) => Some(u16::try_from(*port)?),
                    _ => bail!("missing target"),
                }
            } else {
                None
            },
        };
        self.operation = Some(operation.clone());
        Ok(operation)
    }

    /// An owner placement must name an operator-pinned workload template (its image
    /// and resources) and carry exactly that template's native policy.
    /// Returns the member providers Studio must authorize for the thread's actor.
    fn validate_placement(
        &self,
        target: &DynamicMessage,
        spec: &DynamicMessage,
    ) -> anyhow::Result<Vec<String>> {
        closed(
            target,
            &[
                "workspace_scope",
                "spec",
                "name",
                "request_id",
                "workload_template",
            ],
        )?;
        closed(spec, &["policy", "providers", "command"])?;
        let template = text(target, "workload_template")?;
        let policy = nested(spec, "policy")?;
        ensure!(
            policy.unknown_fields().next().is_none(),
            "unknown native policy field"
        );
        let descriptor = self
            .pool
            .get_message_by_name("openshell.sandbox.v1.SandboxPolicy")
            .context("missing native policy descriptor")?;
        let pinned_as = template.as_str();
        let pinned = self.owner.policies.iter().any(|(pinned_template, bytes)| {
            pinned_template == pinned_as
                && DynamicMessage::decode(descriptor.clone(), bytes.as_slice())
                    .is_ok_and(|pinned| pinned == policy)
        });
        ensure!(
            pinned,
            "placement differs from the operator-pinned template and policy"
        );
        if self.owner.provider_execution_scope == system_provider_library::ExecutionScope::Sandbox {
            validate_network_policy(&policy, self.network_profile.as_ref())?;
        }
        ensure!(
            !strings(spec, "command")?.is_empty(),
            "placement requires an explicit command"
        );
        let mut members = Vec::new();
        for provider in strings(spec, "providers")? {
            ensure!(
                self.owner.provider_execution_scope
                    == system_provider_library::ExecutionScope::Process
                    || (!member_provider(&provider) && !model_provider(&provider)),
                "legacy process-scoped provider must be reconnected for this backend"
            );
            if member_provider(&provider)
                || model_provider(&provider)
                || system_provider_library::connection_id(&provider).is_some()
                || github_provider(&provider)
            {
                members.push(provider);
            } else {
                ensure!(
                    self.owner.installation_providers.contains(&provider),
                    "provider is not attachable"
                );
            }
        }
        Ok(members)
    }

    /// A Studio sign-in placement names the operator-pinned `provider-sign-in`
    /// template, carries exactly its policy and an explicit command, and attaches
    /// no provider: the member's credential leaves the sandbox, never enters it.
    fn validate_sign_in_placement(
        &self,
        target: &DynamicMessage,
        spec: &DynamicMessage,
    ) -> anyhow::Result<()> {
        closed(
            target,
            &[
                "workspace_scope",
                "spec",
                "name",
                "request_id",
                "workload_template",
            ],
        )?;
        closed(spec, &["policy", "command"])?;
        ensure!(
            text(target, "workload_template")? == crate::config::SIGN_IN_TEMPLATE,
            "placement differs from the operator-pinned sign-in template"
        );
        let policy = nested(spec, "policy")?;
        ensure!(
            policy.unknown_fields().next().is_none(),
            "unknown native policy field"
        );
        let descriptor = self
            .pool
            .get_message_by_name("openshell.sandbox.v1.SandboxPolicy")
            .context("missing native policy descriptor")?;
        let pinned = self.owner.sign_in_policy.as_ref().is_some_and(|bytes| {
            DynamicMessage::decode(descriptor, bytes.as_slice())
                .is_ok_and(|pinned| pinned == policy)
        });
        ensure!(
            pinned,
            "placement differs from the operator-pinned sign-in policy"
        );
        if self.owner.provider_execution_scope == system_provider_library::ExecutionScope::Sandbox {
            validate_network_policy(&policy, self.network_profile.as_ref())?;
        }
        ensure!(
            !strings(spec, "command")?.is_empty(),
            "placement requires an explicit command"
        );
        Ok(())
    }

    /// Studio may create, replace or delete only member subscription providers.
    fn accept_provider(&mut self, target: &DynamicMessage) -> anyhow::Result<Operation> {
        let name = if self.method == "ConfigureProviderRefresh" {
            accept_refresh(target)?
        } else if self.method == "DeleteProvider" {
            closed(
                target,
                &["name", "workspace_scope", "allow_missing", "request_id"],
            )?;
            text(target, "name")?
        } else {
            closed(target, &["provider", "workspace_scope", "request_id"])?;
            let provider = nested(target, "provider")?;
            closed(
                &provider,
                &["metadata", "type", "credentials", "profile_workspace"],
            )?;
            // A workspace-scoped type profile may only come from the caller's workspace.
            if let Some(Value::String(profile)) =
                provider.get_field_by_name("profile_workspace").as_deref()
            {
                ensure!(
                    profile.is_empty() || *profile == self.workspace,
                    "profile workspace mismatch"
                );
            }
            let metadata = nested(&provider, "metadata")?;
            closed(&metadata, &["name"])?;
            let name = text(&metadata, "name")?;
            let (expected_type, expected_credential) = credential_shape(&name)
                .ok_or_else(|| anyhow::anyhow!("unsupported scoped provider"))?;
            let kind = match provider.get_field_by_name("type").as_deref() {
                Some(Value::String(kind)) => kind.clone(),
                _ => String::new(),
            };
            ensure!(
                kind == expected_type || (self.method == "UpdateProvider" && kind.is_empty()),
                "unsupported provider type"
            );
            let Some(Value::Map(credentials)) = provider
                .get_field_by_name("credentials")
                .as_deref()
                .cloned()
            else {
                bail!("provider credentials required")
            };
            ensure!(
                credentials.len() == 1
                    && credentials.iter().all(|(key, value)| {
                        matches!(key, prost_reflect::MapKey::String(key) if key == expected_credential)
                            && matches!(value, Value::String(value) if !value.is_empty() && value.len() <= 4096)
                    }),
                "unsupported provider credential"
            );
            name
        };
        ensure!(credential_shape(&name).is_some(), "only scoped providers");
        ensure!(
            self.method == "DeleteProvider"
                || github_provider(&name)
                || self.owner.provider_execution_scope
                    == system_provider_library::ExecutionScope::Process,
            "legacy process-scoped provider must be reconnected for this backend"
        );
        let operation = Operation {
            action: "credential",
            sandbox_ref: name,
            method: self.method.clone(),
            request_id: None,
            update_profile: None,
            our_git_profile_config: None,
            providers: Vec::new(),
            workload_template: None,
            forward_port: None,
        };
        self.operation = Some(operation.clone());
        Ok(operation)
    }
}

/// Only a member GitHub token's OAuth refresh may be handed to the gateway,
/// with exactly the refresh material GitHub's token endpoint takes.
fn accept_refresh(target: &DynamicMessage) -> anyhow::Result<String> {
    closed(
        target,
        &[
            "provider",
            "credential_key",
            "strategy",
            "material",
            "secret_material_keys",
            "workspace_scope",
            "request_id",
            "expiration_time",
        ],
    )?;
    let name = text(target, "provider")?;
    ensure!(
        compact_named(&name, system_github_authority::USER_PROVIDER_PREFIX),
        "unsupported refresh provider"
    );
    ensure!(
        text(target, "credential_key")? == system_github_authority::USER_CREDENTIAL,
        "unsupported refresh credential"
    );
    // PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN
    ensure!(
        matches!(
            target.get_field_by_name("strategy").as_deref(),
            Some(Value::EnumNumber(3))
        ),
        "unsupported refresh strategy"
    );
    let Some(Value::Map(material)) = target.get_field_by_name("material").as_deref().cloned()
    else {
        bail!("refresh material required")
    };
    let mut keys: Vec<String> = material
        .iter()
        .map(|(key, value)| match (key, value) {
            (prost_reflect::MapKey::String(key), Value::String(value))
                if !value.is_empty() && value.len() <= 4096 =>
            {
                Ok(key.clone())
            }
            _ => bail!("invalid refresh material"),
        })
        .collect::<anyhow::Result<_>>()?;
    keys.sort();
    ensure!(
        keys == ["client_id", "client_secret", "refresh_token"],
        "unsupported refresh material"
    );
    Ok(name)
}

/// Reject unset-by-design fields and unknown protobuf data in a message.
fn closed(message: &DynamicMessage, names: &[&str]) -> anyhow::Result<()> {
    ensure!(
        message.unknown_fields().next().is_none(),
        "unknown protobuf field"
    );
    ensure!(
        message
            .fields()
            .all(|(field, _)| names.contains(&field.name())),
        "unsupported request field"
    );
    Ok(())
}
fn strings(message: &DynamicMessage, name: &str) -> anyhow::Result<Vec<String>> {
    match message.get_field_by_name(name).as_deref() {
        Some(Value::List(values)) => values
            .iter()
            .map(|value| match value {
                Value::String(value) => Ok(value.clone()),
                _ => bail!("invalid string list"),
            })
            .collect(),
        _ => bail!("invalid string list"),
    }
}

/// Validate immutable native launch intent before allowing a network update.
#[cfg(test)]
pub(crate) fn verify_network_subset(
    bytes: &[u8],
    requested: &Profile,
    ceiling: Option<&Profile>,
) -> anyhow::Result<()> {
    verify_runtime_network_subset(bytes, requested, ceiling, crate::runtime::Runtime::Docker)
}

pub(crate) fn verify_runtime_network_subset(
    bytes: &[u8],
    requested: &Profile,
    ceiling: Option<&Profile>,
    runtime: crate::runtime::Runtime,
) -> anyhow::Result<()> {
    ensure!(bytes.len() <= MAX_MESSAGE, "native launch policy too large");
    let pool = DescriptorPool::decode(
        include_bytes!(concat!(env!("OUT_DIR"), "/openshell.bin")).as_ref(),
    )?;
    let descriptor = pool
        .get_message_by_name("openshell.sandbox.v1.SandboxPolicy")
        .context("missing native policy descriptor")?;
    let native = DynamicMessage::decode(descriptor, bytes)?;
    let initial = network::validate_runtime_policy(&native, ceiling, runtime, true)?;
    ensure!(
        requested
            .tcp_allow
            .iter()
            .all(|endpoint| initial.contains(endpoint)),
        "network update exceeds immutable initial capability"
    );
    Ok(())
}

#[cfg(test)]
#[path = "policy_network_tests.rs"]
mod network_tests;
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
    fn forward_stream_names_its_tcp_port() {
        let port = |target| {
            let init = TcpForwardFrame {
                payload: Some(tcp_forward_frame::Payload::Init(TcpForwardInit {
                    sandbox: "tm-0123456789ab".into(),
                    workspace: "mine".into(),
                    target: Some(target),
                    ..Default::default()
                })),
            }
            .encode_to_vec();
            Policy::new("ForwardTcp", "mine")
                .expect("test fixture succeeds")
                .accept(&init)
                .map(|operation| operation.forward_port)
        };
        let tcp = |port| {
            tcp_forward_init::Target::Tcp(TcpRelayTarget {
                host: "127.0.0.1".into(),
                port,
            })
        };
        assert_eq!(port(tcp(3000)).expect("tcp target"), Some(3000));
        assert_eq!(
            port(tcp_forward_init::Target::Ssh(SshRelayTarget {})).expect("ssh target"),
            None
        );
        assert!(port(tcp(70000)).is_err(), "a port must fit in u16");
    }
    const PINNED: &str = "version: 1\nlandlock:\n  compatibility: hard_requirement\nnetwork_policies:\n  claude_code:\n    name: claude_code\n    binaries:\n      - path: /usr/local/bin/claude\n    endpoints:\n      - host: api.anthropic.com\n        port: 443\n        protocol: rest\n        access: read-write\n        enforcement: enforce\n";
    fn owner_rules() -> OwnerRules {
        let policy = system_sandbox_placement_policy::SandboxPolicy::parse(PINNED)
            .expect("test fixture succeeds");
        OwnerRules {
            runtime: Default::default(),
            provider_execution_scope: Default::default(),
            policies: vec![("thread-minion".into(), policy.canonical())],
            installation_providers: ["vertex".to_owned()].into(),
            sign_in_policy: None,
        }
    }
    #[test]
    fn sandbox_execution_requires_a_vm_enforceable_base_policy() {
        use system_provider_library::ExecutionScope;
        let legacy =
            system_sandbox_placement_policy::SandboxPolicy::parse(PINNED).expect("process fixture");
        assert!(validate_owner_policy(&legacy.canonical(), ExecutionScope::Process, None).is_ok());
        assert!(validate_owner_policy(&legacy.canonical(), ExecutionScope::Sandbox, None).is_err());
        let empty = system_sandbox_placement_policy::SandboxPolicy::parse("version: 1\n")
            .expect("sandbox fixture");
        assert!(validate_owner_policy(&empty.canonical(), ExecutionScope::Sandbox, None).is_ok());
        let mut rules = owner_rules();
        rules.provider_execution_scope = ExecutionScope::Sandbox;
        rules.policies = vec![("thread-minion".into(), empty.canonical())];
        assert!(
            Policy::for_caller("CreateSandbox", "mine", Caller::Owner, None, rules.clone())
                .expect("policy")
                .accept(&placement(
                    "thread-minion",
                    "version: 1\n",
                    &["system-provider-0123456789abcdef0123456789abcdef"]
                ))
                .is_ok()
        );
        assert!(
            Policy::for_caller("CreateSandbox", "mine", Caller::Owner, None, rules)
                .expect("policy")
                .accept(&placement(
                    "thread-minion",
                    "version: 1\n",
                    &["claude-sub-0123456789ab"]
                ))
                .is_err()
        );
    }
    /// The placement crate's tag for `allow_encoded_slash` must be OpenShell's,
    /// or the supervisor would still reject npm's `/@scope%2fname`.
    #[test]
    fn shipped_thread_policy_reaches_openshell_with_encoded_slash_on_npm_registries() {
        let bytes = system_sandbox_placement_policy::SandboxPolicy::parse(include_str!(
            "../../../apps/studio/server/examples/thread-minion/policy.yaml"
        ))
        .expect("shipped thread policy")
        .canonical();
        let policy = crate::proto::openshell::sandbox::v1::SandboxPolicy::decode(bytes.as_slice())
            .expect("OpenShell decodes the thread policy");
        let allowed: BTreeSet<_> = policy
            .network_policies
            .values()
            .flat_map(|rule| &rule.endpoints)
            .filter(|endpoint| endpoint.allow_encoded_slash)
            .map(|endpoint| endpoint.host.as_str())
            .collect();
        assert_eq!(
            allowed,
            BTreeSet::from(["registry.npmjs.org", "registry.yarnpkg.com"])
        );
    }
    fn placement(template: &str, policy: &str, providers: &[&str]) -> Vec<u8> {
        let policy = system_sandbox_placement_policy::SandboxPolicy::parse(policy)
            .expect("test fixture succeeds")
            .canonical();
        CreateSandboxRequest {
            workspace_scope: scope("mine"),
            name: "tm-0123456789ab".into(),
            workload_template: template.into(),
            spec: Some(SandboxSpec {
                policy: Some(
                    prost::Message::decode(policy.as_slice()).expect("test fixture succeeds"),
                ),
                providers: providers.iter().map(|p| (*p).to_owned()).collect(),
                command: vec!["/usr/local/bin/system-minion-entry".into()],
                ..Default::default()
            }),
            ..Default::default()
        }
        .encode_to_vec()
    }
    fn owner(method: &str) -> anyhow::Result<Policy> {
        Policy::for_caller(method, "mine", Caller::Owner, None, owner_rules())
    }
    #[test]
    fn owner_forwards_github_provider_changes_to_studio_authorization() {
        use crate::proto::openshell::v1::{
            AttachSandboxProviderRequest, DetachSandboxProviderRequest,
        };

        for provider in ["github-user-0123456789ab", "github-repo-0123456789ab"] {
            let attach = AttachSandboxProviderRequest {
                workspace_scope: scope("mine"),
                sandbox: "tm-0123456789ab".into(),
                provider: provider.into(),
                ..Default::default()
            };
            let detach = DetachSandboxProviderRequest {
                workspace_scope: scope("mine"),
                sandbox: "tm-0123456789ab".into(),
                provider: provider.into(),
                ..Default::default()
            };
            for (method, bytes) in [
                ("AttachSandboxProvider", attach.encode_to_vec()),
                ("DetachSandboxProvider", detach.encode_to_vec()),
            ] {
                let operation = owner(method).unwrap().accept(&bytes).unwrap();
                assert_eq!(operation.providers, [provider]);
            }
        }
    }
    #[test]
    fn owner_places_only_pinned_images_and_policies() {
        let operation = owner("CreateSandbox")
            .expect("test fixture succeeds")
            .accept(&placement(
                "thread-minion",
                PINNED,
                &["vertex", "claude-sub-0123456789ab"],
            ))
            .expect("test fixture succeeds");
        assert_eq!(operation.providers, ["claude-sub-0123456789ab"]);
        let wider = PINNED.replace("api.anthropic.com", "example.com");
        for request in [
            placement("team-workspace", PINNED, &[]),
            placement("thread-minion", &wider, &[]),
            placement("thread-minion", PINNED, &["github"]),
            placement("thread-minion", PINNED, &["claude-sub-XYZ"]),
            placement("snap-0123456789abcd", PINNED, &[]),
            placement("sv-0123456789abcd", PINNED, &[]),
            placement("snapshot-builder", PINNED, &[]),
        ] {
            assert!(
                owner("CreateSandbox")
                    .expect("test fixture succeeds")
                    .accept(&request)
                    .is_err()
            );
        }
        for method in [
            "UpdateConfig",
            "CreateSshSession",
            "CreateProvider",
            "ListSandboxes",
        ] {
            assert!(owner(method).is_err(), "{method}");
        }
    }
    #[test]
    fn studio_writes_only_member_subscription_credentials() {
        let studio = |method| {
            Policy::for_caller(method, "mine", Caller::Studio, None, OwnerRules::default())
        };
        let create = |name: &str, kind: &str, key: &str| {
            CreateProviderRequest {
                workspace_scope: scope("mine"),
                provider: Some(crate::proto::openshell::datamodel::v1::Provider {
                    metadata: Some(crate::proto::openshell::datamodel::v1::ObjectMeta {
                        name: name.into(),
                        ..Default::default()
                    }),
                    r#type: kind.into(),
                    credentials: [(key.to_owned(), "secret".to_owned())].into(),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .encode_to_vec()
        };
        let operation = studio("CreateProvider")
            .expect("test fixture succeeds")
            .accept(&create(
                "claude-sub-0123456789ab",
                "claude-subscription",
                "CLAUDE_CODE_OAUTH_TOKEN",
            ))
            .expect("test fixture succeeds");
        assert_eq!(
            (operation.action, operation.sandbox_ref.as_str()),
            ("credential", "claude-sub-0123456789ab")
        );
        for (name, kind, key) in [
            (
                "github-user-0123456789ab",
                "github-user",
                "GITHUB_USER_TOKEN",
            ),
            (
                "github-repo-0123456789ab",
                "github-installation",
                "GITHUB_INSTALLATION_TOKEN",
            ),
        ] {
            assert!(
                studio("CreateProvider")
                    .expect("test fixture succeeds")
                    .accept(&create(name, kind, key))
                    .is_ok()
            );
            assert!(
                studio("CreateProvider")
                    .expect("test fixture succeeds")
                    .accept(&create(name, kind, "OTHER"))
                    .is_err()
            );
            assert!(
                studio("CreateProvider")
                    .expect("test fixture succeeds")
                    .accept(&create(name, "claude-subscription", key))
                    .is_err()
            );
        }
        let refresh = |name: &str, strategy: i32, keys: &[&str]| {
            crate::proto::openshell::v1::ConfigureProviderRefreshRequest {
                workspace_scope: scope("mine"),
                provider: name.into(),
                credential_key: "GITHUB_USER_TOKEN".into(),
                strategy,
                material: keys
                    .iter()
                    .map(|k| (k.to_string(), "value".to_owned()))
                    .collect(),
                ..Default::default()
            }
            .encode_to_vec()
        };
        let material = ["client_id", "client_secret", "refresh_token"];
        let operation = studio("ConfigureProviderRefresh")
            .expect("test fixture succeeds")
            .accept(&refresh("github-user-0123456789ab", 3, &material))
            .expect("member GitHub refresh is admitted");
        assert_eq!(operation.sandbox_ref, "github-user-0123456789ab");
        for (name, strategy, keys) in [
            ("github-repo-0123456789ab", 3, &material[..]),
            ("claude-sub-0123456789ab", 3, &material[..]),
            ("github-user-0123456789ab", 4, &material[..]),
            ("github-user-0123456789ab", 3, &material[..2]),
            (
                "github-user-0123456789ab",
                3,
                &["client_id", "client_secret", "token_url"][..],
            ),
        ] {
            assert!(
                studio("ConfigureProviderRefresh")
                    .expect("test fixture succeeds")
                    .accept(&refresh(name, strategy, keys))
                    .is_err(),
                "{name} {strategy} {keys:?}"
            );
        }
        for (prefix, kind, key) in [
            ("openrouter", "openrouter", "OPENROUTER_API_KEY"),
            ("tuara", "tuara", "TUARA_API_KEY"),
        ] {
            let name = format!("{prefix}-0123456789abcdef0123456789abcdef");
            assert!(
                studio("CreateProvider")
                    .expect("test fixture succeeds")
                    .accept(&create(&name, kind, key))
                    .is_ok()
            );
            assert!(
                studio("CreateProvider")
                    .expect("test fixture succeeds")
                    .accept(&create(&name, "claude-subscription", key))
                    .is_err()
            );
            assert!(
                studio("CreateProvider")
                    .expect("test fixture succeeds")
                    .accept(&create(&name, kind, "OTHER"))
                    .is_err()
            );
            let operation = owner("CreateSandbox")
                .expect("test fixture succeeds")
                .accept(&placement("thread-minion", PINNED, &[&name]))
                .expect("test fixture succeeds");
            assert_eq!(operation.providers, [name]);
        }
        for request in [
            create("vertex", "claude-subscription", "CLAUDE_CODE_OAUTH_TOKEN"),
            create(
                "claude-sub-0123456789ab",
                "github",
                "CLAUDE_CODE_OAUTH_TOKEN",
            ),
            create("claude-sub-0123456789ab", "claude-subscription", "OTHER"),
            create("openrouter-short", "openrouter", "OPENROUTER_API_KEY"),
            create(
                "tuara-0123456789ABCDEF0123456789ABCDEF",
                "tuara",
                "TUARA_API_KEY",
            ),
        ] {
            assert!(
                studio("CreateProvider")
                    .expect("test fixture succeeds")
                    .accept(&request)
                    .is_err()
            );
        }
        for method in [
            "StartSandbox",
            "StopSandbox",
            "ExecSandbox",
            "ForwardTcp",
            "UpdateConfig",
            "GetProviderCredentials",
        ] {
            assert!(studio(method).is_err(), "{method}");
        }
    }
    const SIGN_IN: &str = "ps-0123456789ab";
    fn sign_in_rules() -> OwnerRules {
        let mut rules = owner_rules();
        rules.sign_in_policy = Some(
            system_sandbox_placement_policy::SandboxPolicy::parse(PINNED)
                .expect("test fixture succeeds")
                .canonical(),
        );
        rules
    }
    fn sign_in_create(name: &str, template: &str, policy: &str, providers: &[&str]) -> Vec<u8> {
        let mut request =
            CreateSandboxRequest::decode(placement(template, policy, providers).as_slice())
                .expect("test fixture succeeds");
        request.name = name.into();
        request.encode_to_vec()
    }
    fn studio_as(method: &str, rules: OwnerRules) -> anyhow::Result<Policy> {
        Policy::for_caller(method, "mine", Caller::Studio, None, rules)
    }
    fn exec_start(name: &str) -> Vec<u8> {
        ExecSandboxInput {
            payload: Some(exec_sandbox_input::Payload::Start(ExecSandboxRequest {
                workspace_scope: scope("mine"),
                sandbox: name.into(),
                command: vec!["claude".into()],
                tty: true,
                ..Default::default()
            })),
        }
        .encode_to_vec()
    }
    #[test]
    fn studio_places_only_pinned_sign_in_sandboxes() {
        let operation = studio_as("CreateSandbox", sign_in_rules())
            .expect("test fixture succeeds")
            .accept(&sign_in_create(SIGN_IN, SIGN_IN_TEMPLATE_NAME, PINNED, &[]))
            .expect("test fixture succeeds");
        assert_eq!(operation.action, "create");
        assert_eq!(operation.sandbox_ref, SIGN_IN);
        assert_eq!(
            operation.workload_template.as_deref(),
            Some(SIGN_IN_TEMPLATE_NAME)
        );
        let wider = PINNED.replace("api.anthropic.com", "example.com");
        for (request, rules) in [
            // Other names: an owner placement, upper case, too short, too long.
            (
                sign_in_create("tm-0123456789ab", SIGN_IN_TEMPLATE_NAME, PINNED, &[]),
                sign_in_rules(),
            ),
            (
                sign_in_create("ps-0123456789AB", SIGN_IN_TEMPLATE_NAME, PINNED, &[]),
                sign_in_rules(),
            ),
            (
                sign_in_create("ps-0123", SIGN_IN_TEMPLATE_NAME, PINNED, &[]),
                sign_in_rules(),
            ),
            (
                sign_in_create("ps-0123456789abc", SIGN_IN_TEMPLATE_NAME, PINNED, &[]),
                sign_in_rules(),
            ),
            (
                sign_in_create("job", SIGN_IN_TEMPLATE_NAME, PINNED, &[]),
                sign_in_rules(),
            ),
            // Other templates.
            (
                sign_in_create(SIGN_IN, "thread-minion", PINNED, &[]),
                sign_in_rules(),
            ),
            (
                sign_in_create(SIGN_IN, "team-workspace", PINNED, &[]),
                sign_in_rules(),
            ),
            (sign_in_create(SIGN_IN, "", PINNED, &[]), sign_in_rules()),
            // A policy other than the pinned one, or none pinned at all.
            (
                sign_in_create(SIGN_IN, SIGN_IN_TEMPLATE_NAME, &wider, &[]),
                sign_in_rules(),
            ),
            (
                sign_in_create(SIGN_IN, SIGN_IN_TEMPLATE_NAME, PINNED, &[]),
                owner_rules(),
            ),
            // No credential enters the sign-in sandbox.
            (
                sign_in_create(
                    SIGN_IN,
                    SIGN_IN_TEMPLATE_NAME,
                    PINNED,
                    &["claude-sub-0123456789ab"],
                ),
                sign_in_rules(),
            ),
            (
                sign_in_create(SIGN_IN, SIGN_IN_TEMPLATE_NAME, PINNED, &["vertex"]),
                sign_in_rules(),
            ),
        ] {
            assert!(
                studio_as("CreateSandbox", rules)
                    .expect("test fixture succeeds")
                    .accept(&request)
                    .is_err()
            );
        }
        // The owner cannot use the sign-in template or a sign-in name.
        let mut owner_with_sign_in = sign_in_rules();
        owner_with_sign_in.policies.push((
            SIGN_IN_TEMPLATE_NAME.into(),
            owner_with_sign_in
                .sign_in_policy
                .clone()
                .expect("test fixture succeeds"),
        ));
        assert!(
            Policy::for_caller(
                "CreateSandbox",
                "mine",
                Caller::Owner,
                None,
                owner_with_sign_in
            )
            .expect("test fixture succeeds")
            .accept(&sign_in_create(SIGN_IN, SIGN_IN_TEMPLATE_NAME, PINNED, &[]))
            .is_err()
        );
    }
    #[test]
    fn studio_sign_in_exec_takes_only_the_clients_fields_and_environment() {
        let start = |request: ExecSandboxRequest| {
            ExecSandboxInput {
                payload: Some(exec_sandbox_input::Payload::Start(ExecSandboxRequest {
                    workspace_scope: scope("mine"),
                    sandbox: SIGN_IN.into(),
                    command: vec!["claude".into()],
                    ..request
                })),
            }
            .encode_to_vec()
        };
        let accept = |bytes: Vec<u8>| {
            studio_as("ExecSandboxInteractive", sign_in_rules())
                .expect("test fixture succeeds")
                .accept(&bytes)
        };
        let used = ExecSandboxRequest {
            environment: [
                ("CLAUDE_CONFIG_DIR", "/tmp/c"),
                ("CODEX_HOME", "/tmp/x"),
                ("BROWSER", "/bin/true"),
                ("TERM", "xterm-256color"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
            tty: true,
            cols: 4096,
            rows: 100,
            no_login_shell: true,
            request_id: "r".into(),
            ..Default::default()
        };
        assert!(accept(start(used)).is_ok());
        for refused in [
            ExecSandboxRequest {
                workdir: "/sandbox".into(),
                ..Default::default()
            },
            ExecSandboxRequest {
                stdin: b"x".to_vec(),
                ..Default::default()
            },
            ExecSandboxRequest {
                environment: [("LD_PRELOAD".to_owned(), "/tmp/x.so".to_owned())].into(),
                ..Default::default()
            },
            ExecSandboxRequest {
                environment: [("HTTPS_PROXY".to_owned(), "http://x".to_owned())].into(),
                ..Default::default()
            },
        ] {
            assert!(accept(start(refused)).is_err());
        }
    }
    #[test]
    fn studio_reads_runs_and_deletes_only_sign_in_sandboxes() {
        let mut exec =
            studio_as("ExecSandboxInteractive", sign_in_rules()).expect("test fixture succeeds");
        assert_eq!(
            exec.accept(&exec_start(SIGN_IN))
                .expect("test fixture succeeds")
                .action,
            "execute"
        );
        assert!(
            exec.accept(&exec_start("ps-ba9876543210")).is_err(),
            "no retargeting"
        );
        for name in ["tm-0123456789ab", "tw-0123456789ab", "sandbox", "ps-xyz"] {
            assert!(
                studio_as("ExecSandboxInteractive", sign_in_rules())
                    .expect("test fixture succeeds")
                    .accept(&exec_start(name))
                    .is_err(),
                "{name}"
            );
            let get = GetSandboxRequest {
                workspace_scope: scope("mine"),
                name: name.into(),
            };
            assert!(
                studio_as("GetSandbox", sign_in_rules())
                    .expect("test fixture succeeds")
                    .accept(&get.encode_to_vec())
                    .is_err()
            );
            let delete = DeleteSandboxRequest {
                workspace_scope: scope("mine"),
                name: name.into(),
                ..Default::default()
            };
            assert!(
                studio_as("DeleteSandbox", sign_in_rules())
                    .expect("test fixture succeeds")
                    .accept(&delete.encode_to_vec())
                    .is_err()
            );
        }
        let delete = DeleteSandboxRequest {
            workspace_scope: scope("mine"),
            name: SIGN_IN.into(),
            ..Default::default()
        };
        assert_eq!(
            studio_as("DeleteSandbox", sign_in_rules())
                .expect("test fixture succeeds")
                .accept(&delete.encode_to_vec())
                .expect("test fixture succeeds")
                .action,
            "delete"
        );
        // Neither the runtime nor the owner reaches a sign-in sandbox.
        assert!(
            Policy::new("ExecSandboxInteractive", "mine")
                .expect("test fixture succeeds")
                .accept(&exec_start(SIGN_IN))
                .is_err()
        );
        assert!(
            owner("ExecSandboxInteractive")
                .expect("test fixture succeeds")
                .accept(&exec_start(SIGN_IN))
                .is_err()
        );
    }
    const SIGN_IN_TEMPLATE_NAME: &str = crate::config::SIGN_IN_TEMPLATE;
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
