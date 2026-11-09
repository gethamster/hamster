//! Validation eval: "validated" means a command the runtime recorded, with its
//! exit code, code revision and environment. A sandbox without the toolchain,
//! a failing command, stale evidence or a model-written claim never validates.
use serde_json::json;
use std::path::PathBuf;
use system_agent::{
    knowledge_files::Complete,
    validation::{self, Run},
};

struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    /// A committed git workspace and a bin directory holding only `sh`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let s = Self { dir };
        std::fs::create_dir_all(s.workspace()).unwrap();
        std::fs::create_dir_all(s.bin()).unwrap();
        std::os::unix::fs::symlink("/bin/sh", s.bin().join("sh")).unwrap();
        s.git(&["init", "-q"]);
        std::fs::write(s.workspace().join("README"), "v1").unwrap();
        s.commit();
        s
    }
    fn root(&self) -> PathBuf {
        self.dir.path().join("state")
    }
    fn workspace(&self) -> PathBuf {
        self.dir.path().join("app")
    }
    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }
    fn path(&self) -> String {
        self.bin().display().to_string()
    }
    fn git(&self, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(self.workspace())
            .args([
                "-c",
                "user.name=eval",
                "-c",
                "user.email=eval@example.invalid",
            ])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }
    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "change"]);
    }
    async fn run(&self, id: &str, command: &[&str]) -> anyhow::Result<validation::Record> {
        let input = Run {
            operation_id: id.into(),
            command: command.iter().map(|s| (*s).into()).collect(),
            directory: None,
        };
        validation::run(&self.root(), &self.workspace(), &self.path(), &[], &input).await
    }
    fn cite(&self, ids: &[&str]) -> anyhow::Result<()> {
        let ids: Vec<String> = ids.iter().map(|s| (*s).into()).collect();
        validation::ensure_current(&self.root(), &self.workspace(), &ids)
    }
}

fn workspace_key(s: &Sandbox) -> String {
    s.workspace().display().to_string()
}

#[tokio::test]
async fn pytest_in_a_sandbox_without_python_records_the_missing_toolchain() {
    let s = Sandbox::new();
    let direct = s.run("pytest-direct", &["pytest", "-q"]).await.unwrap();
    assert_eq!(direct.missing_toolchain.as_deref(), Some("pytest"));
    assert_eq!(
        direct.exit_code, None,
        "nothing ran, so there is no exit code"
    );
    assert!(!direct.passed());

    // Through a shell the missing tool surfaces as exit 127 and is still named.
    let shell = s
        .run("pytest-shell", &["sh", "-c", "pytest -q"])
        .await
        .unwrap();
    assert_eq!(shell.missing_toolchain.as_deref(), Some("pytest"));
    assert!(!shell.passed());

    let refused = s.cite(&["pytest-direct"]).unwrap_err().to_string();
    assert!(refused.contains("`pytest` is not installed"), "{refused}");
    assert!(s.cite(&["pytest-shell"]).is_err());
}

#[tokio::test]
async fn a_failing_command_is_recorded_with_its_exit_code_and_cannot_be_cited() {
    let s = Sandbox::new();
    let failed = s
        .run("tests-fail", &["sh", "-c", "echo '1 failed'; exit 3"])
        .await
        .unwrap();
    assert_eq!(failed.exit_code, Some(3));
    assert_eq!(failed.missing_toolchain, None);
    assert!(failed.output_tail.contains("1 failed"));
    assert!(
        s.cite(&["tests-fail"])
            .unwrap_err()
            .to_string()
            .contains("did not pass")
    );
}

#[tokio::test]
async fn a_passing_run_records_command_exit_revision_and_environment() {
    let s = Sandbox::new();
    let passed = s.run("tests-pass", &["sh", "-c", "echo ok"]).await.unwrap();
    assert!(passed.passed());
    assert_eq!(passed.command, ["sh", "-c", "echo ok"]);
    let revision = &passed.revisions[&workspace_key(&s)];
    assert_eq!(revision.commit.len(), 40);
    let tree = std::process::Command::new("git")
        .arg("-C")
        .arg(s.workspace())
        .args(["rev-parse", "HEAD^{tree}"])
        .output()
        .unwrap();
    assert_eq!(revision.tree, String::from_utf8_lossy(&tree.stdout).trim());
    assert!(!revision.dirty);
    assert_eq!(
        passed.environment["toolchain"],
        json!(s.bin().join("sh").display().to_string())
    );
    assert!(
        passed.environment["os"]
            .as_str()
            .is_some_and(|os| !os.is_empty())
    );
    assert!(passed.finished_at >= passed.started_at);
    s.cite(&["tests-pass"]).unwrap();
}

#[tokio::test]
async fn evidence_from_an_earlier_revision_does_not_validate_the_final_code() {
    let s = Sandbox::new();
    // Untracked output a test run leaves behind does not invalidate it.
    let cache = ": > .coverage";
    s.run("before-change", &["sh", "-c", cache]).await.unwrap();
    s.cite(&["before-change"]).unwrap();
    std::fs::write(s.workspace().join("README"), "v2").unwrap();
    // Uncommitted changes already differ from what was validated.
    assert!(s.cite(&["before-change"]).is_err());
    s.commit();
    let stale = s.cite(&["before-change"]).unwrap_err().to_string();
    assert!(stale.contains("rerun validation"), "{stale}");
    s.run("after-change", &["sh", "-c", "exit 0"])
        .await
        .unwrap();
    s.cite(&["after-change"]).unwrap();
}

#[tokio::test]
async fn an_operation_replays_its_record_and_never_names_another_command() {
    let s = Sandbox::new();
    let counter = s.dir.path().join("count");
    let script = format!("echo x >> '{}'", counter.display());
    let first = s.run("replayed", &["sh", "-c", &script]).await.unwrap();
    let replay = s.run("replayed", &["sh", "-c", &script]).await.unwrap();
    assert_eq!(first.finished_at, replay.finished_at);
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap(),
        "x\n",
        "ran once"
    );
    assert!(s.run("replayed", &["sh", "-c", "exit 0"]).await.is_err());
}

#[test]
fn the_model_cannot_write_its_own_validation_evidence() {
    // The old free-text claim is no longer an accepted completion field.
    assert!(
        serde_json::from_value::<Complete>(json!({
            "operationId":"done","summary":"Added the parser.","validation":"pytest: 12 passed"
        }))
        .is_err()
    );
    // Nor can a completion inline a fabricated record instead of citing one.
    assert!(
        serde_json::from_value::<Complete>(json!({
            "operationId":"done","summary":"Added the parser.",
            "validationRuns":[{"command":["pytest"],"exitCode":0}]
        }))
        .is_err()
    );
    // A run request names a command only; outcomes come from the runtime.
    assert!(
        serde_json::from_value::<Run>(json!({
            "operationId":"run","command":["pytest"],"exitCode":0
        }))
        .is_err()
    );
    let cited: Complete = serde_json::from_value(json!({
        "operationId":"done","summary":"Added the parser.","validationRuns":["tests-pass"]
    }))
    .unwrap();
    assert_eq!(cited.validation_runs, ["tests-pass"]);
}

#[tokio::test]
async fn an_unrecorded_run_cannot_be_cited() {
    let s = Sandbox::new();
    let missing = s.cite(&["never-ran"]).unwrap_err().to_string();
    assert!(missing.contains("not recorded"), "{missing}");
}
