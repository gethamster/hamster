//! The acceptance document is mounted read-only. Freeze it once before the first
//! coding attempt and judge a fresh copy of that same SQLite snapshot each turn.
//! Studio retains the snapshot hash outside the coding sandbox.
use super::*;
use sha2::{Digest, Sha256};

const PROGRAM: &str = "/sandbox/.system-agent/bin/oss-verdict";

pub(crate) fn required(status: &Value) -> bool {
    verdict_enabled(status) && status["scopeBinding"]["verdictContract"].is_object()
}

fn pin(status: &Value) -> anyhow::Result<&str> {
    status["scopeBinding"]["scope"]["contentSha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("The accepted scope has no valid SHA-256")
}

fn document(status: &Value, knowledge: &Path) -> anyhow::Result<PathBuf> {
    let path = Path::new(
        status["scopeBinding"]["scope"]["path"]
            .as_str()
            .context("Missing scope path")?,
    );
    ensure!(
        path.extension().is_some_and(|e| e == "md")
            && path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "Invalid path for the accepted scope"
    );
    Ok(knowledge.join(path))
}

pub(crate) fn command(
    status: &Value,
    directories: &[PathBuf],
    run_id: Option<String>,
) -> anyhow::Result<Run> {
    let file = document(status, Path::new("/sandbox/knowledge"))?;
    let project = status["scopeBinding"]["verdictContract"]["project"]
        .as_str()
        .context("Missing contract project")?;
    // The post-coding report can name any checks. It cannot redirect the
    // accepted contract to another repository.
    let directory = match receipt(status) {
        Ok(saved) => PathBuf::from(
            saved["environment"]["workingDirectory"]
                .as_str()
                .context("The freeze did not record a checkout")?,
        ),
        Err(_) => match directories {
            [only] => only.clone(),
            _ => directories
                .iter()
                .find(|d| d.file_name().is_some_and(|name| name == project))
                .context("The task contract must identify one checked-out repository")?
                .clone(),
        },
    };
    let action = if run_id.is_some() { "run" } else { "freeze" };
    Ok(Run {
        operation_id: run_id.unwrap_or(format!("scope-freeze:{}", pin(status)?)),
        command: vec![
            PROGRAM.into(),
            action.into(),
            "--contract".into(),
            file.display().to_string(),
        ],
        directory: Some(directory),
        frozen_contract_path: Some(file),
    })
}

pub(crate) fn receipt(status: &Value) -> anyhow::Result<&Value> {
    let pin = pin(status)?;
    let id = format!("scope-freeze:{pin}");
    status["validationRuns"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| {
            r["operationId"] == id
                && r["command"][0] == PROGRAM
                && r["command"][1] == "freeze"
                && r["exitCode"] == 0
                && r["missingToolchain"].is_null()
                && r["environment"]["verdictTrusted"] == true
                && r["environment"]["verdictScope"] == pin
                && r["environment"]["verdictStoreSha256"].is_string()
        })
        .context("Run delivery_run to freeze the accepted contract before coding")
}

pub(super) fn snapshot(
    root: &Path,
    status: &Value,
    environment: &Value,
) -> anyhow::Result<Vec<u8>> {
    let scope = pin(status)?;
    let bytes = std::fs::read(root.join(format!("scope-{scope}.db"))).context(
        "The pre-coding freeze is missing from this sandbox and was not carried over. Freeze the accepted scope again, or reject the change and start a new thread",
    )?;
    ensure!(
        environment["verdictStoreSha256"] == format!("{:x}", Sha256::digest(&bytes)),
        "The pre-coding freeze has changed"
    );
    Ok(bytes)
}

pub(super) fn observed(workspace: &Path, directory: &Path) -> BTreeMap<String, Revision> {
    let mut all = revisions(workspace);
    if let Some(rev) = all.get_mut(&directory.display().to_string()) {
        rev.dirty |= git(
            directory,
            &["status", "--porcelain", "--untracked-files=normal"],
        )
        .is_none_or(|s| !s.trim().is_empty());
    }
    all
}

pub(super) async fn execute(
    root: &Path,
    workspace: &Path,
    directory: &Path,
    trace: &[(String, String)],
    input: &Run,
    status: &Value,
) -> anyhow::Result<Record> {
    let mut record = Record {
        operation_id: input.operation_id.clone(),
        command: input.command.clone(),
        exit_code: None,
        missing_toolchain: None,
        revisions: observed(workspace, directory),
        environment: json!({"workingDirectory":directory,"os":os(),"verdictTrusted":false}),
        verdict_payload: None,
        output_tail: String::new(),
        started_at: now(),
        finished_at: 0,
    };
    if let Err(error) = judge(
        root,
        directory,
        Path::new("/sandbox/knowledge"),
        trace,
        status,
        &mut record,
    )
    .await
    {
        record.output_tail = report_tail(&format!(
            "Verdict could not validate the accepted scope. {error:#}"
        ));
        record.environment["verdictTrusted"] = json!(false);
    }
    if record.revisions != observed(workspace, directory) {
        record.revisions.clear();
        record.verdict_payload = None;
        record.environment["verdictTrusted"] = json!(false);
        record.output_tail = "Checkout changed during Verdict validation.".into();
    }
    if record.command[1] == "freeze" && !record.passed() {
        // Retain the failure without occupying the immutable successful receipt.
        // A restored toolchain can retry while there is still no coding attempt.
        record.operation_id = format!("scope-freeze-failed:{}", uuid::Uuid::new_v4());
    }
    record.finished_at = now();
    store(root, &record)?;
    Ok(record)
}

async fn judge(
    root: &Path,
    directory: &Path,
    knowledge: &Path,
    trace: &[(String, String)],
    status: &Value,
    record: &mut Record,
) -> anyhow::Result<()> {
    let scope = pin(status)?;
    let file = document(status, knowledge)?;
    let freeze = record.command[1] == "freeze";
    ensure!(
        record.command[2] == "--contract" && Path::new(&record.command[3]) == file,
        "Expected the bound scope"
    );
    ensure!(
        record
            .revisions
            .get(&directory.display().to_string())
            .is_some_and(|r| !r.dirty),
        "The checkout must be clean"
    );
    let body = std::fs::read(&file).context("Read the accepted scope")?;
    ensure!(
        format!("{:x}", Sha256::digest(&body)) == scope,
        "The document differs from the accepted scope"
    );
    let Some(binary) = resolve(&record.command[0], SANDBOX_PATH) else {
        record.missing_toolchain = Some("oss-verdict".into());
        bail!("oss-verdict is not available");
    };
    let temp = tempfile::tempdir()?;
    let database = temp.path().join("verdict.db");
    let frozen_path = root.join(format!("scope-{scope}.db"));
    if freeze {
        ensure!(
            status["codingAttempts"]
                .as_array()
                .is_none_or(Vec::is_empty),
            "Cannot freeze after a coding attempt has started"
        );
    } else {
        let previous = &receipt(status)?["environment"];
        ensure!(
            previous["workingDirectory"] == record.environment["workingDirectory"],
            "The task targets a different checkout"
        );
        let bytes = snapshot(root, status, previous)?;
        record.environment["verdictStoreSha256"] = previous["verdictStoreSha256"].clone();
        std::fs::write(&database, bytes)?;
    }
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(&record.command[1..])
        .current_dir(directory)
        .env_clear()
        .envs(crate::sandbox_env::command_env(
            Some(&root.join("home")),
            std::env::vars(),
        ))
        .envs(trace.iter().cloned())
        .env("PATH", SANDBOX_PATH)
        .env("CI", "1")
        .env("XDG_CACHE_HOME", temp.path())
        .env(
            "OSS_VERDICT_STORE",
            format!("sqlite://{}", database.display()),
        )
        .kill_on_drop(true);
    for (key, field) in [
        ("OSS_VERDICT_MODEL", "codingModel"),
        ("OSS_VERDICT_HARNESS", "codingAgent"),
    ] {
        if let Some(value) = status[field].as_str() {
            cmd.env(key, value);
        }
    }
    if !freeze {
        cmd.args(["--format", "json", "--no-reuse"]);
    }
    let out = capture(&mut cmd, TIMEOUT, Purpose::Verdict)
        .await?
        .context("Verdict timed out")?;
    record.exit_code = out.status.code();
    let (
        Stream::Verdict {
            text: stdout,
            truncated: false,
        },
        Stream::Verdict {
            text: stderr,
            truncated: false,
        },
    ) = (out.stdout, out.stderr)
    else {
        bail!("Verdict output was incomplete")
    };
    record.output_tail = report_tail(&stderr);
    if !verdict_hash_matches(&stderr, Some(scope)) {
        return Ok(());
    }
    // Preserve the attestation even when progress lines outgrow the output tail.
    if !verdict_hash_matches(&record.output_tail, Some(scope)) {
        let source = stderr
            .lines()
            .find(|l| l.starts_with("oss-verdict: contract source: "))
            .context("Missing scope hash")?;
        record.output_tail = report_tail(&format!("{}\n{source}", record.output_tail));
    }
    if freeze {
        ensure!(out.status.success(), "Verdict refused the contract");
        checkpoint(&database).await?;
        ensure!(
            !database
                .with_extension("db-wal")
                .metadata()
                .is_ok_and(|m| m.len() > 0),
            "Verdict did not finish checkpointing the frozen contract"
        );
        let bytes = std::fs::read(&database)?;
        record.environment["verdictStoreSha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
        std::fs::create_dir_all(root)?;
        let mut staged = tempfile::NamedTempFile::new_in(root)?;
        std::io::Write::write_all(&mut staged, &bytes)?;
        staged.persist(&frozen_path)?;
        record.output_tail = report_tail(&format!("{}\n{}", stdout.trim(), record.output_tail));
    } else {
        let verdict: Value = serde_json::from_str(&stdout).context("Missing task judgment")?;
        let reports = read_reports(&database)
            .await
            .context("Missing task evidence")?;
        ensure!(
            reports.as_array().is_some_and(|r| r.len() == 1)
                && reports[0]["verdict"]["decision"] == verdict["decision"]
                && reports[0]["verdict"]["artifact_digest"] == verdict["artifact_digest"]
                && matches!(
                    (record.exit_code, verdict["decision"].as_str()),
                    (Some(0), Some("accept"))
                        | (Some(1), Some("reject"))
                        | (Some(2), Some("gather_evidence"))
                ),
            "Task judgment and evidence disagree"
        );
        let payload = json!({"verdicts":[verdict],"reports":reports});
        ensure!(
            payload.to_string().len() <= 900_000,
            "Task evidence exceeds the recording limit"
        );
        record.verdict_payload = Some(payload);
    }
    record.environment["verdictTrusted"] = json!(true);
    Ok(())
}

// SQLite may leave committed pages in a WAL after the CLI exits. Checkpoint them
// before copying the database, and fail closed if another connection prevents it.
async fn checkpoint(database: &Path) -> anyhow::Result<()> {
    let mut command = tokio::process::Command::new("/usr/bin/python3");
    command
        .args(["-I", "-c", include_str!("verdict_checkpoint.py")])
        .arg(database)
        .env_clear();
    let result = capture(&mut command, VERSION_TIMEOUT, Purpose::Verdict)
        .await?
        .context("Verdict checkpoint timed out")?;
    ensure!(
        result.status.success(),
        "Verdict could not checkpoint the frozen contract"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = "dcd1d82cc95bb6108c2a3db4f64b79575511e4cdbbdc292e3f72d3e507de4b45";

    fn sandbox_with_store(root: &Path, store: &[u8]) {
        let app = root.join("app");
        std::fs::create_dir_all(&app).unwrap();
        for args in [vec!["init", "-q", "-b", "main"], vec!["add", "-A"]] {
            crate::code_checkpoint::git(&app, &args).unwrap();
        }
        std::fs::write(app.join("a.txt"), "a").unwrap();
        crate::code_checkpoint::git(&app, &["add", "-A"]).unwrap();
        crate::code_checkpoint::git(
            &app,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "a",
            ],
        )
        .unwrap();
        std::fs::create_dir_all(root.join(".coding")).unwrap();
        std::fs::write(root.join(format!(".coding/scope-{PIN}.db")), store).unwrap();
    }

    fn placed(archive: &crate::code_checkpoint::Archive, dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("part-0000"), &archive.bytes).unwrap();
        std::fs::write(
            dir.join("checkpoint.json"),
            json!({"id":"c1","digest":archive.digest,"parts":1}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn scope_store_survives_the_checkpoint_to_a_new_generation() {
        let temp = tempfile::tempdir().unwrap();
        let (first, second) = (temp.path().join("one"), temp.path().join("two"));
        sandbox_with_store(&first, b"frozen verdict store");
        let archive = crate::code_checkpoint::capture(&first).unwrap().unwrap();
        placed(&archive, &temp.path().join("placed"));
        std::fs::create_dir_all(&second).unwrap();
        let report = crate::code_checkpoint::restore(&temp.path().join("placed"), &second);
        assert_eq!(report["scopeStores"][0], format!("scope-{PIN}.db"));
        let status = json!({"scopeBinding":{"scope":{"contentSha256":PIN}}});
        let environment =
            json!({"verdictStoreSha256": format!("{:x}", Sha256::digest(b"frozen verdict store"))});
        let bytes = snapshot(&second.join(".coding"), &status, &environment).unwrap();
        assert_eq!(bytes, b"frozen verdict store");
        // A second restore never replaces what the new generation already has.
        std::fs::write(second.join(format!(".coding/scope-{PIN}.db")), "changed").unwrap();
        crate::code_checkpoint::restore(&temp.path().join("placed"), &second);
        assert!(snapshot(&second.join(".coding"), &status, &environment).is_err());
    }

    #[test]
    fn scope_store_changed_or_missing_is_still_refused() {
        let temp = tempfile::tempdir().unwrap();
        let status = json!({"scopeBinding":{"scope":{"contentSha256":PIN}}});
        let environment =
            json!({"verdictStoreSha256": format!("{:x}", Sha256::digest(b"frozen verdict store"))});
        let missing = snapshot(temp.path(), &status, &environment).unwrap_err();
        assert!(format!("{missing:#}").contains("Freeze the accepted scope again"));
        std::fs::write(temp.path().join(format!("scope-{PIN}.db")), "other").unwrap();
        let changed = snapshot(temp.path(), &status, &environment).unwrap_err();
        assert!(format!("{changed:#}").contains("has changed"));
    }

    #[tokio::test]
    async fn checkpoint_preserves_committed_wal_pages_in_the_snapshot() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let database = temp.path().join("verdict.db");
        let status = std::process::Command::new("/usr/bin/python3")
            .args(["-I", "-c", "import os,sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('PRAGMA journal_mode=WAL'); c.execute('CREATE TABLE frozen (value TEXT)'); c.execute(\"INSERT INTO frozen VALUES ('original')\"); c.commit(); os._exit(0)"])
            .arg(&database)
            .status()?;
        assert!(status.success());
        assert!(database.with_extension("db-wal").metadata()?.len() > 0);
        checkpoint(&database).await?;
        assert!(
            !database
                .with_extension("db-wal")
                .metadata()
                .is_ok_and(|m| m.len() > 0)
        );
        let status = std::process::Command::new("/usr/bin/python3")
            .args(["-I", "-c", "import pathlib,sqlite3,sys; p=pathlib.Path(sys.argv[1]).resolve(); c=sqlite3.connect(p.as_uri()+'?mode=ro&immutable=1',uri=True); assert c.execute('SELECT value FROM frozen').fetchone()==('original',)"])
            .arg(&database)
            .status()?;
        assert!(status.success());
        Ok(())
    }

    #[tokio::test]
    async fn checkpoint_rejects_a_missing_store() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let database = temp.path().join("missing.db");
        assert!(checkpoint(&database).await.is_err());
        assert!(!database.exists());
        Ok(())
    }

    fn bound() -> Value {
        json!({"verdictMode":"report",
            "scopeBinding":{"scope":{"path":"task.md","contentSha256":"a".repeat(64)},
            "verdictContract":{"source":"chief_request","project":"shop"}}})
    }

    #[test]
    fn only_the_bound_document_and_checkout_can_supply_the_contract() {
        let mut status = bound();
        let dirs = vec![PathBuf::from("/repos/store"), PathBuf::from("/repos/shop")];
        let freeze = command(&status, &dirs, None).unwrap();
        assert_eq!(freeze.directory.as_deref(), Some(dirs[1].as_path()));
        assert_eq!(freeze.command[3], "/sandbox/knowledge/task.md");
        assert!(receipt(&status).is_err());
        status["scopeBinding"]["verdictContract"]["project"] = json!("absent");
        assert!(command(&status, &dirs, None).is_err());
        for path in ["../task.md", "/repos/shop/task.md", "contract.toml"] {
            status["scopeBinding"]["scope"]["path"] = json!(path);
            assert!(command(&status, &dirs[..1], None).is_err());
        }
        assert!(
            serde_json::from_value::<Run>(json!({"operationId":"mine","command":[PROGRAM,"run"],
            "frozenContractPath":"/repos/shop/task.md"}))
            .is_err()
        );
    }

    #[tokio::test]
    #[ignore = "requires OSS_VERDICT_TEST_BINARY pointing to the oss-verdict CLI"]
    async fn real_scope_contract_freezes_once_and_detects_changed_inputs() -> anyhow::Result<()> {
        let binary = std::env::var("OSS_VERDICT_TEST_BINARY")?;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let dir = root.join("shop");
        std::fs::create_dir(&dir)?;
        let body = r#"# Add the totals

```toml oss-verdict-contract
author = "Chief"
project = "shop"
thread = "cart-total"
version = 1

[[check]]
id = "total"
run = 'actual=$(./cart total 12 8) && [ "$actual" = "20" ] && echo PASS'
expect = "PASS"
timeout_secs = 10

[[obligation]]
id = "sum"
claim = "The sum is 20."
falsifier = "The sum differs or the command fails."
check = "total"
```
"#;
        let file = root.join("task.md");
        std::fs::write(&file, body)?;
        let scope = format!("{:x}", Sha256::digest(body.as_bytes()));
        let mut status = bound();
        status["scopeBinding"]["scope"]["contentSha256"] = json!(scope);
        let commit = |value: &str| {
            use std::os::unix::fs::PermissionsExt;
            let cart = dir.join("cart");
            std::fs::write(&cart, format!("#!/bin/sh\necho {value}\n")).unwrap();
            std::fs::set_permissions(&cart, std::fs::Permissions::from_mode(0o755)).unwrap();
            git(&dir, &["add", "cart"]).unwrap();
            git(
                &dir,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "-qm",
                    value,
                ],
            )
            .unwrap();
        };
        git(&dir, &["init", "-q"]).unwrap();
        // Even two conflicting project roots must not affect an explicit task scope.
        for name in [".verdict", ".oss-verdict"] {
            let folder = dir.join(name);
            std::fs::create_dir(&folder)?;
            std::fs::write(
                folder.join("contract.toml"),
                r#"project="shop"
thread="project-check"
version=1
[[check]]
id="fail"
run="false"
[[obligation]]
id="fails"
claim="The project check passes"
falsifier="The project check fails"
check="fail"
"#,
            )?;
        }
        git(&dir, &["add", "--all"]).unwrap();
        commit("0");
        let make = |action: &str| Record {
            operation_id: if action == "freeze" {
                format!("scope-freeze:{scope}")
            } else {
                "judge".into()
            },
            command: vec![
                binary.clone(),
                action.into(),
                "--contract".into(),
                file.display().to_string(),
            ],
            exit_code: None,
            missing_toolchain: None,
            revisions: observed(&dir, &dir),
            environment: json!({"workingDirectory":dir,"verdictTrusted":false}),
            verdict_payload: None,
            output_tail: String::new(),
            started_at: now(),
            finished_at: 0,
        };
        let mut frozen = make("freeze");
        judge(root, &dir, root, &[], &status, &mut frozen).await?;
        assert!(frozen.passed(), "{frozen:?}");
        frozen.command[0] = PROGRAM.into();
        frozen.environment["verdictScope"] = json!(scope);
        status["validationRuns"] = json!([frozen]);
        assert_eq!(
            command(&status, &[root.join("other")], Some("judge".into()))?
                .directory
                .as_ref(),
            Some(&dir)
        );
        status["codingAttempts"] = json!([{"attemptId":"coding"}]);
        assert!(
            judge(root, &dir, root, &[], &status, &mut make("freeze"))
                .await
                .is_err()
        );
        for (total, accepted) in [("0", false), ("20", true)] {
            if accepted {
                commit(total);
            }
            let mut result = make("run");
            judge(root, &dir, root, &[], &status, &mut result).await?;
            assert_eq!(result.passed(), accepted, "{result:?}");
            assert_eq!(result.environment["verdictTrusted"], true);
            assert_eq!(
                result.environment["verdictStoreSha256"],
                frozen.environment["verdictStoreSha256"]
            );
            let payload = result.verdict_payload.unwrap();
            assert_eq!(payload["verdicts"].as_array().unwrap().len(), 1);
            assert_eq!(payload["reports"].as_array().unwrap().len(), 1);
            assert_eq!(
                payload["reports"][0]["verdict"]["decision"],
                if accepted { "accept" } else { "reject" }
            );
        }
        std::fs::write(&file, format!("{body}\nEdited."))?;
        assert!(
            judge(root, &dir, root, &[], &status, &mut make("run"))
                .await
                .is_err()
        );
        std::fs::write(&file, body)?;
        std::fs::write(root.join(format!("scope-{scope}.db")), "rewritten")?;
        assert!(
            judge(root, &dir, root, &[], &status, &mut make("run"))
                .await
                .is_err()
        );
        Ok(())
    }
}
