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
    type ThreadRuns = (
        Uuid,
        Value,
        Value,
        Option<String>,
        Value,
        Value,
        Option<Value>,
    );
    let rows: Vec<ThreadRuns> = sqlx::query_as(
        "SELECT t.thread_id,COALESCE(b.repositories,'[]'::jsonb),COALESCE(b.checkout_paths,'{}'::jsonb),NULLIF(w.scope_binding->'scope'->>'contentSha256',''),
          COALESCE((SELECT jsonb_agg(jsonb_build_object(
            'command',v.command,'exitCode',v.exit_code,'missingToolchain',v.missing_toolchain,
            'revisions',v.revisions,
            'hasVerdict',jsonb_typeof(v.environment->'verdictPayload'->'verdicts')='array'
              AND v.environment->'verdictPayload'->'verdicts'->0 IS NOT NULL,
            'environment',jsonb_build_object(
              'workingDirectory',v.environment->'workingDirectory',
              'verdictMode',v.environment->'verdictMode','verdictTrusted',v.environment->'verdictTrusted',
              'verdictScope',v.environment->'verdictScope','verdictFreeze',v.environment->'verdictFreeze',
              'verdictStatus',v.environment->'verdictStatus',
              'verdictPayload',v.environment->'verdictPayload'
            )) ORDER BY v.recorded_at DESC,v.operation_id DESC)
            FROM team_validation_runs v WHERE v.thread_id=t.thread_id
              AND v.command->>1='run' AND (v.command->>0='oss-verdict' OR v.command->>0 LIKE '%/oss-verdict')), '[]'::jsonb)
         ,COALESCE(w.scope_binding,'null'::jsonb),
           (SELECT f.environment FROM team_validation_runs f WHERE f.thread_id=t.thread_id
             AND f.operation_id='scope-freeze:' || NULLIF(w.scope_binding->'scope'->>'contentSha256','')
             AND f.command->>1='freeze' AND f.exit_code=0 AND f.environment->'verdictTrusted'='true'::jsonb LIMIT 1)
         FROM unnest($1::uuid[]) AS t(thread_id)
         LEFT JOIN thread_source_bindings b ON b.thread_id=t.thread_id
         LEFT JOIN team_work w ON w.thread_id=t.thread_id"
    ).bind(&threads).fetch_all(&state.pool).await?;
    let jobs: Vec<(Uuid, String, String, Option<String>)> = sqlx::query_as(
        "SELECT j.submission_id,j.desired_head,j.freeze_id,j.failure FROM verdict_refresh_jobs j \
         JOIN source_submissions s ON s.id=j.submission_id WHERE s.thread_id=ANY($1)",
    )
    .bind(&threads)
    .fetch_all(&state.pool)
    .await?;
    for change in changes.iter_mut().filter(|c| open(c)) {
        let Some((_, repositories, paths, scope, runs, bound, receipt)) =
            rows.iter().find(|r| Some(r.0) == change.thread_id)
        else {
            continue;
        };
        let dir = checkout(change, repositories, paths)
            .unwrap_or_default()
            .to_owned();
        let (tasks, suites): (Vec<_>, Vec<_>) = runs
            .as_array()
            .into_iter()
            .flatten()
            .cloned()
            .partition(|r| r["command"][2] == "--contract");
        let mut task = verdict_check(&tasks, &dir, &change.head_sha, scope.as_deref());
        let job = match ChangeId::parse(&change.id) {
            Ok(ChangeId::Submission(id)) => jobs.iter().find(|(submission, head, freeze, _)| {
                *submission == id
                    && head == &change.head_sha
                    && scope
                        .as_deref()
                        .map(|pin| *freeze == format!("scope-freeze:{pin}"))
                        .unwrap_or(true)
            }),
            _ => None,
        };
        if let Some((_, _, _, failure)) = job {
            verdict_refresh::apply_job(&mut task, failure.as_deref());
        }
        let mut suite = verdict_check(&suites, &dir, &change.head_sha, scope.as_deref());
        if task.get("verdictStatus").is_none() && suite.get("verdictStatus").is_none() {
            let all: Vec<_> = tasks.iter().chain(&suites).cloned().collect();
            suite = verdict_check(&all, &dir, &change.head_sha, scope.as_deref());
        }
        let has_task = task.get("verdictStatus").is_some();
        let first = change.checks.len();
        if has_task {
            change
                .checks
                .extend(list_checks("Task verdict", &task, mode));
        } else if bound["verdictContract"]["obligations"].is_array() && !dir.is_empty() {
            if let Some(receipt) = receipt {
                let mut pending = verdict_sources::pending(bound, receipt, &dir, mode);
                for row in &mut pending {
                    row["coverageReason"] = task["coverageReason"].clone();
                    if let Some(object) = row.as_object_mut() {
                        object.remove("decisionRef");
                    }
                }
                change.checks.extend(pending);
            }
        }
        if change.checks.len() == first
            || (suite.get("verdictStatus").is_some() && suite["verdictStatus"] != "no_contract")
        {
            change
                .checks
                .extend(list_checks("Project verdict", &suite, mode));
        }
    }
    Ok(())
}

fn list_checks(name: &str, check: &Value, mode: &str) -> Vec<Value> {
    let Some(reports) = check["verdictPayload"]["reports"]
        .as_array()
        .filter(|r| !r.is_empty())
    else {
        return vec![list_check(name, check, mode)];
    };
    studio_core::verdict::checks(reports).into_iter().map(|row| {
        let insufficient = row["state"] == "pending" && row["evidence"].as_array().is_some_and(|items|
            items.iter().any(|e| e["observation"]["reason_code"] == "evidence_unavailable"));
        json!({"name":row["name"], "displayName":row["explanation"], "explanation":row["explanation"],
            "resultKind":name, "state":row["state"], "reportOnly":true, "verdictMode":mode,
            "obligationState":row["obligationState"], "verdictId":row["verdictId"],
            "contractHash":row["contractHash"], "verdictStatus":if insufficient { json!("insufficient_evidence") } else { Value::Null }})
    }).collect()
}

fn list_check(name: &str, check: &Value, mode: &str) -> Value {
    json!({"name":name, "reportOnly":true, "state":check["state"],
        "verdictMode":mode, "verdictStatus":check["verdictStatus"],
        "refreshFailure":check["refreshFailure"], "coverageReason":check["coverageReason"],
        "previousHead":check["previousHead"], "previousObligations":check["previousObligations"]})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verdict_coverage_list_and_detail_agree() {
        let detail = json!({"state":"pending","verdictStatus":"stale_head", "refreshFailure":"reason",
            "previousHead":"old","previousObligations":[{"name":"one"}],"coverageReason":{"runsSeen":1}});
        let list = list_check("Task verdict", &detail, "enforce");
        for key in [
            "state",
            "verdictStatus",
            "refreshFailure",
            "previousHead",
            "previousObligations",
            "coverageReason",
        ] {
            assert_eq!(list[key], detail[key], "{key}");
        }
        let reports = json!([{"contract":{"digest":"contract","obligations":[{"id":"one","claim":"One"}]},
            "verdict":{"id":"v","obligations":[{"obligation_id":"one","state":"supported"}]}}]);
        let check = json!({"verdictPayload":{"reports":reports}});
        let listed = list_checks("Task verdict", &check, "enforce");
        let mut full = studio_core::verdict::checks(reports.as_array().unwrap());
        for row in &mut full {
            row["verdictMode"] = json!("enforce");
        }
        let status =
            |rows| studio_core::verdict::status(&json!({"checks":rows}), "thread").unwrap();
        assert_eq!(status(&listed)["verdict"], status(&full)["verdict"]);
        assert_eq!(status(&listed)["counts"], status(&full)["counts"]);
    }
    #[test]
    fn verdict_coverage_task_and_project_rows_stay_distinct() {
        let check = json!({"state":"pending"});
        let task = list_check("Task verdict", &check, "report");
        let project = list_check("Project verdict", &check, "report");
        assert_ne!(task["name"], project["name"]);
        let status = studio_core::verdict::status(&json!({"checks":[
            {"name":"same","resultKind":"Task verdict","state":"passed","reportOnly":true,"explanation":"Task"},
            {"name":"same","resultKind":"Project verdict","state":"passed","reportOnly":true,"explanation":"Project"}
        ]}), "thread").unwrap();
        assert_ne!(
            status["obligations"][0]["id"],
            status["obligations"][1]["id"]
        );
        assert_eq!(status["obligations"][0]["obligationId"], "same");
    }
}
