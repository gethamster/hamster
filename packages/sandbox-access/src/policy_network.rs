//! Closed native policy subset for uncredentialed VM-wide public TCP access.
use crate::network_profile::{Endpoint, MAX_ENDPOINTS, Profile, normalize_host};
use anyhow::{Context, bail, ensure};
use prost::Message;
use prost_reflect::{DynamicMessage, Value};

pub(super) fn validate_network_policy(
    policy: &DynamicMessage,
    ceiling: Option<&Profile>,
) -> anyhow::Result<Profile> {
    validate_runtime_policy(policy, ceiling, crate::runtime::Runtime::Docker, false)
}

pub(super) fn validate_runtime_policy(
    policy: &DynamicMessage,
    ceiling: Option<&Profile>,
    runtime: crate::runtime::Runtime,
    observed: bool,
) -> anyhow::Result<Profile> {
    if runtime == crate::runtime::Runtime::Standard {
        use system_sandbox_placement_policy::{
            FilesystemPolicy, LandlockPolicy, ProcessPolicy, standard_runtime,
        };
        let fields = if observed {
            &[
                "version",
                "filesystem",
                "landlock",
                "process",
                "network_policies",
            ][..]
        } else {
            &["version", "filesystem", "landlock", "network_policies"][..]
        };
        closed(policy, fields)?;
        let filesystem = message(policy, "filesystem")?;
        closed(&filesystem, &["include_workdir", "read_only", "read_write"])?;
        ensure!(
            standard_runtime::valid_filesystem(&FilesystemPolicy::decode(
                filesystem.encode_to_vec().as_slice()
            )?),
            "noncanonical normal filesystem policy"
        );
        let landlock = message(policy, "landlock")?;
        closed(&landlock, &["compatibility"])?;
        ensure!(
            LandlockPolicy::decode(landlock.encode_to_vec().as_slice())?
                == standard_runtime::landlock(),
            "normal runtime requires Landlock"
        );
        if policy.has_field_by_name("process") {
            let process = message(policy, "process")?;
            closed(&process, &["run_as_user", "run_as_group"])?;
            ensure!(
                standard_runtime::valid_observed_process(Some(&ProcessPolicy::decode(
                    process.encode_to_vec().as_slice()
                )?)),
                "unexpected hydrated process identity"
            );
        }
    } else {
        closed(policy, &["version", "network_policies"])?;
    }
    ensure!(
        unsigned(policy, "version")? == 1,
        "unsupported native policy version"
    );
    let mut endpoints = Vec::new();
    if let Some(Value::Map(rules)) = policy.get_field_by_name("network_policies").as_deref() {
        ensure!(
            rules.len() <= MAX_ENDPOINTS,
            "too many native network rules"
        );
        for rule in rules.values() {
            let Value::Message(rule) = rule else {
                bail!("invalid native rule")
            };
            closed(rule, &["name", "endpoints", "binaries"])?;
            let binaries = list(rule, "binaries")?;
            ensure!(binaries.len() == 1, "one VM-wide binary selector required");
            let Value::Message(binary) = &binaries[0] else {
                bail!("invalid binary selector")
            };
            closed(binary, &["path"])?;
            ensure!(
                text(binary, "path")? == "/**",
                "process identity policy unsupported"
            );
            let native_endpoints = list(rule, "endpoints")?;
            ensure!(
                !native_endpoints.is_empty(),
                "native rule requires endpoints"
            );
            for endpoint in native_endpoints {
                let Value::Message(endpoint) = endpoint else {
                    bail!("invalid native endpoint")
                };
                closed(
                    &endpoint,
                    &["host", "port", "ports", "protocol", "tls", "enforcement"],
                )?;
                ensure!(
                    text(&endpoint, "protocol")? == "tcp",
                    "explicit TCP required"
                );
                ensure!(
                    unsigned(&endpoint, "tls")? == 1,
                    "TLS inspection unsupported"
                );
                ensure!(
                    matches!(unsigned(&endpoint, "enforcement")?, 0 | 1),
                    "audit mode unsupported"
                );
                let host = normalize_host(&text(&endpoint, "host")?)?;
                let port = unsigned(&endpoint, "port")?;
                let ports = list(&endpoint, "ports")?;
                ensure!(port == 0 || ports.is_empty(), "ambiguous endpoint ports");
                let ports = if ports.is_empty() {
                    vec![port]
                } else {
                    ports
                        .iter()
                        .map(value_unsigned)
                        .collect::<anyhow::Result<Vec<_>>>()?
                };
                for port in ports {
                    ensure!(endpoints.len() < MAX_ENDPOINTS, "too many native endpoints");
                    let endpoint = Endpoint {
                        host: host.clone(),
                        port: u16::try_from(port).context("invalid TCP port")?,
                    };
                    ensure!(
                        endpoint.port != 0
                            && ceiling.is_some_and(|profile| profile.contains(&endpoint)),
                        "native endpoint exceeds operator ceiling"
                    );
                    endpoints.push(endpoint);
                }
            }
        }
    }
    Profile {
        version: 1,
        tcp_allow: endpoints,
    }
    .canonical()
}

pub(super) fn validate_update(message: &DynamicMessage) -> anyhow::Result<()> {
    closed(
        message,
        &[
            "sandbox",
            "policy",
            "workspace_scope",
            "expected_resource_version",
            "request_id",
        ],
    )?;
    ensure!(
        message.has_field_by_name("policy"),
        "policy update required"
    );
    ensure!(
        unsigned(message, "expected_resource_version")? != 0,
        "resource version required"
    );
    let request = text(message, "request_id")?;
    ensure!(
        uuid::Uuid::parse_str(&request).is_ok_and(|id| !id.is_nil() && id.to_string() == request),
        "canonical request UUID required"
    );
    Ok(())
}

pub(super) fn validate_status(message: &DynamicMessage) -> anyhow::Result<()> {
    closed(message, &["sandbox", "version", "workspace_scope"])?;
    ensure!(
        unsigned(message, "version")? != 0,
        "explicit policy version required"
    );
    Ok(())
}

fn closed(message: &DynamicMessage, names: &[&str]) -> anyhow::Result<()> {
    ensure!(
        message.unknown_fields().next().is_none(),
        "unknown protobuf policy field"
    );
    ensure!(
        message
            .fields()
            .all(|(field, _)| names.contains(&field.name())),
        "unsupported policy field"
    );
    Ok(())
}
fn text(message: &DynamicMessage, name: &str) -> anyhow::Result<String> {
    match message.get_field_by_name(name).as_deref() {
        Some(Value::String(value)) => Ok(value.clone()),
        _ => bail!("invalid policy string"),
    }
}
fn list(message: &DynamicMessage, name: &str) -> anyhow::Result<Vec<Value>> {
    match message.get_field_by_name(name).as_deref() {
        Some(Value::List(value)) => Ok(value.clone()),
        _ => bail!("invalid policy list"),
    }
}
fn unsigned(message: &DynamicMessage, name: &str) -> anyhow::Result<u64> {
    value_unsigned(
        message
            .get_field_by_name(name)
            .as_deref()
            .context("missing policy integer")?,
    )
}
fn value_unsigned(value: &Value) -> anyhow::Result<u64> {
    match value {
        Value::U32(value) => Ok(u64::from(*value)),
        Value::U64(value) => Ok(*value),
        Value::EnumNumber(value) => u64::try_from(*value).context("invalid policy enum"),
        _ => bail!("invalid policy integer"),
    }
}

fn message(parent: &DynamicMessage, name: &str) -> anyhow::Result<DynamicMessage> {
    match parent.get_field_by_name(name).as_deref() {
        Some(Value::Message(message)) if parent.has_field_by_name(name) => Ok(message.clone()),
        _ => bail!("missing canonical policy field: {name}"),
    }
}
