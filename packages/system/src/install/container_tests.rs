use super::container::*;
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn api_profile_preserves_the_independent_discovery_owner_mount() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("chatgpt-access.json");
    let original = b"{\"synthetic_owner\":\"independent-discovery\"}\n";
    std::fs::write(&path, original).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    prepare_discovery_owner_mount(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let preserved = std::fs::metadata(&path).unwrap();
    assert_eq!(preserved.ino(), metadata.ino());
    assert_eq!(
        preserved.permissions().mode(),
        metadata.permissions().mode()
    );
    prepare_discovery_owner_mount(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    prepare_discovery_owner_mount(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o400
    );
}

#[test]
fn api_profile_creates_only_an_absent_inert_discovery_mount() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("chatgpt-access.json");
    prepare_discovery_owner_mount(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"{}\n");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn api_profile_rejects_unsafe_discovery_mounts_without_changing_them() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let state = tempfile::tempdir().unwrap();
    let target = state.path().join("target");
    let original = b"independent synthetic owner";
    std::fs::write(&target, original).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    let path = state.path().join("chatgpt-access.json");
    symlink(&target, &path).unwrap();
    assert!(prepare_discovery_owner_mount(&path).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), original);
    std::fs::remove_file(&path).unwrap();
    symlink(state.path().join("absent"), &path).unwrap();
    assert!(prepare_discovery_owner_mount(&path).is_err());
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(prepare_discovery_owner_mount(&path).is_err());
    std::fs::remove_dir(&path).unwrap();
    std::fs::hard_link(&target, &path).unwrap();
    assert!(prepare_discovery_owner_mount(&path).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), original);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, original).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(prepare_discovery_owner_mount(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let oversized = vec![b'x'; 64 * 1024 + 1];
    std::fs::write(&path, &oversized).unwrap();
    assert!(prepare_discovery_owner_mount(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), oversized);
}

#[test]
fn api_profile_container_configuration_preserves_discovery_credentials_and_provider() {
    use super::{InstallOptions, PreparedInstall, ReleaseSource, archive};
    use std::fs;
    let temporary = tempfile::tempdir().unwrap();
    let state = temporary.path().canonicalize().unwrap();
    for directory in ["apps", "config", "apps/native", "apps/observations"] {
        archive::private_directory(&state.join(directory)).unwrap();
    }
    for name in ["release", "signals"] {
        archive::private_write(&state.join(format!("config/{name}.env")), b"EXISTING=1\n").unwrap();
    }
    archive::private_write(&state.join("apps/postgres-env.json"), b"{}").unwrap();
    let owner = b"{\"synthetic_owner\":\"standalone-discovery\"}\n";
    let provider =
        b"ADAM_MODEL_PROVIDER='chatgpt'\nADAM_CHATGPT_ACCESS_FILE='/config/chatgpt-access.json'\n";
    archive::private_write(&state.join("apps/chatgpt-access.json"), owner).unwrap();
    archive::private_write(&state.join("config/discover-provider.env"), provider).unwrap();
    let prepared = PreparedInstall {
        options: InstallOptions {
            track: None,
            scope: "foundry".into(),
            state: state.clone(),
            source: ReleaseSource::Directory(state.clone()),
            port_offset: 0,
            config: None,
        },
        manifest: json!({"compositionProfile":"host-docker"}),
        release_root: state.clone(),
        studio_root: state.clone(),
        agent_root: state.clone(),
        resources_root: state.clone(),
    };
    let routes = json!({"org":{"runtimeUrl":"http://127.0.0.1:17510/","revision":"exact-revision","applicationId":"system-agent"}}).to_string();
    let studio = BTreeMap::from([
        (
            "DATABASE_URL".into(),
            "postgres://system:synthetic@127.0.0.1:5432/studio".into(),
        ),
        ("FOUNDRY_ORGANIZATION_EXECUTION_JSON".into(), routes.clone()),
        ("FOUNDRY_BOOTSTRAP_ORGANIZATION_ID".into(), "org".into()),
        (
            "FOUNDRY_ACCEPTANCE_KEY".into(),
            "synthetic-acceptance".into(),
        ),
        ("FOUNDRY_BACKEND_CREDENTIALS_JSON".into(), "{}".into()),
    ]);
    let native = BTreeMap::from([
        (
            "SYSTEM_AGENT_STATE_DIR".into(),
            state.join("apps/native").to_str().unwrap().into(),
        ),
        (
            "SYSTEM_OBSERVATION_SPOOL".into(),
            state.join("apps/observations").to_str().unwrap().into(),
        ),
        ("ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON".into(), routes),
        ("FOUNDRY_TUARA_API_KEY".into(), "synthetic-tuara-key".into()),
    ]);
    for _ in 0..2 {
        configure(&prepared, &studio, &native).unwrap();
        assert_eq!(
            fs::read(state.join("apps/chatgpt-access.json")).unwrap(),
            owner
        );
        assert_eq!(
            fs::read(state.join("config/discover-provider.env")).unwrap(),
            provider
        );
        let native_env = fs::read_to_string(state.join("config/native-agent.env")).unwrap();
        assert!(native_env.contains("FOUNDRY_TUARA_API_KEY=synthetic-tuara-key\n"));
        assert!(!native_env.contains("SYSTEM_AGENT_CHATGPT_ACCESS_FILE="));
    }
}

#[test]
fn horde_only_component_connection_does_not_expand_release_or_signals_authority() {
    let input = BTreeMap::from([
        ("FOUNDRY_BOOTSTRAP_ORGANIZATION_ID".into(), "org".into()),
        ("FOUNDRY_ACCEPTANCE_KEY".into(), "existing-acceptance".into()),
        ("FOUNDRY_RELEASES_URL".into(), "http://release:8082/".into()),
        ("FOUNDRY_BACKEND_CREDENTIALS_JSON".into(), json!({
            "legacy": {"organizationId":"org","tenantId":"foundry","releasesToken":"existing-release"},
            "discover": {"organizationId":"org","tenantId":"foundry","hordeToken":"private-horde-only","repo":"/private/discover"}
        }).to_string()),
    ]);
    let release = super::apps::release_environment(&input).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&release["RELEASES_FOUNDRY_PROJECTS_JSON"])
            .unwrap(),
        json!([["foundry", "legacy"]])
    );
    let signals = super::apps::signals_environment(&input).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&signals["RELEASES_RESOLUTION_PROJECTS_JSON"])
            .unwrap(),
        json!([{"tenant_id":"foundry","project_id":"legacy","base_url":"http://release:8082/","token":"existing-release"}])
    );
}

#[test]
fn container_routes_preserve_organization_revision_and_public_origins() {
    let route = json!({"org": {"runtimeUrl":"http://127.0.0.1:17416/", "revision":"source:abc", "tenantId":"org", "projectId":"system", "applicationId":"system-agent"}}).to_string();
    let input = BTreeMap::from([
        (
            "DATABASE_URL".into(),
            "postgres://system:opaque@127.0.0.1:17413/studio".into(),
        ),
        (
            "FOUNDRY_PUBLIC_ORIGIN".into(),
            "http://127.0.0.1:17410".into(),
        ),
        ("FOUNDRY_ORGANIZATION_EXECUTION_JSON".into(), route),
        ("FOUNDRY_ADAM_URL".into(), "http://127.0.0.1:17400/".into()),
        ("FOUNDRY_BOOTSTRAP_ORGANIZATION_ID".into(), "org".into()),
        ("FOUNDRY_ACCEPTANCE_KEY".into(), "unchanged-private-key".into()),
        ("FOUNDRY_BACKEND_CREDENTIALS_JSON".into(), json!({"existing-project":{"organizationId":"org","tenantId":"local","releasesToken":"unchanged-private-token"}}).to_string()),
        ("FOUNDRY_RELEASES_URL".into(), "http://127.0.0.1:17403/".into()),
    ]);
    let output = studio_environment(&input).unwrap();
    assert_eq!(
        output["DATABASE_URL"],
        "postgres://system:opaque@postgres:5432/studio"
    );
    assert_eq!(
        output["FOUNDRY_ADAM_URL"],
        "http://discover.system.svc.cluster.local:3000/"
    );
    assert_eq!(
        output["FOUNDRY_PUBLIC_ORIGIN"],
        input["FOUNDRY_PUBLIC_ORIGIN"]
    );
    let routes: serde_json::Value =
        serde_json::from_str(&output["FOUNDRY_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    assert_eq!(routes["org"]["runtimeUrl"], "http://127.0.0.1:17416/");
    assert_eq!(routes["org"]["revision"], "source:abc");
    assert_eq!(routes["org"]["tenantId"], "org");
    let release = super::apps::release_environment(&input).unwrap();
    assert_eq!(
        release["RELEASES_FOUNDRY_ACCEPTANCE_KEY"],
        input["FOUNDRY_ACCEPTANCE_KEY"]
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&release["RELEASES_FOUNDRY_PROJECTS_JSON"])
            .unwrap(),
        json!([["local", "existing-project"]])
    );
    let signals = super::apps::signals_environment(&output).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&signals["RELEASES_RESOLUTION_PROJECTS_JSON"])
            .unwrap(),
        json!([{"tenant_id":"local","project_id":"existing-project","base_url":"http://release.system.svc.cluster.local:8082/","token":"unchanged-private-token"}])
    );
    let mut foreign = input.clone();
    foreign.insert(
        "FOUNDRY_BACKEND_CREDENTIALS_JSON".into(),
        json!({"existing-project":{"organizationId":"other","tenantId":"local"}}).to_string(),
    );
    assert!(super::apps::release_environment(&foreign).is_err());
    assert!(super::apps::signals_environment(&foreign).is_err());
    assert_eq!(
        input["DATABASE_URL"],
        "postgres://system:opaque@127.0.0.1:17413/studio"
    );
}

#[test]
fn container_identity_routes_only_the_validated_backend_to_its_private_service() {
    let input = BTreeMap::from([
        (
            "DATABASE_URL".into(),
            "postgres://system:opaque@127.0.0.1:17413/studio".into(),
        ),
        (
            "STUDIO_ZITADEL_API_URL".into(),
            "http://localhost:17881".into(),
        ),
        ("STUDIO_OIDC_ISSUER".into(), "http://localhost:17881".into()),
        (
            "FOUNDRY_PUBLIC_ORIGIN".into(),
            "http://localhost:17410".into(),
        ),
    ]);
    let output = studio_environment(&input).unwrap();
    assert_eq!(
        output["STUDIO_ZITADEL_API_URL"],
        "http://identity.system.svc.cluster.local:8080"
    );
    assert_eq!(output["STUDIO_OIDC_ISSUER"], input["STUDIO_OIDC_ISSUER"]);
    assert_eq!(
        output["FOUNDRY_PUBLIC_ORIGIN"],
        input["FOUNDRY_PUBLIC_ORIGIN"]
    );
    assert_eq!(input["STUDIO_ZITADEL_API_URL"], "http://localhost:17881");
    let mut unsafe_input = input;
    unsafe_input.insert(
        "STUDIO_ZITADEL_API_URL".into(),
        "http://identity.example".into(),
    );
    assert!(studio_environment(&unsafe_input).is_err());
}

#[test]
fn raw_environment_preserves_json_and_rejects_line_injection() {
    let values = BTreeMap::from([
        ("TOKEN".into(), "a$'\"b".into()),
        ("JSON".into(), json!({"x":"$y"}).to_string()),
    ]);
    let text = raw_environment(&values).unwrap();
    assert!(text.contains("TOKEN=a$'\"b\n"));
    assert!(text.contains("JSON={\"x\":\"$y\"}\n"));
    assert!(raw_environment(&BTreeMap::from([("TOKEN".into(), "a\nOTHER=b".into())])).is_err());
    assert!(raw_environment(&BTreeMap::from([("BAD=KEY".into(), "x".into())])).is_err());
}

#[test]
fn host_release_uses_host_transport_without_changing_recipe_or_reapplying_offsets() {
    use super::{InstallOptions, PreparedInstall, ReleaseSource};
    use std::fs;
    let state = tempfile::tempdir().unwrap();
    fs::create_dir(state.path().join("config")).unwrap();
    let path = state.path().join("config/release.json");
    let original = json!({"projects":[{"project_id":"existing","allowed_image_prefix":"registry:5000/local/hello","required_checks":[["cargo","test"]],"docker_compose":{"daemon_url":"tcp://deploy-docker:2375","project_name":"local-hello","port":19720,"preview_port":19730,"preview_url":"http://127.0.0.1:19730","health_host":"deploy-docker","container_port":8080,"volume_name":"existing-data"}},{"project_id":"cloud","cloud_run":{"service":"existing"}}]});
    fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
    let mut p = PreparedInstall {
        options: InstallOptions {
            track: None,
            scope: "local".into(),
            state: state.path().into(),
            source: ReleaseSource::Directory(state.path().into()),
            port_offset: 2300,
            config: None,
        },
        manifest: json!({}),
        release_root: state.path().into(),
        studio_root: state.path().into(),
        agent_root: state.path().into(),
        resources_root: state.path().into(),
    };
    configure_release(&p).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
        original
    );
    p.manifest = json!({"compositionProfile":"host-docker"});
    configure_release(&p).unwrap();
    let mut expected = original.clone();
    let target = &mut expected["projects"][0]["docker_compose"];
    target["daemon_url"] = json!("unix:///var/run/docker.sock");
    target["registry_transport"] = json!("127.0.0.1:19750");
    target["health_host"] = json!("host.docker.internal");
    target["project_name"] = json!("local-hello-install-2300");
    let updated = fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&updated).unwrap(),
        expected
    );
    configure_release(&p).unwrap();
    assert_eq!(fs::read(&path).unwrap(), updated);
    p.options.port_offset = u16::MAX;
    assert!(configure_release(&p).is_err());
    assert_eq!(fs::read(&path).unwrap(), updated);
}

#[test]
fn container_status_reads_application_endpoints_without_starting_processes() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for path in ["/healthz", "/"] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&mut socket).read_line(&mut request).unwrap();
            assert_eq!(request, format!("GET {path} HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        }
    });
    let origin = format!("http://{address}");
    let result = status(&origin, &origin, "organization").unwrap();
    assert_eq!(result["managedBy"], "compose");
    assert_eq!(result["organizationId"], "organization");
    assert_eq!(result["ready"], true);
    server.join().unwrap();
    assert_eq!(
        status(&origin, &origin, "organization").unwrap()["ready"],
        false
    );
}

#[test]
fn local_studio_translates_only_the_setup_capability_path() {
    let input = BTreeMap::from([
        (
            "DATABASE_URL".into(),
            "postgres://system:opaque@127.0.0.1:17413/studio".into(),
        ),
        ("FOUNDRY_LOCAL_AUTH".into(), "true".into()),
        (
            "FOUNDRY_LOCAL_SETUP_TOKEN_FILE".into(),
            "/private/local/setup-token".into(),
        ),
    ]);
    let output = studio_environment(&input).unwrap();
    assert_eq!(
        output["FOUNDRY_LOCAL_SETUP_TOKEN_FILE"],
        "/run/studio-local-setup-token"
    );
    assert_eq!(
        input["FOUNDRY_LOCAL_SETUP_TOKEN_FILE"],
        "/private/local/setup-token"
    );
}
