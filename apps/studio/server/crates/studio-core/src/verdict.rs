//! Project stored oss-verdict records as report-only checks.
mod behavior;
mod status;
pub use behavior::comparison;
use serde_json::{Value, json};
pub use status::{status, text};

/// Stable identity for one requirement in a particular contract revision.
pub fn requirement_id(contract: &str, revision: &str, obligation: &str) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(&(contract, revision, obligation)).expect("strings serialize");
    format!("requirement:{}", hex::encode(Sha256::digest(bytes)))
}

/// The only claim a revision binding makes about an image.
pub fn image_binding(head: Option<&str>, image_head: Option<&str>) -> &'static str {
    match (head, image_head) {
        (Some(head), Some(image)) if head.eq_ignore_ascii_case(image) => "current",
        (Some(_), Some(_)) => "previous",
        _ => "unbound",
    }
}

/// Render only verdicts read from the verdict service, never a console output tail.
pub fn checks(reports: &[Value]) -> Vec<Value> {
    if reports.is_empty() {
        return vec![json!({"name":"oss-verdict", "state":"pending", "reportOnly":true})];
    }
    let mut checks = Vec::new();
    for report in reports {
        let verdict = &report["verdict"];
        let evidence = report["evidence"].as_array().cloned().unwrap_or_default();
        for obligation in report["contract"]["obligations"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let id = &obligation["id"];
            let row = verdict["obligations"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["obligation_id"] == *id);
            let ids = row
                .and_then(|r| r["evidence_ids"].as_array())
                .cloned()
                .unwrap_or_default();
            let cited: Vec<Value> = evidence
                .iter()
                .filter(|e| ids.contains(&e["id"]))
                .cloned()
                .collect();
            let primary = cited
                .iter()
                .find(|e| e["observation"]["result"] == "fail")
                .or_else(|| cited.first());
            let state = match row.and_then(|r| r["state"].as_str()) {
                Some("supported") => "passed",
                Some("contradicted") => "failed",
                _ => "pending",
            };
            let requirement =
                report["contract"]["digest"]
                    .as_str()
                    .zip(id.as_str())
                    .map(|(contract, id)| {
                        let revision = report["contract"]["version"].to_string();
                        requirement_id(contract, &revision, id)
                    });
            let mut check = json!({"requirementId":requirement, "name": id, "decisionRef":obligation["decision_ref"], "state":state, "reportOnly":true, "explanation":obligation["claim"], "falsifier":obligation["falsifier"], "limitations":obligation["limitations"].as_str().filter(|v| !v.is_empty()), "obligationState":row.map(|r| &r["state"]), "exitCode":primary.map(|e| &e["observation"]["exit_code"]), "output":primary.map(|e| &e["observation"]["output_tail"]), "evidence":cited, "evidenceIds":ids, "verdictId":verdict["id"], "contractHash":report["contract"]["digest"], "artifactHash":verdict["artifact_digest"], "decision":verdict["decision"], "mandatory":obligation["mandatory"]});
            // Knowledge authorization removes raw decision refs. Keep only the
            // matching evidence id, never infer a document link from the model.
            if let Some(item) = status::model_evidence(&check) {
                check["modelProofEvidenceId"] = item["id"].clone();
            }
            checks.push(check);
        }
    }
    if checks.is_empty() {
        checks.push(json!({"name":"oss-verdict", "state":"pending", "reportOnly":true}));
    }
    checks
}

/// Link each cited item to its location in the authorized change JSON.
pub fn link_evidence(checks: &mut [Value], detail: &str, offset: usize) {
    for (index, check) in checks.iter_mut().enumerate() {
        let links: Vec<String> = check["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(evidence, _)| format!("{detail}#/checks/{}/evidence/{evidence}", offset + index))
            .collect();
        if !links.is_empty() {
            check["evidenceLinks"] = json!(links);
        }
    }
}

#[cfg(test)]
mod verdict_tests {
    use super::*;
    #[test]
    fn verdict_checks_carry_only_cited_evidence_and_are_report_only() {
        let report = json!({"verdict":{"id":8,"decision":"reject","obligations":[{"obligation_id":"o1","state":"contradicted","evidence_ids":[7,3]},{"obligation_id":"o2","state":"supported","evidence_ids":[4]}]},"contract":{"digest":"sha256:contract","obligations":[{"id":"o1","claim":"works","falsifier":"breaks"},{"id":"o2","claim":"safe","falsifier":"unsafe","limitations":"Up to eight outcomes."}]},"evidence":[{"id":7,"observation":{"result":"pass","exit_code":0}},{"id":3,"observation":{"result":"fail","exit_code":1,"output_tail":"failure"}},{"id":4,"observation":{"result":"pass","exit_code":0}},{"id":5}]});
        let checks = checks(&[report]);
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0]["state"], "failed");
        assert_eq!(checks[0]["explanation"], "works");
        assert_eq!(checks[0]["contractHash"], "sha256:contract");
        assert_eq!(
            checks[0]["evidence"][1]["observation"]["output_tail"],
            "failure"
        );
        assert_eq!(checks[0]["evidence"].as_array().unwrap().len(), 2);
        assert_eq!(checks[0]["exitCode"], 1);
        assert_eq!(checks[0]["output"], "failure");
        assert_eq!(checks[1]["state"], "passed");
        assert!(checks[0]["limitations"].is_null());
        assert_eq!(checks[1]["limitations"], "Up to eight outcomes.");
        let change = json!({"checks":checks, "state":"pending"});
        let status = status(&change, "release").unwrap();
        let passed = &status["obligations"][1];
        assert_eq!(passed["falsifier"], "unsafe");
        assert_eq!(passed["limitations"], "Up to eight outcomes.");
        assert!(checks.iter().all(|c| c["reportOnly"] == true));
        let mut linked = checks;
        link_evidence(&mut linked, "/changes/id", 2);
        assert_eq!(
            linked[0]["evidenceLinks"][1],
            "/changes/id#/checks/2/evidence/1"
        );
        assert_eq!(
            linked[1]["evidenceLinks"][0],
            "/changes/id#/checks/3/evidence/0"
        );
        assert_eq!(super::checks(&[])[0]["state"], "pending");
    }
}
