//! A single batch for the authorized review queue. Leave evidence and commands
//! out of the list payload. Opening a change re-reads its complete review.
use super::*;

pub(super) async fn attach(state: &AppState, changes: &mut [Change], mode: &str) -> AppResult<()> {
    let open = |change: &Change| {
        change.provider == "our_git" && matches!(change.state.as_str(), "pending" | "available")
    };
    let threads: Vec<_> = changes
        .iter()
        .filter(|c| open(c))
        .filter_map(|c| c.thread_id)
        .collect();
    if threads.is_empty() {
        return Ok(());
    }
    type ThreadRuns = (Uuid, Value, Value, Option<String>, Value);
    let rows: Vec<ThreadRuns> = sqlx::query_as(
        "SELECT b.thread_id,b.repositories,b.checkout_paths,w.scope_binding->'scope'->>'contentSha256',
          COALESCE((SELECT jsonb_agg(jsonb_build_object(
            'command',v.command,'exitCode',v.exit_code,'missingToolchain',v.missing_toolchain,
            'revisions',v.revisions,
            'hasVerdict',jsonb_typeof(v.environment->'verdictPayload'->'verdicts')='array'
              AND v.environment->'verdictPayload'->'verdicts'->0 IS NOT NULL,
            'environment',jsonb_build_object(
              'workingDirectory',v.environment->'workingDirectory',
              'verdictMode',v.environment->'verdictMode','verdictTrusted',v.environment->'verdictTrusted',
              'verdictScope',v.environment->'verdictScope','verdictFreeze',v.environment->'verdictFreeze',
              'verdictStatus',v.environment->'verdictStatus'
            )) ORDER BY v.recorded_at DESC,v.operation_id DESC)
            FROM team_validation_runs v WHERE v.thread_id=b.thread_id
              AND v.command->>1='run' AND v.command->>2 IN ('--all','--contract')), '[]'::jsonb)
         FROM thread_source_bindings b LEFT JOIN team_work w ON w.thread_id=b.thread_id
         WHERE b.thread_id=ANY($1)"
    ).bind(&threads).fetch_all(&state.pool).await?;
    let failures: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT j.submission_id,j.desired_head,j.freeze_id,j.failure FROM verdict_refresh_jobs j \
         JOIN source_submissions s ON s.id=j.submission_id WHERE s.thread_id=ANY($1) AND j.failure IS NOT NULL",
    ).bind(&threads).fetch_all(&state.pool).await?;
    for change in changes.iter_mut().filter(|c| open(c)) {
        let Some((_, repositories, paths, scope, runs)) =
            rows.iter().find(|r| Some(r.0) == change.thread_id)
        else {
            continue;
        };
        let dir = checkout(change, repositories, paths).unwrap_or_default();
        let (tasks, suites): (Vec<_>, Vec<_>) = runs
            .as_array()
            .into_iter()
            .flatten()
            .cloned()
            .partition(|r| r["command"][2] == "--contract");
        let mut task = verdict_check(&tasks, dir, &change.head_sha, scope.as_deref());
        let failure = match ChangeId::parse(&change.id) {
            Ok(ChangeId::Submission(id)) => failures
                .iter()
                .find(|(submission, head, freeze, _)| {
                    *submission == id
                        && head == &change.head_sha
                        && *freeze
                            == format!("scope-freeze:{}", scope.as_deref().unwrap_or_default())
                })
                .map(|(_, _, _, reason)| reason.as_str()),
            _ => None,
        };
        verdict_refresh::apply_failure(&mut task, failure);
        let suite = verdict_check(&suites, dir, &change.head_sha, scope.as_deref());
        let has_task = task.get("verdictStatus").is_some();
        let mut add = |check: &Value| {
            change.checks.push(json!({
                "name":"Verdict", "reportOnly":true, "state":check["state"],
                "verdictMode":mode, "verdictStatus":check["verdictStatus"], "refreshFailure":check["refreshFailure"]
            }));
        };
        if has_task {
            add(&task);
        }
        if !has_task
            || (suite.get("verdictStatus").is_some() && suite["verdictStatus"] != "no_contract")
        {
            add(&suite);
        }
    }
    Ok(())
}
