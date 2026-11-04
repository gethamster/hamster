use super::*;
#[path = "offset_tests.rs"]
mod offset_tests;
#[test]
fn parser_retains_explicit_install_options() {
    for (version, tag) in [
        ("0.1.2", "v0.1.2"),
        ("v0.1.2", "v0.1.2"),
        ("latest", "latest"),
    ] {
        let (_, selected) = parse(&["install", "--version", version].map(String::from)).unwrap();
        assert!(matches!(selected.source, ReleaseSource::Github(ref value) if value == tag));
    }
    let (_, options) = parse(
        &[
            "install",
            "--scope",
            "standalone",
            "--port-offset",
            "1000",
            "--release-dir",
            "/tmp/release",
        ]
        .map(String::from),
    )
    .unwrap();
    assert_eq!(options.scope, "standalone");
    assert_eq!(options.port_offset, 1000);
    assert!(matches!(options.source, ReleaseSource::Directory(_)));
}
#[test]
fn docker_install_is_refused_and_an_existing_one_stays_on_its_release() {
    use std::os::unix::fs::PermissionsExt;
    let refused = run(&["install".into(), "docker".into()]).unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("Docker installation is no longer available"),
        "{refused:#}"
    );
    let state = tempfile::tempdir().unwrap();
    let receipt =
        json!({"schemaVersion":1,"scope":"local","ready":true,"portOffset":0,"profile":"docker"});
    fs::write(
        state.path().join("installation-profile.json"),
        json!({"schemaVersion":1,"profile":"docker"}).to_string(),
    )
    .unwrap();
    fs::write(state.path().join("installation.json"), receipt.to_string()).unwrap();
    fs::set_permissions(
        state.path().join("installation.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fs::set_permissions(
        state.path().join("installation-profile.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let before = fs::read(state.path().join("installation.json")).unwrap();
    let state_dir = state.path().display().to_string();
    let again = run(&["install".into(), "--state-dir".into(), state_dir.clone()]).unwrap_err();
    assert!(again.to_string().contains(DOCKER_RETIRED), "{again:#}");
    assert_eq!(
        fs::read(state.path().join("installation.json")).unwrap(),
        before
    );
    fs::create_dir(state.path().join("data")).unwrap();
    let report = reconcile(&[
        "--scope".into(),
        "local".into(),
        "--state-dir".into(),
        state_dir,
    ])
    .unwrap();
    assert_eq!(report["status"], "frozen");
    assert_eq!(report["updated"], false);
    assert_eq!(report["message"], DOCKER_RETIRED);
    let status: Value = serde_json::from_slice(
        &fs::read(state.path().join("data/system-update/status.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(status["phase"], "frozen");
    assert_eq!(status["error"], DOCKER_RETIRED);
    assert_eq!(
        fs::read(state.path().join("installation.json")).unwrap(),
        before
    );
}

#[test]
fn rejects_unknown_options_and_invalid_scope() {
    assert!(parse(&["install", "--unknown", "x"].map(String::from)).is_err());
    assert!(parse(&["install", "--scope", "../other"].map(String::from)).is_err());
}

#[test]
fn track_selection_is_explicit_and_does_not_combine_with_version_override() {
    let (_, options) = parse(&["install", "--track", "early-release"].map(String::from)).unwrap();
    assert_eq!(
        options.track,
        Some(crate::release_tracks::Track::EarlyRelease)
    );
    for args in [
        vec!["install", "--track", "stable"],
        vec![
            "install",
            "--track",
            "early-release",
            "--track",
            "general-release",
        ],
        vec!["install", "--track", "early-release", "--version", "v1.2.0"],
        vec!["start", "--track", "early-release"],
    ] {
        assert!(parse(&args.into_iter().map(String::from).collect::<Vec<_>>()).is_err());
    }
}
#[test]
fn rejects_archive_links() {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_link_name("/etc/passwd").unwrap();
    header.set_cksum();
    builder
        .append_data(&mut header, "link", std::io::empty())
        .unwrap();
    let bytes = builder.into_inner().unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(archive::extract_tar(bytes.as_slice(), dir.path()).is_err());
    assert!(!dir.path().join("link").exists());
}
#[test]
fn checksum_rejects_same_length_corruption() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("asset");
    fs::write(&path, b"good").unwrap();
    let metadata = json!({"bytes":4,"sha256":format!("{:x}",Sha256::digest(b"good"))});
    archive::verify(&path, &metadata).unwrap();
    fs::write(&path, b"evil").unwrap();
    assert!(archive::verify(&path, &metadata).is_err());
}
fn manifest() -> Value {
    let digest = "a".repeat(64);
    let id = format!("sha256:{digest}");
    json!({"schemaVersion":1,"repository":"gethamster/system","platform":"aarch64-apple-darwin","version":"0.1.1",
 "applications":{"agent":{"local":{"asset":"native.tar.gz"}}},
 "images":{"shared/sandbox/native-base":{"imageId":id,"runtimeAlias":"adam-sandbox-base:latest","sourceCommit":"a642f5ee561619ab6c04a79c8e020bdaffb02eb6"},"local/core/registry":{"imageId":id},"local/workspace/postgres":{"imageId":id},"standalone/core/registry":{"imageId":format!("sha256:{}","b".repeat(64))}},
 "imageArchives":[{"asset":"runtime.tar.gz","imageIds":[id]}],
 "assets":{"studio-0.1.1-aarch64-apple-darwin.tar.gz":{"bytes":0,"sha256":digest},"system-0.1.1-resources.tar.gz":{"bytes":0,"sha256":digest},"native.tar.gz":{"bytes":0,"sha256":digest},"runtime.tar.gz":{"bytes":0,"sha256":digest}}})
}
#[test]
fn selects_only_scope_assets_and_deduplicates_images() {
    let assets = release::selected_assets(&manifest(), "local").unwrap();
    assert_eq!(assets.len(), 4);
    assert!(assets.contains_key("runtime.tar.gz"));
    let mut optional = manifest();
    optional["compositionProfile"] = json!("host-docker");
    optional["images"]["local/core/postgres"] =
        optional["images"]["local/workspace/postgres"].clone();
    let mongo = format!("sha256:{}", "c".repeat(64));
    optional["images"]["shared/signals/mongo"] = json!({"imageId":mongo});
    optional["imageArchives"]
        .as_array_mut()
        .unwrap()
        .push(json!({"asset":"mongo.tar.gz","imageIds":[mongo]}));
    optional["assets"]["mongo.tar.gz"] = json!({"bytes":0,"sha256":"c".repeat(64)});
    let original = optional.clone();
    assert!(
        !release::selected_assets_for_features(&optional, "local", false)
            .unwrap()
            .contains_key("mongo.tar.gz")
    );
    assert!(
        release::selected_assets_for_features(&optional, "local", true)
            .unwrap()
            .contains_key("mongo.tar.gz")
    );
    assert_eq!(
        release::required_images_for_features(&optional, "local", true).unwrap()["mongo"],
        mongo
    );
    assert_eq!(optional, original);
    optional["compositionProfile"] = json!("legacy");
    assert!(
        !release::selected_assets_for_features(&optional, "local", true)
            .unwrap()
            .contains_key("mongo.tar.gz")
    );
    optional["compositionProfile"] = json!("host-docker");
    optional["imageArchives"].as_array_mut().unwrap().pop();
    assert!(release::selected_assets_for_features(&optional, "local", true).is_err());
    assert!(release::selected_assets_for_features(&optional, "local", false).is_ok());
    optional["images"]
        .as_object_mut()
        .unwrap()
        .remove("shared/signals/mongo");
    assert!(release::required_images_for_features(&optional, "local", true).is_err());
    let state = tempfile::tempdir().unwrap();
    let config = state.path().join("input.json");
    let options = InstallOptions {
        track: None,
        scope: "local".into(),
        state: state.path().into(),
        source: ReleaseSource::Directory(state.path().into()),
        port_offset: 0,
        config: Some(config.clone()),
    };
    for (value, expected) in [(json!("0"), false), (json!("1"), true)] {
        archive::private_write(
            &config,
            &serde_json::to_vec(&json!({"SYSTEM_CLICKSTACK_ENABLED":value})).unwrap(),
        )
        .unwrap();
        assert_eq!(
            release::clickstack_requested(&options, &optional).unwrap(),
            expected
        );
    }
    for value in [json!(true), json!("yes"), json!(""), json!(1)] {
        archive::private_write(
            &config,
            &serde_json::to_vec(&json!({"SYSTEM_CLICKSTACK_ENABLED":value})).unwrap(),
        )
        .unwrap();
        assert!(release::clickstack_requested(&options, &optional).is_err());
    }
    archive::private_write(&config, b"{}").unwrap();
    assert!(!release::clickstack_requested(&options, &optional).unwrap());
    archive::private_write(
        &state.path().join("images.json"),
        br#"{"features":{"clickstack":true}}"#,
    )
    .unwrap();
    assert!(release::clickstack_requested(&options, &optional).unwrap());
    archive::private_write(&config, br#"{"SYSTEM_CLICKSTACK_ENABLED":"0"}"#).unwrap();
    assert!(!release::clickstack_requested(&options, &optional).unwrap());
}
#[test]
fn rejects_image_with_no_portable_archive() {
    let mut manifest = manifest();
    manifest["imageArchives"] = json!([]);
    assert!(release::selected_assets(&manifest, "local").is_err());
}
#[test]
fn rejects_distribution_asset_path_escape() {
    let mut manifest = manifest();
    manifest["applications"]["agent"]["local"]["asset"] = json!("../native.tar.gz");
    assert!(release::selected_assets(&manifest, "local").is_err());
}
#[test]
fn archive_extracts_regular_files_and_modes() {
    use std::os::unix::fs::PermissionsExt;
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, "bin/tool", b"data".as_slice())
        .unwrap();
    let bytes = builder.into_inner().unwrap();
    let dir = tempfile::tempdir().unwrap();
    archive::extract_tar(bytes.as_slice(), dir.path()).unwrap();
    assert_eq!(fs::read(dir.path().join("bin/tool")).unwrap(), b"data");
    assert_eq!(
        fs::metadata(dir.path().join("bin/tool"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}
#[test]
fn offline_assets_remain_at_source_after_cache() {
    use sha2::{Digest, Sha256};
    let source = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let asset = "offline.tar.gz";
    fs::write(source.path().join(asset), b"distribution bytes").unwrap();
    let manifest = json!({"assets":{asset:{"bytes":18,"sha256":format!("{:x}",Sha256::digest(b"distribution bytes"))}}});
    release::cache_asset(
        &ReleaseSource::Directory(source.path().into()),
        asset,
        &manifest,
        cache.path(),
        cache.path(),
    )
    .unwrap();
    assert_eq!(
        fs::read(source.path().join(asset)).unwrap(),
        b"distribution bytes"
    );
    assert_eq!(
        fs::read(cache.path().join(asset)).unwrap(),
        b"distribution bytes"
    );
}
#[test]
fn cache_symlink_cannot_overwrite_external_state() {
    let source = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let outside = target.path().join("missing-file");
    std::os::unix::fs::symlink(&outside, cache.path().join("asset.tar.gz")).unwrap();
    let result = release::cache_asset(
        &ReleaseSource::Directory(source.path().into()),
        "asset.tar.gz",
        &json!({}),
        cache.path(),
        cache.path(),
    );
    assert!(result.is_err());
    assert!(!outside.exists());
}
#[test]
fn fresh_offset_updates_each_url_and_release_port_once() {
    let templates: Value =
        serde_json::from_str(include_str!("../bootstrap/init/local.json")).unwrap();
    let release = templates["config/release.json"]["content"]
        .as_str()
        .unwrap();
    let original: Value = serde_json::from_str(release).unwrap();
    for offset in [1, 1000] {
        let updated: Value =
            serde_json::from_str(&release::offset_text(release, "local", offset).unwrap()).unwrap();
        for (old, new) in original["projects"]
            .as_array()
            .unwrap()
            .iter()
            .zip(updated["projects"].as_array().unwrap())
        {
            for field in ["port", "preview_port"] {
                assert_eq!(
                    new["docker_compose"][field].as_u64().unwrap(),
                    old["docker_compose"][field].as_u64().unwrap() + u64::from(offset)
                );
            }
            let port = new["docker_compose"]["preview_port"].as_u64().unwrap();
            assert_eq!(
                new["docker_compose"]["preview_url"],
                format!("http://127.0.0.1:{port}")
            );
            assert_eq!(new["docker_compose"]["container_port"], 8080);
        }
        let env = release::offset_text(
            "ORIGIN='http://local.localhost:17400'\nURL='http://localhost:17401'\n",
            "local",
            offset,
        )
        .unwrap();
        assert!(env.contains(&format!("local.localhost:{}", 17400 + offset)));
        assert!(env.contains(&format!("localhost:{}", 17401 + offset)));
    }
}
#[test]
fn explicit_borrowed_token_enrollment_discards_refresh_material() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let expiry = chrono::Utc::now().timestamp() + 3600;
    let token = format!(
        "header.{}.signature",
        URL_SAFE_NO_PAD.encode(json!({"exp":expiry}).to_string())
    );
    let input = json!({"tokens":{"access_token":token,"account_id":"qualified-account","refresh_token":"never-copy-refresh","id_token":"never-copy-id"}});
    let credential = accounts::credential(&input).unwrap();
    assert_eq!(credential["kind"], "codex_access_token");
    assert_eq!(credential["secret"], token);
    assert_eq!(credential["expires_at"], expiry);
    assert_eq!(
        credential["metadata"],
        json!({"account_id":"qualified-account"})
    );
    assert!(!credential.to_string().contains("never-copy"));
}
#[test]
fn extracts_git_archive_with_global_commit_metadata() {
    let repository = tempfile::tempdir().unwrap();
    fs::write(repository.path().join("README.md"), "qualified source\n").unwrap();
    for arguments in [
        vec!["init", "-b", "main"],
        vec!["add", "README.md"],
        vec![
            "-c",
            "user.name=Archive test",
            "-c",
            "user.email=archive@system.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-m",
            "fixture",
        ],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repository.path())
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repository.path())
        .args(["archive", "--format=tar", "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout[156], b'g');
    let installed = tempfile::tempdir().unwrap();
    archive::extract_tar(output.stdout.as_slice(), installed.path()).unwrap();
    assert_eq!(
        fs::read_to_string(installed.path().join("README.md")).unwrap(),
        "qualified source\n"
    );
    assert!(!installed.path().join("pax_global_header").exists());
}

#[test]
fn required_images_include_the_verified_native_sandbox_dependency() {
    let selected = release::required_images(&manifest(), "local").unwrap();
    assert_eq!(
        selected.get("native-sandbox"),
        Some(&format!("sha256:{}", "a".repeat(64)))
    );
}
#[test]
fn rejects_unrecognized_native_sandbox_alias_or_source_identity() {
    let mut fixture = manifest();
    fixture["images"]["shared/sandbox/native-base"]["runtimeAlias"] = json!("arbitrary:latest");
    assert!(release::required_images(&fixture, "local").is_err());
    fixture["images"]["shared/sandbox/native-base"]["runtimeAlias"] =
        json!("adam-sandbox-base:latest");
    fixture["images"]["shared/sandbox/native-base"]["sourceCommit"] = json!("unverified");
    assert!(release::required_images(&fixture, "local").is_err());
}

#[test]
fn native_dependencies_do_not_replace_required_core_images() {
    let mut fixture = manifest();
    fixture["images"]
        .as_object_mut()
        .unwrap()
        .remove("local/core/registry");
    assert!(release::required_images(&fixture, "local").is_err());
}

#[test]
fn canonical_execution_grants_preserve_existing_project_identity_on_retry() {
    let projects = vec![
        ("calculator".into(), "existing-id".into()),
        ("notes".into(), "new-id".into()),
    ];
    let mut operations = Vec::new();
    provision::register_projects_with("local", &projects, |method, payload| {
        operations.push((method.to_owned(), payload.clone()));
        Ok(if method == "project_list" {
            json!([{"id":"existing-id","slug":"calculator","tenant_id":"local"}])
        } else {
            json!({})
        })
    })
    .unwrap();
    assert_eq!(
        operations
            .iter()
            .filter(|(method, _)| method == "project_create")
            .count(),
        1
    );
    let grants = operations
        .iter()
        .filter(|(method, _)| method == "project_runtime_grant")
        .map(|(_, payload)| payload.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        grants,
        vec![
            json!({"project":"existing-id","runtime":"local"}),
            json!({"project":"new-id","runtime":"local"})
        ]
    );
    let create = operations
        .iter()
        .position(|(method, _)| method == "project_create")
        .unwrap();
    assert_eq!(operations[create + 1].0, "project_runtime_grant");
}

#[test]
fn network_reconciliation_changes_only_the_prior_generated_profile() {
    let configured =
        "[providers.codex]\nkind = \"codex\"\nnetwork = true\naccount = \"owned-account\"\n";
    let prior = configured.replace("network = true\n", "");
    assert_eq!(
        accounts::configuration_update(Some(&prior), configured),
        Some(configured)
    );
    assert_eq!(
        accounts::configuration_update(Some(prior.trim_end()), configured),
        Some(configured)
    );
    assert_eq!(
        accounts::configuration_update(None, configured),
        Some(configured)
    );
    assert_eq!(
        accounts::configuration_update(Some(configured), configured),
        None
    );
    let custom = prior + "# operator customization\n";
    assert_eq!(
        accounts::configuration_update(Some(&custom), configured),
        None
    );
    let restricted = configured.replace("network = true", "network = false");
    assert_eq!(
        accounts::configuration_update(Some(&restricted), configured),
        None
    );
}

#[test]
fn coding_model_is_independent_and_reconciles_only_our_previous_profile() {
    assert_eq!(accounts::coding_model(None).unwrap(), "gpt-5.6-sol");
    assert_eq!(
        accounts::coding_model(Some("gpt-6-astra")).unwrap(),
        "gpt-6-astra"
    );
    for invalid in [
        "",
        "*",
        "latest
secret",
        "../model",
        "model with spaces",
    ] {
        assert!(accounts::coding_model(Some(invalid)).is_err());
    }
    let old = accounts::project_configuration("owned-account", "login", "gpt-6.1-sol");
    let new = accounts::project_configuration("owned-account", "login", "gpt-5.6-sol");
    assert_eq!(
        accounts::configuration_update_from(Some(&old), &new, &old),
        Some(new.as_str())
    );
    assert_eq!(
        accounts::configuration_update_from(Some(&old.replace("network = true\n", "")), &new, &old),
        Some(new.as_str())
    );
    for custom in [
        old.clone() + "# operator customization\n",
        old.replace("gpt-6.1-sol", "gpt-6-astra"),
    ] {
        assert_eq!(
            accounts::configuration_update_from(Some(&custom), &new, &old),
            None
        );
    }
    assert_eq!(
        accounts::configuration_update_from(Some(&new), &new, &old),
        None
    );
}

#[test]
fn delivery_repository_identity_can_commit_and_preserves_custom_identity() {
    use std::process::Command;
    let directory = tempfile::tempdir().unwrap();
    let run = |arguments: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory.path())
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    run(&["init"]);
    let configure = || {
        assert!(
            Command::new("sh")
                .args(["-eu", "-c", provision::GIT_IDENTITY_SCRIPT, "--"])
                .arg(directory.path())
                .status()
                .unwrap()
                .success()
        );
    };
    configure();
    run(&["commit", "--allow-empty", "-m", "service merge identity"]);
    assert_eq!(run(&["config", "--local", "user.name"]), "System Delivery");
    assert_eq!(
        run(&["config", "--local", "user.email"]),
        "system-delivery@localhost"
    );
    run(&["config", "user.name", "Existing Author"]);
    run(&["config", "user.email", "existing@example.test"]);
    configure();
    assert_eq!(run(&["config", "--local", "user.name"]), "Existing Author");
    assert_eq!(
        run(&["config", "--local", "user.email"]),
        "existing@example.test"
    );
}

#[test]
fn checked_container_release_distinguishes_flag_and_track_changes() {
    let current = serde_json::json!({"track":"general-release","release_id":"r1",
        "manifest_digest":"a","feature_flags":{"studio.release-details":false},
        "component_versions":{"studio":"1"}});
    assert_eq!(available_release(&current, &current)["no_change"], true);
    for (name, value) in [
        ("manifest_digest", serde_json::json!("b")),
        (
            "feature_flags",
            serde_json::json!({"studio.release-details":true}),
        ),
        ("track", serde_json::json!("early-release")),
    ] {
        let mut next = current.clone();
        next[name] = value;
        let available = available_release(&current, &next);
        assert_eq!(available["no_change"], false, "{name}");
        assert_eq!(available["versions"], next["component_versions"]);
        assert_eq!(available["feature_flags"], next["feature_flags"]);
    }
}
