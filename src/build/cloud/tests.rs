use super::*;
use serde_json::json;
#[test]
fn reviewed_profiles_and_revisions_are_fixed() {
    assert!(Profile::get("adam", Some("main")).is_err());
    assert!(Profile::get("signals", Some(&"a".repeat(40))).is_err());
    let profile = Profile::get("signals", None).unwrap();
    assert_eq!(profile.images[0].1, "signals:0.1.4");
    assert!(Profile::get("unknown", None).is_err());
}
#[test]
fn incident_release_has_its_own_approved_profile_without_changing_legacy_receipts() {
    let profile = Profile::get("signals-0.1.5", None).unwrap();
    assert_eq!(
        profile.revision,
        Some("746992c822b6f252ae51866de89ad66f0e6eb709")
    );
    assert_eq!(profile.images[0].1, "signals:0.1.5");
    assert!(Profile::get("signals-0.1.5", Some(&"a".repeat(40))).is_err());
    assert_eq!(
        Profile::get("signals", None).unwrap().images[0].1,
        "signals:0.1.4"
    );
}
#[test]
fn rendered_job_preserves_private_cache_and_has_no_python() {
    let profile = Profile::get("adam", Some(&"a".repeat(40))).unwrap();
    let job = render::job(&profile, &"a".repeat(40), 123, false, "test-job");
    let spec = &job["spec"]["template"]["spec"];
    assert_eq!(spec["automountServiceAccountToken"], false);
    assert_eq!(spec["nodeSelector"]["kubernetes.io/arch"], "amd64");
    let script = spec["containers"][0]["command"][2].as_str().unwrap();
    assert!(!script.contains("python"));
    assert!(script.contains("command -v jq"));
    assert!(script.contains("--password-stdin"));
    assert!(script.contains("refusing existing immutable tag"));
    assert!(script.contains("120GB"));
}
#[test]
fn cloud_receipt_requires_approved_source_digest_and_labels() {
    let profile = Profile::get("signals", None).unwrap();
    let revision = profile.revision.unwrap();
    let digest = format!("sha256:{}", "c".repeat(64));
    let receipt = json!({"profile":"signals","sourceRevision":revision,"cacheOnly":false,"images":{"signals":digest}});
    let output=registry::verify_receipt(&profile,&receipt,revision,|reference|Ok(json!({"RepoDigests":[reference],"Config":{"Labels":{"org.opencontainers.image.revision":revision,"org.opencontainers.image.source":profile.source,"org.opencontainers.image.version":"0.1.4"}}}))).unwrap();
    assert_eq!(output["artifactIdentityVerified"], true);
    let mut bad = receipt;
    bad["cacheOnly"] = json!(true);
    assert!(
        registry::verify_receipt(&profile, &bad, revision, |_| panic!(
            "must fail before lookup"
        ))
        .is_err()
    );
}
#[test]
fn incident_receipts_cannot_reuse_a_legacy_version_or_another_producers_identity() {
    let profile = Profile::get("signals-0.1.5", None).unwrap();
    let revision = profile.revision.unwrap();
    let receipt = json!({"profile":profile.name,"sourceRevision":revision,"cacheOnly":false,"images":{"signals":format!("sha256:{}", "c".repeat(64))}});
    let valid = |reference: &str| json!({"RepoDigests":[reference],"Config":{"Labels":{"org.opencontainers.image.revision":revision,"org.opencontainers.image.source":profile.source,"org.opencontainers.image.version":"0.1.5"}}});
    assert!(registry::verify_receipt(&profile, &receipt, revision, |r| Ok(valid(r))).is_ok());
    for (label, wrong) in [
        ("org.opencontainers.image.version", "0.1.4"),
        ("org.opencontainers.image.revision", "unreviewed"),
        (
            "org.opencontainers.image.source",
            "https://example.test/signals",
        ),
    ] {
        assert!(
            registry::verify_receipt(&profile, &receipt, revision, |r| {
                let mut image = valid(r);
                image["Config"]["Labels"][label] = json!(wrong);
                Ok(image)
            })
            .is_err(),
            "accepted mismatched {label}"
        );
    }
    let wrong = json!({"profile":"signals","sourceRevision":revision,"cacheOnly":false,"images":receipt["images"]});
    assert!(
        registry::verify_receipt(&profile, &wrong, revision, |_| panic!(
            "reject before lookup"
        ))
        .is_err()
    );
    assert!(
        registry::verify_receipt(&profile, &receipt, revision, |r| {
            let mut image = valid(r);
            image["RepoDigests"] = json!([]);
            Ok(image)
        })
        .is_err()
    );
}

#[test]
fn incident_cloud_recipe_passes_the_admitted_pins_and_current_version() {
    let profile = Profile::get("signals-0.1.5", None).unwrap();
    let job = render::job(&profile, profile.revision.unwrap(), 123, false, "test");
    let script = job["spec"]["template"]["spec"]["containers"][0]["command"][2]
        .as_str()
        .unwrap();
    assert!(script.contains("--build-arg GO_IMAGE=golang@sha256:8ac98ca534ac3f51e1f420a1dd2c15e74c75cfa0f23f3ad27eb5d7236c349a0c"));
    assert!(script.contains("--build-arg RUNTIME_IMAGE=gcr.io/distroless/static-debian12@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab"));
    assert!(script.contains("--label org.opencontainers.image.version=0.1.5"));
    assert!(script.contains("name=$REGISTRY/signals:0.1.5,push=true"));
}

#[test]
fn registry_inspection_rejects_missing_or_ambiguous_runtime_configuration() {
    let digest = format!("sha256:{}", "a".repeat(64));
    let reference = format!("{REGISTRY}/signals@{digest}");
    let child = json!({"digest":format!("sha256:{}", "b".repeat(64)),"platform":{"os":"linux","architecture":"amd64"}});
    let image = json!({"os":"linux","architecture":"amd64","config":{"Labels":{}}});
    let mut remote = json!({"manifest":{"digest":digest,"manifests":[child]},"image":{"runtime":image,"attestation":{"os":"unknown","architecture":"unknown"}}});
    assert!(registry::select(&remote, &reference).is_ok());
    remote["image"] = json!({"attestation":{"os":"unknown","architecture":"unknown"}});
    assert!(registry::select(&remote, &reference).is_err());
    remote["image"] = json!([]);
    assert!(registry::select(&remote, &reference).is_err());
    remote["image"] = json!({"os":"linux","architecture":"arm64"});
    assert!(registry::select(&remote, &reference).is_err());
    assert!(registry::select(&remote, "mutable:latest").is_err());
    assert!(registry::select(&remote, "image@sha256:bad").is_err());
}
#[test]
fn multiarch_selection_requires_unique_amd64_child() {
    let reference = format!("{REGISTRY}/image@sha256:{}", "a".repeat(64));
    let digest = format!("sha256:{}", "a".repeat(64));
    let child = json!({"digest":format!("sha256:{}","b".repeat(64)),"platform":{"os":"linux","architecture":"amd64"}});
    let remote = json!({"manifest":{"digest":digest,"manifests":[child.clone()]},"image":{"os":"linux","architecture":"amd64","config":{"Labels":{}}}});
    assert!(registry::select(&remote, &reference).is_ok());
    let mut bad = remote;
    bad["manifest"]["manifests"]
        .as_array_mut()
        .unwrap()
        .push(child);
    assert!(registry::select(&bad, &reference).is_err());
}

struct Fake {
    calls: std::cell::RefCell<Vec<Vec<String>>>,
    owner: std::cell::RefCell<String>,
    deleted: std::cell::Cell<bool>,
    contention: bool,
    uncertain_create: bool,
    uncertain_stop: bool,
    failed: bool,
    stream_lost: bool,
    other_owner: bool,
    wrong_receipt: bool,
}
impl Fake {
    fn new() -> Self {
        Self {
            calls: Default::default(),
            owner: Default::default(),
            deleted: Default::default(),
            contention: false,
            uncertain_create: false,
            uncertain_stop: false,
            failed: false,
            stream_lost: false,
            other_owner: false,
            wrong_receipt: false,
        }
    }
    fn called(&self, first: &str, second: &str) -> bool {
        self.calls
            .borrow()
            .iter()
            .any(|c| c.first().is_some_and(|v| v == first) && c.get(1).is_some_and(|v| v == second))
    }
}
impl runtime::Backend for Fake {
    fn kube(&self, args: &[&str], _: Option<&str>) -> Result<String> {
        self.calls
            .borrow_mut()
            .push(args.iter().map(|s| s.to_string()).collect());
        match args {
            ["create","configmap",_,owner]=>{if self.contention {anyhow::bail!("contended")};self.owner.replace(owner.strip_prefix("--from-literal=owner=").unwrap().into());Ok(String::new())},
            ["create","-f",_]=>{if self.uncertain_create{anyhow::bail!("lost create response")};Ok(String::new())},
            ["get","pods",..]=>{if self.deleted.get()&&!self.uncertain_stop{Ok(json!({"items":[]}).to_string())}else{Ok(json!({"items":[{"metadata":{"name":"owned-pod"},"status":{"phase":"Running","containerStatuses":[{"name":"builder","state":{"running":{}}}]}}]}).to_string())}},
            ["get","pod",..]=>Ok(json!({"status":{"containerStatuses":[{"name":"builder","state":{"terminated":{"exitCode":if self.failed {1}else{0},"message":json!({"sourceRevision":if self.wrong_receipt {"b".repeat(40)}else{"a".repeat(40)},"cacheOnly":true,"images":{}}).to_string()}}}]}}).to_string()),
            ["delete","job",..]=>{self.deleted.set(true);if self.uncertain_stop{anyhow::bail!("stop uncertain")};Ok(String::new())},
            ["get","job",..]=>{if args.contains(&"--ignore-not-found=true")&&!self.uncertain_stop{Ok(String::new())}else{Ok(json!({"kind":"Job"}).to_string())}},
            ["get","configmap",..]=>Ok(json!({"data":{"owner":if self.other_owner {"other".into()}else{self.owner.borrow().clone()}}}).to_string()),
            ["logs","-f",..]=>{if self.stream_lost{anyhow::bail!("log connection lost")};Ok(String::new())},
            ["logs",..]=>Ok("bounded log evidence".into()),
            _=>Ok(String::new()),
        }
    }
    fn upload(&self, _: &str, _: &Path) -> Result<()> {
        self.calls.borrow_mut().push(vec!["upload".into()]);
        Ok(())
    }
}
fn lifecycle(fake: &Fake) -> (tempfile::TempDir, Result<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let request = Request {
        mode: "publish".into(),
        profile: "adam".into(),
        repo: dir.path().into(),
        revision: Some("a".repeat(40)),
        receipt: dir.path().join("receipt.json"),
        cache_only: true,
        reuse_receipt: None,
    };
    let profile = Profile::get("adam", request.revision.as_deref()).unwrap();
    let result = runtime::publish_with(
        &request,
        &profile,
        123,
        &dir.path().join("source.tar"),
        fake,
    );
    (dir, result)
}
#[test]
fn successful_cloud_job_captures_diagnostics_then_releases_owned_lock() {
    let fake = Fake::new();
    let (dir, result) = lifecycle(&fake);
    assert!(result.is_ok());
    assert!(fake.called("delete", "configmap"));
    let calls = fake.calls.borrow();
    let capture = calls
        .iter()
        .position(|c| c[0] == "logs" && c[1] != "-f")
        .unwrap();
    let delete = calls
        .iter()
        .position(|c| c[0] == "delete" && c[1] == "job")
        .unwrap();
    assert!(capture < delete);
    assert!(dir.path().join("receipt.json.diagnostics.json").is_file());
}
#[test]
fn contended_cloud_lock_never_deletes_other_work() {
    let mut fake = Fake::new();
    fake.contention = true;
    assert!(lifecycle(&fake).1.is_err());
    assert!(!fake.called("create", "-f"));
    assert!(!fake.called("delete", "job"));
}
#[test]
fn uncertain_cloud_submission_keeps_lock_until_stop_confirmed() {
    let mut fake = Fake::new();
    fake.uncertain_create = true;
    fake.uncertain_stop = true;
    let (dir, result) = lifecycle(&fake);
    assert!(result.unwrap_err().to_string().contains("lock retained"));
    assert!(dir.path().join("receipt.json.diagnostics.json").exists());
    assert!(!fake.called("delete", "configmap"));
}
#[test]
fn failed_builder_records_diagnostics_and_preserves_missing_receipt() {
    let mut fake = Fake::new();
    fake.failed = true;
    let (dir, result) = lifecycle(&fake);
    assert!(result.is_err());
    assert!(!dir.path().join("receipt.json").exists());
    assert!(dir.path().join("receipt.json.diagnostics.json").exists());
    assert!(fake.called("delete", "configmap"));
}
#[test]
fn lost_log_stream_does_not_change_success_or_delete_another_lock() {
    let mut fake = Fake::new();
    fake.stream_lost = true;
    fake.other_owner = true;
    let (_, result) = lifecycle(&fake);
    assert_eq!(result.unwrap()["logStreamInterrupted"], true);
    assert!(!fake.called("delete", "configmap"));
}
#[test]
fn all_cloud_shells_parse_and_cache_mode_cannot_publish() {
    for name in ["adam", "signals", "signals-0.1.5", "bridge"] {
        let profile = Profile::get(
            name,
            if name == "adam" {
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            } else {
                None
            },
        )
        .unwrap();
        for cache in [true, false] {
            let job = render::job(
                &profile,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                123,
                cache,
                "test",
            );
            let script = job["spec"]["template"]["spec"]["containers"][0]["command"][2]
                .as_str()
                .unwrap();
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), script).unwrap();
            assert!(
                std::process::Command::new("bash")
                    .arg("-n")
                    .arg(file.path())
                    .status()
                    .unwrap()
                    .success()
            );
            if cache {
                assert!(!script.contains("push=true"));
                assert!(script.contains("type=cacheonly"));
            } else {
                assert!(script.contains("push=true"));
            }
            assert!(!script.contains("python"));
        }
    }
}

#[test]
fn cloud_docker_auth_directory_is_private_before_docker_can_create_it() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let cache = temp.path().join("cache");
    let bin = temp.path().join("bin");
    for path in [&source, &cache, &bin] {
        std::fs::create_dir(path).unwrap();
    }
    std::fs::write(source.join("ready"), "").unwrap();
    let archive = std::process::Command::new("tar")
        .args([
            "cf",
            source.join("source.tar").to_str().unwrap(),
            "--files-from",
            "/dev/null",
        ])
        .status()
        .unwrap();
    assert!(archive.success());
    for (name, script) in [
        (
            "docker",
            "#!/bin/sh\nif test -n \"${DOCKER_CONFIG:-}\"; then mkdir -p \"$DOCKER_CONFIG\"; ls -ld \"$DOCKER_CONFIG\" > \"$DOCKER_CONFIG.permissions\"; fi\ncase \"$1\" in login) cat >/dev/null;; esac\n",
        ),
        (
            "curl",
            "#!/bin/sh\nprintf '%s\\n' '{\"access_token\":\"disposable-fixture\"}'\n",
        ),
        (
            "df",
            "#!/bin/sh\nprintf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\nfixture 99999999 1 99999998 1%% /cache\\n'\n",
        ),
    ] {
        let path = bin.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let runner = include_str!("runner.sh")
        .replace("/source/source.tar", "__FIXTURE_ARCHIVE__")
        .replace("/source", source.to_str().unwrap())
        .replace(
            "__FIXTURE_ARCHIVE__",
            source.join("source.tar").to_str().unwrap(),
        )
        .replace("/cache", cache.to_str().unwrap())
        .replace(
            "/dev/termination-log",
            temp.path().join("termination.json").to_str().unwrap(),
        )
        .replace("__PREFLIGHT__", "")
        .replace("__BUILDS__", "true");
    let path = temp.path().join("run.sh");
    std::fs::write(&path, runner).unwrap();
    let result = std::process::Command::new("bash")
        .arg(path)
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("SOURCE_REV", "a".repeat(40))
        .env("SOURCE_DATE_EPOCH", "123")
        .env("CACHE_ONLY", "false")
        .env("PROFILE", "signals-0.1.5")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(source.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(receipt["exitCode"], 0);
    assert!(
        std::fs::read_to_string(source.join("docker-auth.permissions"))
            .unwrap()
            .starts_with("drwx------")
    );
    assert!(
        !source.join("docker-auth").exists(),
        "temporary credentials must be cleaned"
    );
}

#[test]
fn render_request_uses_committed_source_without_submitting_a_job() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |arguments: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.test"]);
    std::fs::write(repo.join("source.txt"), "committed").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "seed"]);
    let revision = git(&["rev-parse", "HEAD"]);
    let path = temp.path().join("request.json");
    std::fs::write(&path,json!({"mode":"render","profile":"adam","repo":"repo","revision":revision,"receipt":"receipt.json","cache_only":true}).to_string()).unwrap();
    let output = run(&path).unwrap();
    assert_eq!(output["kind"], "List");
    assert_eq!(output["items"].as_array().unwrap().len(), 4);
    assert!(!temp.path().join("receipt.json").exists());
    assert!(!temp.path().join("receipt.json.submission.json").exists());
}

#[test]
fn index_config_must_match_its_digest_pinned_child() {
    let top = format!("sha256:{}", "b".repeat(64));
    let child = format!("sha256:{}", "c".repeat(64));
    let reference = format!("{REGISTRY}/adam-runs@{top}");
    let image =
        json!({"os":"linux","architecture":"amd64","config":{"Labels":{"revision":"approved"}}});
    let parent = json!({"manifest":{"digest":top,"manifests":[{"digest":child,"platform":{"os":"linux","architecture":"amd64"}}]},"image":image});
    let linked = json!({"manifest":{"digest":child},"image":image});
    assert!(
        registry::inspect_with(&reference, |r| Ok(if r == reference {
            parent.clone()
        } else {
            linked.clone()
        }))
        .is_ok()
    );
    let mut wrong = linked;
    wrong["image"]["config"]["Labels"]["revision"] = json!("other");
    assert!(
        registry::inspect_with(&reference, |r| Ok(if r == reference {
            parent.clone()
        } else {
            wrong.clone()
        }))
        .is_err()
    );
}

#[test]
fn registry_never_looks_up_an_unpinned_runtime_child() {
    let top = format!("sha256:{}", "b".repeat(64));
    let reference = format!("{REGISTRY}/signals@{top}");
    let parent = json!({"manifest":{"digest":top,"manifests":[{"digest":"mutable:latest","platform":{"os":"linux","architecture":"amd64"}}]},"image":{"os":"linux","architecture":"amd64","config":{"Labels":{}}}});
    let calls = std::cell::Cell::new(0);
    assert!(
        registry::inspect_with(&reference, |r| {
            calls.set(calls.get() + 1);
            assert_eq!(r, reference, "must not follow the untrusted child");
            Ok(parent.clone())
        })
        .is_err()
    );
    assert_eq!(calls.get(), 1);
}

struct Dispatch {
    fake: Fake,
    wrong_origin: bool,
    generated: bool,
}
impl runtime::Backend for Dispatch {
    fn command(&self, _: &str, args: &[&str]) -> Result<String> {
        self.fake
            .calls
            .borrow_mut()
            .push(args.iter().map(|x| x.to_string()).collect());
        Ok(if args.contains(&"remote") {
            if self.wrong_origin {
                "https://github.com/other/signals".into()
            } else {
                "https://github.com/gethamster/signals.git".into()
            }
        } else {
            String::new()
        })
    }
    fn archive(&self, _: &Path, _: &str, out: &Path) -> Result<(String, u64)> {
        self.fake.calls.borrow_mut().push(vec!["archive".into()]);
        let directory = out.join(if self.generated {
            "node_modules"
        } else {
            "src"
        });
        std::fs::create_dir(directory).unwrap();
        Ok(("b".repeat(40), 123))
    }
    fn archive_file(&self, _: &Path, _: &str, _: &Path) -> Result<()> {
        Ok(())
    }
    fn inspect(&self, reference: &str) -> Result<Value> {
        Ok(
            json!({"RepoDigests":[reference],"Config":{"Labels":{"org.opencontainers.image.revision":"a6a852e57fb7ee9ded27e91ffa56432011a839d1","org.opencontainers.image.source":"https://github.com/gethamster/signals","org.opencontainers.image.version":"0.1.4"}}}),
        )
    }
    fn existing(&self, _: &str) -> Result<Option<String>> {
        Ok(Some(format!("sha256:{}", "b".repeat(64))))
    }
    fn kube(&self, args: &[&str], input: Option<&str>) -> Result<String> {
        runtime::Backend::kube(&self.fake, args, input)
    }
    fn upload(&self, pod: &str, path: &Path) -> Result<()> {
        runtime::Backend::upload(&self.fake, pod, path)
    }
}
fn service_request(path: &Path, mode: &str) -> Request {
    Request {
        mode: mode.into(),
        profile: "signals".into(),
        repo: path.into(),
        revision: None,
        receipt: path.join("receipt.json"),
        cache_only: false,
        reuse_receipt: None,
    }
}
#[test]
fn service_existing_tag_and_reuse_never_submit_cloud_jobs() {
    let temp = tempfile::tempdir().unwrap();
    let backend = Dispatch {
        fake: Fake::new(),
        wrong_origin: false,
        generated: false,
    };
    let profile = Profile::get("signals", None).unwrap();
    let request = service_request(temp.path(), "publish");
    let saved = runtime::run_with(&request, &profile, &backend).unwrap();
    assert_eq!(saved["existingTagReconciled"], true);
    assert!(!backend.fake.called("create", "configmap"));
    let mut reuse = service_request(temp.path(), "reuse");
    reuse.reuse_receipt = Some(request.receipt);
    reuse.receipt = temp.path().join("reverified.json");
    let saved = runtime::run_with(&reuse, &profile, &backend).unwrap();
    assert_eq!(saved["artifactIdentityVerified"], true);
    assert!(reuse.receipt.exists());
}
#[test]
fn service_render_validates_origin_and_excludes_generated_input() {
    let temp = tempfile::tempdir().unwrap();
    let profile = Profile::get("signals", None).unwrap();
    let request = service_request(temp.path(), "render");
    let mut backend = Dispatch {
        fake: Fake::new(),
        wrong_origin: false,
        generated: false,
    };
    assert_eq!(
        runtime::run_with(&request, &profile, &backend).unwrap()["kind"],
        "Job"
    );
    assert!(!request.receipt.exists());
    backend.wrong_origin = true;
    assert!(runtime::run_with(&request, &profile, &backend).is_err());
    backend.wrong_origin = false;
    backend.generated = true;
    assert!(runtime::run_with(&request, &profile, &backend).is_err());
    assert!(!backend.fake.called("create", "configmap"));
}
#[test]
fn wrong_completed_job_receipt_never_becomes_a_publication_receipt() {
    let mut fake = Fake::new();
    fake.wrong_receipt = true;
    let (dir, result) = lifecycle(&fake);
    assert!(result.is_err());
    assert!(!dir.path().join("receipt.json").exists());
    assert!(fake.called("delete", "configmap"));
}
