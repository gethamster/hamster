//! The acceptance document is mounted read-only. Freeze it once before the first
//! coding attempt and judge a fresh copy of that same SQLite snapshot each turn.
//! Studio retains the snapshot hash outside the coding sandbox.
use super::*;
use sha2::{Digest, Sha256};

const PROGRAM: &str = "/sandbox/.system-agent/bin/oss-verdict";

pub(crate) fn required(status: &Value) -> bool {
    verdict_enabled(status) && status["scopeBinding"]["verdictContract"].is_object()
}

pub(crate) fn pin(status: &Value) -> anyhow::Result<&str> {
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

/// The contract names its repository as `owner/name` or `name`. A checkout
/// whose folder is that name wins; without one, a lone checkout is used.
fn checkout(project: &str, directories: &[PathBuf]) -> anyhow::Result<PathBuf> {
    let name = project.rsplit('/').next().unwrap_or(project);
    if let Some(found) = directories
        .iter()
        .find(|d| d.file_name().is_some_and(|folder| folder == name))
    {
        return Ok(found.clone());
    }
    match directories {
        [only] => Ok(only.clone()),
        _ => {
            let present = directories
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "The task contract names the repository {project}, and no checkout matches it. Checkouts present: {}",
                if present.is_empty() { "none" } else { &present }
            )
        }
    }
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
        Err(_) => checkout(project, directories)?,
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

fn store_name(status: &Value) -> anyhow::Result<String> {
    Ok(format!("scope-{}.db", pin(status)?))
}

fn recovery(status: &Value, reason: &str) -> anyhow::Error {
    if status["codingAttempts"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        return anyhow::anyhow!("{reason} Start a new thread to try again.");
    }
    let thread = status["threadId"]
        .as_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .map_or_else(
            || "this thread".into(),
            |id| format!("[this thread](/threads/{id})"),
        );
    anyhow::anyhow!(
        "{reason} If there’s a change in Artifacts on {thread}, reject it. Start a new thread to try again."
    )
}

fn store_read_failure(error: &anyhow::Error, environment: &Value) -> anyhow::Error {
    let missing = error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    let carry_limit = crate::code_checkpoint::MAX_SCOPE_STORE_BYTES as u64;
    let oversized = environment["verdictStoreBytes"]
        .as_u64()
        .is_some_and(|bytes| bytes > carry_limit);
    let reason = match (missing, oversized) {
        (true, true) => "The saved checks were too large to carry to this sandbox.",
        (true, false) => "The saved scope checks are missing.",
        (false, _) => "The saved scope checks can’t be used.",
    };
    anyhow::anyhow!("{reason}")
}

pub(super) fn snapshot(
    root: &Path,
    status: &Value,
    environment: &Value,
) -> anyhow::Result<Vec<u8>> {
    let name = store_name(status)?;
    let bytes =
        crate::code_checkpoint::read_scope_store(root, &name, crate::code_checkpoint::MAX_BYTES)
            .map_err(|error| {
                tracing::warn!(%name, %error, "Could not read the saved scope store");
                store_read_failure(&error, environment)
            })?;
    ensure!(
        environment["verdictStoreSha256"] == format!("{:x}", Sha256::digest(&bytes)),
        "The saved scope checks don’t match the original freeze."
    );
    Ok(bytes)
}

pub(super) fn reuse_freeze_result(root: &Path, status: &Value, saved: &Value) -> Value {
    match reuse_freeze_with(root, status, saved, crate::code_checkpoint::repair_scope) {
        Ok(()) => json!({"passed":true,"operationId":saved["operationId"]}),
        Err(error) => {
            // This diagnostic comes from the worker, never a check's output.
            let guidance = recovery(status, &error.to_string()).to_string();
            json!({"passed":false,"outputTail":guidance,"scopeRecovery":guidance})
        }
    }
}

fn reuse_freeze_with(
    root: &Path,
    status: &Value,
    saved: &Value,
    repair: impl FnOnce(&Path, &str, &str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let name = store_name(status)?;
    let environment = &saved["environment"];
    let digest = environment["verdictStoreSha256"]
        .as_str()
        .context("Missing freeze receipt digest")?;
    if let Err(refused) = snapshot(root, status, environment) {
        if let Err(error) = repair(root, &name, digest) {
            tracing::warn!(%name, %error, "Could not recover the saved scope store");
            bail!("{refused} Couldn’t restore the saved checks.");
        }
        snapshot(root, status, environment)?;
    }
    remember_freeze(root, status, saved);
    Ok(())
}

pub(super) fn remember_freeze(root: &Path, status: &Value, saved: &Value) {
    let retained = || -> anyhow::Result<()> {
        let name = store_name(status)?;
        let digest = saved["environment"]["verdictStoreSha256"]
            .as_str()
            .context("Missing freeze receipt digest")?;
        crate::code_checkpoint::remember_scope(root, &name, digest)
    };
    if let Err(error) = retained() {
        tracing::warn!(%error, "Could not mark the scope store for the next checkpoint");
    }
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

pub(crate) fn current(workspace: &Path, record: &Value) -> bool {
    let Some(directory) = record["environment"]["workingDirectory"].as_str() else {
        return false;
    };
    let revisions = observed(workspace, Path::new(directory));
    revisions.get(directory).is_some_and(|v| !v.dirty)
        && serde_json::to_value(revisions).is_ok_and(|now| now == record["revisions"])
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
        record.output_tail = failure_tail(&record.output_tail, &error);
        record.verdict_payload = None;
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

fn diagnostic_tail(text: &str) -> String {
    static HOME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"/(?:Users|home)/[^/\s]+").expect("home directory pattern")
    });
    let safe = system_secret_redact::redact_log(&crate::redaction::text(text));
    report_tail(&HOME.replace_all(&safe, "~"))
}

fn failure_tail(stderr: &str, error: &anyhow::Error) -> String {
    // Keep the CLI diagnostic and the reason we refused the result in the bounded log.
    let detail = format!(
        "{}\nVerdict could not validate the accepted scope. {error:#}",
        stderr.trim_end()
    );
    diagnostic_tail(detail.trim_start())
}

fn task_judgment(code: Option<i32>, stdout: &str) -> anyhow::Result<Value> {
    let expected = match code {
        Some(0) => "accept",
        Some(1) => "reject",
        Some(2) => "gather_evidence",
        Some(code) => bail!("Verdict stopped with exit code {code}. Review the check output."),
        None => bail!("The Verdict process stopped without an exit code."),
    };
    ensure!(!stdout.trim().is_empty(), "Verdict returned no judgment.");
    let judgment: Value = serde_json::from_str(stdout)
        .map_err(|_| anyhow::anyhow!("Verdict returned an unreadable judgment."))?;
    ensure!(
        judgment["artifact_digest"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
            && judgment["decision"] == expected,
        "The judgment has no file digest or its decision conflicts with the exit code."
    );
    Ok(judgment)
}

fn confirm_evidence(verdict: &Value, reports: &Value) -> anyhow::Result<()> {
    ensure!(
        reports.as_array().is_some_and(|r| r.len() == 1)
            && reports[0]["verdict"]["decision"] == verdict["decision"]
            && reports[0]["verdict"]["artifact_digest"] == verdict["artifact_digest"],
        "Task judgment and evidence disagree"
    );
    Ok(())
}

// A retried operation may return a record saved by a previous worker. Preserve
// the original record, but recheck its evidence before sending it to review.
pub(super) fn verify_replay(record: &Record) -> anyhow::Result<()> {
    if record.environment["verdictTrusted"] == false {
        return Ok(());
    }
    ensure!(
        record.environment["verdictTrusted"] == true && record.missing_toolchain.is_none(),
        "The saved check has no trusted result."
    );
    let payload = record
        .verdict_payload
        .as_ref()
        .context("Missing task evidence")?;
    let expected = match record.exit_code {
        Some(0) => "accept",
        Some(1) => "reject",
        Some(2) => "gather_evidence",
        _ => bail!("The saved check did not finish."),
    };
    ensure!(
        payload["reports"].as_array().is_some_and(|r| r.len() == 1)
            && payload["verdicts"].as_array().is_some_and(|v| v.len() == 1)
            && payload["verdicts"][0]["decision"] == expected
            && checked_results(&payload["verdicts"][0], &payload["reports"][0]).is_some(),
        "The saved result does not match the cited evidence."
    );
    Ok(())
}

pub(super) fn verify_freeze(record: &Record, receipt: &Value) -> anyhow::Result<()> {
    let frozen = &receipt["environment"];
    ensure!(
        record.environment["verdictTrusted"] == false
            || (record.environment["verdictStoreSha256"] == frozen["verdictStoreSha256"]
                && record.environment["workingDirectory"] == frozen["workingDirectory"]),
        "The saved result belongs to a different frozen contract."
    );
    Ok(())
}

pub(crate) enum CheckedResult<'a> {
    Supported,
    Contradicted(&'a Value),
    Missing,
}

// The command and the saved report must describe the same run. Check at
// collection and again on replay, including before quoting a passing claim.
pub(crate) fn checked_results<'a>(
    judgment: &Value,
    report: &'a Value,
) -> Option<BTreeMap<&'a str, CheckedResult<'a>>> {
    let verdict = &report["verdict"];
    for key in [
        "id",
        "tenant_id",
        "contract_id",
        "contract_version",
        "environment_id",
        "runner_id",
        "decision",
        "artifact_digest",
    ] {
        if judgment[key].is_null() || judgment[key] != verdict[key] {
            return None;
        }
    }
    // The CLI embeds its attempt in runner_id. The database also stores it
    // separately. Row numbers alone can repeat across disposable stores.
    let attempt = judgment["runner_id"]
        .as_str()?
        .strip_prefix("oss-verdict-cli ")?;
    if !attempt.starts_with("att-") || verdict["attempt_id"] != attempt {
        return None;
    }
    let mut observations = BTreeMap::new();
    for e in report["evidence"].as_array()? {
        let id = e["id"].as_u64()?;
        if id == 0 || observations.insert(id, e).is_some() {
            return None;
        }
    }
    // Match by requirement ID. Storage is free to reorder the rows.
    let index = |value: &'a Value| -> Option<BTreeMap<&'a str, &'a Value>> {
        let mut rows = BTreeMap::new();
        for row in value["obligations"].as_array()? {
            if rows.insert(row["obligation_id"].as_str()?, row).is_some() {
                return None;
            }
        }
        Some(rows)
    };
    let mut rows = index(verdict)?;
    let reported = judgment["obligations"].as_array()?;
    if reported.len() != rows.len() {
        return None;
    }
    let mut matched = BTreeMap::new();
    for item in reported {
        let (id, row) = rows.remove_entry(item["obligation_id"].as_str()?)?;
        if row["state"] != item["state"] || row["evidence_ids"] != item["evidence_ids"] {
            return None;
        }
        matched.insert(id, row);
    }
    let mut results = BTreeMap::new();
    let mut required = false;
    let mut expected = "accept";
    for obligation in report["contract"]["obligations"].as_array()? {
        let id = obligation["id"].as_str()?;
        let row = matched.remove(id)?;
        let state = row["state"].as_str()?;
        let checked = match state {
            "supported" | "contradicted" => {
                cited_result(verdict, obligation, row, &mut observations)?
            }
            "unknown" | "inconclusive" => CheckedResult::Missing,
            _ => return None,
        };
        if obligation["mandatory"].as_bool()? {
            required = true;
            match checked {
                CheckedResult::Contradicted(_) => expected = "reject",
                CheckedResult::Missing if expected == "accept" => expected = "gather_evidence",
                _ => {}
            }
        }
        results.insert(id, checked);
    }
    (required && matched.is_empty() && verdict["decision"] == expected).then_some(results)
}

// A failure can be decisive even with partial collection. A pass needs at
// least one citation, and all of its observations must be complete passes.
fn cited_result<'a>(
    verdict: &Value,
    obligation: &Value,
    row: &Value,
    observations: &mut BTreeMap<u64, &'a Value>,
) -> Option<CheckedResult<'a>> {
    let supported = row["state"] == "supported";
    let ids = row["evidence_ids"].as_array()?;
    if ids.is_empty() {
        return None;
    }
    let producer = obligation["evidence_requirement"]["producer"].as_str()?;
    let mut failure = None;
    for id in ids {
        let e = observations.remove(&id.as_u64()?)?;
        if producer.is_empty()
            || (e["procedure_id"] != producer && e["producer_identity"] != producer)
            || e["obligation_id"] != obligation["id"]
            || e["artifact_digest"] != verdict["artifact_digest"]
            || !(e["artifact_match"] == 1 || e["artifact_match"] == true)
            || e["environment_id"] != verdict["environment_id"].as_str()?
            || e["contract_id"] != verdict["contract_id"].as_u64()?
            || e["tenant_id"] != verdict["tenant_id"].as_str()?
            || e["attempt_id"] != verdict["attempt_id"].as_str()?
            || !matches!(
                e["collection_status"].as_str(),
                Some("complete" | "partial")
            )
        {
            return None;
        }
        let observed = &e["observation"];
        if supported
            && (e["collection_status"] != "complete"
                || observed["result"] != "pass"
                || observed["exit_code"].as_i64() != Some(0))
        {
            return None;
        }
        if observed["result"] == "fail"
            && (failure.is_none() || e["collection_status"] == "complete")
        {
            failure = Some(e);
        }
    }
    if supported {
        Some(CheckedResult::Supported)
    } else {
        failure.map(CheckedResult::Contradicted)
    }
}

fn scope_output(
    record: &mut Record,
    output: Option<Captured>,
    scope: &str,
) -> anyhow::Result<String> {
    let out = output.context("Verdict timed out. Check how long each command takes.")?;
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
    record.output_tail = diagnostic_tail(&stderr);
    ensure!(
        verdict_hash_matches(&stderr, Some(scope)),
        "Verdict did not confirm the accepted scope."
    );
    // Preserve the attestation even when progress lines outgrow the output tail.
    if !verdict_hash_matches(&record.output_tail, Some(scope)) {
        let source = stderr
            .lines()
            .find(|l| verdict_contract_source(l).is_some())
            .context("Missing scope hash")?;
        record.output_tail = diagnostic_tail(&format!("{}\n{source}", record.output_tail));
    }
    Ok(stdout)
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
        let bytes = snapshot(root, status, previous)
            .map_err(|error| recovery(status, &error.to_string()))?;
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
    let comparison = (!freeze).then(|| behavior::prepare(&mut cmd)).flatten();
    let output = capture(&mut cmd, TIMEOUT, Purpose::Verdict).await?;
    let stdout = scope_output(record, output, scope)?;
    if freeze {
        ensure!(record.exit_code == Some(0), "Verdict refused the contract");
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
        record.environment["verdictStoreBytes"] = json!(bytes.len());
        std::fs::create_dir_all(root)?;
        let mut staged = tempfile::NamedTempFile::new_in(root)?;
        std::io::Write::write_all(&mut staged, &bytes)?;
        staged.persist(&frozen_path)?;
        record.output_tail = diagnostic_tail(&format!("{}\n{}", stdout.trim(), record.output_tail));
    } else {
        let verdict = task_judgment(record.exit_code, &stdout)?;
        let reports = read_reports(&database)
            .await
            .context("Missing task evidence")?;
        confirm_evidence(&verdict, &reports)?;
        ensure!(
            checked_results(&verdict, &reports[0]).is_some(),
            "The check results do not match the cited evidence."
        );
        let mut payload = json!({"verdicts":[verdict],"reports":reports});
        behavior::attach(comparison, &mut payload);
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
    fn scope_store_recovery() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let (first, second) = (temp.path().join("one"), temp.path().join("two"));
        let name = format!("scope-{PIN}.db");
        let body = b"frozen verdict store";
        let digest = format!("{:x}", Sha256::digest(body));
        sandbox_with_store(&first, body);
        crate::code_checkpoint::remember_scope(&first.join(".coding"), &name, &digest)?;

        let archive = crate::code_checkpoint::capture(&first)?.context("No checkpoint")?;
        let boot = temp.path().join("placed");
        placed(&archive, &boot);
        std::fs::create_dir_all(&second)?;
        let report = crate::code_checkpoint::restore(&boot, &second);
        assert_eq!(report["scopeStores"][0], name);
        let status = json!({"scopeBinding":{"scope":{"contentSha256":PIN}}});
        let saved = json!({"environment":{"verdictStoreSha256":digest}});
        let root = second.join(".coding");
        assert_eq!(snapshot(&root, &status, &saved["environment"])?, body);
        let next =
            crate::code_checkpoint::capture(&second)?.context("No checkpoint after restore")?;
        let next_boot = temp.path().join("next-boot");
        placed(&next, &next_boot);
        let third = temp.path().join("three");
        std::fs::create_dir(&third)?;
        let report = crate::code_checkpoint::restore(&next_boot, &third);
        assert_eq!(report["scopeStores"][0], name);

        std::fs::write(root.join(&name), "changed")?;
        let report = crate::code_checkpoint::restore(&boot, &second);
        assert_eq!(report["status"], "partial");
        assert_eq!(report["scopeStore"]["name"], name);
        assert_eq!(std::fs::read(root.join(&name))?, b"changed");
        assert!(snapshot(&root, &status, &saved["environment"]).is_err());
        reuse_freeze_with(&root, &status, &saved, |root, name, digest| {
            crate::code_checkpoint::repair_scope_from(&boot, root, name, digest)
        })?;
        assert_eq!(snapshot(&root, &status, &saved["environment"])?, body);
        Ok(())
    }

    #[test]
    fn scope_store_receipt_mismatch() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let (first, second) = (temp.path().join("one"), temp.path().join("two"));
        let name = format!("scope-{PIN}.db");
        let changed = b"other verdict store";
        sandbox_with_store(&first, changed);
        crate::code_checkpoint::remember_scope(
            &first.join(".coding"),
            &name,
            &format!("{:x}", Sha256::digest(changed)),
        )?;

        let archive = crate::code_checkpoint::capture(&first)?.context("No checkpoint")?;
        let boot = temp.path().join("placed");
        placed(&archive, &boot);
        std::fs::create_dir_all(&second)?;
        let report = crate::code_checkpoint::restore(&boot, &second);
        assert_eq!(report["scopeStores"][0], name);
        let status = json!({"scopeBinding":{"scope":{"contentSha256":PIN}}});
        let original = format!("{:x}", Sha256::digest(b"original"));
        let saved = json!({"environment":{"verdictStoreSha256":original}});
        let root = second.join(".coding");
        assert!(snapshot(&root, &status, &saved["environment"]).is_err());
        assert!(
            reuse_freeze_with(&root, &status, &saved, |root, name, digest| {
                crate::code_checkpoint::repair_scope_from(&boot, root, name, digest)
            })
            .is_err()
        );
        assert_eq!(std::fs::read(root.join(name))?, changed);
        Ok(())
    }

    #[test]
    fn large_scope_store_validates_in_place() -> anyhow::Result<()> {
        let sandbox = tempfile::tempdir()?;
        let replacement = tempfile::tempdir()?;
        let boot = tempfile::tempdir()?;
        let body = vec![42; crate::code_checkpoint::MAX_SCOPE_STORE_BYTES + 1];
        let name = format!("scope-{PIN}.db");
        let digest = format!("{:x}", Sha256::digest(&body));
        let status = json!({"scopeBinding":{"scope":{"contentSha256":PIN}}});
        let saved =
            json!({"environment":{"verdictStoreSha256":digest,"verdictStoreBytes":body.len()}});
        sandbox_with_store(sandbox.path(), &body);
        let root = sandbox.path().join(".coding");
        reuse_freeze_with(&root, &status, &saved, |_, _, _| {
            panic!("live store should validate")
        })?;
        assert_eq!(snapshot(&root, &status, &saved["environment"])?, body);

        let archive = crate::code_checkpoint::capture(sandbox.path())?.context("No checkpoint")?;
        placed(&archive, boot.path());
        let report = crate::code_checkpoint::restore(boot.path(), replacement.path());
        assert_eq!(report["status"], "restored");
        assert!(report["scopeStore"].is_null());
        let root = replacement.path().join(".coding");
        assert!(!root.join(name).exists());
        let error = snapshot(&root, &status, &saved["environment"]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("too large to carry to this sandbox")
        );
        Ok(())
    }

    #[test]
    fn scope_store_refusal_names_the_cause_and_next_step() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let mut status = json!({"scopeBinding":{"scope":{"contentSha256":PIN}}});
        let digest = format!("{:x}", Sha256::digest(b"frozen verdict store"));
        let saved = json!({"environment":{"verdictStoreSha256":digest}});
        let missing = reuse_freeze_with(temp.path(), &status, &saved, |_, _, _| {
            bail!("No saved copy")
        })
        .unwrap_err()
        .to_string();
        assert_eq!(
            missing,
            "The saved scope checks are missing. Couldn’t restore the saved checks."
        );
        assert_eq!(
            recovery(&status, &missing).to_string(),
            format!("{missing} Start a new thread to try again.")
        );

        status["codingAttempts"] = json!([{}]);
        std::fs::write(temp.path().join(format!("scope-{PIN}.db")), "other")?;
        let changed = snapshot(temp.path(), &status, &saved["environment"]).unwrap_err();
        assert_eq!(
            recovery(&status, &changed.to_string()).to_string(),
            concat!(
                "The saved scope checks don’t match the original freeze. ",
                "If there’s a change in Artifacts on this thread, reject it. ",
                "Start a new thread to try again."
            )
        );
        Ok(())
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
    fn contract_project_full_repository_name_binds_named_checkout_beside_others() {
        let mut status = bound();
        status["scopeBinding"]["verdictContract"]["project"] = json!("gethamster/shop");
        let dirs = vec![PathBuf::from("/repos/store"), PathBuf::from("/repos/shop")];
        let freeze = command(&status, &dirs, None).unwrap();
        assert_eq!(freeze.directory.as_deref(), Some(dirs[1].as_path()));
        status["scopeBinding"]["verdictContract"]["project"] = json!("shop");
        let freeze = command(&status, &dirs, None).unwrap();
        assert_eq!(freeze.directory.as_deref(), Some(dirs[1].as_path()));
        status["scopeBinding"]["verdictContract"]["project"] = json!("gethamster/other");
        let lone = command(&status, &dirs[..1], None).unwrap();
        assert_eq!(lone.directory.as_deref(), Some(dirs[0].as_path()));
    }

    #[test]
    fn scope_contract_failure_names_project_and_checkouts() {
        let mut status = bound();
        status["scopeBinding"]["verdictContract"]["project"] = json!("gethamster/absent");
        let dirs = vec![PathBuf::from("/repos/store"), PathBuf::from("/repos/shop")];
        let error = format!("{:#}", command(&status, &dirs, None).unwrap_err());
        assert!(error.contains("gethamster/absent"), "{error}");
        assert!(
            error.contains("/repos/store") && error.contains("/repos/shop"),
            "{error}"
        );
        let error = format!("{:#}", command(&status, &[], None).unwrap_err());
        assert!(
            error.contains("gethamster/absent") && error.contains("none"),
            "{error}"
        );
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

    #[test]
    fn failed_run_keeps_diagnostic_without_a_judgment() {
        let diagnostic = "Verdict could not record the result. The disk is full.";
        let stderr = format!(
            "{}\nopenshell:resolve:env:example\n{diagnostic}\n",
            "進".repeat(OUTPUT_TAIL)
        );
        let error = task_judgment(Some(3), "").unwrap_err();
        let tail = failure_tail(&stderr, &error);
        assert!(tail.contains(diagnostic));
        assert!(tail.contains("exit code 3"));
        assert!(!tail.contains("openshell:resolve:"));
        assert!(!tail.contains("EOF"));
        assert!(tail.len() <= OUTPUT_BYTES);
        assert!(tail.chars().count() <= OUTPUT_TAIL);
    }

    #[test]
    fn invalid_output_cannot_create_a_trusted_judgment() {
        let accept = r#"{"decision":"accept","artifact_digest":"sha256:example"}"#;
        for code in [None, Some(3), Some(137)] {
            assert!(task_judgment(code, accept).is_err());
        }
        for code in 0..=2 {
            for bad in ["", "   ", "{", "null", "{}", r#"{"decision":"accept"}"#] {
                assert!(task_judgment(Some(code), bad).is_err());
            }
        }
    }

    #[test]
    fn judgment_must_match_exit_code_and_saved_evidence() {
        for (code, decision) in [(0, "accept"), (1, "reject"), (2, "gather_evidence")] {
            let verdict = json!({"decision":decision,"artifact_digest":"sha256:current"});
            let text = verdict.to_string();
            let parsed = task_judgment(Some(code), &text).unwrap();
            assert!(task_judgment(Some((code + 1) % 3), &text).is_err());
            let mut reports = json!([{"verdict":verdict}]);
            confirm_evidence(&parsed, &reports).unwrap();
            reports[0]["verdict"]["artifact_digest"] = json!("sha256:older");
            assert!(confirm_evidence(&parsed, &reports).is_err());
        }
        let unknown = json!({"decision":"other","artifact_digest":"sha256:current"});
        assert!(task_judgment(Some(0), &unknown.to_string()).is_err());
    }

    #[tokio::test]
    async fn scope_confirmation_and_safe_diagnostics_are_required() -> anyhow::Result<()> {
        let pin = "b".repeat(64);
        let mut record = Record {
            operation_id: "probe".into(),
            command: vec![PROGRAM.into(), "run".into()],
            exit_code: None,
            missing_toolchain: None,
            revisions: BTreeMap::new(),
            environment: json!({"verdictTrusted":false}),
            verdict_payload: None,
            output_tail: String::new(),
            started_at: 0,
            finished_at: 0,
        };
        let timeout = scope_output(&mut record, None, &pin).unwrap_err();
        assert!(timeout.to_string().contains("timed out"));
        let token = format!("ghp_{}", "A".repeat(36));
        let log = format!(
            "{token}\nAPI_TOKEN=private-example\n/home/alice/build /Users/sam/file\ncheck failed"
        );
        let source = format!("oss-verdict: contract source: /sandbox/task.md sha256:{pin}");
        for header in ["", source.as_str()] {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args([
                "-c",
                "printf '%s\\n' \"$1\" \"$2\" >&2",
                "test",
                header,
                &log,
            ]);
            let captured = capture(&mut command, VERSION_TIMEOUT, Purpose::Verdict).await?;
            let result = scope_output(&mut record, captured, &pin);
            let tail = if header.is_empty() {
                let error = result.unwrap_err();
                assert!(error.to_string().contains("did not confirm"));
                assert!(!record.passed());
                failure_tail(&record.output_tail, &error)
            } else {
                result?;
                assert!(verdict_hash_matches(&record.output_tail, Some(&pin)));
                record.output_tail.clone()
            };
            assert!(tail.contains("check failed"));
            for private in [&token[..], "private-example", "alice", "/Users/sam"] {
                assert!(!tail.contains(private));
            }
        }
        Ok(())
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
        status["scopeBinding"]["verdictContract"]["obligations"] = json!([{
            "id":"sum","claim":"The sum is 20.","falsifier":"The sum differs or the command fails."
        }]);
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
        let mut records = Vec::new();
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
            verify_replay(&result)?;
            verify_freeze(&result, &status["validationRuns"][0])?;
            let mut wrong_freeze = status["validationRuns"][0].clone();
            wrong_freeze["environment"]["verdictStoreSha256"] = json!("0".repeat(64));
            assert!(verify_freeze(&result, &wrong_freeze).is_err());
            let mut record = serde_json::to_value(&result)?;
            assert!(current(&dir, &record));
            let extra = dir.join("untracked");
            std::fs::write(&extra, "changed")?;
            assert!(!current(&dir, &record));
            std::fs::remove_file(extra)?;
            assert!(current(&dir, &record));
            record["passed"] = json!(result.passed());
            record["operationId"] = json!(format!("verify:scope:{}", records.len() + 1));
            records.push(record);
            let payload = result.verdict_payload.unwrap();
            assert_eq!(payload["verdicts"].as_array().unwrap().len(), 1);
            assert_eq!(payload["reports"].as_array().unwrap().len(), 1);
            assert_eq!(
                payload["reports"][0]["verdict"]["decision"],
                if accepted { "accept" } else { "reject" }
            );
        }
        crate::delivery_run::tests::replay_task_repair(status.clone(), records).await?;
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
