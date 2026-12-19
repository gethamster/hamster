use serde_json::{Value, json};
use studio_core::verdict::{checks, image_binding, requirement_id, status};

fn projected(mandatory: bool) -> Value {
    let mut obligations = Vec::new();
    let mut results = Vec::new();
    for n in 0..8 {
        let id = format!("check-{n}");
        obligations.push(json!({"id":id,"claim":id,"mandatory":if n == 7 {mandatory} else {true}}));
        results.push(
            json!({"obligation_id":id,"state":if n == 7 {"contradicted"} else {"supported"}}),
        );
    }
    let report = json!({"contract":{"digest":"contract","obligations":obligations},"verdict":{"id":1,"decision":if mandatory {"reject"} else {"accept"},"obligations":results}});
    let mut rows = checks(&[report]);
    for row in &mut rows {
        row["verdictMode"] = json!("enforce");
        row["verdictRevision"] = json!("revision");
    }
    status(
        &json!({"checks":rows,"state":"pending","threadId":"thread"}),
        "release",
    )
    .unwrap()
}

#[test]
fn optional_failure_projects_accepted() {
    let result = projected(false);
    assert_eq!(result["verdict"], "passed");
    assert_eq!(result["merge"]["allowed"], true);
    let row = result["obligations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "check-7")
        .unwrap();
    assert_eq!(row["status"], "failed");
    assert_eq!(row["mandatory"], false);
}
#[test]
fn mandatory_failure_projects_failed() {
    let result = projected(true);
    assert_eq!(result["verdict"], "failed");
    assert_eq!(result["merge"]["allowed"], false);
    assert_eq!(result["obligations"][0]["mandatory"], true);
}
#[test]
fn duplicate_names_open_their_own_requirement() {
    let first = requirement_id("contract-a", "revision", "documented");
    let second = requirement_id("contract-b", "revision", "documented");
    assert_ne!(first, second);
    let input = json!({"checks":[{"name":"documented","contractHash":"contract-a","verdictRevision":"revision","state":"passed","reportOnly":true},{"name":"documented","contractHash":"contract-b","verdictRevision":"revision","state":"passed","reportOnly":true}]});
    let result = status(&input, "release").unwrap();
    assert_eq!(result["obligations"][0]["id"], first);
    assert_eq!(result["obligations"][1]["id"], second);
}
#[test]
fn requirement_identity_is_stable_for_contract_and_revision() {
    assert_eq!(
        requirement_id("contract", "rev", "id"),
        requirement_id("contract", "rev", "id")
    );
    assert_ne!(
        requirement_id("contract", "rev", "id"),
        requirement_id("contract", "rev2", "id")
    );
}
#[test]
fn passed_image_states_current_previous_or_unbound() {
    assert_eq!(image_binding(Some("ABC"), Some("abc")), "current");
    assert_eq!(image_binding(Some("new"), Some("old")), "previous");
    assert_eq!(image_binding(Some("new"), None), "unbound");
}
#[test]
fn stale_head_keeps_prior_contract_and_result() {
    let input = json!({"checks":[{"name":"Verdict","reportOnly":true,"verdictStatus":"stale_head","previousHead":"old","previousDecision":"passed","previousObligations":[{"name":"one","state":"passed","reportOnly":true,"contractHash":"hash","verdictId":1,"explanation":"works"}]}],"headSha":"new"});
    let result = status(&input, "release").unwrap();
    assert_eq!(result["verdict"], "out_of_date");
    assert_eq!(result["previous_result"], "passed");
    assert_eq!(result["contract"]["locked"], true);
    assert_eq!(result["obligations"][0]["status"], "passed");
}
#[test]
fn retry_offered_only_when_eligible() {
    let mut input = json!({"checks":[{"name":"Verdict","reportOnly":true,"verdictStatus":"stale_head"}],"state":"pending","threadId":"thread","retryEligible":false});
    assert!(
        !status(&input, "release").unwrap()["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("try_again"))
    );
    input["retryEligible"] = json!(true);
    assert!(
        status(&input, "release").unwrap()["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("try_again"))
    );
}
