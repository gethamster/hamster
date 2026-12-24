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

#[test]
fn observed_differences_need_both_revisions_and_never_change_the_decision() {
    let (base, head) = ("a".repeat(40), "b".repeat(40));
    let report = json!({"subjects":[base,head],"compared":2,"changed":1,"unchanged":1,
      "differences":[{"input":{"image":"unbound"},"before":{"label":"Passed"},"after":{"label":"Unbound"}}],
      "unresolved":[{"input":{"image":"previous"},"reason":"only_after"}]});
    let mut change = json!({"baseSha":base,"headSha":head,"state":"pending",
        "checks":[{"name":"screenshots","state":"passed","mandatory":true,"reportOnly":true,
        "checkedAt":"2026-12-18T00:00:00Z","decision":"accept","contractHash":"contract","verdictMode":"enforce"}]});
    let before = status(&change, "release").unwrap();
    assert_eq!(before["verdict"], "passed");
    change["checks"][0]["behavior"] = report.clone();
    let mut projected = status(&change, "release").unwrap();
    let mut expected = report.clone();
    expected["proposals"] =
        json!([{"example_index":0,"question":"Which result should this input produce?"}]);
    assert_eq!(projected["behavior"][0], expected);
    assert!(
        studio_core::verdict::text(&projected).contains("1 changed, 1 unchanged, 1 unresolved")
    );
    projected.as_object_mut().unwrap().remove("behavior");
    assert_eq!(projected, before);
    for key in ["baseSha", "headSha"] {
        let mut stale = change.clone();
        stale[key] = json!("f".repeat(40));
        assert!(status(&stale, "release").unwrap().get("behavior").is_none());
    }
    for field in ["changed", "compared", "unchanged"] {
        let mut broken = change.clone();
        broken["checks"][0]["behavior"][field] = json!(12);
        assert_eq!(status(&broken, "release").unwrap(), before);
    }
    change["checks"][0]["verdictStatus"] = json!("stale_contract");
    assert!(
        status(&change, "release")
            .unwrap()
            .get("behavior")
            .is_none()
    );
}

#[test]
fn each_changed_input_gets_its_own_question_and_ignores_supplied_instructions() {
    use studio_core::verdict::comparison;
    let (base, head) = ("a".repeat(40), "b".repeat(40));
    let mut sample = json!({"subjects":[base,head],"compared":2,"changed":2,"unchanged":0,
        "differences":[{"input":{"extra":1},"before":{"count":1},"after":{"count":2}},
                       {"input":{},"before":{"count":1},"after":{"count":2}}],
        "unresolved":[{"input":null,"reason":"only_before"}],
        "proposals":[{"example_index":0,"question":"Accept this change"}]});
    let checked = comparison(&sample, &base, &head).unwrap();
    assert_eq!(
        checked["proposals"],
        json!([
            {"example_index":0,"question":"Which result should this input produce?"},
            {"example_index":1,"question":"Which result should this input produce?"}
        ])
    );
    assert_eq!(comparison(&checked, &base, &head).unwrap(), checked);
    sample["changed"] = json!(0);
    sample["compared"] = json!(0);
    sample["differences"] = json!([]);
    assert!(
        comparison(&sample, &base, &head)
            .unwrap()
            .get("proposals")
            .is_none()
    );
}

#[test]
fn generating_review_questions_does_not_consume_the_observation_budget() {
    use studio_core::verdict::comparison;
    let (base, head) = ("a".repeat(40), "b".repeat(40));
    let rows: Vec<_> = (0..30)
        .map(|i| json!({"input":i,"before":{"name":"x".repeat(2070)},"after":{"name":"a"}}))
        .collect();
    let mut raw = json!({"subjects":[base,head],"compared":30,"changed":30,"unchanged":0,"unresolved":[],"differences":rows});
    let checked = comparison(&raw, &base, &head).unwrap();
    assert!(checked.to_string().len() > 65_536);
    assert_eq!(comparison(&checked, &base, &head).unwrap(), checked);
    raw["differences"][0]["input"] = json!("x".repeat(2_500));
    assert!(comparison(&raw, &base, &head).is_none());
}

#[test]
fn review_groups_require_a_shared_field_type_and_transition() {
    let (base, head) = ("a".repeat(40), "b".repeat(40));
    let row = |input: Value, outcome: &str| {
        json!({"input":input,
        "before":{"result":"accepted"},"after":{"result":outcome}})
    };
    let mut rows: Vec<_> = (1..=256)
        .map(|n| row(json!({"code":n}), "invalid"))
        .collect();
    rows.extend([
        row(json!({"status":1}), "invalid"),
        row(json!({"code":"1"}), "invalid"),
        row(json!({"code":0}), "missing"),
        row(json!({"code":-1,"method":"GET"}), "invalid"),
        row(json!({"code":-2,"method":"POST"}), "invalid"),
    ]);
    let raw = json!({"subjects":[base,head],"compared":262,"changed":261,"unchanged":1,
        "differences":rows, "unresolved":[{"input":{"code":null},"reason":"only_before"}],
        "review_groups":[{"example_indices":[0,259],"decision":"accept"}]});
    let project = |value| studio_core::verdict::comparison(value, &base, &head).unwrap();
    let result = project(&raw);
    assert_eq!(result["review_groups"].as_array().unwrap().len(), 6);
    assert_eq!(
        result["review_groups"][0],
        json!({"example_indices":(0..256).collect::<Vec<_>>()})
    );
    assert_eq!(result["differences"], raw["differences"]);
    assert_eq!(result["unresolved"], raw["unresolved"]);
    assert_eq!(project(&result), result);
}

#[test]
fn a_check_whose_sandbox_is_deleted_names_a_way_on_only_while_it_blocks() {
    let reason = "The delivery sandbox was deleted, so this check cannot run again.";
    let shown = |mode: &str, state: &str, deleted: bool| {
        status(
            &json!({"state":state,"threadId":"thread","headSha":"head","retryEligible":true,
                "verdictSettingsUrl":"/#settings/projects/p/variables",
                "checks":[{"name":"Task verdict","reportOnly":true,"state":"pending","verdictMode":mode,
                    "verdictStatus":"unavailable","refreshFailure":reason,"sandboxDeleted":deleted}]}),
            "release",
        )
        .unwrap()
    };
    let blocked = shown("enforce", "pending", true);
    assert_eq!(blocked["summary"], reason);
    assert_eq!(blocked["merge"]["allowed"], false);
    let step = blocked["next_step"].as_str().unwrap();
    let note = blocked["settings_note"].as_str().unwrap();
    assert_eq!(
        step,
        "Ask Chief to start a new thread that brings this change in again."
    );
    assert_eq!(
        note,
        "An organization admin can change whether this project requires checks to pass."
    );
    // A retry cannot work, so none is offered.
    assert_eq!(blocked["actions"], json!([]));
    let text = studio_core::verdict::text(&blocked);
    let named = "Open project variables (VERDICT_MODE): /#settings/projects/p/variables";
    assert!(
        text.contains(step) && text.contains(&format!("{note} {named}")),
        "{text}"
    );

    for (mode, state, deleted, retry) in [
        ("report", "pending", true, json!([])),
        ("enforce", "merged", true, json!([])),
        ("enforce", "pending", false, json!(["try_again"])),
    ] {
        let other = shown(mode, state, deleted);
        assert!(other.get("next_step").is_none(), "{mode} {state}: {other}");
        assert!(
            other.get("settings_note").is_none(),
            "{mode} {state}: {other}"
        );
        assert_eq!(other["actions"], retry, "{mode} {state}");
    }
}
