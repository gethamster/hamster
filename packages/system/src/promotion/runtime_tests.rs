use super::*;
#[test]
fn admission_is_bounded_and_validated() {
    let p = json!({"max_registry_bytes":4096,"estimated_publish_bytes":1024});
    assert_eq!(
        admission("local", &p, "3 /var/lib/registry").unwrap()["admitted"],
        true
    );
    assert_eq!(
        admission("local", &p, "4 /var/lib/registry").unwrap()["admitted"],
        false
    );
    assert!(admission("local", &p, "3 /etc").is_err());
    assert!(admission("local", &p, "18446744073709551615 /var/lib/registry").is_err());
}
struct Fake {
    calls: std::cell::Cell<usize>,
    fail: std::cell::Cell<bool>,
}
impl Effects for Fake {
    fn copy(&self, build: &Value) -> Result<String> {
        self.calls.set(self.calls.get() + 1);
        Ok(text(build, "image")?.replace("17350", "17450"))
    }
    fn prepare(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn deploy(&self, _: &Path, _: &str, _: &str) -> Result<()> {
        ensure!(!self.fail.replace(false), "lost response");
        Ok(())
    }
    fn health(&self, _: &Path) -> Result<Value> {
        Ok(json!({"all_endpoints_healthy":true}))
    }
}
#[test]
fn promotion_retries_exact_artifact_and_preserves_other_pins() {
    let temp = tempfile::tempdir().unwrap();
    let (release, build, lock) = super::super::tests::inputs();
    atomic(&temp.path().join("images.json"), &lock).unwrap();
    let expected = manifest_hash(&lock).unwrap();
    let association = validate_association("signals", &release, &build).unwrap();
    let fake = Fake {
        calls: std::cell::Cell::new(0),
        fail: std::cell::Cell::new(true),
    };
    let first = promote_locked(
        temp.path(),
        "signals",
        &build,
        &expected,
        "promotion-1",
        "request",
        &association,
        &fake,
    )
    .unwrap();
    assert_eq!(first["state"], "retryable_failure");
    let second = promote_locked(
        temp.path(),
        "signals",
        &build,
        &expected,
        "promotion-1",
        "request",
        &association,
        &fake,
    )
    .unwrap();
    assert_eq!(second["state"], "succeeded");
    assert_eq!(second["association"], association);
    let again = promote_locked(
        temp.path(),
        "signals",
        &build,
        &expected,
        "promotion-1",
        "request",
        &association,
        &fake,
    )
    .unwrap();
    assert_eq!(again, second);
    assert_eq!(fake.calls.get(), 2);
    assert!(
        promote_locked(
            temp.path(),
            "signals",
            &build,
            &expected,
            "promotion-1",
            "changed",
            &association,
            &fake
        )
        .is_err()
    );
    assert!(
        promote_locked(
            temp.path(),
            "signals",
            &build,
            &expected,
            "promotion-2",
            "request",
            &association,
            &fake
        )
        .is_err()
    );
    assert_eq!(fake.calls.get(), 2);
}

#[test]
fn accepted_release_is_fetched_with_scope_and_credential_then_promoted_under_lease() {
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
    };
    let root = tempfile::tempdir().unwrap();
    let studio = root.path().join("standalone");
    let local = root.path().join("local");
    fs::create_dir(&studio).unwrap();
    fs::create_dir(&local).unwrap();
    atomic(
        &studio.join("credentials.json"),
        &json!({"scope":"standalone","release":"private-token"}),
    )
    .unwrap();
    atomic(&local.join("credentials.json"), &json!({"scope":"local"})).unwrap();
    let (release, build, lock) = super::super::tests::inputs();
    atomic(&local.join("images.json"), &lock).unwrap();
    let expected = manifest_hash(&lock).unwrap();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    let handler = std::thread::spawn(move || {
        let (stream, _) = server.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        assert!(first.contains("/v1/releases/release-system-1?tenant_id=standalone&project_id="));
        let mut authorized = false;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            authorized |= line
                .to_ascii_lowercase()
                .starts_with("authorization: bearer private-token");
        }
        assert!(authorized);
        let mut stream = reader.into_inner();
        let bytes = serde_json::to_vec(&release).unwrap();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
        .unwrap();
        stream.write_all(&bytes).unwrap();
    });
    let fake = Fake {
        calls: std::cell::Cell::new(0),
        fail: std::cell::Cell::new(false),
    };
    let result = promote_with(
        &studio,
        &local,
        "signals",
        "release-system-1",
        &build,
        &expected,
        "promotion-1",
        &origin,
        &fake,
    )
    .unwrap();
    handler.join().unwrap();
    assert_eq!(result["state"], "succeeded");
    assert_eq!(fake.calls.get(), 1);
    assert!(!result.to_string().contains("private-token"));
}
#[test]
fn admission_reads_scoped_policy_and_rejects_bad_state_before_probe() {
    let root = tempfile::tempdir().unwrap();
    atomic(
        &root.path().join("credentials.json"),
        &json!({"scope":"local"}),
    )
    .unwrap();
    atomic(
        &root.path().join("config/artifact-policy.json"),
        &json!({"max_registry_bytes":4096,"estimated_publish_bytes":1024}),
    )
    .unwrap();
    assert!(
        artifact_admission_with("standalone", root.path(), |_| panic!(
            "wrong scope must not probe"
        ))
        .is_err()
    );
    let result = artifact_admission_with("local", root.path(), |scope| {
        assert_eq!(scope, "local");
        Ok("3 /var/lib/registry".into())
    })
    .unwrap();
    assert_eq!(result["admitted"], true);
}
#[test]
fn running_image_verification_checks_configured_pin_id_and_liveness() {
    let image = "registry/image@sha256:accepted";
    for (configured, id, running) in [
        (image, "same", true),
        ("wrong", "same", true),
        (image, "different", true),
        (image, "same", false),
    ] {
        let result = verify_running("container", image, |args| {
            if args[0] == "inspect" {
                assert_eq!(args.last(), Some(&"container"));
                Ok(json!({"configured":configured,"image_id":id,"running":running}).to_string())
            } else {
                assert_eq!(args.last(), Some(&image));
                Ok(json!("same").to_string())
            }
        });
        assert_eq!(
            result.is_ok(),
            configured == image && id == "same" && running
        );
    }
}
