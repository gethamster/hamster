//! Validation evidence a Delivery completion may cite.
//!
//! `team.validation` records a command the thread environment's runtime actually
//! executed: its argv, exit code, the code revisions it ran against and the
//! toolchain that ran it. The model never supplies these fields; it names a
//! command and the runtime reports what happened. A completion then cites runs by
//! operation ID and is refused unless every cited run passed on committed code.
use super::*;

const MAX_ARGS: usize = 64;
const MAX_REVISIONS: usize = 32;
const MAX_CITED: usize = 20;
const MAX_JSON: usize = 16 * 1024;
const MAX_OUTPUT: usize = 8000;

/// Set VERDICT_MODE in the project's Variables settings; absence means off.
/// For a bound task the accepted scope supplies the document.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum VerdictMode {
    #[default]
    Off,
    Report,
    Enforce,
}

async fn verdict_mode(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<VerdictMode> {
    let value: Option<String> = sqlx::query_scalar("SELECT v.value FROM team_work w JOIN project_variables v ON v.project_id=w.project_id WHERE w.thread_id=$1 AND v.name='VERDICT_MODE' AND v.environment='' AND v.kind='variable'")
        .bind(thread).fetch_optional(&mut **tx).await?;
    match value {
        None => Ok(VerdictMode::default()),
        Some(value) => serde_json::from_value(json!(value)).map_err(|_| {
            AppError::Invalid(
                "Set project variable VERDICT_MODE to off, report, or enforce.".into(),
            )
        }),
    }
}

fn bounded_depth(value: &Value, depth: usize) -> bool {
    depth <= 32
        && match value {
            Value::Array(items) => items.iter().all(|item| bounded_depth(item, depth + 1)),
            Value::Object(items) => items.values().all(|item| bounded_depth(item, depth + 1)),
            _ => true,
        }
}

fn bounded_json(value: &Value, key: &str) -> AppResult<()> {
    if value.to_string().len() > MAX_JSON || !bounded_depth(value, 0) {
        return Err(AppError::Invalid(format!("{key} is too large.")));
    }
    Ok(())
}

fn command(args: &Value) -> AppResult<Value> {
    let parts = args["command"]
        .as_array()
        .filter(|parts| !parts.is_empty() && parts.len() <= MAX_ARGS)
        .ok_or_else(|| AppError::Invalid("Provide the executed command as argv.".into()))?;
    if !parts
        .iter()
        .all(|p| p.as_str().is_some_and(|s| !s.contains('\0')))
        || parts[0].as_str().is_some_and(|s| s.trim().is_empty())
    {
        return Err(AppError::Invalid(
            "Validation command arguments must be strings.".into(),
        ));
    }
    bounded_json(&args["command"], "command")?;
    Ok(args["command"].clone())
}

/// A Git object ID: SHA-1 or SHA-256 in hex.
fn object_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Trust only the document hash printed by oss-verdict for the bound scope.
fn verdict_trusted(command: &Value, output: &str, pinned: Option<&str>) -> Option<bool> {
    let args = command.as_array()?;
    if args.first()?.as_str()? != "/sandbox/.system-agent/bin/oss-verdict"
        || !matches!(args.get(1)?.as_str()?, "freeze" | "run")
    {
        return None;
    }
    let hashes: Vec<&str> = output
        .lines()
        .filter_map(|line| {
            let line = line
                .strip_prefix("verdict: contract source: ")
                .or_else(|| line.strip_prefix("oss-verdict: contract source: "))?;
            let (_, hash) = line.rsplit_once(" sha256:")?;
            Some(hash)
        })
        .collect();
    Some(pinned.is_some_and(|pin| pin.len() == 64 && hashes.as_slice() == [pin]))
}

/// `{ "<repository path>": { "commit": "<hex>", "tree": "<hex>", "dirty": bool } }`.
/// Runtimes that predate recorded trees omit `tree`.
fn revisions(args: &Value) -> AppResult<Value> {
    let map = args["revisions"]
        .as_object()
        .filter(|m| m.len() <= MAX_REVISIONS)
        .ok_or_else(|| {
            AppError::Invalid("Provide the code revisions the command ran against.".into())
        })?;
    for (path, revision) in map {
        let commit = revision["commit"].as_str().unwrap_or_default();
        let tree = &revision["tree"];
        if path.is_empty()
            || path.len() > 512
            || !object_id(commit)
            || !(tree.is_null() || tree.as_str().is_some_and(object_id))
            || !revision["dirty"].is_boolean()
        {
            return Err(AppError::Invalid("Invalid recorded code revision.".into()));
        }
    }
    Ok(args["revisions"].clone())
}

fn timestamp(args: &Value, key: &str) -> AppResult<chrono::DateTime<chrono::Utc>> {
    args[key]
        .as_i64()
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .ok_or_else(|| AppError::Invalid(format!("Provide {key}.")))
}

/// `team.validation`: one executed command, immutable under its operation ID.
pub(super) async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<()> {
    let op = text(args, "operationId", 128)?;
    crate::integrations::operations::validate_operation(op)?;
    if args["generation"].as_i64() != Some(binding.generation) {
        return Err(AppError::Conflict(
            "Stale delivery sandbox generation.".into(),
        ));
    }
    let command = command(args)?;
    let is_verdict = verdict_trusted(&command, "", None).is_some();
    let mode = if is_verdict {
        Some(verdict_mode(tx, binding.thread).await?)
    } else {
        None
    };
    if mode == Some(VerdictMode::Off) {
        return Ok(());
    }
    let revisions = revisions(args)?;
    let mut environment = args["environment"]
        .as_object()
        .map(|_| args["environment"].clone())
        .ok_or_else(|| AppError::Invalid("Provide the execution environment.".into()))?;
    if is_verdict && matches!(mode, Some(VerdictMode::Report | VerdictMode::Enforce)) {
        if !args["verdictPayload"].is_null() {
            environment["verdictPayload"] = args["verdictPayload"].clone();
        }
        if environment.to_string().len() > 1024 * 1024 || !bounded_depth(&environment, 0) {
            return Err(AppError::Invalid("Verdict report is too large.".into()));
        }
    } else {
        bounded_json(&environment, "environment")?;
    }
    let exit = match &args["exitCode"] {
        Value::Null => None,
        value => Some(
            value
                .as_i64()
                .and_then(|c| i32::try_from(c).ok().map(i64::from))
                .ok_or_else(|| AppError::Invalid("Invalid exit code.".into()))?,
        ),
    };
    let missing = match &args["missingToolchain"] {
        Value::Null => None,
        _ => Some(text(args, "missingToolchain", 256)?),
    };
    if missing.is_some() && exit.is_some() {
        return Err(AppError::Invalid(
            "A command whose toolchain is missing did not run.".into(),
        ));
    }
    let output = args["outputTail"].as_str().unwrap_or_default();
    if output.len() > MAX_OUTPUT || output.contains('\0') {
        return Err(AppError::Invalid("Output tail is too large.".into()));
    }
    let scope: Option<Value> =
        sqlx::query_scalar("SELECT scope_binding FROM team_work WHERE thread_id=$1")
            .bind(binding.thread)
            .fetch_one(&mut **tx)
            .await?;
    if let Some(mut trusted) = verdict_trusted(
        &command,
        output,
        scope
            .as_ref()
            .and_then(|s| s["scope"]["contentSha256"].as_str()),
    ) {
        if let Some(binding_scope) = scope.as_ref().filter(|s| s["verdictContract"].is_object()) {
            let pin = binding_scope["scope"]["contentSha256"]
                .as_str()
                .unwrap_or_default();
            let file = format!(
                "/sandbox/knowledge/{}",
                binding_scope["scope"]["path"].as_str().unwrap_or_default()
            );
            let freeze = format!("scope-freeze:{pin}");
            let store = environment["verdictStoreSha256"]
                .as_str()
                .unwrap_or_default();
            let directory = environment["workingDirectory"].as_str().unwrap_or_default();
            trusted &= command.as_array().is_some_and(|a| a.len() == 4)
                && command[2] == "--contract"
                && command[3] == file
                && environment["verdictTrusted"] == true
                && store.len() == 64
                && store.bytes().all(|c| c.is_ascii_hexdigit())
                && revisions[directory]["dirty"] == false;
            if trusted && command[1] == "freeze" {
                trusted = op == freeze
                    && exit == Some(0)
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT NOT EXISTS(SELECT 1 FROM team_coding_attempts WHERE thread_id=$1)",
                    )
                    .bind(binding.thread)
                    .fetch_one(&mut **tx)
                    .await?;
            } else if trusted {
                // A later freeze cannot certify work that already started. A replay
                // still refers to the original insert-only receipt.
                trusted = sqlx::query_scalar::<_,bool>(
                    "SELECT EXISTS(SELECT 1 FROM team_validation_runs f
                     WHERE f.thread_id=$1 AND f.operation_id=$2 AND f.command->>1='freeze'
                       AND f.exit_code=0 AND f.environment->'verdictTrusted'='true'::jsonb
                       AND f.environment->>'verdictScope'=$3 AND f.environment->>'verdictStoreSha256'=$4
                       AND f.environment->>'workingDirectory'=$5
                       AND f.recorded_at <= (SELECT min(created_at) FROM team_coding_attempts WHERE thread_id=$1))"
                ).bind(binding.thread).bind(&freeze).bind(pin).bind(store).bind(directory).fetch_one(&mut **tx).await?;
                if trusted {
                    environment["verdictFreeze"] = json!(freeze);
                }
            }
            environment["verdictSource"] = binding_scope["verdictContract"]["source"].clone();
            environment["verdictRevision"] = binding_scope["revision"].clone();
        }
        environment["verdictTrusted"] = json!(trusted);
        environment["verdictMode"] = json!(mode);
        environment["verdictScope"] = json!(
            scope
                .as_ref()
                .and_then(|s| s["scope"]["contentSha256"].as_str())
        );
    }
    let (started, finished) = (
        timestamp(args, "startedAt")?,
        timestamp(args, "finishedAt")?,
    );
    let inserted = sqlx::query("INSERT INTO team_validation_runs(thread_id,operation_id,generation,member_id,command,exit_code,missing_toolchain,revisions,environment,output_tail,started_at,finished_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT(thread_id,operation_id) DO NOTHING")
        .bind(binding.thread).bind(op).bind(binding.generation).bind(binding.actor).bind(&command)
        .bind(exit).bind(missing).bind(&revisions).bind(&environment).bind(output)
        .bind(started).bind(finished).execute(&mut **tx).await?;
    if inserted.rows_affected() == 0 {
        // A replay reports the same execution; anything else is a different run.
        let same: bool = sqlx::query_scalar("SELECT command=$3 AND exit_code IS NOT DISTINCT FROM $4 AND missing_toolchain IS NOT DISTINCT FROM $5 AND revisions=$6 FROM team_validation_runs WHERE thread_id=$1 AND operation_id=$2")
            .bind(binding.thread).bind(op).bind(&command).bind(exit).bind(missing).bind(&revisions)
            .fetch_one(&mut **tx).await?;
        if !same {
            return Err(AppError::Conflict(
                "Validation operation already names a different run.".into(),
            ));
        }
    }
    Ok(())
}

fn evidence(row: &sqlx::postgres::PgRow) -> Value {
    json!({
        "operationId": row.get::<String,_>("operation_id"),
        "command": row.get::<Value,_>("command"),
        "exitCode": row.get::<Option<i64>,_>("exit_code"),
        "missingToolchain": row.get::<Option<String>,_>("missing_toolchain"),
        "revisions": row.get::<Value,_>("revisions"),
        "environment": row.get::<Value,_>("environment"),
        "generation": row.get::<i64,_>("generation"),
        "outputTail": row.get::<String,_>("output_tail"),
        "startedAt": row.get::<chrono::DateTime<chrono::Utc>,_>("started_at"),
        "finishedAt": row.get::<chrono::DateTime<chrono::Utc>,_>("finished_at"),
    })
}

const COLUMNS: &str = "operation_id,command,exit_code,missing_toolchain,revisions,environment,generation,output_tail,started_at,finished_at";

/// Every recorded run on a thread, oldest first, for status.
pub(super) async fn list(state: &AppState, thread: Uuid) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM team_validation_runs WHERE thread_id=$1 ORDER BY recorded_at,operation_id"
    ))
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows.iter().map(evidence).collect())
}

fn quoted(command: &Value) -> String {
    command
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The cited runs, in citation order. Refuses a completion that cites no run,
/// an unrecorded run, a run whose toolchain was missing, a failed run, or a run
/// recorded with uncommitted changes to tracked files.
pub(super) async fn cited(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    args: &Value,
) -> AppResult<Vec<Value>> {
    let ids: Vec<&str> = args["validationRuns"]
        .as_array()
        .filter(|ids| !ids.is_empty() && ids.len() <= MAX_CITED)
        .ok_or_else(|| {
            AppError::Invalid(
                "Cite the passing validation runs System recorded (validationRuns).".into(),
            )
        })?
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| AppError::Invalid("Invalid validation run ID.".into()))
        })
        .collect::<AppResult<_>>()?;
    let mut runs = Vec::with_capacity(ids.len());
    let mode = verdict_mode(tx, thread).await?;
    for id in ids {
        let row = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM team_validation_runs WHERE thread_id=$1 AND operation_id=$2"
        ))
        .bind(thread)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| {
            AppError::Conflict(format!(
                "Validation run {id} was not recorded by this thread's environment."
            ))
        })?;
        let run = evidence(&row);
        if verdict_trusted(&run["command"], "", None).is_some() {
            // A judgment supplements ordinary validation. Citing the judgment
            // itself must never satisfy the requirement for matching revisions.
            if mode != VerdictMode::Enforce
                || run["command"][1] == "freeze"
                || run["environment"]["verdictFreeze"].is_string()
            {
                continue;
            }
            if run["environment"]["verdictTrusted"] != true {
                return Err(AppError::Conflict(format!(
                    "Validation run {id} is untrusted: its contract hash is missing or differs from the bound scope."
                )));
            }
        }
        if let Some(tool) = run["missingToolchain"].as_str() {
            return Err(AppError::Conflict(format!(
                "Validation run {id} did not run: `{tool}` is not installed in this thread's environment. Record the missing toolchain and ask; do not complete."
            )));
        }
        if run["exitCode"] != json!(0) {
            return Err(AppError::Conflict(format!(
                "Validation run {id} (`{}`) did not pass: exit code {}.",
                quoted(&run["command"]),
                run["exitCode"]
            )));
        }
        if run["revisions"].as_object().is_none_or(|r| r.is_empty()) {
            return Err(AppError::Conflict(format!(
                "Validation run {id} names no code revision; run it in the committed workspace."
            )));
        }
        let dirty: Vec<&str> = run["revisions"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, r)| r["dirty"] == true)
            .map(|(path, _)| path.as_str())
            .collect();
        if !dirty.is_empty() {
            return Err(AppError::Conflict(format!(
                "Validation run {id} ran with uncommitted changes in {}; commit them (and push them if the repository has a remote), then run validation again.",
                dirty.join(", ")
            )));
        }
        runs.push(run);
    }
    if runs.is_empty() {
        return Err(AppError::Conflict(
            "Cite a passing validation run for the delivery.".into(),
        ));
    }
    if mode == VerdictMode::Enforce {
        let row = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM team_validation_runs WHERE thread_id=$1 AND command->>0='/sandbox/.system-agent/bin/oss-verdict' AND command->>1='run' ORDER BY recorded_at DESC,operation_id DESC LIMIT 1"
        )).bind(thread).fetch_optional(&mut **tx).await?;
        let required: bool = sqlx::query_scalar(
            "SELECT COALESCE(scope_binding ? 'verdictContract',false) FROM team_work WHERE thread_id=$1"
        ).bind(thread).fetch_one(&mut **tx).await?;
        if required && row.is_none() {
            return Err(AppError::Conflict(
                "The accepted task contract has no recorded judgment.".into(),
            ));
        }
        if let Some(row) = row {
            let verdict = evidence(&row);
            if (required && !verdict["environment"]["verdictFreeze"].is_string())
                || verdict["environment"]["verdictTrusted"] != true
                || verdict["exitCode"] != json!(0)
                || verdict["missingToolchain"] != Value::Null
                || !runs
                    .iter()
                    .any(|run| run["revisions"] == verdict["revisions"])
            {
                return Err(AppError::Conflict("The latest verdict is untrusted, failed, or ran on different code. Run validation again.".into()));
            }
        }
    }
    Ok(runs)
}

/// Markdown evidence for the published result. Values come from recorded runs.
pub(super) fn markdown(runs: &[Value]) -> String {
    let cell = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    let mut out = String::from(
        "| Command | Exit | Revisions | Environment | Finished |\n|---|---|---|---|---|\n",
    );
    for run in runs {
        let revisions = run["revisions"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(path, r)| format!("{path}@{}", r["commit"].as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(", ");
        let env = &run["environment"];
        let environment = [&env["toolchain"], &env["toolchainVersion"], &env["os"]]
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} |\n",
            cell(&quoted(&run["command"])),
            run["exitCode"],
            cell(&revisions),
            cell(&environment),
            run["finishedAt"].as_str().unwrap_or_default()
        ));
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn verdict_mode_defaults_to_off_and_parses_project_values() {
        assert_eq!(VerdictMode::default(), VerdictMode::Off);
        for (value, expected) in [
            ("off", VerdictMode::Off),
            ("report", VerdictMode::Report),
            ("enforce", VerdictMode::Enforce),
        ] {
            assert_eq!(
                serde_json::from_value::<VerdictMode>(json!(value)).unwrap(),
                expected
            );
        }
        assert!(serde_json::from_value::<VerdictMode>(json!("invalid")).is_err());
    }

    #[test]
    fn verdict_requires_the_bound_scope_hash() {
        let cmd = json!(["/sandbox/.system-agent/bin/oss-verdict", "run"]);
        let pin = "a".repeat(64);
        let output = format!("oss-verdict: contract source: /tmp/scope.md sha256:{pin}\n");
        assert_eq!(verdict_trusted(&cmd, &output, Some(&pin)), Some(true));
        let public = format!("verdict: contract source: /tmp/scope.md sha256:{pin}\n");
        assert_eq!(verdict_trusted(&cmd, &public, Some(&pin)), Some(true));
        assert_eq!(
            verdict_trusted(&cmd, &public, Some(&"b".repeat(64))),
            Some(false)
        );
        assert_eq!(
            verdict_trusted(&cmd, &format!("{output}{public}"), Some(&pin)),
            Some(false)
        );
        assert_eq!(
            verdict_trusted(&json!(["/tmp/verdict", "run"]), &public, Some(&pin)),
            None
        );
        let freeze = json!([
            "/sandbox/.system-agent/bin/oss-verdict",
            "freeze",
            "--contract",
            "/tmp/scope.md"
        ]);
        assert_eq!(verdict_trusted(&freeze, &output, Some(&pin)), Some(true));
        assert_eq!(
            verdict_trusted(&freeze, &output.repeat(2), Some(&pin)),
            Some(false)
        );
        assert_eq!(verdict_trusted(&cmd, "", Some(&pin)), Some(false));
        assert_eq!(
            verdict_trusted(&cmd, &output, Some(&"b".repeat(64))),
            Some(false)
        );
        assert_eq!(verdict_trusted(&cmd, &output, None), Some(false));
    }

    async fn task_fixture(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        pin: &str,
    ) -> anyhow::Result<minion::Binding> {
        // Exercise the production validation table and queries with only the
        // thread, project variable and attempt columns needed by this test.
        sqlx::raw_sql("CREATE TEMP TABLE team_work(thread_id uuid, project_id uuid, scope_binding jsonb);
            CREATE TEMP TABLE project_variables(project_id uuid, name text, environment text, kind text, value text);
            CREATE TEMP TABLE team_coding_attempts(thread_id uuid, created_at timestamptz);
            CREATE TEMP TABLE team_validation_runs (LIKE team_validation_runs INCLUDING ALL);")
            .execute(&mut **tx).await?;
        let thread = Uuid::new_v4();
        let binding = minion::Binding {
            id: Uuid::new_v4(),
            thread,
            actor: Uuid::new_v4(),
            org: Uuid::new_v4(),
            conversation: Uuid::new_v4(),
            grant: Uuid::new_v4(),
            generation: 1,
            sandbox_id: "local".into(),
            sandbox_name: "local".into(),
        };
        let scope = json!({"scope":{"contentSha256":pin,"path":"scopes/total.md"},
            "revision":"scope-revision","verdictContract":{"source":"chief_request","project":"shop"}});
        sqlx::query("INSERT INTO team_work VALUES ($1,$1,$2)")
            .bind(thread)
            .bind(scope)
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "INSERT INTO project_variables VALUES ($1,'VERDICT_MODE','','variable','enforce')",
        )
        .bind(thread)
        .execute(&mut **tx)
        .await?;
        Ok(binding)
    }

    fn task_run(pin: &str, op: &str, action: &str, store: &str, code: i32) -> Value {
        let program = "/sandbox/.system-agent/bin/oss-verdict";
        let file = "/sandbox/knowledge/scopes/total.md";
        json!({
            "operationId":op,"command":[program,action,"--contract",file],"generation":1,"exitCode":code,
            "environment":{"workingDirectory":"/shop","verdictStoreSha256":store,"verdictTrusted":true},
            "outputTail":format!("oss-verdict: contract source: {file} sha256:{pin}"),
            "revisions":{"/shop":{"commit":"a".repeat(40),"tree":"b".repeat(40),"dirty":false}},
            "startedAt":1800000000,"finishedAt":1800000001
        })
    }

    pub(crate) async fn check_refresh_completion(pool: sqlx::PgPool) -> anyhow::Result<()> {
        use crate::source::changes::verdict_refresh::tests::accepted_payload;
        use crate::team_work::verdict_refresh::complete;

        let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
        let mut tx = pool.begin().await?;
        let pin = "a".repeat(64);
        let binding = task_fixture(&mut tx, &pin).await?;
        let store = "f".repeat(64);
        let freeze = format!("scope-freeze:{pin}");
        record(
            &mut tx,
            &binding,
            &task_run(&pin, &freeze, "freeze", &store, 0),
        )
        .await?;
        sqlx::query("INSERT INTO team_coding_attempts VALUES ($1,clock_timestamp())")
            .bind(binding.thread)
            .execute(&mut *tx)
            .await?;

        // A completed delivery has one claimed check and no opportunity to code again.
        sqlx::raw_sql("CREATE TEMP TABLE source_submissions(id uuid, thread_id uuid, state text, head_sha text);
            CREATE TEMP TABLE verdict_refresh_jobs (LIKE verdict_refresh_jobs INCLUDING ALL);")
            .execute(&mut *tx).await?;
        let submission = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let head = "c".repeat(40);
        sqlx::query("INSERT INTO source_submissions VALUES ($1,$2,'pending',$3)")
            .bind(submission)
            .bind(binding.thread)
            .bind(&head)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO verdict_refresh_jobs(submission_id,desired_head,freeze_id,running_head,running_freeze_id,running_attempt,running_binding) VALUES ($1,$2,$3,$2,$3,$4,$5)")
            .bind(submission).bind(&head).bind(&freeze).bind(attempt).bind(binding.id)
            .execute(&mut *tx).await?;
        let op = format!("verdict-refresh:{attempt}");
        let mut args = json!({"submissionId":submission,"attemptId":attempt,
            "record":task_run(&pin, &op, "run", &store, 0)});
        args["record"]["verdictPayload"] = accepted_payload(&head, &pin);
        // The old head, a dirty checkout and a replacement freeze all fail the same claim.
        assert!(matches!(
            complete(&state, &mut tx, &binding, &args).await,
            Err(AppError::Conflict(_))
        ));
        args["record"]["revisions"]["/shop"]["commit"] = json!(head);
        args["record"]["revisions"]["/shop"]["dirty"] = json!(true);
        assert!(matches!(
            complete(&state, &mut tx, &binding, &args).await,
            Err(AppError::Conflict(_))
        ));
        args["record"]["revisions"]["/shop"]["dirty"] = json!(false);
        args["record"]["command"][1] = json!("freeze");
        assert!(matches!(
            complete(&state, &mut tx, &binding, &args).await,
            Err(AppError::Conflict(_))
        ));
        args["record"]["command"][1] = json!("run");
        complete(&state, &mut tx, &binding, &args).await?;
        assert!(matches!(
            complete(&state, &mut tx, &binding, &args).await,
            Err(AppError::Conflict(_))
        ));
        let environment: Value = sqlx::query_scalar(
            "SELECT environment FROM team_validation_runs WHERE operation_id=$1",
        )
        .bind(&op)
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(environment["verdictTrusted"], true);
        assert_eq!(environment["verdictFreeze"], freeze);
        assert_eq!(
            environment["verdictPayload"],
            args["record"]["verdictPayload"]
        );
        let counts: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM team_validation_runs),
            (SELECT count(*) FROM team_coding_attempts), (SELECT count(*) FROM verdict_refresh_jobs)")
            .fetch_one(&mut *tx).await?;
        assert_eq!(
            counts,
            (2, 1, 0),
            "one freeze, one run, no new coding or pending check"
        );
        tx.rollback().await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL"]
    async fn postgres_task_judgment_needs_an_earlier_freeze_and_matching_tree() -> anyhow::Result<()>
    {
        let schema = studio_db::test_util::TestSchema::create("scope_receipt", 1).await?;
        let pool = schema.pool();
        let mut tx = pool.begin().await?;
        let pin = "a".repeat(64);
        let binding = task_fixture(&mut tx, &pin).await?;
        let thread = binding.thread;
        let run = |op: &str, action: &str, store: &str, code: i32| {
            task_run(&pin, op, action, store, code)
        };
        let db = "f".repeat(64);
        let mut ordinary = run("check", "run", &db, 0);
        ordinary["command"] = json!(["cargo", "test"]);
        record(&mut tx, &binding, &ordinary).await?;
        let ids = json!({"validationRuns":["check"]});
        assert!(cited(&mut tx, thread, &ids).await.is_err());
        let freeze = run(&format!("scope-freeze:{pin}"), "freeze", &db, 0);
        record(&mut tx, &binding, &freeze).await?;
        assert!(cited(&mut tx, thread, &ids).await.is_err());
        sqlx::query("INSERT INTO team_coding_attempts VALUES ($1,clock_timestamp())")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        record(&mut tx, &binding, &freeze).await?;
        for (id, hash, exit, pass) in [
            ("run-1", "d".repeat(64), 0, false),
            ("run-2", db.clone(), 1, false),
            ("run-3", db.clone(), 0, true),
        ] {
            record(&mut tx, &binding, &run(id, "run", &hash, exit)).await?;
            assert_eq!(cited(&mut tx, thread, &ids).await.is_ok(), pass, "{id}");
        }
        assert!(
            cited(&mut tx, thread, &json!({"validationRuns":["run-3"]}))
                .await
                .is_err()
        );
        let mut stale = run("run-4", "run", &db, 0);
        stale["revisions"]["/shop"]["tree"] = json!("c".repeat(40));
        record(&mut tx, &binding, &stale).await?;
        assert!(cited(&mut tx, thread, &ids).await.is_err());
        sqlx::query("UPDATE project_variables SET value='report'")
            .execute(&mut *tx)
            .await?;
        assert!(cited(&mut tx, thread, &ids).await.is_ok());
        tx.rollback().await?;
        schema.drop().await?;
        Ok(())
    }

    fn checked(revision: Value) -> AppResult<Value> {
        revisions(&json!({"revisions":{"/sandbox/app":revision}}))
    }

    #[test]
    fn a_revision_may_name_its_tree() {
        let commit = "a".repeat(40);
        let with_tree = json!({"commit":commit,"tree":"b".repeat(40),"dirty":false});
        assert_eq!(
            checked(with_tree.clone()).unwrap()["/sandbox/app"],
            with_tree
        );
        assert!(checked(json!({"commit":commit,"dirty":false})).is_ok());
        assert!(checked(json!({"commit":commit,"tree":"c".repeat(64),"dirty":true})).is_ok());
        for tree in [
            json!(""),
            json!("b".repeat(39)),
            json!("z".repeat(40)),
            json!(1),
        ] {
            assert!(
                matches!(
                    checked(json!({"commit":commit,"tree":tree,"dirty":false})),
                    Err(AppError::Invalid(_))
                ),
                "{tree}"
            );
        }
    }
}
