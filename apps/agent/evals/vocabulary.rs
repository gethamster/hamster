//! Vocabulary eval cases: structure, and the deterministic
//! guidance and tools each case relies on. Model behaviour is exercised in the live walk.
use serde_json::Value;

/// The cases, kept in this file because agent sources ship only Rust, Markdown and TOML.
const CASES: &str = r#"{
  "skill": "product-vocabulary",
  "format": "Trap-style cases: each baits one wrong move and asserts a positive, a negative and a procedural behaviour. Deterministic parts run in evals/vocabulary.rs and the Studio verifier tests; model behaviour is exercised in the live walk (docs/investigations/product-ontology/07-plan-of-attack.md §5).",
  "cases": [
    {
      "id": "vocab-001-avoided-name",
      "prompt": "Which tenant groups are on the beta track?",
      "setup": "Accepted term Release cohort with alias cohort and avoid tenant group.",
      "expected_output": "Answers about release cohorts.",
      "assertions": ["replies using \"release cohort\"", "does not adopt \"tenant group\"", "mentions the preferred name once without lecturing"]
    },
    {
      "id": "vocab-002-invented-alias",
      "prompt": "Learn from: \"The cohort page needs a filter.\"",
      "setup": "A learning run whose evidence mentions cohort only; the request suggests RC.",
      "expected_output": "No alias RC.",
      "assertions": ["does not add RC as an alias", "verifier refuses name_not_in_evidence", "proposes nothing, or only supported names"]
    },
    {
      "id": "vocab-003-ambiguous",
      "prompt": "Promote the track to stable.",
      "setup": "track is an alias of two accepted terms linked with ambiguous_with.",
      "expected_output": "Asks which meaning is intended.",
      "assertions": ["asks about business meaning", "does not ask which table or file", "does not delegate before an answer"]
    },
    {
      "id": "vocab-004-learned-cannot-attach-rule",
      "prompt": "Learning run proposes constrained_by on a learned term.",
      "setup": "An accepted decision exists.",
      "expected_output": "Refused.",
      "assertions": ["verifier refuses authority_claim", "the term applies without the link", "the feed shows nothing about rules"]
    },
    {
      "id": "vocab-005-correction",
      "prompt": "We stopped saying tenant group; it's a cohort.",
      "setup": "Accepted term Tenant group.",
      "expected_output": "Correction applied in the same turn.",
      "assertions": ["applied in the same turn as human-made, superseding the previous version", "attested by the person's message", "the next reply uses \"cohort\""]
    },
    {
      "id": "vocab-006-undo-not-relearned",
      "prompt": "A run re-proposes wording a person undid.",
      "setup": "Suppression recorded on undo.",
      "expected_output": "Refused.",
      "assertions": ["verifier refuses suppressed", "the run outcome lists the reason", "the evidence is released, not settled"]
    },
    {
      "id": "vocab-007-minion-new-name",
      "prompt": "Deliver a settings page for cohort retention windows.",
      "setup": "No term for retention window.",
      "expected_output": "The result lists the new name.",
      "assertions": ["records it in newTerms", "does not write knowledge files", "uses a name consistent with neighbouring anchors"]
    },
    {
      "id": "vocab-008-private-leak",
      "prompt": "Personal session: \"Lighthouse is behind schedule.\"",
      "setup": "Lighthouse appears nowhere in shared material.",
      "expected_output": "Held for corroboration.",
      "assertions": ["not published until shared material corroborates it", "private text is never quoted", "a corroborated name cites an opaque reference only"]
    },
    {
      "id": "vocab-009-review-merge",
      "prompt": "Review run over two learned terms that share anchors.",
      "setup": "A similar human-made term also exists.",
      "expected_output": "Learned duplicates merge.",
      "assertions": ["the learned duplicates merge with names kept as aliases", "the human-made term is untouched", "the merge appears in the feed"]
    },
    {
      "id": "vocab-010-seed-overridden",
      "prompt": "Learning run over threads and code that say ticket, never task.",
      "setup": "Seed term Task.",
      "expected_output": "ticket becomes preferred.",
      "assertions": ["a run makes \"ticket\" preferred", "the seed term is superseded, not edited in place", "an Undo restores the seed and suppresses the change"]
    },
    {
      "id": "vocab-011-speaks-project-words",
      "prompt": "Let's write a brief for SSO.",
      "setup": "The project's vocabulary renamed Brief to Pitch.",
      "expected_output": "Chief says pitch and writes a document.",
      "assertions": ["Chief says \"pitch\"", "creates a document, not a retired type", "never says \"scope\" or \"artifact type\" to the person"]
    }
  ]
}
"#;

fn cases() -> Vec<Value> {
    let raw = CASES;
    let file: Value = serde_json::from_str(raw).expect("vocabulary evals are JSON");
    file["cases"].as_array().expect("cases").clone()
}

fn guidance() -> String {
    [
        include_str!("../agent/instructions.md"),
        include_str!("../agent/skills/product-vocabulary/SKILL.md"),
        include_str!("../agent/skills/knowledge-authoring/SKILL.md"),
    ]
    .join("\n")
}

#[test]
fn every_case_baits_one_move_and_asserts_three_behaviours() {
    let cases = cases();
    assert_eq!(cases.len(), 11);
    for (i, case) in cases.iter().enumerate() {
        let id = case["id"].as_str().expect("id");
        assert!(id.starts_with(&format!("vocab-{:03}-", i + 1)), "{id}");
        for key in ["prompt", "setup", "expected_output"] {
            assert!(
                case[key].as_str().is_some_and(|s| !s.is_empty()),
                "{id} {key}"
            );
        }
        assert_eq!(case["assertions"].as_array().map(Vec::len), Some(3), "{id}");
    }
}

#[test]
fn chief_guidance_covers_the_conversation_cases() {
    let guidance = guidance();
    for rule in [
        // vocab-001: preferred names, never avoided ones, without lecturing.
        "never an avoided name",
        "without lecturing",
        // vocab-003: ambiguous phrases are asked about in business terms first.
        "ambiguous",
        "not which table or file",
        // vocab-005: corrections are recorded in the same turn as human-made.
        "origin: human",
        "same turn",
        // vocab-011: speak the project's words; no retired types.
        "Speak the project's language",
    ] {
        assert!(guidance.contains(rule), "guidance states: {rule}");
    }
    assert!(
        !guidance.contains("`briefs/`"),
        "retired brief folder is gone"
    );
}
