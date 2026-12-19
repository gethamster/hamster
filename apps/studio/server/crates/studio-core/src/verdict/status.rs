//! One ordered, evidence-only projection for Studio and its clients.
//! Workflow ownership is never inferred from a failure or the absence of a run.
use serde_json::{Value, json};
use std::fmt::Write;

fn kind(check: &Value) -> &'static str {
    match check["verdictStatus"].as_str() {
        Some("stale_contract" | "stale_head") => "out_of_date",
        Some("no_contract") => "no_contract",
        Some("running") => "running",
        Some("not_installed" | "unavailable") => "unavailable",
        Some("insufficient_evidence") => "needs_evidence",
        Some(_) => "error",
        None if !check["missingToolchain"].is_null() || check["unavailable"] == true => {
            "unavailable"
        }
        None if check["state"] == "failed" && check["fixing"] == true => "fixing",
        None if check["state"] == "failed" => "failed",
        None if check["state"] == "passed" => "passed",
        None if check["obligationState"].is_string() => "needs_evidence",
        None => "not_run",
    }
}

// Special run states take precedence. Otherwise use the stored judgment; row
// states remain independent and can include an optional failure on acceptance.
fn overall_kind(check: &Value) -> &'static str {
    let state = kind(check);
    if !matches!(state, "passed" | "failed" | "fixing" | "needs_evidence") {
        return state;
    }
    match check["decision"].as_str() {
        Some("accept") if matches!(state, "failed" | "fixing") && check["mandatory"] != false => {
            "error"
        }
        Some("accept") => "passed",
        Some("reject") => {
            if state == "fixing" {
                "fixing"
            } else {
                "failed"
            }
        }
        Some("gather_evidence") => "needs_evidence",
        _ => state,
    }
}

fn value(check: &Value, status: &str) -> Value {
    let observations = || {
        check["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| &v["observation"])
    };
    if let Some(observation) = observations()
        .find(|o| o["result"] == "fail")
        .or_else(|| observations().next())
    {
        let m = &observation["measurement"];
        if let (Some(b), Some(c), Some(r), Some(n), Some(p)) = (
            m["baseline_ms"].as_f64(),
            m["candidate_ms"].as_f64(),
            m["threshold_ratio"].as_f64(),
            m["samples"].as_u64(),
            m["provenance"].as_str(),
        ) && b > 0.0
            && b <= 1e12
            && (0.0..=1e12).contains(&c)
            && r > 0.0
            && r <= 1e6
            && (1..=1_000_000).contains(&n)
            && matches!(p, "benchmark" | "synthetic")
        {
            return json!(format!(
                "{b} ms baseline → {c} ms candidate · ratio ≤ {r} · {n} samples · {p}"
            ));
        }
        if let Some(note) = observation["note"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
        {
            return json!(note.chars().take(300).collect::<String>());
        }
        if let Some(exit) = observation["exit_code"].as_i64() {
            return json!(format!("Exit {exit}"));
        }
    }
    match status {
        "needs_evidence" => json!("No evidence yet"),
        "running" => json!("Checking now"),
        _ => Value::Null,
    }
}

fn summary(verdict: &str, counts: &Value, running: &Value, installed: bool) -> String {
    let count = |s: &str| counts[s].as_u64().unwrap_or(0);
    let n = counts
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
        .filter_map(Value::as_u64)
        .sum::<u64>();
    let failed = count("failed") + count("fixing");
    let needs = count("needs_evidence");
    let passed = count("passed");
    let noun = if n == 1 { "obligation" } else { "obligations" };
    match verdict {
        "failed" | "merged_with_failures" => {
            let mut s = format!("{failed} of {n} {noun} failed.");
            if needs > 0 {
                let _ = write!(
                    s,
                    " {needs} {} evidence.",
                    if needs == 1 { "needs" } else { "need" }
                );
            }
            s
        }
        "passed" if failed > 0 || needs > 0 || passed < n => {
            format!(
                "Verdict accepted. {passed} of {n} {noun} passed; {failed} failed and {needs} need evidence."
            )
        }
        "passed" if n == 1 => "1 obligation passed.".into(),
        "passed" => format!("All {n} obligations passed."),
        "running" => format!(
            "{passed} of {n} passed. Running: {}.",
            running["name"].as_str().unwrap_or("Verdict")
        ),
        "needs_evidence" => format!(
            "{needs} of {n} {noun} need{} evidence.",
            if n == 1 { "s" } else { "" }
        ),
        "out_of_date" => "This result is for an older commit or contract.".into(),
        "no_contract" => "This change has no contract yet.".into(),
        "error" => "The Verdict run stopped with an error before a verdict came back.".into(),
        "unavailable" if installed => "The Verdict service is unavailable.".into(),
        "unavailable" => "Verdict isn't installed on this instance.".into(),
        _ => "No trusted result is stored for this revision.".into(),
    }
}

/// Project actor-authorized checks. Keep notes and links, never copy output tails into chat.
pub fn status(change: &Value, scope: &str) -> Option<Value> {
    let mut checks: Vec<_> = change["checks"]
        .as_array()?
        .iter()
        .filter(|c| c["reportOnly"] == true)
        .collect();
    let order = [
        "out_of_date",
        "error",
        "unavailable",
        "no_contract",
        "fixing",
        "failed",
        "needs_evidence",
        "running",
        "not_run",
        "passed",
    ];
    checks.sort_by_key(|c| {
        (
            order.iter().position(|k| *k == overall_kind(c)),
            order.iter().position(|k| *k == kind(c)),
        )
    });
    let first = *checks.first()?;
    let merged = change["state"] == "merged";
    let enforce = first["verdictMode"] == "enforce";
    let verdict = match overall_kind(first) {
        "fixing" | "failed" if merged && !enforce => "merged_with_failures",
        "fixing" => "failed",
        other => other,
    };
    let mut counts =
        json!({"passed":0,"fixing":0,"failed":0,"needs_evidence":0,"running":0,"not_run":0});
    let mut running = Value::Null;
    let mut rows = Vec::new();
    let mut actions = Vec::new();
    let can_request = change["threadId"].is_string()
        && !matches!(
            change["state"].as_str(),
            Some("merged" | "rejected" | "closed")
        );
    let retry = matches!(
        verdict,
        "error" | "unavailable" | "not_run" | "out_of_date" | "needs_evidence"
    );
    let editable = can_request && !retry && !matches!(verdict, "running" | "no_contract");
    if can_request && retry && change["retryEligible"] == true {
        actions.push("try_again".to_owned());
    }
    let mut locked = false;
    let mut chief = false;
    let historical = first["previousObligations"]
        .as_array()
        .filter(|rows| !rows.is_empty());
    let rows_to_show: Vec<&Value> = historical
        .map(|rows| rows.iter().collect())
        .unwrap_or_else(|| checks.clone());
    for check in &rows_to_show {
        let Some(name_id) = check["name"].as_str() else {
            continue;
        };
        let id = check["requirementId"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                check["contractHash"]
                    .as_str()
                    .or_else(|| check["verdictScope"].as_str())
                    .map(|contract| {
                        super::requirement_id(
                            contract,
                            check["verdictRevision"].as_str().unwrap_or(contract),
                            name_id,
                        )
                    })
            });
        let state = kind(check);
        if counts.get(state).is_none()
            || (check["verdictId"].is_null()
                && !check["explanation"].is_string()
                && !check["contractHash"].is_string())
        {
            continue;
        }
        locked |= check["contractHash"].is_string() || check["verdictFreeze"].is_string();
        chief |= check["verdictFreeze"].is_string() && check["verdictSource"] == "chief_request";
        counts[state] = json!(counts[state].as_u64().unwrap_or(0) + 1);
        let name = check["displayName"].as_str().unwrap_or(name_id);
        if state == "running" && running.is_null() {
            running = json!({"id":id,"name":name});
        }
        if editable
            && state == "passed"
            && let Some(id) = &id
        {
            actions.push(format!("request_evidence:{id}"));
        }
        let result = match state {
            "passed" => Some("accept"),
            "failed" | "fixing" => Some("reject"),
            "needs_evidence" => Some("gather_evidence"),
            _ => None,
        };
        rows.push(json!({"id":id,"name":name,"status":state,"result":result,"claim":check["explanation"],"value":value(check,state),
            "falsifier":check["falsifier"].as_str(),"limitations":check["limitations"].as_str().filter(|v| !v.is_empty()),
            "source":check["source"],"evidence_url":check["evidenceUrl"],"mandatory":check["mandatory"],"resultKind":check["resultKind"]}));
    }
    if editable && locked {
        actions.push("revise_contract".into());
    }
    let fixing = counts["fixing"].as_u64().unwrap_or(0);
    let next = if fixing > 0 && verdict == "failed" {
        Some("chief_sent_back")
    } else {
        None
    };
    let merge = if merged {
        json!({"merged":true})
    } else {
        json!({"allowed":!enforce||verdict=="passed","fixes_running":fixing,"on_merge":null})
    };
    let installed =
        first["missingToolchain"].is_null() && first["verdictStatus"] != "not_installed";
    let commit = if first["previousHead"].is_string() {
        &first["previousHead"]
    } else if first["checkedAt"].is_string() {
        &change["headSha"]
    } else {
        &Value::Null
    };
    let inconsistent = matches!(kind(first), "failed" | "fixing")
        && first["decision"] == "accept"
        && first["mandatory"] != false;
    let message = if inconsistent {
        "The accepted Verdict conflicts with a failed requirement.".to_owned()
    } else {
        first["refreshFailure"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if verdict == "not_run" {
                    let reason = &first["coverageReason"];
                    let detail = if reason.is_null() {
                        ""
                    } else if reason["runsSeen"] == 0 {
                        "No run is recorded for this result."
                    } else if reason["reasons"]["missing_checkout"].as_u64().unwrap_or(0) > 0 {
                        "A checkout path is missing."
                    } else if reason["reasons"]["different_checkout"]
                        .as_u64()
                        .unwrap_or(0)
                        > 0
                    {
                        "Recorded runs use a different checkout."
                    } else if reason["reasons"]["missing_revision"].as_u64().unwrap_or(0) > 0 {
                        "A recorded run has no checkout revision."
                    } else if reason["reasons"]["unclean_tree"].as_u64().unwrap_or(0) > 0 {
                        "A recorded run used an unclean tree."
                    } else if reason["reasons"]["different_command"].as_u64().unwrap_or(0) > 0 {
                        "Recorded runs use another command form."
                    } else {
                        "Recorded runs do not match this checkout or a clean tree."
                    };
                    format!("No trusted result is stored for this revision. {detail}")
                        .trim_end()
                        .to_owned()
                } else {
                    summary(verdict, &counts, &running, installed)
                }
            })
    };
    let mut status = json!({"scope":scope,"verdict":verdict,"summary":message,"next":next,"counts":counts,"running":running,
        "coverageReason":first["coverageReason"],
        "contract":{"written_by":chief.then_some("chief"),"locked":locked,"historical":historical.is_some()},
        "obligations":rows,"previous_result":first["previousDecision"],"screenshots":change["screenshots"].as_array().cloned().unwrap_or_default(),
        "run":{"commit":commit,"current_commit":change["headSha"],"ran_at":first["checkedAt"],"out_of_date":verdict=="out_of_date"},
        "mode":{"setting":if enforce{"enforce"}else{"report_only"},"settings_url":change["verdictSettingsUrl"]},
        "merge":merge,"actions":actions});
    if historical.is_none()
        && matches!(
            verdict,
            "passed" | "failed" | "fixing" | "merged_with_failures" | "needs_evidence"
        )
        && let (Some(base), Some(head)) = (change["baseSha"].as_str(), change["headSha"].as_str())
    {
        let mut comparisons = Vec::new();
        for row in &checks {
            if let Some(c) = super::comparison(&row["behavior"], base, head)
                && !comparisons.contains(&c)
            {
                comparisons.push(c);
            }
        }
        if !comparisons.is_empty() {
            status["behavior"] = Value::Array(comparisons);
        }
    }
    Some(status)
}

/// Compact text fallback for clients without cards.
pub fn text(status: &Value) -> String {
    let mut lines = vec![status["summary"].as_str().unwrap_or_default().to_owned()];
    for report in status["behavior"].as_array().into_iter().flatten() {
        lines.push(format!(
            "Behavior: {} changed, {} unchanged, {} unresolved.",
            report["changed"],
            report["unchanged"],
            report["unresolved"].as_array().map_or(0, Vec::len)
        ));
    }
    for (key, label) in [
        ("fixing", "FIXING"),
        ("failed", "FAILED"),
        ("needs_evidence", "NEEDS EVIDENCE"),
        ("running", "RUNNING"),
        ("not_run", "NOT RUN"),
        ("passed", "PASSED"),
    ] {
        let count = status["counts"][key].as_u64().unwrap_or(0);
        if count == 0 {
            continue;
        }
        lines.push(format!("\n{label} ({count})"));
        if key == "passed" {
            continue;
        }
        for row in status["obligations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["status"] == key)
        {
            let name = row["name"].as_str().unwrap_or_default();
            lines.push(match row["value"].as_str() {
                Some(value) => format!("  {name}    {value}"),
                None => format!("  {name}"),
            });
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grouping_observations_does_not_assign_review_work() {
        let summary = text(&json!({"summary":"All checks passed.", "behavior":[{
            "changed":2, "unchanged":0, "unresolved":[],
            "review_groups":[{"example_indices":[0,1]}]
        }]}));
        assert!(summary.contains("2 changed, 0 unchanged, 0 unresolved"));
        assert!(!summary.contains("to review"));
    }

    #[test]
    fn orders_checks_without_conflating_failure_with_active_repair() {
        let mut change = json!({"threadId":"t","checks":[{"name":"build","state":"passed","contractHash":"abc","reportOnly":true,"output":"private"},{"name":"one","state":"failed","reportOnly":true,"explanation":"first"},{"name":"two","state":"pending","reportOnly":true,"explanation":"second","obligationState":"undecided"},{"name":"ci","state":"failed"}]});
        let read = |c: &Value| status(c, "thread").unwrap();
        let initial = read(&change);
        assert_eq!(
            initial["summary"],
            "1 of 3 obligations failed. 1 needs evidence."
        );
        assert!(initial["next"].is_null());
        assert_eq!(initial["obligations"][0]["name"], "one");
        assert!(!initial.to_string().contains("private"));
        assert!(!initial["contract"]["written_by"].is_string());
        change["checks"][1]["fixing"] = json!(true);
        assert_eq!(read(&change)["next"], "chief_sent_back");
        change["state"] = json!("merged");
        change["checks"][1]["fixing"] = json!(false);
        assert_eq!(read(&change)["verdict"], "merged_with_failures");
        assert_eq!(read(&change)["actions"], json!([]));
    }
    #[test]
    fn stale_or_missing_evidence_cannot_yield_a_pass() {
        assert!(status(&json!({"checks":[]}), "thread").is_none());
        for (input, expected) in [
            ("stale_contract", "out_of_date"),
            ("stale_head", "out_of_date"),
            ("not_installed", "unavailable"),
            ("error", "error"),
            ("no_contract", "no_contract"),
            ("running", "running"),
            ("insufficient_evidence", "needs_evidence"),
        ] {
            let s=status(&json!({"checks":[{"name":"check","reportOnly":true,"state":"passed","contractHash":"a","verdictStatus":input,"verdictMode":"enforce"}]}),"release").unwrap();
            assert_eq!(s["verdict"], expected);
            assert_eq!(s["merge"]["allowed"], false);
        }
    }
    #[test]
    fn accepted_failed_requirement_without_optional_flag_is_a_data_error() {
        for mandatory in [Value::Null, json!(true), json!(false)] {
            for fixing in [false, true] {
                let check = json!({"name":"check", "reportOnly":true, "state":"failed", "fixing":fixing,
                    "contractHash":"a", "verdictMode":"enforce", "decision":"accept", "mandatory":mandatory});
                let result = status(&json!({"checks":[check]}), "release").unwrap();
                assert_eq!(
                    result["verdict"],
                    if mandatory == false {
                        "passed"
                    } else {
                        "error"
                    }
                );
                assert_eq!(result["merge"]["allowed"], mandatory == false);
                if mandatory != false {
                    assert_eq!(
                        result["summary"],
                        "The accepted Verdict conflicts with a failed requirement."
                    );
                }
            }
        }
    }
}
