use super::*;
use crate::{
    network_profile::Profile,
    proto::openshell::{
        datamodel::v1::{WorkspaceSelector, workspace_selector},
        sandbox::v1::{NetworkBinary, NetworkEndpoint, NetworkPolicyRule, SandboxPolicy},
        v1::{
            CreateSandboxRequest, GetSandboxPolicyStatusRequest, SandboxSpec, UpdateConfigRequest,
        },
    },
};
use prost::Message;

fn scope() -> Option<WorkspaceSelector> {
    Some(WorkspaceSelector {
        selection: Some(workspace_selector::Selection::Workspace("mine".into())),
    })
}
fn ceiling() -> Profile {
    Profile::parse(br#"{"version":1,"tcp_allow":[{"host":"example.com","port":443}]}"#)
        .expect("operator profile")
}
fn native() -> SandboxPolicy {
    SandboxPolicy {
        version: 1,
        network_policies: [(
            "public-tcp".into(),
            NetworkPolicyRule {
                name: "public-tcp".into(),
                endpoints: vec![NetworkEndpoint {
                    host: "example.com".into(),
                    port: 443,
                    protocol: "tcp".into(),
                    tls: 1,
                    ..Default::default()
                }],
                binaries: vec![NetworkBinary { path: "/**".into() }],
            },
        )]
        .into(),
        ..Default::default()
    }
}
fn create(policy: SandboxPolicy) -> Vec<u8> {
    CreateSandboxRequest {
        name: "sandbox".into(),
        workspace_scope: scope(),
        spec: Some(SandboxSpec {
            policy: Some(policy),
            ..Default::default()
        }),
        ..Default::default()
    }
    .encode_to_vec()
}
fn update() -> UpdateConfigRequest {
    UpdateConfigRequest {
        sandbox: "sandbox".into(),
        workspace_scope: scope(),
        policy: Some(native()),
        expected_resource_version: 12,
        request_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".into(),
        ..Default::default()
    }
}
fn admitted(method: &str, bytes: &[u8], profile: Option<&Profile>) -> bool {
    Policy::with_network_profile(method, "mine", profile)
        .and_then(|mut policy| policy.accept(bytes))
        .is_ok()
}

#[test]
fn managed_network_is_explicit_and_bounded_by_operator_hosts_and_ports() {
    for spec in [None, Some(SandboxSpec::default())] {
        let missing = CreateSandboxRequest {
            name: "sandbox".into(),
            workspace_scope: scope(),
            spec,
            ..Default::default()
        }
        .encode_to_vec();
        assert!(
            !admitted("CreateSandbox", &missing, Some(&ceiling())),
            "native network intent must be explicit at creation"
        );
    }
    assert!(!admitted("CreateSandbox", &create(native()), None));
    assert!(admitted(
        "CreateSandbox",
        &create(native()),
        Some(&ceiling())
    ));
    let denied = SandboxPolicy {
        version: 1,
        ..Default::default()
    };
    assert!(admitted("CreateSandbox", &create(denied), None));
    for endpoint in [
        NetworkEndpoint {
            host: "other.example".into(),
            ..native().network_policies["public-tcp"].endpoints[0].clone()
        },
        NetworkEndpoint {
            port: 22,
            ..native().network_policies["public-tcp"].endpoints[0].clone()
        },
        NetworkEndpoint {
            host: "*.example.com".into(),
            ..native().network_policies["public-tcp"].endpoints[0].clone()
        },
    ] {
        let mut policy = native();
        policy
            .network_policies
            .get_mut("public-tcp")
            .expect("rule")
            .endpoints = vec![endpoint];
        assert!(!admitted(
            "CreateSandbox",
            &create(policy),
            Some(&ceiling())
        ));
    }
}

#[test]
fn native_claims_cannot_smuggle_layer_seven_credentials_or_process_identity() {
    for endpoint in [
        NetworkEndpoint {
            protocol: "rest".into(),
            ..native().network_policies["public-tcp"].endpoints[0].clone()
        },
        NetworkEndpoint {
            token_grant_owner: "forged".into(),
            ..native().network_policies["public-tcp"].endpoints[0].clone()
        },
        NetworkEndpoint {
            allowed_ips: vec!["10.0.0.1".into()],
            ..native().network_policies["public-tcp"].endpoints[0].clone()
        },
        NetworkEndpoint {
            tls: 0,
            ..native().network_policies["public-tcp"].endpoints[0].clone()
        },
    ] {
        let mut policy = native();
        policy
            .network_policies
            .get_mut("public-tcp")
            .expect("rule")
            .endpoints = vec![endpoint];
        assert!(!admitted(
            "CreateSandbox",
            &create(policy),
            Some(&ceiling())
        ));
    }
    let mut policy = native();
    policy
        .network_policies
        .get_mut("public-tcp")
        .expect("rule")
        .binaries[0]
        .path = "/usr/bin/curl".into();
    assert!(!admitted(
        "CreateSandbox",
        &create(policy),
        Some(&ceiling())
    ));
    let mut policy = native();
    policy.filesystem = Some(Default::default());
    assert!(!admitted(
        "CreateSandbox",
        &create(policy),
        Some(&ceiling())
    ));
}

#[test]
fn policy_updates_are_scoped_concurrent_and_idempotent() {
    let request = update();
    assert!(admitted(
        "UpdateConfig",
        &request.encode_to_vec(),
        Some(&ceiling())
    ));
    for request in [
        UpdateConfigRequest {
            global: true,
            ..update()
        },
        UpdateConfigRequest {
            expected_resource_version: 0,
            ..update()
        },
        UpdateConfigRequest {
            request_id: String::new(),
            ..update()
        },
        UpdateConfigRequest {
            request_id: uuid::Uuid::nil().to_string(),
            ..update()
        },
        UpdateConfigRequest {
            setting_key: "proxy".into(),
            ..update()
        },
        UpdateConfigRequest {
            annotations: [("claim".into(), "approved".into())].into(),
            ..update()
        },
        UpdateConfigRequest {
            policy: None,
            ..update()
        },
    ] {
        assert!(!admitted(
            "UpdateConfig",
            &request.encode_to_vec(),
            Some(&ceiling())
        ));
    }
    let status = GetSandboxPolicyStatusRequest {
        sandbox: "sandbox".into(),
        workspace_scope: scope(),
        version: 2,
        global: false,
    };
    assert!(admitted(
        "GetSandboxPolicyStatus",
        &status.encode_to_vec(),
        None
    ));
    assert!(!admitted(
        "GetSandboxPolicyStatus",
        &GetSandboxPolicyStatusRequest {
            global: true,
            ..status.clone()
        }
        .encode_to_vec(),
        None
    ));
    assert!(!admitted(
        "GetSandboxPolicyStatus",
        &GetSandboxPolicyStatusRequest {
            version: 0,
            ..status
        }
        .encode_to_vec(),
        None
    ));
}

#[test]
fn unknown_native_fields_are_rejected_instead_of_silently_discarded() {
    // Unknown SandboxPolicy field 99, varint 1, nested in an otherwise valid Create.
    let mut policy = native().encode_to_vec();
    policy.extend_from_slice(&[0x98, 0x06, 0x01]);
    let pool =
        DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"), "/openshell.bin")).as_ref())
            .expect("descriptor");
    let descriptor = pool
        .get_message_by_name("openshell.sandbox.v1.SandboxPolicy")
        .expect("policy descriptor");
    let unknown = DynamicMessage::decode(descriptor, policy.as_slice()).expect("protobuf");
    assert!(validate_network_policy(&unknown, Some(&ceiling())).is_err());
}

#[test]
fn immutable_initial_deny_all_cannot_be_widened_to_the_operator_ceiling() {
    let initial = SandboxPolicy {
        version: 1,
        ..Default::default()
    }
    .encode_to_vec();
    assert!(verify_network_subset(&initial, &ceiling(), Some(&ceiling())).is_err());
    assert!(verify_network_subset(&initial, &Profile::empty(), Some(&ceiling())).is_ok());
    assert!(
        verify_network_subset(
            &native().encode_to_vec(),
            &Profile::empty(),
            Some(&ceiling())
        )
        .is_ok()
    );
    let mut unknown = native().encode_to_vec();
    unknown.extend_from_slice(&[0x98, 0x06, 0x01]);
    assert!(verify_network_subset(&unknown, &Profile::empty(), Some(&ceiling())).is_err());
}

#[test]
fn standard_runtime_pins_filesystem_and_rejects_caller_process_authority() {
    use crate::runtime::Runtime;
    use system_sandbox_placement_policy::{SandboxPolicy as FixedPolicy, standard_runtime};
    let descriptor =
        DescriptorPool::decode(include_bytes!(concat!(env!("OUT_DIR"), "/openshell.bin")).as_ref())
            .expect("valid policy fixture")
            .get_message_by_name("openshell.sandbox.v1.SandboxPolicy")
            .expect("valid policy fixture");
    let fixed = FixedPolicy {
        version: 1,
        filesystem: Some(standard_runtime::filesystem()),
        landlock: Some(standard_runtime::landlock()),
        ..Default::default()
    };
    let decode = |policy: &FixedPolicy| {
        DynamicMessage::decode(descriptor.clone(), policy.encode_to_vec().as_slice())
            .expect("valid policy fixture")
    };
    let validate = |policy: &FixedPolicy, observed| {
        network::validate_runtime_policy(&decode(policy), None, Runtime::Standard, observed)
    };
    assert!(validate(&fixed, false).is_ok());
    let mut legacy = fixed.clone();
    legacy.filesystem = Some(standard_runtime::legacy_filesystem());
    assert!(validate(&legacy, false).is_ok());
    assert!(
        standard_runtime::filesystem()
            .read_write
            .iter()
            .any(|path| path == "/var/lib/system-agent")
    );
    let admitted_standard = |method: &str, bytes: &[u8]| {
        Policy::for_caller(
            method,
            "mine",
            Caller::Runtime,
            None,
            OwnerRules {
                runtime: Runtime::Standard,
                ..Default::default()
            },
        )
        .and_then(|mut policy| policy.accept(bytes))
        .is_ok()
    };
    let native_fixed =
        SandboxPolicy::decode(fixed.encode_to_vec().as_slice()).expect("valid policy fixture");
    assert!(admitted_standard(
        "CreateSandbox",
        &create(native_fixed.clone())
    ));
    let update = UpdateConfigRequest {
        policy: Some(native_fixed),
        ..update()
    }
    .encode_to_vec();
    assert!(admitted_standard("UpdateConfig", &update));
    assert!(!admitted_standard(
        "CreateSandbox",
        &create(SandboxPolicy {
            version: 1,
            ..Default::default()
        })
    ));

    assert!(network::validate_network_policy(&decode(&fixed), None).is_err());
    let mut bad = fixed.clone();
    bad.filesystem = None;
    assert!(validate(&bad, false).is_err());
    bad = fixed.clone();
    bad.filesystem
        .as_mut()
        .expect("valid policy fixture")
        .read_write
        .push("/".into());
    assert!(validate(&bad, false).is_err());
    bad = fixed.clone();
    bad.filesystem
        .as_mut()
        .expect("valid policy fixture")
        .include_workdir = true;
    assert!(validate(&bad, false).is_err());
    bad = fixed.clone();
    bad.landlock
        .as_mut()
        .expect("valid policy fixture")
        .compatibility = "best_effort".into();
    assert!(validate(&bad, false).is_err());
    bad = fixed.clone();
    bad.process = Some(system_sandbox_placement_policy::ProcessPolicy {
        run_as_user: "sandbox".into(),
        run_as_group: "sandbox".into(),
    });
    assert!(validate(&bad, false).is_err());
    assert!(validate(&bad, true).is_ok());
    assert!(
        verify_runtime_network_subset(
            &bad.encode_to_vec(),
            &Profile::empty(),
            None,
            Runtime::Standard
        )
        .is_ok()
    );
    bad.process
        .as_mut()
        .expect("valid policy fixture")
        .run_as_user = "root".into();
    assert!(validate(&bad, true).is_err());
    let mut unknown = decode(&fixed);
    let mut fs = fixed
        .filesystem
        .expect("valid policy fixture")
        .encode_to_vec();
    fs.extend([0x20, 1]);
    let fs_descriptor = descriptor
        .get_field_by_name("filesystem")
        .expect("valid policy fixture")
        .kind();
    let prost_reflect::Kind::Message(fs_descriptor) = fs_descriptor else {
        panic!("message")
    };
    unknown.set_field_by_name(
        "filesystem",
        Value::Message(
            DynamicMessage::decode(fs_descriptor, fs.as_slice()).expect("valid policy fixture"),
        ),
    );
    assert!(network::validate_runtime_policy(&unknown, None, Runtime::Standard, false).is_err());
}
