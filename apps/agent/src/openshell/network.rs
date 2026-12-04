//! Explicit uncredentialed VM-wide network intent, bounded by operator policy.
use super::{
    network_profile::{Endpoint, Profile, normalize_host},
    wire,
};
use adam::SandboxNetworkPolicy;
use anyhow::{Result, ensure};
use serde_json::Value;

pub const MANAGED: &str = "managed-public-tcp-v1";

pub fn restore_metadata(previous: &Value, ceiling: Option<&Profile>) -> Result<(Profile, Profile)> {
    ensure!(
        previous
            .get("network_profile_sha256")
            .is_none_or(|value| value.is_null() || value.is_string()),
        "persisted operator profile digest has invalid type"
    );
    let ceiling_digest = ceiling.map(Profile::digest).transpose()?;
    ensure!(
        previous
            .get("network_profile_sha256")
            .and_then(Value::as_str)
            == ceiling_digest.as_deref(),
        "persisted OpenShell operator network profile changed"
    );
    let parse = |field: &str, digest_field: &str, fallback: Option<&Profile>| -> Result<Profile> {
        match previous.get(field) {
            Some(value) => {
                let profile = Profile::parse(&serde_json::to_vec(value)?)?;
                ensure!(
                    previous.get(digest_field).and_then(Value::as_str)
                        == Some(profile.digest()?.as_str()),
                    "persisted OpenShell network capability digest differs"
                );
                Ok(profile)
            }
            None => fallback
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("persisted OpenShell network capability missing")),
        }
    };
    let legacy = ceiling.is_none().then(Profile::empty);
    let requested = parse(
        "requested_network",
        "requested_network_sha256",
        legacy.as_ref(),
    )?;
    let intent = parse(
        "initial_network_intent",
        "initial_network_intent_sha256",
        Some(&requested),
    )?;
    ensure!(
        intent
            .tcp_allow
            .iter()
            .all(|endpoint| ceiling.is_some_and(|profile| profile.contains(endpoint))),
        "persisted initial network intent exceeds operator profile"
    );
    ensure!(
        requested
            .tcp_allow
            .iter()
            .all(|endpoint| intent.contains(endpoint)),
        "persisted current policy exceeds initial network intent"
    );
    Ok((intent, requested))
}

pub fn select(options: &Value, ceiling: Option<&Profile>) -> Result<Profile> {
    if let Some(value @ Value::Object(_)) = options.get("networkPolicy") {
        let fields = value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("SDK policy object required"))?;
        ensure!(
            fields.len() == 1 && fields.contains_key("allow"),
            "unsupported SDK network policy field"
        );
        let domains = fields
            .get("allow")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow::anyhow!("SDK allow map required"))?;
        ensure!(
            domains
                .values()
                .all(|rules| rules.as_array().is_some_and(|rules| rules
                    .iter()
                    .all(|rule| rule.as_object().is_some_and(|fields| fields.is_empty())))),
            "SDK TCP rules cannot carry unsupported fields or transforms"
        );
        ensure!(
            options.get("networkProfileSha256").is_none(),
            "SDK network selection cannot choose a profile identity"
        );
        return from_sdk(
            &serde_json::from_value::<SandboxNetworkPolicy>(value.clone())?,
            ceiling,
        );
    }
    match options.get("networkPolicy").and_then(Value::as_str) {
        Some("deny-all") => {
            ensure!(
                options.get("networkProfileSha256").is_none(),
                "deny-all cannot select a network profile"
            );
            Ok(Profile::empty())
        }
        Some(MANAGED) => {
            let profile = ceiling
                .ok_or_else(|| anyhow::anyhow!("managed network profile is not configured"))?;
            ensure!(
                options.get("networkProfileSha256").and_then(Value::as_str)
                    == Some(profile.digest()?.as_str()),
                "network profile identity mismatch"
            );
            Ok(profile.clone())
        }
        _ => anyhow::bail!("explicit supported OpenShell network policy is required"),
    }
}

pub fn from_sdk(policy: &SandboxNetworkPolicy, ceiling: Option<&Profile>) -> Result<Profile> {
    if *policy == SandboxNetworkPolicy::DENY_ALL {
        return Ok(Profile::empty());
    }
    let SandboxNetworkPolicy::Allow { allow } = policy else {
        anyhow::bail!("allow-all is unsupported")
    };
    if allow.is_empty() {
        return Ok(Profile::empty());
    }
    ensure!(
        allow.len() <= super::network_profile::MAX_ENDPOINTS,
        "too many SDK network domains"
    );
    let ceiling =
        ceiling.ok_or_else(|| anyhow::anyhow!("managed network profile is not configured"))?;
    let mut endpoints = Vec::new();
    for (host, rules) in allow {
        let host = normalize_host(host)?;
        ensure!(
            !rules.is_empty()
                && rules.len() <= super::network_profile::MAX_ENDPOINTS
                && rules.iter().all(|rule| rule.transform.is_none()),
            "credential and header transforms are unsupported"
        );
        let selected: Vec<_> = ceiling
            .tcp_allow
            .iter()
            .filter(|endpoint| endpoint.host == host)
            .cloned()
            .collect();
        ensure!(
            !selected.is_empty(),
            "domain exceeds operator network ceiling"
        );
        endpoints.extend(selected);
        ensure!(
            endpoints.len() <= super::network_profile::MAX_ENDPOINTS,
            "too many SDK network endpoints"
        );
    }
    Profile {
        version: 1,
        tcp_allow: endpoints,
    }
    .canonical()
}

pub fn native(profile: &Profile) -> wire::VmPolicy {
    let rules = if profile.tcp_allow.is_empty() {
        Default::default()
    } else {
        [(
            "system_public_tcp".into(),
            wire::NetworkRule(wire::NetworkRuleFields {
                name: "system_public_tcp".into(),
                endpoints: profile
                    .tcp_allow
                    .iter()
                    .map(|endpoint| {
                        wire::NetworkEndpoint(wire::NetworkEndpointFields {
                            host: endpoint.host.clone(),
                            port: endpoint.port.into(),
                            protocol: "tcp".into(),
                            tls: 1,
                            enforcement: 0,
                            ..Default::default()
                        })
                    })
                    .collect(),
                binaries: vec![wire::NetworkBinary(wire::NetworkBinaryFields {
                    path: "/**".into(),
                })],
            }),
        )]
        .into()
    };
    wire::VmPolicy(wire::VmPolicyFields {
        version: 1,
        network_policies: rules,
        ..Default::default()
    })
}

pub fn native_for_runtime(profile: &Profile, runtime: super::runtime::Runtime) -> wire::VmPolicy {
    let mut policy = native(profile);
    if runtime == super::runtime::Runtime::Standard {
        let standard = system_sandbox_placement_policy::standard_runtime::filesystem();
        policy.0.filesystem = Some(wire::FilesystemPolicy(standard));
        policy.0.landlock = Some(wire::LandlockPolicy(
            system_sandbox_placement_policy::standard_runtime::landlock(),
        ));
    }
    policy
}

#[cfg(test)]
pub fn parse_native(policy: &wire::VmPolicy) -> Result<Profile> {
    parse_native_for_runtime(policy, super::runtime::Runtime::Docker)
}

pub fn parse_native_for_runtime(
    policy: &wire::VmPolicy,
    runtime: super::runtime::Runtime,
) -> Result<Profile> {
    use system_sandbox_placement_policy::standard_runtime;
    match runtime {
        super::runtime::Runtime::Standard => {
            ensure!(
                policy
                    .0
                    .filesystem
                    .as_ref()
                    .is_some_and(|v| standard_runtime::valid_filesystem(&v.0))
                    && policy.0.landlock.as_ref().map(|v| &v.0)
                        == Some(&standard_runtime::landlock())
                    && standard_runtime::valid_observed_process(
                        policy.0.process.as_ref().map(|v| &v.0)
                    ),
                "normal runtime filesystem or process authority changed"
            );
        }
        super::runtime::Runtime::Docker => ensure!(
            policy.0.filesystem.is_none()
                && policy.0.landlock.is_none()
                && policy.0.process.is_none(),
            "unsupported Docker runtime policy fields"
        ),
    }

    ensure!(policy.0.version == 1, "unsupported native policy version");
    let mut endpoints = Vec::new();
    for rule in policy.0.network_policies.values() {
        ensure!(
            rule.0.binaries.len() == 1
                && rule.0.binaries[0].0.path == "/**"
                && !rule.0.endpoints.is_empty(),
            "VM networking requires the all-binary selector"
        );
        for endpoint in &rule.0.endpoints {
            let endpoint = &endpoint.0;
            ensure!(
                matches!(endpoint.protocol.as_str(), "" | "tcp")
                    && endpoint.tls == 1
                    && matches!(endpoint.enforcement, 0 | 1)
                    && endpoint.token_grant_owner.is_empty(),
                "unsupported native TCP behavior"
            );
            let ports = if endpoint.ports.is_empty() {
                vec![endpoint.port]
            } else {
                ensure!(
                    endpoint.port == 0 || endpoint.ports.contains(&endpoint.port),
                    "ambiguous native ports"
                );
                endpoint.ports.clone()
            };
            for port in ports {
                endpoints.push(Endpoint {
                    host: normalize_host(&endpoint.host)?,
                    port: u16::try_from(port)?,
                });
            }
        }
    }
    Profile {
        version: 1,
        tcp_allow: endpoints,
    }
    .canonical()
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;
    fn ceiling() -> Profile {
        Profile::parse(br#"{"version":1,"tcp_allow":[{"host":"example.com","port":443},{"host":"example.com","port":80},{"host":"github.com","port":443}]}"#).expect("profile")
    }
    #[test]
    fn normal_policy_is_fixed_and_accepts_only_gateway_identity_hydration() {
        use super::super::runtime::Runtime;
        let profile = ceiling();
        let policy = native_for_runtime(&profile, Runtime::Standard);
        assert_eq!(
            parse_native_for_runtime(&policy, Runtime::Standard).expect("valid policy fixture"),
            profile
        );
        assert!(parse_native_for_runtime(&policy, Runtime::Docker).is_err());
        assert!(parse_native_for_runtime(&native(&profile), Runtime::Standard).is_err());
        let mut hydrated = policy.clone();
        hydrated.0.process = Some(wire::ProcessPolicy(
            system_sandbox_placement_policy::ProcessPolicy {
                run_as_user: "sandbox".into(),
                run_as_group: "sandbox".into(),
            },
        ));
        assert!(parse_native_for_runtime(&hydrated, Runtime::Standard).is_ok());
        hydrated
            .0
            .process
            .as_mut()
            .expect("valid policy fixture")
            .0
            .run_as_user = "root".into();
        assert!(parse_native_for_runtime(&hydrated, Runtime::Standard).is_err());
        let mut widened = policy.clone();
        widened
            .0
            .filesystem
            .as_mut()
            .expect("valid policy fixture")
            .0
            .read_write
            .push("/".into());
        assert!(parse_native_for_runtime(&widened, Runtime::Standard).is_err());
        let mut soft = policy.clone();
        soft.0
            .landlock
            .as_mut()
            .expect("valid policy fixture")
            .0
            .compatibility = "best_effort".into();
        assert!(parse_native_for_runtime(&soft, Runtime::Standard).is_err());
        let mut nested = policy
            .0
            .filesystem
            .expect("valid policy fixture")
            .encode_to_vec();
        nested.extend([0x20, 1]);
        assert!(wire::FilesystemPolicy::decode(nested.as_slice()).is_err());
    }

    #[test]
    fn caller_deny_all_is_never_widened_by_operator_opt_in() {
        assert_eq!(
            select(
                &serde_json::json!({"networkPolicy":"deny-all"}),
                Some(&ceiling())
            )
            .expect("intent"),
            Profile::empty()
        );
        assert!(
            select(
                &serde_json::json!({"networkPolicy":MANAGED,"networkProfileSha256":"wrong"}),
                Some(&ceiling())
            )
            .is_err()
        );
        assert!(select(&serde_json::json!({"networkPolicy":MANAGED}), None).is_err());
        let profile = ceiling();
        assert_eq!(select(&serde_json::json!({"networkPolicy":MANAGED,"networkProfileSha256":profile.digest().expect("digest")}), Some(&profile)).expect("intent"), profile);
    }
    #[test]
    fn restored_narrowing_keeps_original_capability_and_rejects_profile_drift() {
        let initial = ceiling();
        let current = Profile::empty();
        let saved = serde_json::json!({"network_profile_sha256":initial.digest().expect("digest"), "initial_network_intent":initial,"initial_network_intent_sha256":initial.digest().expect("digest"),"requested_network":current,"requested_network_sha256":current.digest().expect("digest")});
        assert_eq!(
            restore_metadata(&saved, Some(&initial)).expect("restore"),
            (initial.clone(), current)
        );
        assert!(restore_metadata(&saved, None).is_err());
        let mut changed = saved.clone();
        changed["requested_network_sha256"] = "wrong".into();
        assert!(restore_metadata(&changed, Some(&initial)).is_err());
        changed = saved.clone();
        changed["initial_network_intent_sha256"] = "wrong".into();
        assert!(restore_metadata(&changed, Some(&initial)).is_err());
        assert_eq!(
            restore_metadata(&serde_json::json!({}), None).expect("legacy deny-all"),
            (Profile::empty(), Profile::empty())
        );
        assert!(
            restore_metadata(
                &serde_json::json!({"network_profile_sha256":initial.digest().expect("digest")}),
                Some(&initial)
            )
            .is_err()
        );
    }
    #[test]
    fn native_semantic_digest_survives_gateway_port_normalization() {
        let profile = ceiling();
        let policy = native(&profile);
        assert_eq!(parse_native(&policy).expect("native"), profile);
        let bytes = policy.encode_to_vec();
        let mut unknown = bytes;
        unknown.extend([0x32, 0]); // native middleware is outside this capability.
        assert!(wire::VmPolicy::decode(unknown.as_slice()).is_err());
    }

    #[test]
    fn native_tcp_omits_l7_only_enforcement_for_pinned_gateway_admission() {
        // OpenShell v0.1.6 openshell-policy/src/lib.rs rejects nonzero
        // enforcement on explicit TCP in validate_explicit_tcp_additional_fields.
        for rule in native(&ceiling()).0.network_policies.values() {
            for endpoint in &rule.0.endpoints {
                assert_eq!(endpoint.0.protocol, "tcp");
                assert_eq!(endpoint.0.tls, 1);
                assert_eq!(
                    endpoint.0.enforcement, 0,
                    "TCP transport must not author L7 enforcement"
                );
            }
        }
    }
    #[test]
    fn sdk_domains_cannot_introduce_ports_transforms_or_allow_all() {
        let policy: SandboxNetworkPolicy =
            serde_json::from_value(serde_json::json!({"allow":{"example.com":[{}]}}))
                .expect("SDK policy");
        let selected = from_sdk(&policy, Some(&ceiling())).expect("selection");
        assert_eq!(selected.tcp_allow.len(), 2);
        assert_eq!(
            select(&serde_json::json!({"networkPolicy":{"allow":{}}}), None)
                .expect("empty SDK profile"),
            Profile::empty()
        );
        assert!(
            select(
                &serde_json::json!({"networkPolicy":{"allow":{"example.com":[{"unknown":true}]}}}),
                Some(&ceiling())
            )
            .is_err()
        );
        assert!(
            select(
                &serde_json::json!({"networkPolicy":{"allow":{},"unknown":true}}),
                Some(&ceiling())
            )
            .is_err()
        );
        assert!(from_sdk(&SandboxNetworkPolicy::ALLOW_ALL, Some(&ceiling())).is_err());
        let transformed: SandboxNetworkPolicy = serde_json::from_value(serde_json::json!({"allow":{"example.com":[{"transform":[{"headers":{"x-secret":"value"}}]}]}})).expect("SDK policy");
        assert!(from_sdk(&transformed, Some(&ceiling())).is_err());
        assert!(from_sdk(&policy, Some(&Profile::empty())).is_err());
        let selected = select(
            &serde_json::json!({"networkPolicy":{"allow":{"example.com":[{}]}}}),
            Some(&ceiling()),
        )
        .expect("explicit SDK subset");
        assert_eq!(selected.tcp_allow.len(), 2);
    }
}
