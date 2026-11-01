use super::*;
use serde_json::json;
use std::{fs, process::Command};
fn request() -> Request {
    serde_json::from_value(json!({"repo":"/tmp/source","revision":"a".repeat(40),"registry":"127.0.0.1:17350","name":"system/signals","dockerfile":"Dockerfile","target":"runtime","component":"signals","receipt":"/tmp/receipt.json","state_dir":"/tmp/studio"})).unwrap()
}
fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().into()
}
#[test]
fn source_archive_uses_only_committed_regular_files() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.test"]);
    fs::write(repo.join("Dockerfile"), "FROM scratch\n").unwrap();
    fs::write(repo.join("source"), "committed").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "seed"]);
    let revision = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("source"), "dirty").unwrap();
    fs::write(repo.join("secret.env"), "secret").unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    let (tree, epoch) = source::archive(&repo, &revision, &out).unwrap();
    assert_eq!(tree.len(), 40);
    assert!(epoch > 0);
    assert_eq!(fs::read_to_string(out.join("source")).unwrap(), "committed");
    assert!(!out.join("secret.env").exists());
}
#[test]
fn untrusted_paths_and_registry_scopes_are_rejected() {
    for path in ["/Dockerfile", "../Dockerfile", "a/../../Dockerfile", ""] {
        assert!(source::relative(path).is_err());
    }
    assert!(source::relative("build/Dockerfile").is_ok());
    for host in [
        "example.com:17350",
        "localhost:99999",
        "localhost:17550",
        "user@localhost:17350",
        "localhost:17350/path",
    ] {
        assert!(registry::scope(host).is_err());
    }
    assert_eq!(registry::scope("localhost:17350").unwrap(), "standalone");
    assert_eq!(registry::scope("127.0.0.1:17450").unwrap(), "local");
}
#[test]
fn identity_binds_recipe_arguments_and_component() {
    let base = request();
    let hash = publish::recipe_identity(&base).unwrap();
    assert_eq!(hash.len(), 64);
    let mut changed = base.clone();
    changed.component = Some("discover".into());
    assert_ne!(hash, publish::recipe_identity(&changed).unwrap());
    changed = base.clone();
    changed.build_args.insert("FEATURE".into(), "two".into());
    assert_ne!(hash, publish::recipe_identity(&changed).unwrap());
    changed = base.clone();
    changed.component = Some("unknown".into());
    assert!(publish::recipe_identity(&changed).is_err());
    let image = json!({"architecture":"arm64","os":"linux","config":{"Labels":{"org.opencontainers.image.revision":base.revision,"sh.horde.tree":"b".repeat(40),"sh.horde.recipe":hash,"sh.horde.component":"signals"}}});
    assert!(publish::verify(&base, &image, &"b".repeat(40), &hash).is_ok());
    let mut wrong = image.clone();
    wrong["architecture"] = json!("amd64");
    assert!(publish::verify(&base, &wrong, &"b".repeat(40), &hash).is_err());
}

fn fixture() -> (tempfile::TempDir, Request, String) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.test"]);
    fs::write(repo.join("Dockerfile"), "FROM scratch\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "seed"]);
    let mut r = request();
    r.repo = repo;
    r.revision = git(&r.repo, &["rev-parse", "HEAD"]);
    r.receipt = temp.path().join("receipt.json");
    r.state_dir = temp.path().join("state");
    fs::create_dir(&r.state_dir).unwrap();
    fs::write(
        r.state_dir.join("credentials.json"),
        r#"{"scope":"standalone"}"#,
    )
    .unwrap();
    let tree = git(&r.repo, &["rev-parse", "HEAD^{tree}"]);
    (temp, r, tree)
}
fn image(r: &Request, tree: &str) -> Value {
    json!({"architecture":"arm64","os":"linux","config":{"Labels":{"org.opencontainers.image.revision":r.revision,"sh.horde.tree":tree,"sh.horde.recipe":publish::recipe_identity(r).unwrap(),"sh.horde.component":"signals"}}})
}
struct Backend {
    images: std::cell::RefCell<std::collections::VecDeque<Option<(Value, String)>>>,
    calls: std::cell::RefCell<Vec<Vec<String>>>,
    admitted: bool,
}
impl Backend {
    fn new(images: Vec<Option<(Value, String)>>, admitted: bool) -> Self {
        Self {
            images: std::cell::RefCell::new(images.into()),
            calls: Default::default(),
            admitted,
        }
    }
}
impl publish::Backend for Backend {
    fn inspect(&self, _: &Request, _: &str) -> Result<Option<(Value, String)>> {
        Ok(self
            .images
            .borrow_mut()
            .pop_front()
            .expect("unexpected inspection"))
    }
    fn admit(&self, _: &str, _: &Path) -> Result<()> {
        anyhow::ensure!(self.admitted, "admission held");
        Ok(())
    }
    fn available(&self, _: &Path) -> Result<u64> {
        Ok(8 << 30)
    }
    fn docker(&self, args: &[String], _: Option<&Path>) -> Result<()> {
        self.calls.borrow_mut().push(args.to_vec());
        Ok(())
    }
}
#[test]
fn existing_verified_artifact_reuses_without_admission_or_build() {
    let (_temp, r, tree) = fixture();
    let backend = Backend::new(
        vec![Some((
            image(&r, &tree),
            format!("sha256:{}", "c".repeat(64)),
        ))],
        false,
    );
    let receipt = publish::publish_with(&r, &backend).unwrap();
    assert_eq!(receipt["reused"], true);
    assert!(backend.calls.borrow().is_empty());
    assert!(r.receipt.exists());
    assert!(publish::publish_with(&r, &backend).is_err());
}
#[test]
fn new_artifact_requires_admission_and_verifies_registry_after_push() {
    let (_temp, r, tree) = fixture();
    let backend = Backend::new(
        vec![
            None,
            Some((image(&r, &tree), format!("sha256:{}", "d".repeat(64)))),
        ],
        true,
    );
    let receipt = publish::publish_with(&r, &backend).unwrap();
    assert_eq!(receipt["reused"], false);
    let calls = backend.calls.borrow();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0][0], "buildx");
    assert!(calls[0].contains(&"linux/arm64".into()));
    assert!(calls[0].contains(&format!("sh.horde.tree={tree}")));
    assert_eq!(calls[1][0], "push");
}
#[test]
fn denied_admission_and_wrong_provenance_leave_no_receipt() {
    let (_temp, r, tree) = fixture();
    let denied = Backend::new(vec![None], false);
    assert!(publish::publish_with(&r, &denied).is_err());
    assert!(denied.calls.borrow().is_empty());
    assert!(!r.receipt.exists());
    let mut wrong = image(&r, &tree);
    wrong["architecture"] = json!("amd64");
    let backend = Backend::new(
        vec![Some((wrong, format!("sha256:{}", "c".repeat(64))))],
        true,
    );
    assert!(publish::publish_with(&r, &backend).is_err());
    assert!(!r.receipt.exists());
}
#[test]
fn source_archive_rejects_committed_symlinks() {
    let (temp, r, _) = fixture();
    std::os::unix::fs::symlink("/etc/passwd", r.repo.join("link")).unwrap();
    git(&r.repo, &["add", "link"]);
    git(&r.repo, &["commit", "-qm", "link"]);
    let revision = git(&r.repo, &["rev-parse", "HEAD"]);
    let out = temp.path().join("out");
    fs::create_dir(&out).unwrap();
    assert!(source::archive(&r.repo, &revision, &out).is_err());
}
#[test]
fn invalid_build_arguments_never_reach_backend() {
    let (_temp, mut r, _) = fixture();
    let backend = Backend::new(vec![], true);
    r.build_args.insert("SOURCE_DATE_EPOCH".into(), "1".into());
    assert!(publish::publish_with(&r, &backend).is_err());
    r.build_args.clear();
    r.build_args
        .insert("bad-key".into(), "private-secret".into());
    let error = publish::publish_with(&r, &backend).unwrap_err().to_string();
    assert!(!error.contains("private-secret"));
    assert!(backend.calls.borrow().is_empty());
}
#[test]
fn registry_verifies_actual_config_bytes_and_manifest_digest() {
    use sha2::{Digest, Sha256};
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let config = json!({"architecture":"arm64","os":"linux"}).to_string();
    let config_digest = format!("sha256:{:x}", Sha256::digest(config.as_bytes()));
    let manifest = json!({"config":{"digest":config_digest}}).to_string();
    let expected = format!("sha256:{:x}", Sha256::digest(manifest.as_bytes()));
    let thread = std::thread::spawn(move || {
        for body in [manifest, config] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            assert!(stream.read(&mut buf).unwrap() > 0);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    });
    let (image, digest) =
        registry::inspect_at(&format!("http://{address}"), "system/signals", "test")
            .unwrap()
            .unwrap();
    assert_eq!(image["architecture"], "arm64");
    assert_eq!(digest, expected);
    thread.join().unwrap();
}

#[test]
fn bad_requests_and_scopes_fail_before_build() {
    let (_temp, base, _) = fixture();
    let backend = Backend::new(vec![], true);
    for min in [0, 3, u64::MAX] {
        let mut r = base.clone();
        r.min_free_gib = min;
        assert!(publish::publish_with(&r, &backend).is_err());
    }
    let mut r = base.clone();
    r.target = Some("bad target".into());
    assert!(publish::publish_with(&r, &backend).is_err());
    r = base.clone();
    r.revision = "main".into();
    assert!(publish::publish_with(&r, &backend).is_err());
    r = base.clone();
    r.registry = "localhost:17450".into();
    assert!(publish::publish_with(&r, &backend).is_err());
    assert!(backend.calls.borrow().is_empty());
}
#[test]
fn bad_request_files_are_redacted_and_bounded() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("input.json");
    fs::write(&path, "private-secret invalid json").unwrap();
    assert!(
        !run(&path)
            .unwrap_err()
            .to_string()
            .contains("private-secret")
    );
    fs::write(&path, vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert!(
        run(&path)
            .unwrap_err()
            .to_string()
            .contains("exceeds limit")
    );
}
#[test]
fn registry_missing_and_redirect_responses_are_not_followed() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    for code in [404, 302, 401] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            assert!(stream.read(&mut buf).unwrap() > 0);
            write!(stream,"HTTP/1.1 {code} Test\r\nLocation: http://127.0.0.1:1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let result = registry::inspect_at(&origin, "system/signals", "test");
        if code == 404 {
            assert!(result.unwrap().is_none());
        } else {
            assert!(result.is_err());
        }
        server.join().unwrap();
    }
}
#[test]
fn recipe_hash_preserves_published_unicode_identity() {
    let mut r = request();
    r.build_args.insert("FEATURE".into(), "café 🚀".into());
    assert_eq!(
        publish::recipe_identity(&r).unwrap(),
        "fa9e2edb637664e066ff71bf0e25850adc360a6bca017fc6b9d0494a6f01ce29"
    );
}

#[test]
fn build_request_resolves_paths_relative_to_manifest_without_using_working_directory() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("request.json");
    let mut value = serde_json::to_value(request()).unwrap();
    value["repo"] = json!("repo");
    value["receipt"] = json!("output/receipt.json");
    value["state_dir"] = json!("state");
    value.as_object_mut().unwrap().remove("dockerfile");
    value.as_object_mut().unwrap().remove("min_free_gib");
    fs::write(&path, value.to_string()).unwrap();
    let value = dispatch(&path, |r| {
        assert_eq!(r.repo, temp.path().join("repo"));
        assert_eq!(r.state_dir, temp.path().join("state"));
        assert_eq!(r.receipt, temp.path().join("output/receipt.json"));
        assert_eq!(r.dockerfile, "Dockerfile");
        assert_eq!(r.min_free_gib, 4);
        Ok(json!({"checked":true}))
    })
    .unwrap();
    assert_eq!(value["checked"], true);
}
#[test]
fn source_commands_bound_output_and_redact_failed_processes() {
    let args = |text: &str| ["-c".into(), text.into()];
    assert!(source::command("/no-such-program", &[], None, false).is_err());
    assert!(source::command("/bin/sh", &args("printf '\\377'"), None, false).is_err());
    let error = source::command(
        "/bin/sh",
        &args("echo private-secret >&2; exit 2"),
        None,
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(!error.contains("private-secret"));
    assert!(source::command("/bin/sh", &args("head -c 1048577 /dev/zero"), None, false).is_err());
    assert_eq!(
        source::command("/bin/sh", &args("echo suppressed"), None, true).unwrap(),
        ""
    );
}
