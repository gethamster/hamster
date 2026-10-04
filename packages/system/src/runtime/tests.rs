use super::environment::{parse, scoped_environment};
use super::images::{Recipes, validate_image, validate_native};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn raw_values_preserve_spaces_quotes_dollars_and_empty_values() {
    let parsed = parse("KEY=  \"quoted $opaque\"  \nEMPTY=\n # comment\n", true).unwrap();
    assert_eq!(parsed["KEY"], "  \"quoted $opaque\"  ");
    assert_eq!(parsed["EMPTY"], "");
}
#[test]
fn legacy_quoted_values_are_literals_without_shell_evaluation() {
    let parsed = parse("MODE='loopback-compose'\nJSON='{\"token\":\"$opaque'\\''quote\"}'\nCODE=$(touch /never-execute)\n", false).unwrap();
    assert_eq!(parsed["MODE"], "loopback-compose");
    assert_eq!(parsed["JSON"], "{\"token\":\"$opaque'quote\"}");
    assert_eq!(parsed["CODE"], "$(touch /never-execute)");
    for text in [
        "BAD-KEY=x",
        "KEY='unfinished",
        "KEY='first' 'second'",
        "NOKEY",
    ] {
        assert!(parse(text, false).is_err());
    }
}
#[test]
fn child_environment_omits_ambient_secrets_and_keeps_owners_separate() {
    let files = tempfile::tempdir().unwrap();
    let adam = files.path().join("adam.env");
    let native = files.path().join("native.env");
    std::fs::write(&adam, "ADAM_DB='/data/adam.db'\n").unwrap();
    std::fs::write(&native, "ADAM_DB=/private/native.db\n").unwrap();
    let ambient = BTreeMap::from([
        ("PATH".into(), "/bin".into()),
        ("ADAM_DB".into(), "foreign".into()),
        ("SECRET".into(), "do-not-forward".into()),
    ]);
    let a = scoped_environment(&[format!("shell:{}", adam.display())], &ambient).unwrap();
    let b = scoped_environment(
        &[
            format!("raw:{}", native.display()),
            "set:DOCKER_HOST=unix:///var/run/docker.sock".into(),
        ],
        &ambient,
    )
    .unwrap();
    assert_eq!(a["ADAM_DB"], "/data/adam.db");
    assert_eq!(b["ADAM_DB"], "/private/native.db");
    assert_eq!(b["DOCKER_HOST"], "unix:///var/run/docker.sock");
    assert!(!a.contains_key("SECRET"));
    assert!(!b.contains_key("SECRET"));
}
#[test]
fn build_inputs_require_exact_image_and_linux_arm64_platform() {
    let id = format!("sha256:{}", "a".repeat(64));
    let valid = json!({"Id":id,"Architecture":"arm64","Os":"linux"});
    validate_image(&id, &valid).unwrap();
    for value in [
        json!({"Id":id,"Architecture":"amd64","Os":"linux"}),
        json!({"Id":"different","Architecture":"arm64","Os":"linux"}),
    ] {
        assert!(validate_image(&id, &value).is_err());
    }
    assert!(validate_image("sha256:short", &valid).is_err());
}
#[test]
fn native_build_gate_rejects_mac_dirty_or_other_source_identity() {
    let commit = "a".repeat(40);
    let native = json!({"platform":{"os":"Linux","architecture":"aarch64"},"source":{"gitCommit":commit,"dirty":false},"artifacts":{"nativeDeploymentId":format!("build:{}","a".repeat(32))}});
    validate_native(&native, &commit).unwrap();
    for (path, value) in [
        ("/platform/os", json!("Darwin")),
        ("/source/dirty", json!(true)),
        ("/source/gitCommit", json!("b".repeat(40))),
    ] {
        let mut invalid = native.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(validate_native(&invalid, &commit).is_err());
    }
}
#[test]
fn discovery_recipe_requires_upstream_adam_runs_and_current_system_helper() {
    let recipes = Recipes::all();
    assert_eq!(recipes.len(), 6);
    let discovery = recipes
        .iter()
        .find(|recipe| recipe.name == "discover")
        .unwrap();
    assert_eq!(
        discovery.dependencies,
        &[
            ("DISCOVERY_IMAGE", "discover"),
            ("RUNS_IMAGE", "discover-runs")
        ]
    );
    assert!(discovery.native_package);
}

#[test]
fn legacy_double_quotes_preserve_nonquote_backslash_sequences() {
    let parsed = parse(r#"KEY="a\nb\q\$c""#, false).unwrap();
    assert_eq!(parsed["KEY"], r"a\nb\q\$c");
    assert_eq!(parse(r#"KEY="a\\b\"c""#, false).unwrap()["KEY"], "a\\b\"c");
}

struct BuildBackend {
    calls: std::cell::RefCell<Vec<(String, Vec<String>)>>,
    fault: &'static str,
}
impl super::build::Backend for BuildBackend {
    fn call(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
        _stream: bool,
    ) -> anyhow::Result<String> {
        let args: Vec<_> = args
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        self.calls.borrow_mut().push((program.into(), args.clone()));
        match program {
            "git" if args.iter().any(|argument| argument == "rev-parse") => Ok("a".repeat(40)),
            "git" => Ok(if self.fault == "dirty" {
                " M source".into()
            } else {
                String::new()
            }),
            "python3" if self.fault == "package-verification" => {
                anyhow::bail!("package verification failed")
            }
            "docker" if args.get(1).is_some_and(|arg| arg == "inspect") => {
                let identity = args[2].clone();
                let built = identity.starts_with("system-host-candidate:");
                let altered =
                    self.fault == "tag-recheck" && identity.starts_with("system-build-input:");
                let id = if built {
                    format!("sha256:{}", "c".repeat(64))
                } else if altered {
                    format!("sha256:{}", "b".repeat(64))
                } else {
                    format!("sha256:{}", "a".repeat(64))
                };
                Ok(json!([{"Id":id,"Architecture":if self.fault=="platform"{"amd64"}else{"arm64"},"Os":"linux"}]).to_string())
            }
            "docker" if args[0] == "build" && self.fault == "build" => {
                anyhow::bail!("build failed")
            }
            _ => Ok(String::new()),
        }
    }
}
fn build_fixture() -> (tempfile::TempDir, Vec<String>) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repository");
    let package = fixture.path().join("native");
    std::fs::create_dir_all(&package).unwrap();
    for recipe in Recipes::all() {
        let path = root.join(recipe.path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "qualified recipe").unwrap();
    }
    let manifest = json!({"platform":{"os":"Linux","architecture":"aarch64"},"source":{"gitCommit":"a".repeat(40),"dirty":false},"artifacts":{"nativeDeploymentId":format!("build:{}","a".repeat(32))}});
    std::fs::write(package.join("manifest.json"), manifest.to_string()).unwrap();
    let inputs: BTreeMap<_, _> = Recipes::all()
        .iter()
        .flat_map(|recipe| recipe.dependencies.iter())
        .map(|(_, name)| {
            (
                *name,
                json!({"imageId":format!("sha256:{}","a".repeat(64))}),
            )
        })
        .collect();
    let input = fixture.path().join("inputs.json");
    std::fs::write(&input, serde_json::to_vec(&inputs).unwrap()).unwrap();
    let output = fixture.path().join("candidate.json");
    let args = vec![
        "--repository".into(),
        root.to_str().unwrap().into(),
        "--inputs".into(),
        input.to_str().unwrap().into(),
        "--native-package".into(),
        package.to_str().unwrap().into(),
        "--output".into(),
        output.to_str().unwrap().into(),
    ];
    (fixture, args)
}
#[test]
fn candidate_pipeline_verifies_inputs_tags_native_and_actual_built_images() {
    let (_fixture, args) = build_fixture();
    let backend = BuildBackend {
        calls: Default::default(),
        fault: "",
    };
    let result = super::build::candidate_with(&args, &backend).unwrap();
    assert_eq!(result["images"].as_object().unwrap().len(), 6);
    assert_eq!(
        result["images"]["discover"]["imageId"],
        format!("sha256:{}", "c".repeat(64))
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&args[7]).unwrap()).unwrap(),
        result
    );
    let calls = backend.calls.borrow();
    assert!(
        calls
            .iter()
            .any(|(program, args)| program == "python3"
                && args.contains(&"--manifest-sha256".into()))
    );
    let builds: Vec<_> = calls
        .iter()
        .filter(|(program, args)| program == "docker" && args[0] == "build")
        .collect();
    assert_eq!(builds.len(), 6);
    assert!(
        builds[0]
            .1
            .iter()
            .any(|argument| argument.starts_with("native_package="))
    );
    assert!(
        builds[0]
            .1
            .iter()
            .any(|argument| argument.starts_with("SYSTEM_SOURCE_COMMIT="))
    );
    let studio = &builds.last().unwrap().1;
    assert!(studio.last().unwrap().ends_with("apps/studio"));
    assert!(
        calls
            .iter()
            .filter(|(program, args)| program == "docker"
                && args.get(1).is_some_and(|arg| arg == "tag"))
            .count()
            >= 8
    );
}
#[test]
fn candidate_failures_stop_before_writing_output_and_bad_gates_do_not_build() {
    for fault in [
        "dirty",
        "package-verification",
        "platform",
        "tag-recheck",
        "build",
    ] {
        let (_fixture, args) = build_fixture();
        let backend = BuildBackend {
            calls: Default::default(),
            fault,
        };
        assert!(
            super::build::candidate_with(&args, &backend).is_err(),
            "accepted {fault}"
        );
        assert!(!std::path::Path::new(&args[7]).exists());
        if fault != "build" {
            assert!(
                !backend
                    .calls
                    .borrow()
                    .iter()
                    .any(|(program, args)| program == "docker" && args[0] == "build")
            );
        }
    }
}
#[test]
fn candidate_preflight_rejects_existing_output_checkout_output_and_missing_dependencies() {
    let (_fixture, mut args) = build_fixture();
    let backend = BuildBackend {
        calls: Default::default(),
        fault: "",
    };
    std::fs::write(&args[7], "existing identity").unwrap();
    assert!(super::build::candidate_with(&args, &backend).is_err());
    assert!(backend.calls.borrow().is_empty());
    std::fs::remove_file(&args[7]).unwrap();
    args[7] = std::path::Path::new(&args[1])
        .join("candidate.json")
        .to_str()
        .unwrap()
        .into();
    assert!(super::build::candidate_with(&args, &backend).is_err());
    assert!(backend.calls.borrow().is_empty());
    let (_fixture, args) = build_fixture();
    std::fs::write(&args[3], "{}").unwrap();
    assert!(super::build::candidate_with(&args, &backend).is_err());
    assert!(
        !backend
            .calls
            .borrow()
            .iter()
            .any(|(program, _)| program == "docker")
    );
}

#[test]
fn legacy_comments_start_after_closed_quotes_without_whitespace() {
    let values=parse("KEY='value'#comment\nHASH='value#literal'#comment\nESCAPED='value'\\#literal\nUNQUOTED=value#literal\n",false).unwrap();
    assert_eq!(values["KEY"], "value");
    assert_eq!(values["HASH"], "value#literal");
    assert_eq!(values["ESCAPED"], "value#literal");
    assert_eq!(values["UNQUOTED"], "value#literal");
}

#[test]
fn native_package_verification_binds_manifest_hash_and_validator_success() {
    use sha2::{Digest, Sha256};
    let (fixture, args) = build_fixture();
    let package = std::path::Path::new(&args[5]);
    let bytes = std::fs::read(package.join("manifest.json")).unwrap();
    let digest = format!("{:x}", Sha256::digest(bytes));
    // Only the existing packaging-verifier boundary is substituted in this test.
    let verifier = fixture.path().join("test-packaging-verifier.py");
    std::fs::write(&verifier, "import sys\nsys.exit(0)\n").unwrap();
    let native =
        super::images::verify_package(package, &digest, &"a".repeat(40), &verifier).unwrap();
    assert_eq!(native["platform"]["os"], "Linux");
    assert!(super::images::verify_package(package, "short", &"a".repeat(40), &verifier).is_err());
    assert!(
        super::images::verify_package(package, &"b".repeat(64), &"a".repeat(40), &verifier)
            .is_err()
    );
    assert!(super::images::verify_package(package, &digest, &"b".repeat(40), &verifier).is_err());
    std::fs::write(&verifier, "import sys\nsys.exit(9)\n").unwrap();
    assert!(super::images::verify_package(package, &digest, &"a".repeat(40), &verifier).is_err());
    let command = vec![
        "verify-native".into(),
        "--package".into(),
        args[5].clone(),
        "--manifest-sha256".into(),
        digest,
        "--source-commit".into(),
        "a".repeat(40),
    ];
    // The actual verifier rejects this deliberately incomplete native fixture.
    assert!(super::run(&command).is_err());
}
#[test]
fn local_command_boundary_captures_output_and_rejects_failed_processes() {
    use std::ffi::OsStr;
    assert_eq!(
        super::build::command(
            "sh",
            &[OsStr::new("-c"), OsStr::new("printf 'qualified output'")],
            false
        )
        .unwrap(),
        "qualified output"
    );
    assert!(super::build::command("sh", &[OsStr::new("-c"), OsStr::new("exit 7")], false).is_err());
    super::build::command("sh", &[OsStr::new("-c"), OsStr::new("exit 0")], true).unwrap();
    assert!(super::build::command("sh", &[OsStr::new("-c"), OsStr::new("exit 7")], true).is_err());
}
#[test]
fn runtime_dispatch_and_options_fail_before_external_effects_for_invalid_requests() {
    assert!(super::run(&[]).is_err());
    assert!(super::run(&["unknown".into()]).is_err());
    assert!(super::run(&["build-images".into()]).is_err());
    assert!(super::run(&["verify-native".into()]).is_err());
    assert!(super::run(&["exec".into()]).is_err());
    assert!(super::run(&["exec".into(), "--".into()]).is_err());
    assert!(
        super::run(&[
            "exec".into(),
            "--".into(),
            "/definitely-missing-system-runtime-command".into()
        ])
        .is_err()
    );
    for args in [
        vec!["--key".into()],
        vec!["--foreign".into(), "value".into()],
        vec!["--key".into(), "one".into(), "--key".into(), "two".into()],
        vec!["--key".into(), "".into()],
    ] {
        assert!(super::options(&args, &["--key"]).is_err());
    }
    let ambient = BTreeMap::new();
    for source in [
        "foreign:config",
        "set:INVALID-KEY=value",
        "set:MISSING_SEPARATOR",
        "missing-separator",
    ] {
        assert!(scoped_environment(&[source.into()], &ambient).is_err());
    }
}
