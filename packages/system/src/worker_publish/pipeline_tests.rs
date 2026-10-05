use super::*;
use std::{
    cell::RefCell,
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

struct Mock {
    root: tempfile::TempDir,
    request: Request,
    images: RefCell<VecDeque<Option<Value>>>,
    calls: RefCell<Vec<Vec<String>>>,
    endpoint: String,
    fault: &'static str,
    recipe_override: Option<String>,
}
impl Backend for Mock {
    fn execute(
        &self,
        program: &str,
        values: &[String],
        _: Option<&Path>,
        _: bool,
    ) -> Result<String> {
        let mut call = vec![program.into()];
        call.extend_from_slice(values);
        self.calls.borrow_mut().push(call);
        if program == "git" {
            return Ok(if values[1] == "HEAD" {
                if self.fault == "head" {
                    "wrong".into()
                } else {
                    self.request.built_commit.clone()
                }
            } else if self.fault == "tree" {
                "wrong".into()
            } else {
                self.request.tree_sha.clone()
            });
        }
        match values[0].as_str() {
            "image" if values[1] == "tag" => Ok(String::new()),
            "image" => self
                .images
                .borrow_mut()
                .pop_front()
                .expect("unexpected image inspect")
                .map(|image| json!([image]).to_string())
                .ok_or_else(|| anyhow!("missing image")),
            "buildx" if self.fault == "build" => Err(anyhow!("failed build")),
            "push" if self.fault == "push" => Err(anyhow!("failed push")),
            "pull" if self.fault == "pull" => Err(anyhow!("failed pull")),
            _ => Ok(String::new()),
        }
    }
    fn archive(&self, _: &Path, _: &str, destination: &Path) -> Result<(String, u64)> {
        if self.fault != "recipe" {
            let recipe = self.recipe_override.clone().unwrap_or_else(|| format!("FROM {} AS build\nCOPY . .\nRUN echo checked\nFROM {}\nCOPY --from=build /app /app\n",self.request.builder_image,self.request.runtime_image));
            std::fs::write(destination.join(&self.request.dockerfile), recipe)?;
        }
        Ok((
            if self.fault == "archive-tree" {
                "wrong".into()
            } else {
                self.request.tree_sha.clone()
            },
            0,
        ))
    }
    fn lock_path(&self) -> PathBuf {
        self.root.path().join("publish.lock")
    }
    fn available(&self, _: &Path) -> Result<u64> {
        Ok(if self.fault == "disk" { 0 } else { 8u64 << 30 })
    }
    fn origin(&self) -> String {
        self.endpoint.clone()
    }
    fn docker_host(&self) -> Option<String> {
        Some(
            if self.fault == "host" || self.fault == "host-mismatch" {
                "unix:///var/run/docker.sock"
            } else if self.fault == "daemon" {
                "wrong"
            } else {
                "tcp://sandbox-docker:2375"
            }
            .into(),
        )
    }
    fn publish_endpoint(&self) -> Option<String> {
        ["host", "host-mismatch"]
            .contains(&self.fault)
            .then(|| "127.0.0.1:17450".into())
    }
    fn now(&self) -> Result<f64> {
        Ok(100.0)
    }
    fn reservation(&self, _: &Value) -> Result<Value> {
        self.calls
            .borrow_mut()
            .push(vec!["admission".into(), "check".into()]);
        let (_, recipe) = self.request.identity()?;
        let built = self
            .calls
            .borrow()
            .iter()
            .any(|call| call.get(1).is_some_and(|value| value == "buildx"));
        Ok(
            json!({"schema_version":1,"id":"e".repeat(64),"state":if self.fault == "revoked" && built {"released"} else {"admitted"},"lease_expiry":1000,"identity":{"schema_version":1,"scope":self.request.scope,"project_id":self.request.project_id,"run_id":self.request.run_id,"built_commit":self.request.built_commit,"recipe_hash":recipe,"estimated_publish_bytes":if self.fault == "oversized" {90} else {100}}}),
        )
    }
}
fn registry(responses: Vec<(u16, Option<String>)>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut requests = vec![];
        for (status, digest) in responses {
            let started = Instant::now();
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            started.elapsed() < Duration::from_secs(5),
                            "expected registry request never arrived"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            requests.push(request);
            let header = digest
                .map(|digest| format!("Docker-Content-Digest: {digest}\r\n"))
                .unwrap_or_default();
            write!(stream,"HTTP/1.1 {status} Response\r\n{header}Content-Length: 0\r\nLocation: /must-not-follow\r\nConnection: close\r\n\r\n").unwrap();
        }
        requests
    });
    (origin, handle)
}
fn image(request: &Request, published: bool) -> Value {
    let (_, recipe) = request.identity().unwrap();
    let mut image = json!({"Size":100,"Architecture":"arm64","Os":"linux","Config":{"Labels":{"org.opencontainers.image.revision":request.built_commit,"sh.horde.tree":request.tree_sha,"sh.horde.recipe":recipe}},"RepoDigests":[]});
    if let Some(component) = &request.component {
        image["Config"]["Labels"]["sh.horde.component"] = json!(component);
    }
    if published {
        image["RepoDigests"] = json!([format!(
            "registry:5000/{}/{}@sha256:{}",
            request.scope,
            request.project_slug,
            "f".repeat(64)
        )]);
    }
    image
}
fn fixture(
    request: Request,
    images: Vec<Option<Value>>,
    responses: Vec<(u16, Option<String>)>,
) -> (Mock, thread::JoinHandle<Vec<String>>) {
    let (endpoint, server) = registry(responses);
    (
        Mock {
            root: tempfile::tempdir().unwrap(),
            request,
            images: RefCell::new(images.into()),
            calls: RefCell::new(vec![]),
            endpoint,
            fault: "",
            recipe_override: None,
        },
        server,
    )
}
fn admitted() -> Request {
    Request {
        registry_admission: Some(json!({"scope":"local","admitted":true,"checked_at":100})),
        ..super::tests::request()
    }
}
fn digest() -> Option<String> {
    Some(format!("sha256:{}", "f".repeat(64)))
}
#[test]
fn fresh_publication_builds_checks_pushes_and_verifies_registry_receipt() {
    let mut request = admitted();
    request.scope = "foundry".into();
    request.project_slug = "system".into();
    request.component = Some("signals".into());
    request.project_id = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        b"https://horde.sh/installations/foundry/projects/system",
    )
    .to_string();
    request.registry_admission.as_mut().unwrap()["scope"] = json!("foundry");
    let (mock, server) = fixture(
        request.clone(),
        vec![
            None,
            Some(image(&request, false)),
            Some(image(&request, true)),
        ],
        vec![(404, None), (200, digest())],
    );
    let receipt = run_with(serde_json::to_value(request.clone()).unwrap(), &mock).unwrap();
    assert_eq!(receipt["reused"], false);
    assert_eq!(receipt["publication_reused"], false);
    assert_eq!(receipt["component"], "signals");
    let calls = mock.calls.borrow();
    let build = calls.iter().find(|a| a[1] == "buildx").unwrap();
    assert!(build.contains(&"sh.horde.component=signals".into()));
    assert!(build.contains(&format!("BUILDER_IMAGE={}", request.builder_image)));
    assert!(build.contains(&format!("GO_IMAGE={}", request.builder_image)));
    assert!(calls.iter().any(|a| a[1] == "push"));
    assert!(
        server
            .join()
            .unwrap()
            .iter()
            .all(|request| request.starts_with("HEAD /v2/foundry/system/manifests/"))
    );
}
#[test]
fn lost_push_response_reuses_verified_artifact_without_admission_or_rebuild() {
    let request = super::tests::request();
    let (mock, server) = fixture(
        request.clone(),
        vec![
            Some(image(&request, false)),
            Some(image(&request, true)),
            Some(image(&request, true)),
            Some(image(&request, true)),
        ],
        vec![(200, digest()), (200, digest())],
    );
    let receipt = run_with(serde_json::to_value(request).unwrap(), &mock).unwrap();
    assert_eq!(receipt["publication_reused"], true);
    let calls = mock.calls.borrow();
    assert!(calls.iter().any(|a| a[1] == "pull"));
    assert!(
        !calls
            .iter()
            .any(|a| ["buildx", "push"].contains(&a[1].as_str()))
    );
    server.join().unwrap();
}
#[test]
fn probe_rejects_wrong_provenance_even_with_matching_remote_digest() {
    for bad in [false, true] {
        let mut request = super::tests::request();
        request.mode = Some("probe".into());
        let mut metadata = image(&request, true);
        if bad {
            metadata["Config"]["Labels"]["sh.horde.tree"] = json!("wrong");
        }
        let (mock, server) = fixture(request.clone(), vec![Some(metadata)], vec![(200, digest())]);
        let result = run_with(serde_json::to_value(request).unwrap(), &mock);
        if bad {
            assert!(result.is_err())
        } else {
            assert_eq!(result.unwrap(), json!({"reused":true}))
        }
        server.join().unwrap();
    }
}
#[test]
fn early_admission_and_source_failures_never_build_or_push() {
    for fault in ["daemon", "head", "tree", "disk", "recipe"] {
        let request = admitted();
        let inspect = ["disk", "recipe"].contains(&fault);
        let (mut mock, server) = fixture(
            request.clone(),
            if inspect { vec![None] } else { vec![] },
            if inspect { vec![(404, None)] } else { vec![] },
        );
        mock.fault = fault;
        assert!(
            run_with(serde_json::to_value(request).unwrap(), &mock).is_err(),
            "{fault}"
        );
        assert!(
            !mock
                .calls
                .borrow()
                .iter()
                .any(|a| a[0] == "docker" && ["buildx", "push", "pull"].contains(&a[1].as_str()))
        );
        server.join().unwrap();
    }
}
#[test]
fn failed_build_push_and_final_digest_cannot_produce_receipts() {
    for fault in [
        "build",
        "push",
        "digest",
        "labels",
        "ambiguous",
        "admission",
    ] {
        let mut request = admitted();
        if fault == "admission" {
            request.registry_admission = None;
        }
        let mut metadata = image(&request, false);
        if fault == "labels" {
            metadata["Architecture"] = json!("amd64");
        }
        let mut final_image = image(&request, true);
        if fault == "ambiguous" {
            final_image["RepoDigests"]
                .as_array_mut()
                .unwrap()
                .push(json!(format!(
                    "registry:5000/local/hello@sha256:{}",
                    "e".repeat(64)
                )));
        }
        let mut images = vec![None];
        if !["build", "admission"].contains(&fault) {
            images.push(Some(metadata));
        }
        if ["digest", "ambiguous"].contains(&fault) {
            images.push(Some(final_image));
        }
        let mut responses = vec![(404, None)];
        if ["digest", "ambiguous"].contains(&fault) {
            responses.push((
                200,
                if fault == "digest" {
                    Some(format!("sha256:{}", "e".repeat(64)))
                } else {
                    digest()
                },
            ));
        }
        let (mut mock, server) = fixture(request.clone(), images, responses);
        mock.fault = fault;
        assert!(
            run_with(serde_json::to_value(request).unwrap(), &mock).is_err(),
            "{fault}"
        );
        server.join().unwrap();
    }
}
#[test]
fn registry_redirect_failure_and_bad_digest_are_rejected() {
    for (status, digest) in [
        (302, None),
        (500, None),
        (200, None),
        (200, Some("bad".into())),
    ] {
        let request = super::tests::request();
        let (mock, server) = fixture(request, vec![], vec![(status, digest)]);
        assert!(registry_digest(&mock, "registry:5000/local/hello:tag").is_err());
        server.join().unwrap();
    }
}
#[test]
fn published_digest_reuse_remains_available_during_disk_pressure() {
    let request = super::tests::request();
    let (mut mock, server) = fixture(
        request.clone(),
        vec![
            Some(image(&request, true)),
            Some(image(&request, true)),
            Some(image(&request, true)),
        ],
        vec![(200, digest()), (200, digest())],
    );
    mock.fault = "disk";
    let result = run_with(serde_json::to_value(request).unwrap(), &mock).unwrap();
    assert_eq!(result["publication_reused"], true);
    server.join().unwrap();
}
#[test]
fn automated_publication_rechecks_authority_and_actual_size_before_push() {
    for fault in ["live", "revoked", "oversized"] {
        let mut request = super::tests::request();
        request.mode = Some("automated".into());
        request.registry_admission = Some(
            json!({"reservation_id":"e".repeat(64),"endpoint":"http://registry-admission:8092","token_file":"/run/system/admission-token"}),
        );
        let mut images = vec![None, Some(image(&request, false))];
        let mut responses = vec![(404, None)];
        if fault == "live" {
            images.push(Some(image(&request, true)));
            responses.push((200, digest()));
        }
        let (mut mock, server) = fixture(request.clone(), images, responses);
        mock.fault = fault;
        let result = run_with(serde_json::to_value(request).unwrap(), &mock);
        assert_eq!(result.is_ok(), fault == "live");
        let calls = mock.calls.borrow();
        assert!(calls.iter().any(|call| call[1] == "buildx"));
        assert_eq!(calls.iter().any(|call| call[1] == "push"), fault == "live");
        server.join().unwrap();
    }
}

#[test]
fn ignored_image_arguments_and_foreign_recipe_never_reach_admission_or_publication() {
    for recipe in [
        "ARG BUILDER_IMAGE\nARG RUNTIME_IMAGE\nFROM golang:latest AS build\nFROM debian:latest\n",
        "FROM attacker@sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee AS build\nFROM debian@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\n",
        "FROM rust@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc AS build\nFROM debian@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd\nCOPY --from=attacker:latest /payload /payload\n",
    ] {
        let mut request = admitted();
        request.mode = Some("automated".into());
        request.registry_admission = Some(json!({"reservation_id":"e".repeat(64)}));
        let (mut mock, server) = fixture(
            request.clone(),
            vec![
                None,
                Some(image(&request, false)),
                Some(image(&request, true)),
            ],
            vec![(404, None)],
        );
        mock.recipe_override = Some(recipe.into());
        let result = run_with(serde_json::to_value(request).unwrap(), &mock);
        assert!(
            result.is_err(),
            "recipe with ignored or foreign images was accepted"
        );
        assert!(
            !mock.calls.borrow().iter().any(
                |call| call[0] == "admission" || ["buildx", "push"].contains(&call[1].as_str())
            )
        );
        // A rejected recipe probes the existing registry once, then has no effects.
        server.join().unwrap();
    }
}

#[test]
fn unpublished_local_cache_is_rebuilt_after_recipe_validation_before_push() {
    let request = admitted();
    let (mock, server) = fixture(
        request.clone(),
        vec![
            Some(image(&request, false)),
            Some(image(&request, false)),
            Some(image(&request, true)),
        ],
        vec![(404, None), (200, digest())],
    );
    let result = run_with(serde_json::to_value(request).unwrap(), &mock).unwrap();
    assert_eq!(result["reused"], false);
    assert_eq!(result["publication_reused"], false);
    let calls = mock.calls.borrow();
    let build = calls.iter().position(|call| call[1] == "buildx").unwrap();
    let push = calls.iter().position(|call| call[1] == "push").unwrap();
    assert!(build < push);
    server.join().unwrap();
}
#[test]
fn invalid_archived_recipe_is_rejected_even_when_unpublished_local_cache_exists() {
    let mut request = admitted();
    request.mode = Some("automated".into());
    request.registry_admission = Some(json!({"reservation_id":"e".repeat(64)}));
    let (mut mock, server) = fixture(
        request.clone(),
        vec![Some(image(&request, false))],
        vec![(404, None)],
    );
    mock.recipe_override = Some("FROM scratch\n".into());
    assert!(run_with(serde_json::to_value(request).unwrap(), &mock).is_err());
    assert!(
        !mock
            .calls
            .borrow()
            .iter()
            .any(|call| call[0] == "admission" || ["buildx", "push"].contains(&call[1].as_str()))
    );
    server.join().unwrap();
}
#[test]
fn unpublished_probe_rejects_invalid_committed_recipe_before_controller_admission() {
    let mut request = super::tests::request();
    request.mode = Some("probe".into());
    let (mut mock, server) = fixture(request.clone(), vec![None], vec![(404, None)]);
    mock.recipe_override = Some("FROM scratch\n".into());
    let result = run_with(serde_json::to_value(request).unwrap(), &mock);
    assert!(
        result.is_err(),
        "probe allowed controller admission of an invalid recipe"
    );
    assert!(
        !mock
            .calls
            .borrow()
            .iter()
            .any(|call| call[0] == "admission" || ["buildx", "push"].contains(&call[1].as_str()))
    );
    server.join().unwrap();
}

#[test]
fn unpublished_probe_binds_archived_tree_and_preserves_valid_probe_contract() {
    for fault in ["", "archive-tree", "recipe"] {
        let mut request = super::tests::request();
        request.mode = Some("probe".into());
        let (mut mock, server) = fixture(request.clone(), vec![None], vec![(404, None)]);
        mock.fault = fault;
        let result = run_with(serde_json::to_value(request).unwrap(), &mock);
        if fault.is_empty() {
            assert_eq!(result.unwrap(), json!({"reused":false}))
        } else {
            assert!(result.is_err())
        }
        assert!(
            !mock.calls.borrow().iter().any(
                |call| call[0] == "admission" || ["buildx", "push"].contains(&call[1].as_str())
            )
        );
        server.join().unwrap();
    }
}

#[test]
fn host_publication_verifies_transport_digest_but_retains_canonical_identity() {
    let request = admitted();
    let mut transport_image = image(&request, true);
    transport_image["RepoDigests"] = json!([format!(
        "127.0.0.1:17450/local/hello@sha256:{}",
        "f".repeat(64)
    )]);
    let (mut mock, server) = fixture(
        request.clone(),
        vec![None, Some(image(&request, false)), Some(transport_image)],
        vec![(404, None), (200, digest())],
    );
    mock.fault = "host";
    let receipt = run_with(serde_json::to_value(request).unwrap(), &mock).unwrap();
    assert_eq!(
        receipt["image"],
        format!("registry:5000/local/hello@sha256:{}", "f".repeat(64))
    );
    assert_eq!(
        receipt["publication_image"],
        format!("127.0.0.1:17450/local/hello@sha256:{}", "f".repeat(64))
    );
    assert!(
        mock.calls
            .borrow()
            .iter()
            .any(|call| call.get(1).is_some_and(|v| v == "push")
                && call[2].starts_with("127.0.0.1:17450/local/hello:"))
    );
    server.join().unwrap();
}

#[test]
fn host_publication_rejects_disagreement_between_registry_and_transport_digest() {
    let request = admitted();
    let mut transport_image = image(&request, true);
    transport_image["RepoDigests"] = json!([format!(
        "127.0.0.1:17450/local/hello@sha256:{}",
        "e".repeat(64)
    )]);
    let (mut mock, server) = fixture(
        request.clone(),
        vec![None, Some(image(&request, false)), Some(transport_image)],
        vec![(404, None), (200, digest())],
    );
    mock.fault = "host-mismatch";
    assert!(
        run_with(serde_json::to_value(request).unwrap(), &mock)
            .unwrap_err()
            .to_string()
            .contains("published image does not match registry digest")
    );
    server.join().unwrap();
}

#[test]
fn host_lost_push_response_recovers_actual_transport_identity_without_rebuilding() {
    let request = admitted();
    let mut published = image(&request, true);
    published["RepoDigests"] = json!([format!(
        "127.0.0.1:17450/local/hello@sha256:{}",
        "f".repeat(64)
    )]);
    let (mut mock, server) = fixture(
        request.clone(),
        vec![
            Some(image(&request, false)),
            Some(published.clone()),
            Some(published.clone()),
            Some(published),
        ],
        vec![(200, digest()), (200, digest())],
    );
    mock.fault = "host";
    let receipt = run_with(serde_json::to_value(request).unwrap(), &mock).unwrap();
    assert_eq!(receipt["publication_reused"], true);
    let calls = mock.calls.borrow();
    assert!(
        calls
            .iter()
            .any(|call| call.get(1).is_some_and(|v| v == "pull")
                && call[2].starts_with("127.0.0.1:17450/local/hello:"))
    );
    assert!(!calls.iter().any(|call| {
        call.get(1)
            .is_some_and(|v| ["buildx", "push"].contains(&v.as_str()))
    }));
    server.join().unwrap();
}
