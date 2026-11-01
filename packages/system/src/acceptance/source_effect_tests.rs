use super::*;
use std::cell::RefCell;

struct Effects {
    workspace_head: String,
    remote_head: String,
    calls: RefCell<Vec<String>>,
    reject_push: bool,
}
impl SourceIo for Effects {
    fn git(&self, repo: &Path, args: &[&str], token: Option<&str>) -> Result<String> {
        self.calls
            .borrow_mut()
            .push(format!("git {}", args.join(" ")));
        if args.first() == Some(&"push") {
            assert_eq!(args, &["push", "origin", "main"]);
            assert_eq!(token, Some("fixture-private-git-token"));
            ensure!(!self.reject_push, "fixture push rejected");
            return Ok(String::new());
        }
        if args.first() == Some(&"ls-remote") {
            assert_eq!(token, Some("fixture-private-git-token"));
            return Ok(format!("{}\trefs/heads/main", self.remote_head));
        }
        git(repo, args, token)
    }
    fn compose(&self, driver: &Acceptance, args: &[&str]) -> Result<String> {
        self.calls
            .borrow_mut()
            .push(format!("compose {} {}", driver.scope, args.join(" ")));
        Ok(self.workspace_head.clone())
    }
    fn register_git(&self, driver: &Acceptance) -> Result<()> {
        assert_eq!(driver.scope, "local");
        self.calls.borrow_mut().push("register local".into());
        Ok(())
    }
    fn record(
        &self,
        driver: &mut Acceptance,
        stage: &str,
        _: Instant,
        identity: Value,
    ) -> Result<Value> {
        self.calls.borrow_mut().push(format!("record {stage}"));
        if driver.scope == "standalone" {
            driver.receipt["identity"] = identity.clone();
        } else {
            driver.receipt["projects"][&driver.project] = identity.clone();
        }
        let mut entry = identity.clone();
        entry["stage"] = json!(stage);
        driver.receipt["stages"].as_array_mut().unwrap().push(entry);
        driver.save()?;
        Ok(identity)
    }
}
fn effects(head: &str) -> Effects {
    Effects {
        workspace_head: head.into(),
        remote_head: head.into(),
        calls: RefCell::new(Vec::new()),
        reject_push: false,
    }
}
fn driver(scope: &str) -> (tempfile::TempDir, Acceptance) {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("credentials.json"),
        json!({"scope":scope,"git_operator":"fixture-private-git-token"}).to_string(),
    )
    .unwrap();
    let driver = Acceptance::new(
        scope,
        if scope == "local" { "hello" } else { "system" },
        directory.path(),
        "fixture",
    )
    .unwrap();
    (directory, driver)
}
fn studio_fixture(driver: &Acceptance) -> String {
    let source = driver.state.join("fixture-source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("main.go"), "package main\nfunc main() {}\n").unwrap();
    let recipe = driver.state.join("fixture.Dockerfile");
    fs::write(
        &recipe,
        format!(
            "FROM golang@sha256:{} AS checks\nFROM gcr.io/distroless/static-debian12@sha256:{}\n",
            "a".repeat(64),
            "b".repeat(64)
        ),
    )
    .unwrap();
    let head =
        seed_repository(&driver.state.join("repositories/system"), &source, &recipe).unwrap();
    fs::write(
        driver.state.join("system-seed.json"),
        json!({"project_id":driver.project_id,"seed_commit":head}).to_string(),
    )
    .unwrap();
    head
}

#[test]
fn local_seed_registers_before_push_and_replays_without_replacing_source() {
    let (_directory, mut driver) = driver("local");
    let io = effects(&"a".repeat(40));
    let first = driver.seed_with(&io).unwrap();
    assert!(valid_sha(text(&first, "commit_sha").unwrap()));
    assert!(valid_sha(text(&first, "tree_sha").unwrap()));
    let calls = io.calls.borrow();
    assert!(
        calls
            .iter()
            .position(|call| call == "register local")
            .unwrap()
            < calls
                .iter()
                .position(|call| call == "git push origin main")
                .unwrap()
    );
    assert!(
        calls
            .iter()
            .any(|call| call == "git remote add origin http://127.0.0.1:17405/local/hello.git")
    );
    drop(calls);
    assert_eq!(driver.seed_with(&io).unwrap(), first);
    let repo = driver.state.join("repositories/hello");
    assert_eq!(
        fs::metadata(&repo).unwrap().permissions().mode() & 0o777,
        0o700
    );
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "http://127.0.0.1:9999/foreign.git",
        ],
        None,
    )
    .unwrap();
    let held = effects(&"a".repeat(40));
    assert!(
        driver
            .seed_with(&held)
            .unwrap_err()
            .to_string()
            .contains("remote differs")
    );
    assert!(
        !held
            .calls
            .borrow()
            .iter()
            .any(|call| call.starts_with("git push"))
    );
}

#[test]
fn failed_seed_push_cannot_record_success() {
    let (_directory, mut driver) = driver("local");
    let mut io = effects(&"a".repeat(40));
    io.reject_push = true;
    assert!(driver.seed_with(&io).is_err());
    assert!(driver.receipt["stages"].as_array().unwrap().is_empty());
}

#[test]
fn studio_workspace_binds_seed_commit_receipt_remote_and_scoped_git_proxy() {
    let (_directory, mut driver) = driver("standalone");
    let head = studio_fixture(&driver);
    let io = effects(&head);
    assert_eq!(driver.workspace_with(&io).unwrap()["commit_sha"], head);
    let calls = io.calls.borrow();
    assert!(
        calls.iter().any(|call| call
            == "git ls-remote http://127.0.0.1:17305/standalone/system.git refs/heads/main")
    );
    assert!(
        calls
            .iter()
            .any(|call| call.contains("compose standalone exec -T deliver sh -c")
                && call.ends_with("-- /workspace/system http://deliver-bridge:8090/git/system"))
    );
    assert_eq!(driver.receipt["stages"][0]["stage"], "seed_verified");
    assert_eq!(driver.receipt["stages"][1]["stage"], "workspace_ready");
}

#[test]
fn studio_seed_and_workspace_mismatch_gates_never_record_ready() {
    for kind in [
        "remote",
        "receipt-project",
        "receipt-commit",
        "workspace",
        "dirty",
        "branch",
        "recipe",
        "missing",
    ] {
        let (_directory, mut driver) = driver("standalone");
        let head = studio_fixture(&driver);
        let mut io = effects(&head);
        let repo = driver.state.join("repositories/system");
        match kind {
            "remote" => io.remote_head = "b".repeat(40),
            "workspace" => io.workspace_head = "b".repeat(40),
            "receipt-project" | "receipt-commit" => {
                let mut receipt = read_json(&driver.state.join("system-seed.json")).unwrap();
                receipt[if kind == "receipt-project" {
                    "project_id"
                } else {
                    "seed_commit"
                }] = json!("wrong");
                fs::write(driver.state.join("system-seed.json"), receipt.to_string()).unwrap();
            }
            "dirty" => fs::write(repo.join("main.go"), "modified").unwrap(),
            "branch" => {
                git(&repo, &["checkout", "-b", "other"], None).unwrap();
            }
            "recipe" => {
                fs::write(
                    repo.join("Dockerfile"),
                    "FROM golang:latest\nFROM scratch\n",
                )
                .unwrap();
                git(&repo, &["add", "Dockerfile"], None).unwrap();
                git(&repo, &["commit", "-m", "bad recipe"], None).unwrap();
                io.remote_head = git(&repo, &["rev-parse", "HEAD"], None).unwrap();
                fs::write(
                    driver.state.join("system-seed.json"),
                    json!({"project_id":driver.project_id,"seed_commit":io.remote_head})
                        .to_string(),
                )
                .unwrap();
            }
            "missing" => {
                fs::rename(repo.join(".git"), repo.join("hidden-git")).unwrap();
            }
            _ => unreachable!(),
        }
        assert!(driver.workspace_with(&io).is_err(), "{kind}");
        assert!(
            !driver.receipt["stages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["stage"] == "workspace_ready"),
            "{kind}"
        );
    }
}

#[test]
fn local_workspace_and_read_only_tree_commands_keep_exact_project_and_run_paths() {
    let (_directory, mut driver) = driver("local");
    let io = effects(&"a".repeat(40));
    driver.workspace_with(&io).unwrap();
    assert!(
        io.calls
            .borrow()
            .iter()
            .any(|call| call.ends_with("-- /workspace/hello http://deliver-bridge:8090/git/hello"))
    );
    assert_eq!(
        driver
            .integrated_tree_with("run-1", &"b".repeat(40), &io)
            .unwrap(),
        "a".repeat(40)
    );
    assert!(io.calls.borrow().iter().any(|call| call.contains(&format!(
        "git -C /data/horde/projects/{}/workspaces/run-1/integrated rev-parse {}^{{tree}}",
        driver.project_id,
        "b".repeat(40)
    ))));
    for bad in [".", "..", "../escape", "run/other"] {
        assert!(
            driver
                .integrated_tree_with(bad, &"b".repeat(40), &io)
                .is_err()
        );
    }
    let bad = effects("not-a-sha");
    assert!(driver.workspace_with(&bad).is_err());
    assert!(
        driver
            .integrated_tree_with("run-1", &"b".repeat(40), &bad)
            .is_err()
    );
    driver.project = "../other".into();
    assert!(driver.workspace_with(&io).is_err());
}

#[test]
fn command_generation_binds_compose_scope_and_keeps_git_credentials_out_of_arguments() {
    let (_directory, driver) = driver("standalone");
    let command = compose_command(
        &driver,
        &["exec", "-T", "deliver", "git", "status", "--porcelain"],
    );
    assert_eq!(command.get_program(), "docker");
    let args = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        &args[..4],
        &["compose", "--project-name", "hamster-standalone", "--file"]
    );
    assert_eq!(Path::new(args[4]), driver.state.join("compose.json"));
    assert_eq!(
        &args[5..],
        &["exec", "-T", "deliver", "git", "status", "--porcelain"]
    );
    let head = studio_fixture(&driver);
    // This authenticates only a local rev-parse; no remote or provider is contacted.
    assert_eq!(
        git(
            &driver.state.join("repositories/system"),
            &["rev-parse", "HEAD"],
            Some("fixture-private-git-token")
        )
        .unwrap(),
        head
    );
    let io = effects(&head);
    let workspace = format!(
        "/workspace/.horde-workspaces/{}/run-1/worker-1",
        driver.project_id
    );
    assert_eq!(io.head(&driver, &workspace).unwrap(), head);
    assert!(
        io.calls
            .borrow()
            .iter()
            .any(|call| call.ends_with(&format!("git -C {workspace} rev-parse HEAD^{{commit}}")))
    );
    assert!(effects("wrong").head(&driver, &workspace).is_err());
}
