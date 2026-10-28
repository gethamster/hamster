use super::*;

#[test]
fn validates_okf_without_rewriting_unknown_fields_or_unicode() {
    let content =
        "---\ntype: Feature\nprovenance: {custom: '保留'}\nunknown: [one, two]\n---\n# Café\n";
    let file = File {
        id: Uuid::new_v4(),
        path: "decisions/review.md".into(),
        content: content.into(),
    };
    validate(std::slice::from_ref(&file)).expect("valid OKF");
    assert_eq!(file.content.as_bytes(), content.as_bytes());
    let renamed = File {
        path: "renamed/review.md".into(),
        ..file.clone()
    };
    validate(std::slice::from_ref(&renamed)).expect("rename preserves stable identity");
    assert_eq!(renamed.id, file.id);
}

#[test]
fn rejects_traversal_missing_type_and_duplicate_identity() {
    let mut file = File {
        id: Uuid::new_v4(),
        path: "../escape.md".into(),
        content: "---\ntype: Feature\n---\nbody".into(),
    };
    assert!(validate(std::slice::from_ref(&file)).is_err());
    file.path = "feature.md".into();
    assert!(validate(&[file.clone(), file.clone()]).is_err());
    file.content = "---\ntitle: Feature\n---\nbody".into();
    assert!(validate(&[file]).is_err());
}

#[test]
fn reserved_okf_names_cannot_be_published_as_concepts() {
    for path in [
        "index.md",
        "log.md",
        "decisions/index.md",
        "decisions/log.md",
    ] {
        let file = File {
            id: Uuid::new_v4(),
            path: path.into(),
            content: "---\ntype: Feature\n---\nbody\n".into(),
        };
        assert!(validate(&[file]).is_err(), "accepted reserved path {path}");
    }
}

fn corpus() -> (Uuid, Uuid, Uuid, graph::Graph) {
    let (old, new, feature) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let graph = graph::Graph::build(
        Uuid::new_v4(),
        vec![
            (
                old,
                "decisions/review-checks.md".into(),
                "---\ntype: Decision\ntitle: Reviewer settings retain mandatory org checks\nsupabuild:\n  status: accepted\n  applies_to: [reviewer-settings]\n---\nOrg checks cannot be disabled per repository.\n".into(),
            ),
            (
                new,
                "decisions/optional-checks.md".into(),
                format!("---\ntype: Decision\ntitle: Allow optional checks\nsupabuild:\n  status: proposed\n  supersedes: {old}\n---\nSee [settings](../features/settings.md).\n"),
            ),
            (
                feature,
                "features/settings.md".into(),
                "---\ntype: Feature\ntitle: Settings page\nsupabuild:\n  links:\n    - rel: constrained_by\n      target: ../decisions/review-checks.md\n    - rel: depends_on\n      target: missing.md\n---\nBody\n".into(),
            ),
        ],
    );
    (old, new, feature, graph)
}

#[test]
fn derives_typed_links_backlinks_and_reports_dangling_targets() {
    let (old, new, feature, graph) = corpus();
    let rels: Vec<_> = graph
        .outgoing(new)
        .map(|e| (e.rel.as_str(), e.to))
        .collect();
    assert!(rels.contains(&("supersedes", old)));
    assert!(rels.contains(&("references", feature)));
    let back: Vec<_> = graph
        .incoming(old)
        .map(|e| (e.rel.as_str(), e.from))
        .collect();
    assert!(back.contains(&("constrained_by", feature)));
    assert!(back.contains(&("supersedes", new)));
    assert_eq!(graph.dangling.len(), 1);
    assert_eq!(graph.dangling[0].2, "missing.md");
}

#[test]
fn standing_distinguishes_accepted_proposed_and_reference() {
    let (old, new, feature, graph) = corpus();
    assert_eq!(graph.standing(old), "accepted");
    assert_eq!(graph.standing(new), "proposed");
    assert_eq!(graph.standing(feature), "reference");
}

#[test]
fn lexical_search_ranks_and_filters_by_standing() {
    let (old, _, _, graph) = corpus();
    let hits = graph.search("disable mandatory reviewer checks", None, 5);
    assert_eq!(hits.first().map(|h| h.0), Some(old));
    assert!(
        graph
            .search("reviewer checks", Some("proposed"), 5)
            .iter()
            .all(|h| h.0 != old)
    );
    assert!(graph.search("zebra", None, 5).is_empty());
}

#[test]
fn traversal_is_bounded_by_depth_rel_and_direction() {
    let (old, new, feature, graph) = corpus();
    let one = graph.traverse(feature, 1, &[], "out", 10);
    assert_eq!(one.len(), 1);
    assert_eq!(one[0]["document"]["id"], json!(old));
    let two = graph.traverse(feature, 2, &[], "both", 10);
    assert!(two.iter().any(|n| n["document"]["id"] == json!(new)));
    let filtered = graph.traverse(old, 3, &["supersedes".into()], "in", 10);
    assert_eq!(filtered.len(), 1);
    assert_eq!(graph.traverse(old, 3, &[], "both", 1).len(), 1);
}

#[test]
fn lifecycle_rewrite_preserves_unknown_fields_and_body() {
    let content = "---\ntype: Decision\ncustom: keep\nsupabuild:\n  status: proposed\n  applies_to: [x]\n---\n# Body\n";
    let out = okf::with_lifecycle(
        content,
        okf::Status::Accepted,
        &[("decided_by", "u".into())],
    )
    .unwrap();
    let parsed = okf::parse(&out).unwrap();
    assert_eq!(parsed.status, Some(okf::Status::Accepted));
    assert_eq!(parsed.applies_to, vec!["x"]);
    assert!(out.contains("custom: keep") && out.ends_with("---\n# Body\n"));
}

fn object() -> storage::ObjectRef {
    serde_json::from_value(json!({"store":"s","key":"k","version":"v","sha256":"x"})).unwrap()
}

#[test]
fn agents_cannot_claim_or_alter_decided_records() {
    let id = Uuid::new_v4();
    let accepted = "---\ntype: Decision\nsupabuild:\n  status: accepted\n---\nKeep checks.\n";
    let base = vec![(id, "d.md".to_string(), accepted.to_string(), object())];
    let same = File {
        id,
        path: "moved/d.md".into(),
        content: accepted.into(),
    };
    lifecycle_guard(&base, std::slice::from_ref(&same)).expect("a move keeps exact bytes");
    let edited = File {
        content: accepted.replace("Keep", "Drop"),
        ..same.clone()
    };
    assert!(
        lifecycle_guard(&base, &[edited]).is_err(),
        "accepted text is immutable"
    );
    assert!(
        lifecycle_guard(&base, &[]).is_err(),
        "accepted record cannot be deleted"
    );
    let forged = File {
        id: Uuid::new_v4(),
        path: "new.md".into(),
        content: accepted.into(),
    };
    assert!(
        lifecycle_guard(&[], &[forged]).is_err(),
        "new files cannot self-accept"
    );
    let proposal = File {
        id: Uuid::new_v4(),
        path: "p.md".into(),
        content: format!(
            "---\ntype: Decision\nsupabuild:\n  status: proposed\n  supersedes: {id}\n---\nDrop checks.\n"
        ),
    };
    lifecycle_guard(&base, &[same, proposal]).expect("replacement proposals are allowed");
}
