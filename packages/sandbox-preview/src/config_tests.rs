use super::config::*;
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};

fn write(path: &std::path::Path, bytes: &[u8]) {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .expect("fixture file");
    file.write_all(bytes).expect("fixture write");
}
/// The private sandbox access origin a hosted preview must use: the access host
/// under the hosted domain's internal zone, with the release cohort's suffix.
fn access(cohort: &str) -> String {
    let domain = "tryhamster.dev";
    format!("https://sandbox-access{cohort}.internal.{domain}")
}
fn input(directory: &std::path::Path) -> Value {
    let certificate = rcgen::generate_simple_self_signed(vec!["fixture".into()])
        .expect("fixture certificate")
        .cert
        .pem();
    let token =
        system_identity::test_util::configuration(directory, "http://127.0.0.1:9", "tenant-a");
    json!({"schema_version":1,"domain":"tryhamster.dev","access_origin":access(""),"access_ca_pem":certificate,
        "tenants":[{"tenant_id":"tenant-a","origin":"https://tenant-a.tryhamster.dev","studio_origin":"https://studio-internal.team-tenant-a.svc.cluster.local",
            "studio_ca_pem":certificate,"service_identity_file":token,"workspace_id":"tenant-a","sandbox_image":format!("registry.test/guest@sha256:{}","a".repeat(64)),
            "workload_template":"system-agent","workload_template_version":"1"}]})
}
fn load(directory: &std::path::Path, value: &Value) -> anyhow::Result<Config> {
    let path = directory.join("config.json");
    write(&path, value.to_string().as_bytes());
    Config::load(&path)
}

#[test]
fn valid_enrollment_pins_origins_and_private_credentials_without_inference() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let input = input(directory.path());
    let config = load(directory.path(), &input).expect("valid configuration");
    assert_eq!(config.preview_host_prefix, "pv");
    let tenant = config
        .tenant("tenant-a.tryhamster.dev")
        .expect("own tenant");
    assert!(
        config
            .validate_listeners("0.0.0.0:8080", "0.0.0.0:8081")
            .is_ok(),
        "hosted listener configurability remains unchanged"
    );
    assert_eq!(tenant.workspace, "tenant-a");
    assert_eq!(tenant.version, 1);
    assert_eq!(tenant.identity.principal().subject(), "tenant-a");
    assert!(config.tenant("tenant-a.tryhamster.dev.attacker").is_none());
    let mut empty = input;
    empty["tenants"] = json!([]);
    assert!(
        load(directory.path(), &empty)
            .expect("pending configuration")
            .tenants
            .is_empty()
    );
}

#[test]
fn cohort_preview_hosts_require_the_matching_enrolled_access_origin() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    value["preview_host_prefix"] = json!("pv-r012345abcdef");
    value["access_origin"] = json!(access("-r012345abcdef"));
    let config = load(directory.path(), &value).expect("cohort configuration");
    assert_eq!(config.preview_host_prefix, "pv-r012345abcdef");
    assert!(config.tenant("tenant-a.tryhamster.dev").is_some());
    for prefix in [
        "",
        "pv-",
        "pv-r012345abcde",
        "pv-r012345abcdeF",
        "pv-r012345abcdef-",
        "other",
    ] {
        let mut invalid = value.clone();
        invalid["preview_host_prefix"] = json!(prefix);
        assert!(load(directory.path(), &invalid).is_err(), "{prefix}");
    }
    for origin in [
        access(""),
        access("-rfedcba654321"),
        format!("{}:8443", access("-r012345abcdef")),
        format!("{}/other", access("-r012345abcdef")),
    ] {
        let mut invalid = value.clone();
        invalid["access_origin"] = json!(origin);
        assert!(load(directory.path(), &invalid).is_err(), "{origin}");
    }
    value["preview_host_prefix"] = json!("pv");
    assert!(
        load(directory.path(), &value).is_err(),
        "default prefix cannot use cohort Access"
    );
}

#[test]
fn invalid_origin_identity_template_and_broad_destinations_never_load() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let original = input(directory.path());
    for (field, value) in [
        ("schema_version", json!(2)),
        ("domain", json!("attacker.test")),
        ("access_origin", json!("https://attacker.test")),
        ("access_ca_pem", json!("PRIVATE KEY")),
        ("unrecognized", json!(true)),
    ] {
        let mut changed = original.clone();
        changed[field] = value;
        assert!(load(directory.path(), &changed).is_err(), "{field}");
    }
    for (field, value) in [
        ("tenant_id", json!("../other")),
        ("workspace_id", json!("tenant-b")),
        ("origin", json!("http://tenant-a.tryhamster.dev")),
        ("studio_origin", json!("https://attacker.test")),
        (
            "studio_origin",
            json!("https://studio-internal.team-tenant-a.svc.cluster.local:9000"),
        ),
        (
            "studio_origin",
            json!("https://user:password@studio-internal.team-tenant-a.svc.cluster.local"),
        ),
        (
            "studio_origin",
            json!("https://studio-internal.team-tenant-a.svc.cluster.local/other"),
        ),
        (
            "studio_origin",
            json!("https://studio-internal.team-tenant-a.svc.cluster.local?q=1"),
        ),
        ("sandbox_image", json!("registry.test/guest:latest")),
        (
            "sandbox_image",
            json!(format!("registry.test/guest@sha256:{}", "A".repeat(64))),
        ),
        ("workload_template", json!("foreign-template")),
        ("workload_template_version", json!("0")),
        ("workload_template_version", json!("01")),
        ("studio_ca_pem", json!("bad certificate")),
        ("unrecognized", json!(true)),
    ] {
        let mut changed = original.clone();
        changed["tenants"][0][field] = value;
        assert!(load(directory.path(), &changed).is_err(), "{field}");
    }
    let mut duplicate = original.clone();
    duplicate["tenants"] = json!([original["tenants"][0], original["tenants"][0]]);
    assert!(load(directory.path(), &duplicate).is_err());
    let mut too_many = original.clone();
    too_many["tenants"] = json!(vec![original["tenants"][0].clone(); 129]);
    assert!(load(directory.path(), &too_many).is_err());
    let mut second = original["tenants"][0].clone();
    second["tenant_id"] = json!("tenant-b");
    second["workspace_id"] = json!("tenant-b");
    second["origin"] = json!("https://tenant-b.tryhamster.dev");
    second["studio_origin"] = json!("https://studio-internal.team-tenant-b.svc.cluster.local");
    duplicate["tenants"] = json!([original["tenants"][0], second]);
    assert!(
        load(directory.path(), &duplicate).is_err(),
        "same credential cannot bind another tenant"
    );
}

#[test]
fn runtime_secret_files_reject_public_modes_symlinks_special_files_and_oversize() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let original = input(directory.path());
    let path = directory.path().join("config.json");
    write(&path, original.to_string().as_bytes());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("fixture mode");
    assert!(Config::load(&path).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("fixture mode");
    let link = directory.path().join("link");
    std::os::unix::fs::symlink(&path, &link).expect("fixture symlink");
    assert!(Config::load(&link).is_err());
    assert!(private_file(directory.path(), 1024).is_err());
    assert!(private_file(std::path::Path::new("relative"), 1024).is_err());
    write(&path, &vec![b'a'; 1_048_577]);
    assert!(Config::load(&path).is_err());
    let token = directory.path().join("tenant-a-identity.json");
    for bytes in [
        b"short".as_slice(),
        b"invalid credential".as_slice(),
        &[0xff; 64],
        &vec![b'a'; 8193],
    ] {
        write(&token, bytes);
        assert!(load(directory.path(), &original).is_err());
    }
    write(&token, "t".repeat(64).as_bytes());
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o644)).expect("fixture mode");
    assert!(load(directory.path(), &original).is_err());
}

#[test]
fn standalone_studio_requires_explicit_profile_and_exact_private_origins() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    value["deployment_profile"] = json!("standalone");
    value["instance_id"] = json!("studio");
    value["domain"] = json!("studio.tryhamster.dev");
    value["access_origin"] = json!("https://127.0.0.1:17321");
    value["tenants"][0]["tenant_id"] = json!("studio");
    value["tenants"][0]["workspace_id"] = json!("studio");
    value["tenants"][0]["origin"] = json!("https://studio.tryhamster.dev");
    value["tenants"][0]["studio_origin"] = json!("https://127.0.0.1:17311");
    let config = load(directory.path(), &value).expect("explicit standalone enrollment");
    assert!(
        config
            .validate_listeners("127.0.0.1:17322", "127.0.0.1:17323")
            .is_ok()
    );
    for (control, public) in [
        ("0.0.0.0:17322", "127.0.0.1:17323"),
        ("127.0.0.1:17322", "0.0.0.0:17323"),
        ("127.0.0.1:17323", "127.0.0.1:17322"),
        ("localhost:17322", "127.0.0.1:17323"),
    ] {
        assert!(config.validate_listeners(control, public).is_err());
    }
    assert_eq!(
        config
            .tenant("studio.tryhamster.dev")
            .expect("own tenant")
            .workspace,
        "studio"
    );
    assert!(config.tenant("tenant-a.tryhamster.dev").is_none());
    let mut renamed = value.clone();
    renamed["instance_id"] = json!("research");
    renamed["domain"] = json!("research.example.test");
    renamed["tenants"][0]["tenant_id"] = json!("research");
    renamed["tenants"][0]["workspace_id"] = json!("research");
    renamed["tenants"][0]["origin"] = json!("https://research.example.test");
    let renamed = load(directory.path(), &renamed).expect("operator-selected instance");
    assert_eq!(
        renamed
            .tenant("research.example.test")
            .expect("enrolled instance")
            .workspace,
        "research"
    );
    let mut cohort = value.clone();
    cohort["preview_host_prefix"] = json!("pv-r012345abcdef");
    assert!(
        load(directory.path(), &cohort).is_err(),
        "standalone prefix remains fixed"
    );
    let mut missing_instance = value.clone();
    missing_instance
        .as_object_mut()
        .expect("fixture object")
        .remove("instance_id");
    assert!(load(directory.path(), &missing_instance).is_err());
    for endpoint in [
        "http://127.0.0.1:17321",
        "https://localhost:17321",
        "https://127.0.0.1:17322",
        "https://127.0.0.1:17321/",
        "https://attacker.test",
    ] {
        let mut changed = value.clone();
        changed["access_origin"] = json!(endpoint);
        assert!(load(directory.path(), &changed).is_err(), "{endpoint}");
    }
    for (field, bad) in [
        ("tenant_id", "tenant-a"),
        ("workspace_id", "tenant-a"),
        ("origin", "https://tenant-a.tryhamster.dev"),
        ("studio_origin", "https://localhost:17311"),
        ("studio_origin", "https://127.0.0.1:17312"),
        ("studio_origin", "https://127.0.0.1:17311/?q=1"),
    ] {
        let mut changed = value.clone();
        changed["tenants"][0][field] = json!(bad);
        assert!(load(directory.path(), &changed).is_err(), "{field}: {bad}");
    }
    let mut absent = value.clone();
    absent
        .as_object_mut()
        .expect("object")
        .remove("deployment_profile");
    assert!(load(directory.path(), &absent).is_err());
    let mut empty = value;
    empty["tenants"] = json!([]);
    assert!(load(directory.path(), &empty).is_err());
}

#[test]
fn runtime_workload_pins_are_matched_as_complete_tuples() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    let docker_image = format!("registry.test/docker@sha256:{}", "b".repeat(64));
    value["tenants"][0]["docker_sandbox_image"] = json!(docker_image);
    value["tenants"][0]["docker_workload_template"] = json!("system-agent");
    value["tenants"][0]["docker_workload_template_version"] = json!("2");
    let config = load(directory.path(), &value).expect("complete runtime pins");
    let tenant = config.tenant("tenant-a.tryhamster.dev").expect("tenant");
    assert!(tenant.workload_matches(&docker_image, "system-agent", "2"));
    assert!(!tenant.workload_matches(&docker_image, "system-agent", "1"));
    assert!(!tenant.workload_matches(&tenant.image, "system-agent", "2"));
    value["tenants"][0]
        .as_object_mut()
        .expect("tenant object")
        .remove("docker_workload_template_version");
    assert!(load(directory.path(), &value).is_err());
}

fn owner_pin(template: &str, digit: &str, version: &str) -> Value {
    json!({"sandbox_image":format!("registry.test/{template}@sha256:{}",digit.repeat(64)),
        "workload_template":template,"workload_template_version":version})
}

#[test]
fn owner_workload_previews_need_an_exact_tuple_without_an_owner_binding() {
    use crate::backend::{Target, verify_sandbox};
    use crate::proto::openshell::{datamodel::v1::ObjectMeta, v1::*};
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    let pins = vec![
        owner_pin("thread-minion", "b", "2"),
        owner_pin("thread-minion", "c", "3"),
        owner_pin("team-workspace", "d", "4"),
        owner_pin("team-workspace", "e", "5"),
    ];
    value["tenants"][0]["owner_workloads"] = json!(pins);
    let config = load(directory.path(), &value).expect("owner enrollment");
    let tenant = config.tenant("tenant-a.tryhamster.dev").expect("tenant");
    let id = uuid::Uuid::new_v4();
    let target = Target {
        actor: uuid::Uuid::new_v4(),
        organization: uuid::Uuid::new_v4(),
        conversation: uuid::Uuid::new_v4(),
        sandbox: "owner-work".into(),
        port: 8080,
        thread: None,
        owner_binding: None,
    };
    for pin in &pins {
        let image = pin["sandbox_image"].as_str().expect("image");
        let template = pin["workload_template"].as_str().expect("template");
        let version = pin["workload_template_version"].as_str().expect("version");
        let sandbox = Sandbox {
            metadata: Some(ObjectMeta {
                id: id.to_string(),
                name: target.sandbox.clone(),
                workspace: tenant.workspace.clone(),
                labels: std::collections::HashMap::from([(
                    "system.horde.sh/conversation".into(),
                    target.conversation.to_string(),
                )]),
                ..Default::default()
            }),
            spec: Some(SandboxSpec {
                template: Some(SandboxTemplate {
                    image: image.into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            status: Some(SandboxStatus {
                phase: SandboxPhase::Ready as i32,
                ..Default::default()
            }),
            created_from_workload_template: Some(SandboxWorkloadTemplateProvenance {
                name: template.into(),
                resource_version: version.into(),
            }),
            ..Default::default()
        };
        assert_eq!(
            verify_sandbox(&tenant, &target, &sandbox).expect("enrolled owner"),
            id
        );
        let mut owner_target = target.clone();
        owner_target.owner_binding = Some(crate::backend::OwnerBinding {
            binding_id: uuid::Uuid::new_v4(),
            generation: 1,
            sandbox_id: id,
            workload_template: template.to_owned(),
            project_id: Some(uuid::Uuid::new_v4()),
        });
        let mut unlabelled = sandbox.clone();
        unlabelled
            .metadata
            .as_mut()
            .expect("metadata")
            .labels
            .clear();
        assert_eq!(
            verify_sandbox(&tenant, &owner_target, &unlabelled).expect("authorized owner"),
            id
        );
        assert!(
            verify_sandbox(&tenant, &target, &unlabelled).is_err(),
            "generic sandboxes still require conversation labels"
        );
        unlabelled.metadata.as_mut().expect("metadata").id = uuid::Uuid::new_v4().to_string();
        assert!(
            verify_sandbox(&tenant, &owner_target, &unlabelled).is_err(),
            "owner UUID replacement is rejected"
        );
        unlabelled.metadata.as_mut().expect("metadata").id = id.to_string();
        owner_target
            .owner_binding
            .as_mut()
            .expect("binding")
            .workload_template = "system-agent".into();
        assert!(
            verify_sandbox(&tenant, &owner_target, &unlabelled).is_err(),
            "owner kind cannot change"
        );
        for (other_template, other_version) in [
            (template, "1"),
            ("system-agent", version),
            ("foreign", version),
        ] {
            let mut changed = sandbox.clone();
            changed.created_from_workload_template = Some(SandboxWorkloadTemplateProvenance {
                name: other_template.into(),
                resource_version: other_version.into(),
            });
            assert!(verify_sandbox(&tenant, &target, &changed).is_err());
        }
        let mut other_workspace = sandbox.clone();
        other_workspace
            .metadata
            .as_mut()
            .expect("metadata")
            .workspace = "tenant-b".into();
        assert!(verify_sandbox(&tenant, &target, &other_workspace).is_err());
    }
    assert!(tenant.workload_matches(&tenant.image, "system-agent", "1"));
    assert!(!tenant.workload_matches(
        pins[0]["sandbox_image"].as_str().expect("image"),
        "thread-minion",
        "3"
    ));
}

/// A retained owner sandbox keeps the image of the build that placed it. Each
/// build publishes new digests in the same repositories and Access converges the
/// templates to them, so an owner-bound preview admits any digest of its own
/// template's enrolled repository, while a sandbox without an owner binding still
/// needs the exact tuple.
#[test]
fn owner_previews_admit_an_earlier_build_of_their_own_template_repository() {
    use crate::backend::{OwnerBinding, Target, verify_sandbox};
    use crate::proto::openshell::{datamodel::v1::ObjectMeta, v1::*};
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    value["tenants"][0]["owner_workloads"] = json!([
        owner_pin("thread-minion", "b", "2"),
        owner_pin("team-workspace", "d", "4"),
    ]);
    let config = load(directory.path(), &value).expect("owner enrollment");
    let tenant = config.tenant("tenant-a.tryhamster.dev").expect("tenant");
    let id = uuid::Uuid::new_v4();
    let conversation = uuid::Uuid::new_v4();
    let sandbox = |image: &str, template: Option<&str>, version: &str| Sandbox {
        metadata: Some(ObjectMeta {
            id: id.to_string(),
            name: "tw-retained".into(),
            workspace: tenant.workspace.clone(),
            labels: std::collections::HashMap::from([(
                "system.horde.sh/conversation".into(),
                conversation.to_string(),
            )]),
            ..Default::default()
        }),
        spec: Some(SandboxSpec {
            template: Some(SandboxTemplate {
                image: image.into(),
                ..Default::default()
            }),
            ..Default::default()
        }),
        status: Some(SandboxStatus {
            phase: SandboxPhase::Ready as i32,
            ..Default::default()
        }),
        created_from_workload_template: template.map(|name| SandboxWorkloadTemplateProvenance {
            name: name.into(),
            resource_version: version.into(),
        }),
        ..Default::default()
    };
    let target = |template: &str, sandbox_id: uuid::Uuid| Target {
        actor: uuid::Uuid::new_v4(),
        organization: uuid::Uuid::new_v4(),
        conversation,
        sandbox: "tw-retained".into(),
        port: 8080,
        thread: None,
        owner_binding: Some(OwnerBinding {
            binding_id: uuid::Uuid::new_v4(),
            generation: 1,
            sandbox_id,
            workload_template: template.into(),
            project_id: None,
        }),
    };
    for template in ["thread-minion", "team-workspace"] {
        let earlier = format!("registry.test/{template}@sha256:{}", "a".repeat(64));
        let owner = target(template, id);
        assert_eq!(
            verify_sandbox(&tenant, &owner, &sandbox(&earlier, Some(template), "1"))
                .expect("an earlier build of the enrolled repository"),
            id,
            "{template}"
        );
        let generic = Target {
            owner_binding: None,
            ..owner.clone()
        };
        assert!(
            verify_sandbox(&tenant, &generic, &sandbox(&earlier, Some(template), "1")).is_err(),
            "{template}: a sandbox without an owner binding needs the exact tuple"
        );
        let other = if template == "thread-minion" {
            "team-workspace"
        } else {
            "thread-minion"
        };
        for (image, provenance, why) in [
            (
                format!("registry.test/{other}@sha256:{}", "a".repeat(64)),
                Some(template),
                "the other owner template's repository",
            ),
            (
                format!("registry.test/foreign@sha256:{}", "a".repeat(64)),
                Some(template),
                "a foreign repository",
            ),
            (
                format!("registry.test/{template}/nested@sha256:{}", "a".repeat(64)),
                Some(template),
                "a nested repository",
            ),
            (
                format!("registry.test/{template}:latest"),
                Some(template),
                "a tag",
            ),
            (
                format!("registry.test/{template}@sha256:{}", "A".repeat(64)),
                Some(template),
                "an uppercase digest",
            ),
            (
                format!("registry.test/{template}@sha256:{}", "a".repeat(63)),
                Some(template),
                "a short digest",
            ),
            (
                earlier.clone(),
                Some(other),
                "the other template's provenance",
            ),
            (earlier.clone(), None, "no provenance"),
        ] {
            assert!(
                verify_sandbox(&tenant, &owner, &sandbox(&image, provenance, "1")).is_err(),
                "{template}: {why}"
            );
        }
        assert!(
            verify_sandbox(
                &tenant,
                &target(template, uuid::Uuid::new_v4()),
                &sandbox(&earlier, Some(template), "1")
            )
            .is_err(),
            "{template}: the binding still pins the sandbox UUID"
        );
    }
}

/// The hosted shape: each owner template is enrolled twice, the normal image and
/// its Kata guest (`-kata`) in a sibling repository. An owner-bound sandbox may
/// run any build of either repository of its own template, and nothing else.
#[test]
fn owner_previews_admit_both_runtime_repositories_of_their_own_template_only() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    let base = "registry.test/oss/dashboard";
    let pin = |name: &str, template: &str| {
        json!({"sandbox_image":format!("{base}/{name}@sha256:{}","b".repeat(64)),
            "workload_template":template,"workload_template_version":"2"})
    };
    value["tenants"][0]["owner_workloads"] = json!([
        pin("thread-minion", "thread-minion"),
        pin("thread-minion-kata", "thread-minion"),
        pin("team-workspace", "team-workspace"),
        pin("team-workspace-kata", "team-workspace"),
    ]);
    let config = load(directory.path(), &value).expect("hosted owner enrollment");
    let tenant = config.tenant("tenant-a.tryhamster.dev").expect("tenant");
    let image = |name: &str| format!("{base}/{name}@sha256:{}", "a".repeat(64));
    for (template, own, other) in [
        ("thread-minion", "thread-minion", "team-workspace"),
        ("team-workspace", "team-workspace", "thread-minion"),
    ] {
        for name in [own.to_owned(), format!("{own}-kata")] {
            assert!(
                tenant.owner_image_matches(template, &image(&name)),
                "{name}"
            );
        }
        for name in [
            other.to_owned(),
            format!("{other}-kata"),
            format!("{own}-kata-next"),
            format!("{own}-kat"),
            format!("{own}/kata"),
        ] {
            assert!(
                !tenant.owner_image_matches(template, &image(&name)),
                "{template}: {name}"
            );
        }
    }
}

/// An enrolled reference may carry a tag before its digest (operator images do;
/// Access accepts `:` in a reference). The repository comparison is the exact
/// enrolled reference before `@sha256:`, so the tag is part of it: only that
/// tagged reference is admitted at another digest, and dropping or changing the
/// tag, or reusing the tagged name for another template, is denied.
#[test]
fn a_tagged_owner_enrollment_admits_only_its_exact_tagged_reference() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    value["tenants"][0]["owner_workloads"] = json!([
        {"sandbox_image":format!("registry.test:5000/thread-minion:v1@sha256:{}","b".repeat(64)),
            "workload_template":"thread-minion","workload_template_version":"2"},
        owner_pin("team-workspace", "d", "4"),
    ]);
    let config = load(directory.path(), &value).expect("tagged owner enrollment");
    let tenant = config.tenant("tenant-a.tryhamster.dev").expect("tenant");
    let digest = "a".repeat(64);
    assert!(tenant.owner_image_matches(
        "thread-minion",
        &format!("registry.test:5000/thread-minion:v1@sha256:{digest}")
    ));
    for image in [
        format!("registry.test:5000/thread-minion@sha256:{digest}"),
        format!("registry.test:5000/thread-minion:v2@sha256:{digest}"),
        format!(
            "registry.test:5000/thread-minion:v1@sha256:{}",
            "A".repeat(64)
        ),
        format!("registry.test:5000/thread-minion:v1@sha256:{digest}@sha256:{digest}"),
        "registry.test:5000/thread-minion:v1".to_owned(),
    ] {
        assert!(
            !tenant.owner_image_matches("thread-minion", &image),
            "{image}"
        );
    }
    assert!(!tenant.owner_image_matches(
        "team-workspace",
        &format!("registry.test:5000/thread-minion:v1@sha256:{digest}")
    ));
}

#[test]
fn owner_workload_enrollment_rejects_unknown_incomplete_or_unpinned_tuples() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let base = input(directory.path());
    for pin in [
        json!({}),
        owner_pin("foreign", "b", "1"),
        owner_pin("system-agent", "b", "1"),
        owner_pin("team-workspace", "b", "0"),
        owner_pin("team-workspace", "b", "01"),
        owner_pin("team-workspace", "z", "1"),
        json!({"sandbox_image":"registry.test/owner:latest","workload_template":"team-workspace","workload_template_version":"1"}),
        json!({"sandbox_image":format!("registry.test/owner@sha256:{}","b".repeat(64)),"workload_template":"team-workspace","workload_template_version":"1","gateway_endpoint":"https://foreign.invalid"}),
    ] {
        let mut value = base.clone();
        value["tenants"][0]["owner_workloads"] = json!([pin]);
        assert!(load(directory.path(), &value).is_err());
    }
    for pins in [
        vec![owner_pin("team-workspace", "b", "1"); 2],
        (1..=5)
            .map(|version| owner_pin("team-workspace", "b", &version.to_string()))
            .collect(),
    ] {
        let mut value = base.clone();
        value["tenants"][0]["owner_workloads"] = json!(pins);
        assert!(load(directory.path(), &value).is_err());
    }
}

#[test]
fn a_tenant_preview_prefix_serves_exactly_its_one_tenant() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    value["preview_host_prefix"] = json!("pv-tenant-a");
    let config = load(directory.path(), &value).expect("tenant prefix");
    assert_eq!(config.preview_host_prefix, "pv-tenant-a");
    let mut other = value.clone();
    other["preview_host_prefix"] = json!("pv-tenant-b");
    assert!(
        load(directory.path(), &other).is_err(),
        "another tenant's prefix"
    );
    let mut second = value["tenants"][0].clone();
    second["tenant_id"] = json!("tenant-b");
    second["workspace_id"] = json!("tenant-b");
    second["origin"] = json!("https://tenant-b.tryhamster.dev");
    second["studio_origin"] = json!("https://studio-internal.team-tenant-b.svc.cluster.local");
    second["service_identity_file"] = json!(system_identity::test_util::configuration(
        directory.path(),
        "http://127.0.0.1:9",
        "tenant-b"
    ));
    let mut two = value.clone();
    two["tenants"] = json!([value["tenants"][0], second]);
    assert!(load(directory.path(), &two).is_err(), "two tenants");
    two["preview_host_prefix"] = json!("pv");
    assert!(
        load(directory.path(), &two).is_ok(),
        "shared prefix still serves many"
    );
    let mut letter = value.clone();
    letter["preview_host_prefix"] = json!("pv-rabc");
    letter["tenants"][0]["tenant_id"] = json!("rabc");
    letter["tenants"][0]["workspace_id"] = json!("rabc");
    letter["tenants"][0]["origin"] = json!("https://rabc.tryhamster.dev");
    letter["tenants"][0]["studio_origin"] =
        json!("https://studio-internal.team-rabc.svc.cluster.local");
    assert!(
        load(directory.path(), &letter).is_ok(),
        "an id starting with r is not a cohort"
    );
    let mut cohort = letter;
    cohort["preview_host_prefix"] = json!("pv-r012345abcdef");
    cohort["tenants"][0]["tenant_id"] = json!("r012345abcdef");
    cohort["tenants"][0]["workspace_id"] = json!("r012345abcdef");
    cohort["tenants"][0]["origin"] = json!("https://r012345abcdef.tryhamster.dev");
    cohort["tenants"][0]["studio_origin"] =
        json!("https://studio-internal.team-r012345abcdef.svc.cluster.local");
    assert!(
        load(directory.path(), &cohort).is_err(),
        "a cohort-shaped id is a cohort prefix and cannot use the shared Access origin"
    );
}

fn thread_minion(image: &str) -> Value {
    json!({"sandbox_image":format!("{image}@sha256:{}","b".repeat(64)),
        "workload_template":"thread-minion","workload_template_version":"2"})
}

struct TenantSource {
    _directory: tempfile::TempDir,
    env: std::collections::HashMap<&'static str, String>,
}
impl TenantSource {
    fn new(issuer: &str) -> Self {
        let directory = tempfile::tempdir().expect("fixture directory");
        let certificate = rcgen::generate_simple_self_signed(vec!["fixture".into()])
            .expect("fixture certificate")
            .cert
            .pem();
        let ca = directory.path().join("ca.crt");
        std::fs::write(&ca, certificate).expect("public CA");
        std::fs::set_permissions(&ca, std::fs::Permissions::from_mode(0o644)).expect("mode");
        let identity = system_identity::test_util::configuration(directory.path(), issuer, "rt");
        let ca = ca.to_str().expect("path").to_owned();
        let env = std::collections::HashMap::from([
            ("SYSTEM_AGENT_OPENSHELL_WORKSPACE", "tenant-a".into()),
            ("SYSTEM_AGENT_OPENSHELL_ENDPOINT", access("")),
            ("SYSTEM_AGENT_OPENSHELL_CA_FILE", ca.clone()),
            ("SANDBOX_PREVIEW_STUDIO_CA_FILE", ca),
            (
                "SYSTEM_SERVICE_IDENTITY_FILE",
                identity.to_str().expect("path").to_owned(),
            ),
            (
                "SYSTEM_AGENT_OPENSHELL_IMAGE",
                format!(
                    "registry.test/oss/dashboard/system-agent@sha256:{}",
                    "a".repeat(64)
                ),
            ),
            (
                "SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE",
                "system-agent".into(),
            ),
            (
                "SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION",
                "1".into(),
            ),
            (
                "SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS",
                json!([thread_minion("registry.test/oss/dashboard/thread-minion")]).to_string(),
            ),
        ]);
        Self {
            _directory: directory,
            env,
        }
    }
    fn load(&self) -> anyhow::Result<Config> {
        Config::from_env(|key| self.env.get(key).cloned())
    }
}

#[test]
fn the_tenant_env_source_builds_one_hosted_tenant_from_runtime_mounts() {
    let source = TenantSource::new("https://tenant-a.tryhamster.dev");
    let config = source.load().expect("tenant source");
    assert_eq!(config.preview_host_prefix, "pv-tenant-a");
    assert_eq!(config.access_origin, access(""));
    let tenant = config
        .tenant("tenant-a.tryhamster.dev")
        .expect("issuer host");
    assert_eq!(tenant.id, "tenant-a");
    assert_eq!(tenant.workspace, "tenant-a");
    assert_eq!(
        tenant.studio_origin,
        "https://studio-internal.team-tenant-a.svc.cluster.local"
    );
    assert_eq!(tenant.snapshot_prefixes, ["registry.test/oss/snapshots"]);
    assert!(tenant.runs_threads());
    assert_eq!(config.preview_domain, "tryhamster.io");
    let mut override_source = TenantSource::new("https://tenant-a.tryhamster.dev");
    override_source.env.insert(
        "SANDBOX_PREVIEW_SNAPSHOT_REGISTRY",
        "registry.example/team/snapshots".into(),
    );
    assert_eq!(
        override_source
            .load()
            .expect("override")
            .tenant("tenant-a.tryhamster.dev")
            .expect("tenant")
            .snapshot_prefixes,
        ["registry.example/team/snapshots"]
    );
}

/// A dashboard-created team: a `p` + 18 hex resource id as tenant id, and the
/// member-chosen slug as host label (for example a team named `team-a`).
#[test]
fn the_tenant_env_source_takes_its_origin_from_the_host_label() {
    let mut source = TenantSource::new("https://team-a.tryhamster.dev");
    source.env.insert(
        "SYSTEM_AGENT_OPENSHELL_WORKSPACE",
        "p0123456789abcdef01".into(),
    );
    let config = source
        .load()
        .expect("a label that differs from the tenant id");
    assert!(
        config
            .tenant("p0123456789abcdef01.tryhamster.dev")
            .is_none()
    );
    let tenant = config
        .tenant("team-a.tryhamster.dev")
        .expect("label origin");
    assert_eq!(tenant.origin, "https://team-a.tryhamster.dev");
    assert_eq!(tenant.id, "p0123456789abcdef01");
    assert_eq!(tenant.workspace, "p0123456789abcdef01");
    assert_eq!(
        tenant.studio_origin,
        "https://studio-internal.team-p0123456789abcdef01.svc.cluster.local"
    );
    assert_eq!(config.preview_host_prefix, "pv-p0123456789abcdef01");
    assert_eq!(config.preview_domain, "tryhamster.io");
    let host = format!("pv-p0123456789abcdef01-{}.tryhamster.io", "0".repeat(32));
    assert!(crate::policy::preview_host(
        &host,
        &config.preview_domain,
        &config.preview_host_prefix
    ));
    assert!(
        host.split('.')
            .next()
            .is_some_and(|label| label.len() <= 63)
    );
}

#[test]
fn the_tenant_env_source_accepts_separate_configured_sites() {
    let mut source = TenantSource::new("https://team-a.work.example.com");
    source.env.extend([
        ("SANDBOX_PREVIEW_TENANT_DOMAIN", "work.example.com".into()),
        ("SANDBOX_PREVIEW_DOMAIN", "preview.example.net".into()),
        (
            "SYSTEM_AGENT_OPENSHELL_ENDPOINT",
            "https://sandbox-access.internal.work.example.com".into(),
        ),
    ]);
    let config = source.load().expect("separate sites");
    assert_eq!(config.preview_domain, "preview.example.net");
    assert_eq!(config.preview_host_prefix, "pv-tenant-a");
    assert_eq!(
        config
            .tenant("team-a.work.example.com")
            .expect("signed issuer")
            .origin,
        "https://team-a.work.example.com"
    );
    assert!(config.tenant("tenant-a.work.example.com").is_none());
    for (domain, allowed) in [("preview.example.net", true), ("work.example.com", false)] {
        assert_eq!(
            crate::policy::preview_host(
                &format!("pv-tenant-a-{}.{domain}", "0".repeat(32)),
                &config.preview_domain,
                &config.preview_host_prefix,
            ),
            allowed
        );
    }
}

#[test]
fn the_tenant_env_source_rejects_same_site_and_invalid_bases() {
    for (tenant, preview) in [
        ("work.example.com", "preview.example.com"),
        ("work.example.co.uk", "preview.example.co.uk"),
        ("work.team.github.io", "preview.team.github.io"),
        ("work.example.com", "work.example.com"),
        ("work.example.com", "com"),
        ("work.example.com", "https://preview.example.net"),
        ("work.example.com", "preview.example.net:443"),
        ("work.example.com", "preview.example.net/path"),
        ("work.example.com", "preview.example.net."),
        ("work.example.com", "*.preview.example.net"),
        ("work.example.com", "preview..example.net"),
        ("work.example.com", "PREVIEW.example.net"),
        ("work.example.com", "127.0.0.1"),
        ("work..example.com", "preview.example.net"),
    ] {
        let mut source = TenantSource::new(&format!("https://team-a.{tenant}"));
        source.env.extend([
            ("SANDBOX_PREVIEW_TENANT_DOMAIN", tenant.into()),
            ("SANDBOX_PREVIEW_DOMAIN", preview.into()),
            (
                "SYSTEM_AGENT_OPENSHELL_ENDPOINT",
                format!("https://sandbox-access.internal.{tenant}"),
            ),
        ]);
        assert!(source.load().is_err(), "{tenant} / {preview}");
    }
}

#[test]
fn configured_tenant_domains_preserve_exact_origin_placement() {
    for issuer in [
        "https://work.example.com",
        "https://nested.team-a.work.example.com",
        "https://team-a.work.example.com.attacker.net",
        "https://team-a.preview.example.net",
        "https://pv-team-a.work.example.com",
    ] {
        let mut source = TenantSource::new(issuer);
        source.env.extend([
            ("SANDBOX_PREVIEW_TENANT_DOMAIN", "work.example.com".into()),
            ("SANDBOX_PREVIEW_DOMAIN", "preview.example.net".into()),
            (
                "SYSTEM_AGENT_OPENSHELL_ENDPOINT",
                "https://sandbox-access.internal.work.example.com".into(),
            ),
        ]);
        assert!(source.load().is_err(), "{issuer}");
    }
}

#[test]
fn the_tenant_env_source_starts_without_a_thread_owner_and_refuses_thread_images() {
    let mut source = TenantSource::new("https://tenant-a.tryhamster.dev");
    source.env.remove("SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS");
    let config = source.load().expect("no owner workloads");
    let tenant = config.tenant("tenant-a.tryhamster.dev").expect("tenant");
    assert!(tenant.snapshot_prefixes.is_empty());
    assert!(!tenant.runs_threads());
    source.env.insert(
        "SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS",
        json!([owner_pin("team-workspace", "d", "4")]).to_string(),
    );
    let config = source.load().expect("a workspace owner alone");
    assert!(
        !config
            .tenant("tenant-a.tryhamster.dev")
            .expect("tenant")
            .runs_threads()
    );
}

#[test]
fn the_tenant_env_source_rejects_cohort_ids_the_preview_domain_and_foreign_origins() {
    let changes: [(&str, Option<&str>); 8] = [
        ("SYSTEM_AGENT_OPENSHELL_WORKSPACE", Some("r012345abcdef")),
        (
            "SYSTEM_AGENT_OPENSHELL_WORKSPACE",
            Some("a".repeat(28).leak()),
        ),
        (
            "SYSTEM_AGENT_OPENSHELL_ENDPOINT",
            Some(access("-r012345abcdef").leak()),
        ),
        ("SYSTEM_AGENT_OPENSHELL_IMAGE", None),
        ("SYSTEM_AGENT_OPENSHELL_CA_FILE", Some("relative/ca.crt")),
        ("SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS", Some("[{}]")),
        (
            "SYSTEM_AGENT_OPENSHELL_DOCKER_IMAGE",
            Some("registry.test/docker@sha256:x"),
        ),
        ("SYSTEM_SERVICE_IDENTITY_FILE", None),
    ];
    for (key, value) in changes {
        let mut source = TenantSource::new("https://tenant-a.tryhamster.dev");
        match value {
            Some(value) => source.env.insert(key, value.into()),
            None => source.env.remove(key),
        };
        assert!(source.load().is_err(), "{key}={value:?}");
    }
    let error = TenantSource::new("https://tenant-a.tryhamster.io")
        .load()
        .err()
        .expect("a tenant on the preview domain")
        .to_string();
    assert!(error.contains("preview domain"), "{error}");
    for issuer in [
        "https://tryhamster.io",
        "https://pv-tenant-a.tryhamster.dev",
        "https://pv.tryhamster.dev",
        "https://team.tenant-a.tryhamster.dev",
        "https://-tenant.tryhamster.dev",
        "https://tenant-a.example.test",
    ] {
        assert!(TenantSource::new(issuer).load().is_err(), "{issuer}");
    }
}

#[test]
fn a_file_config_previews_on_its_own_domain() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let value = input(directory.path());
    let config = load(directory.path(), &value).expect("hosted file");
    assert_eq!(config.preview_domain, "tryhamster.dev");
    let mut cohort = value.clone();
    cohort["preview_host_prefix"] = json!("pv-r012345abcdef");
    cohort["access_origin"] = json!(access("-r012345abcdef"));
    assert_eq!(
        load(directory.path(), &cohort)
            .expect("cohort")
            .preview_domain,
        "tryhamster.dev"
    );
    let mut chosen = value;
    chosen["preview_domain"] = json!("tryhamster.io");
    assert!(
        load(directory.path(), &chosen).is_err(),
        "only the tenant-env source sets a preview domain"
    );
}

#[test]
fn snapshot_prefixes_follow_access_derivation_or_its_override() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let prefixes = |owners: Vec<Value>, registry: Option<&str>| {
        let mut value = input(directory.path());
        value["tenants"][0]["owner_workloads"] = json!(owners);
        if let Some(registry) = registry {
            value["snapshot_registry"] = json!(registry);
        }
        load(directory.path(), &value).map(|config| {
            config
                .tenant("tenant-a.tryhamster.dev")
                .expect("tenant")
                .snapshot_prefixes
                .clone()
        })
    };
    assert_eq!(
        prefixes(
            vec![thread_minion(
                "registry.example/example-project/dashboard/thread-minion"
            )],
            None
        )
        .expect("derived"),
        ["registry.example/example-project/snapshots"]
    );
    let mut docker = thread_minion("registry.example/example-project/docker/thread-minion");
    docker["sandbox_image"] = json!(format!(
        "registry.example/example-project/docker/thread-minion@sha256:{}",
        "c".repeat(64)
    ));
    assert_eq!(
        prefixes(
            vec![
                thread_minion("registry.example/example-project/dashboard/thread-minion"),
                docker
            ],
            None
        )
        .expect("two runtimes"),
        ["registry.example/example-project/snapshots"],
        "runtimes sharing a parent share one prefix"
    );
    for shallow in [
        "registry.test/thread-minion",
        "registry.test/org/thread-minion",
    ] {
        assert!(
            prefixes(vec![thread_minion(shallow)], None)
                .expect("enrolled")
                .is_empty(),
            "{shallow} stays out of another owner's namespace"
        );
    }
    assert!(
        prefixes(vec![], None).expect("JSON source").is_empty(),
        "the file source still loads without a thread-minion workload"
    );
    assert_eq!(
        prefixes(
            vec![thread_minion("registry.test/thread-minion")],
            Some("registry.example/team/snapshots")
        )
        .expect("override"),
        ["registry.example/team/snapshots"]
    );
    for registry in [
        "",
        "https://registry.example/snapshots",
        "registry.example/snapshots/",
        "registry.example//snapshots",
        "Registry.example/snapshots",
        "registry.example/snapshots@sha256",
    ] {
        assert!(prefixes(vec![], Some(registry)).is_err(), "{registry}");
    }
}

#[test]
fn project_template_thread_sandboxes_run_the_thread_image_or_their_own_snapshot() {
    use crate::backend::{OwnerBinding, Target, verify_sandbox};
    use crate::proto::openshell::{datamodel::v1::ObjectMeta, v1::*};
    let directory = tempfile::tempdir().expect("fixture directory");
    let mut value = input(directory.path());
    let thread_image = format!(
        "registry.test/oss/dashboard/thread-minion@sha256:{}",
        "b".repeat(64)
    );
    value["tenants"][0]["owner_workloads"] = json!([
        thread_minion("registry.test/oss/dashboard/thread-minion"),
        owner_pin("team-workspace", "d", "4"),
    ]);
    let config = load(directory.path(), &value).expect("owner enrollment");
    let tenant = config.tenant("tenant-a.tryhamster.dev").expect("tenant");
    let id = uuid::Uuid::new_v4();
    let project = uuid::Uuid::new_v4();
    let snapshot = |project: uuid::Uuid, hash: &str| {
        format!("registry.test/oss/snapshots/tenant-a/{project}@sha256:{hash}")
    };
    let target = |template: &str, project: Option<uuid::Uuid>| Target {
        actor: uuid::Uuid::new_v4(),
        organization: uuid::Uuid::new_v4(),
        conversation: uuid::Uuid::new_v4(),
        sandbox: "tm-thread".into(),
        port: 5173,
        thread: Some(uuid::Uuid::new_v4()),
        owner_binding: Some(OwnerBinding {
            binding_id: uuid::Uuid::new_v4(),
            generation: 3,
            sandbox_id: id,
            workload_template: template.into(),
            project_id: project,
        }),
    };
    let sandbox = |image: &str, provenance: Option<&str>| Sandbox {
        metadata: Some(ObjectMeta {
            id: id.to_string(),
            name: "tm-thread".into(),
            workspace: "tenant-a".into(),
            ..Default::default()
        }),
        spec: Some(SandboxSpec {
            template: Some(SandboxTemplate {
                image: image.into(),
                ..Default::default()
            }),
            ..Default::default()
        }),
        status: Some(SandboxStatus {
            phase: SandboxPhase::Ready as i32,
            ..Default::default()
        }),
        created_from_workload_template: provenance.map(|name| SandboxWorkloadTemplateProvenance {
            name: name.into(),
            resource_version: "7".into(),
        }),
        ..Default::default()
    };
    let thread = target("thread-minion", Some(project));
    let own_snapshot = snapshot(project, &"e".repeat(64));
    let template = format!("snap-{}", &project.simple().to_string()[..14]);
    let template = Some(template.as_str());
    // An earlier build of the enrolled thread image stays previewable.
    let earlier_thread_image = format!(
        "registry.test/oss/dashboard/thread-minion@sha256:{}",
        "a".repeat(64)
    );
    for image in [
        own_snapshot.as_str(),
        thread_image.as_str(),
        earlier_thread_image.as_str(),
    ] {
        assert_eq!(
            verify_sandbox(&tenant, &thread, &sandbox(image, template))
                .expect("project template sandbox"),
            id,
            "{image}"
        );
    }
    for (image, why) in [
        (
            format!("registry.test/foreign/image@sha256:{}", "e".repeat(64)),
            "foreign image",
        ),
        (
            format!("registry.test/team-workspace@sha256:{}", "d".repeat(64)),
            "the enrolled team-workspace image",
        ),
        (
            format!("registry.test/team-workspace@sha256:{}", "a".repeat(64)),
            "another build of the team-workspace repository",
        ),
        (
            snapshot(uuid::Uuid::new_v4(), &"e".repeat(64)),
            "another project's snapshot",
        ),
        (snapshot(project, &"E".repeat(64)), "uppercase digest"),
        (snapshot(project, &"e".repeat(63)), "short digest"),
        (
            format!(
                "registry.test/oss/snapshots/tenant-b/{project}@sha256:{}",
                "e".repeat(64)
            ),
            "another tenant's snapshot",
        ),
        (
            format!("registry.test/oss/snapshots/tenant-a/{project}:latest"),
            "tag",
        ),
    ] {
        assert!(
            verify_sandbox(&tenant, &thread, &sandbox(&image, template)).is_err(),
            "{why}"
        );
    }
    for (owner, why) in [
        (
            target("team-workspace", Some(project)),
            "workspace owners keep exact provenance",
        ),
        (target("thread-minion", None), "no project"),
    ] {
        assert!(
            verify_sandbox(&tenant, &owner, &sandbox(&own_snapshot, template)).is_err(),
            "{why}"
        );
    }
    for (name, why) in [
        (None, "provenance is required"),
        (Some("snap-0123456789abcd"), "another project's template"),
        (Some("sv-0123456789abcd"), "a snapshot candidate"),
    ] {
        assert!(
            verify_sandbox(&tenant, &thread, &sandbox(&own_snapshot, name)).is_err(),
            "{why}"
        );
    }
}

thread_local! {
    static CAPTURED: std::cell::RefCell<Option<Vec<u8>>> = const { std::cell::RefCell::new(None) };
}

/// Load the tenant source and return what it logged.
fn load_logged(source: &TenantSource) -> (anyhow::Result<Config>, String) {
    // One process-wide logger that writes only for a capturing thread. A scoped logger
    // races other tests that reach the same warning with none: one of them can cache
    // the callsite as uninterested after this test rebuilt it, and the warning is lost.
    static LOGGER: std::sync::Once = std::sync::Once::new();
    LOGGER.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_writer(|| LogWriter)
                .with_ansi(false)
                .finish(),
        )
        .expect("test logger");
    });
    tracing::callsite::rebuild_interest_cache();
    CAPTURED.with(|captured| *captured.borrow_mut() = Some(Vec::new()));
    let result = source.load();
    let logs = CAPTURED.with(|captured| captured.borrow_mut().take().unwrap_or_default());
    (result, String::from_utf8(logs).expect("UTF-8 log"))
}
struct LogWriter;
impl std::io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        CAPTURED.with(|captured| {
            if let Some(logs) = captured.borrow_mut().as_mut() {
                logs.extend_from_slice(bytes);
            }
        });
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_thread_warning_follows_whether_thread_previews_can_run() {
    let mut source = TenantSource::new("https://tenant-a.tryhamster.dev");
    source.env.remove("SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS");
    let (config, logs) = load_logged(&source);
    assert!(
        !config
            .expect("no owner")
            .tenants
            .values()
            .any(|t| t.runs_threads())
    );
    assert!(logs.contains("thread previews will be refused"), "{logs}");
    source.env.insert(
        "SANDBOX_PREVIEW_SNAPSHOT_REGISTRY",
        "registry.example/team/snapshots".into(),
    );
    let (config, logs) = load_logged(&source);
    assert!(
        config
            .expect("registry")
            .tenants
            .values()
            .all(|t| t.runs_threads())
    );
    assert!(
        !logs.contains("thread previews will be refused"),
        "a snapshot registry lets threads run: {logs}"
    );
}
