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
fn a_filter_on_a_word_the_project_does_not_use_says_so() {
    let (.., graph) = corpus();
    let words = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert_eq!(graph.unused_types(&[]), None);
    assert_eq!(graph.unused_types(&words(&["decision", "bug"])), None);
    assert_eq!(
        graph.unused_types(&words(&["bug", "task"])).unwrap(),
        "No document here has the type bug or task. In use: Decision, Feature."
    );
    assert_eq!(graph.unused_relations(&words(&["supersedes"])), None);
    // A walk follows a relation only as written, so another case finds nothing either.
    assert!(graph.unused_relations(&words(&["Supersedes"])).is_some());
    let note = graph.unused_relations(&words(&["blocks"])).unwrap();
    assert!(note.starts_with("No link here has the relation blocks. In use: "));
    assert!(note.contains("constrained_by"), "{note}");
}

#[test]
fn a_link_written_as_a_root_path_resolves_to_that_document() {
    let (thread, reference, feature, local) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let doc = |kind: &str, title: &str| format!("---\ntype: {kind}\ntitle: {title}\n---\nBody\n");
    let graph = graph::Graph::build(
        Uuid::new_v4(),
        vec![
            (
                reference,
                "references/eval-contracts.md".into(),
                doc("reference", "Contracts"),
            ),
            (
                feature,
                "features/open-threads.md".into(),
                doc("feature", "Open threads"),
            ),
            (
                local,
                "decisions/notes/plan.md".into(),
                doc("note", "Nearer plan"),
            ),
            (
                local_root(),
                "notes/plan.md".into(),
                doc("note", "Root plan"),
            ),
            (
                thread,
                "decisions/thread-is-one-idea.md".into(),
                format!(
                    "---\ntype: decision\ntitle: One idea\nsupabuild:\n  status: proposed\n  supersedes: features/open-threads.md\n  links:\n  - rel: references\n    target: references/eval-contracts.md\n  - rel: references\n    target: notes/plan.md\n  - rel: references\n    target: {reference}\n  - rel: references\n    target: references/missing.md\n---\nBody\n"
                ),
            ),
        ],
    );
    let mut out: Vec<_> = graph
        .outgoing(thread)
        .map(|e| (e.rel.as_str(), e.to))
        .collect();
    out.sort();
    let mut want = vec![
        ("references", reference),
        ("references", local),
        ("supersedes", feature),
    ];
    want.sort();
    // An id target and a path target to the same document are one relation.
    assert_eq!(out, want);
    // A path relative to the linking document still wins over the same path from the root.
    assert!(graph.incoming(local_root()).next().is_none());
    assert_eq!(
        graph.links(thread)["unresolved"],
        json!([{"rel":"references","target":"references/missing.md"}])
    );
    assert_eq!(
        graph.summary(thread)["linkWarning"],
        "1 link in this document does not open: references/missing.md."
    );
}

#[test]
fn only_a_proposal_warns_about_links_that_do_not_open() {
    let (proposed, accepted, whole) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let doc = |status: &str, body: &str| {
        format!("---\ntype: decision\ntitle: T\nsupabuild:\n  status: {status}\n---\n{body}\n")
    };
    let dead = "[a](a.md) [b](b.md) [a again](a.md#part) [c](c.md) [d](d.md)";
    let graph = graph::Graph::build(
        Uuid::new_v4(),
        vec![
            (proposed, "decisions/x.md".into(), doc("proposed", dead)),
            (accepted, "decisions/y.md".into(), doc("accepted", dead)),
            (
                whole,
                "decisions/z.md".into(),
                doc(
                    "proposed\n  links:\n  - rel: references\n    target: https://example.com/spec",
                    "[x](x.md)",
                ),
            ),
        ],
    );
    assert_eq!(
        graph.link_warning(proposed).as_deref(),
        Some("4 links in this document do not open: a.md, b.md, c.md and 1 more.")
    );
    assert_eq!(graph.link_warning(accepted), None);
    // An outside address is never called broken.
    assert_eq!(
        graph.links(whole)["unresolved"][0]["target"],
        "https://example.com/spec"
    );
    assert_eq!(graph.link_warning(whole), None);
    assert!(graph.summary(whole).get("linkWarning").is_none());
}

fn local_root() -> Uuid {
    Uuid::from_u128(0x5eed)
}

#[test]
fn a_body_link_to_a_named_reference_is_one_relation() {
    let (freeze, bar, hold) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let accepted = |title: &str| {
        format!("---\ntype: Decision\ntitle: {title}\nsupabuild:\n  status: accepted\n---\nBody\n")
    };
    let graph = graph::Graph::build(
        Uuid::new_v4(),
        vec![
            (freeze, "decisions/freeze.md".into(), accepted("Freeze the DDL")),
            (bar, "decisions/bar.md".into(), accepted("Rollback bar")),
            (
                hold,
                "decisions/hold.md".into(),
                "---\ntype: Decision\ntitle: Hold at 25%\nsupabuild:\n  status: proposed\n  links:\n    - rel: references\n      target: freeze.md\n    - rel: constrained_by\n      target: bar.md\n---\n[The DDL freeze](./freeze.md) stays on, under [the bar](bar.md).\n".into(),
            ),
        ],
    );
    let edges = |id| {
        let mut found: Vec<_> = graph
            .incoming(id)
            .map(|e| (e.rel.as_str(), e.from))
            .collect();
        found.sort();
        found
    };
    assert_eq!(edges(freeze), [("references", hold)]);
    // A body link to a document named under another relation still references it.
    assert_eq!(edges(bar), [("constrained_by", hold), ("references", hold)]);
    assert_eq!(graph.outgoing(hold).count(), 3);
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
    let hits = graph.search("disable mandatory reviewer checks", None, &[], 5);
    assert_eq!(hits.first().map(|h| h.0), Some(old));
    assert!(
        graph
            .search("reviewer checks", Some("proposed"), &[], 5)
            .iter()
            .all(|h| h.0 != old)
    );
    assert!(graph.search("zebra", None, &[], 5).is_empty());
}

/// A snippet is the body's first line of prose, listed or searched: a heading line, whether it
/// repeats the title, rewords it or names a section, is never one, and a query that matches only
/// a heading gives the prose under it. `#Title` without a space is prose, and a leading list
/// marker is dropped.
#[test]
fn snippets_are_prose_never_a_heading() {
    let title = "Freeze ClickHouse events table DDL until the EU-Frankfurt cutover is signed off";
    let doc = |body: &str| {
        (
            Uuid::new_v4(),
            format!("decisions/{}.md", Uuid::new_v4()),
            format!(
                "---\ntype: Decision\ntitle: {title:?}\nsupabuild:\n  status: accepted\n---\n{body}"
            ),
        )
    };
    let files = vec![
        doc(&format!(
            "# {title}\n\nOwner: Marcus Rodriguez, Platform + Ingest.\n\nNo DDL on events.\n"
        )),
        doc(&format!("## {title}\n\nOwner: Jordan Kim.\n")),
        doc(&format!("Intro line.\n\n# {title}\n")),
        doc(&format!("# {title}\n")),
        doc(&format!("#   {title} ##\nClosed heading.\n")),
        doc(&format!("#{title}\nNo space.\n")),
        doc("# Context\n\nOwner: Jordan Kim.\n"),
        doc(
            "# A reworded title\n\n## Decision\n\n1. When a proposal is brought to a thread, its decider hears of it once.\n",
        ),
        doc(
            "## Symptom\n\n- `cargo test -p studio` finds no package.\n\n## Fix\n\nRun it from apps/studio/server.\n",
        ),
    ];
    let ids: Vec<Uuid> = files.iter().map(|f| f.0).collect();
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let snippet = |index: usize| graph.snippet(ids[index], "");
    assert_eq!(snippet(0), "Owner: Marcus Rodriguez, Platform + Ingest.");
    assert_eq!(graph.snippet(ids[0], "freeze ddl"), "No DDL on events.");
    assert_eq!(snippet(1), "Owner: Jordan Kim.");
    assert_eq!(snippet(2), "Intro line.");
    assert_eq!(snippet(3), "");
    assert_eq!(snippet(4), "Closed heading.");
    assert_eq!(snippet(5), format!("#{title}"));
    assert_eq!(snippet(6), "Owner: Jordan Kim.");
    assert_eq!(
        snippet(7),
        "When a proposal is brought to a thread, its decider hears of it once."
    );
    assert_eq!(snippet(8), "`cargo test -p studio` finds no package.");
    assert_eq!(
        graph.snippet(ids[8], "fix"),
        "Run it from apps/studio/server."
    );
}

/// `proposed` lists every proposal whatever its type, beside the typed documents: a
/// proposed Scope is listed, an accepted Scope is not, and decisions are listed at any standing.
#[test]
fn listing_adds_proposals_of_any_type() {
    let doc = |kind: &str, status: &str| {
        (
            Uuid::new_v4(),
            format!("docs/{}.md", Uuid::new_v4()),
            format!(
                "---\ntype: {kind}\ntitle: \"{kind} {status}\"\nsupabuild:\n  status: {status}\n---\nBody\n"
            ),
        )
    };
    let files = vec![
        doc("Scope", "proposed"),
        doc("Scope", "accepted"),
        doc("Decision", "accepted"),
        doc("Decision", "proposed"),
    ];
    let ids: Vec<Uuid> = files.iter().map(|f| f.0).collect();
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let decision = ["decision".to_owned()];
    let listed = |proposed: bool| -> Vec<bool> {
        ids.iter()
            .map(|id| graph.lists(*id, &decision, None, proposed))
            .collect()
    };
    assert_eq!(listed(true), [true, false, true, true]);
    assert_eq!(listed(false), [false, false, true, true]);
    assert!(
        graph.lists(ids[0], &decision, Some("accepted"), true),
        "proposals beside a standing filter"
    );
    assert!(!graph.lists(ids[3], &decision, Some("accepted"), false));
}

/// A path filter keeps only documents under that prefix, and none at all for no match.
#[test]
fn a_path_prefix_keeps_documents_under_it() {
    let doc = |path: &str| {
        (
            Uuid::new_v4(),
            path.to_owned(),
            "---\ntype: note\ntitle: Claim\n---\nBody\n".to_owned(),
        )
    };
    let files = vec![
        doc("notes/claims/oss-system--a--20261120.md"),
        doc("notes/claims-old.md"),
        doc("notes/thread-load.md"),
    ];
    let ids: Vec<Uuid> = files.iter().map(|f| f.0).collect();
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let under = |prefix| {
        ids.iter()
            .map(|id| graph.under(*id, prefix))
            .collect::<Vec<_>>()
    };
    assert_eq!(under(Some("notes/claims/")), [true, false, false]);
    assert_eq!(under(Some("notes/")), [true, true, true]);
    assert_eq!(under(Some("decisions/")), [false, false, false]);
    assert_eq!(under(None), [true, true, true]);
}

/// A type filter applies before the limit: many better-matching documents of another type
/// never push a matching decision out of the results.
#[test]
fn search_filters_by_type_before_the_limit() {
    let decision = Uuid::new_v4();
    let mut files = vec![(
        decision,
        "decisions/retries.md".to_owned(),
        "---\ntype: Decision\ntitle: Retry once\nsupabuild:\n  status: accepted\n---\nA failed checkout is tried again once.\n".to_owned(),
    )];
    files.extend((0..60).map(|n| {
        (
            Uuid::new_v4(),
            format!("goals/checkout-{n}.md"),
            format!("---\ntype: Goal\ntitle: Checkout retries {n}\nsupabuild:\n  status: proposed\n---\nCheckout retries checkout retries checkout retries.\n"),
        )
    }));
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let unfiltered = graph.search("checkout retries", None, &[], 50);
    assert_eq!(unfiltered.len(), 50);
    assert!(
        unfiltered.iter().all(|h| h.0 != decision),
        "the decision ranks below 50 goals"
    );
    let decisions = graph.search("checkout retries", None, &["decision".to_owned()], 50);
    assert_eq!(
        decisions.iter().map(|h| h.0).collect::<Vec<_>>(),
        [decision]
    );
}

#[test]
fn traversal_is_bounded_by_depth_rel_and_direction() {
    let (old, new, feature, graph) = corpus();
    let one = graph.traverse(feature, 1, &[], "out", 10);
    assert_eq!(one.neighbors.len(), 1);
    assert_eq!(one.neighbors[0]["document"]["id"], json!(old));
    assert!(one.complete(), "outgoing closure of depth 1 is exhaustive");
    let two = graph.traverse(feature, 2, &[], "both", 10);
    assert!(
        two.neighbors
            .iter()
            .any(|n| n["document"]["id"] == json!(new))
    );
    let filtered = graph.traverse(old, 3, &["supersedes".into()], "in", 10);
    assert_eq!(filtered.neighbors.len(), 1);
    let cut = graph.traverse(old, 3, &[], "both", 1);
    assert_eq!(cut.neighbors.len(), 1);
    assert!(
        cut.limit_reached && !cut.complete(),
        "limit cut is reported"
    );
    let (ids, chain) = chain_graph(3);
    let shallow = chain.traverse(ids[0], 1, &[], "out", 10);
    assert!(
        shallow.depth_reached && !shallow.complete(),
        "depth cut is reported"
    );
    assert!(chain.traverse(ids[0], 4, &[], "out", 10).complete());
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

#[test]
fn an_agent_proposal_cannot_plant_a_decision() {
    let planted = File {
        id: Uuid::new_v4(),
        path: "decisions/p.md".into(),
        content: "---\ntype: Decision\ncustom: keep\nsupabuild:\n  status: proposed\n  decided_via: mcp-app\n  decided_by: forged\n  decision_note: forged\n---\nShip it.\n".into(),
    };
    let stripped = strip_decision(&[], planted.clone()).unwrap();
    let parsed = okf::parse(&stripped.content).unwrap();
    assert_eq!(parsed.status, Some(okf::Status::Proposed));
    assert!(
        stripped.content.contains("custom: keep")
            && stripped.content.ends_with("---\nShip it.\n")
            && !stripped.content.contains("decided_")
            && !stripped.content.contains("decision_note"),
        "{}",
        stripped.content
    );
    lifecycle_guard(&[], &[stripped]).expect("it is still a proposal");
    let plain = File {
        content: "---\ntype: Decision\nsupabuild:\n  status: proposed\n---\nShip it.\n".into(),
        ..planted.clone()
    };
    assert_eq!(
        strip_decision(&[], plain.clone()).unwrap().content,
        plain.content,
        "a file with nothing to drop keeps its exact bytes"
    );
    let base = vec![(
        planted.id,
        planted.path.clone(),
        planted.content.clone(),
        object(),
    )];
    assert_eq!(
        strip_decision(&base, planted.clone()).unwrap().content,
        planted.content,
        "an unchanged published file keeps its exact bytes"
    );
}

#[test]
fn a_zero_character_is_taken_out_at_publishing_but_not_from_an_unchanged_file() {
    let written = File {
        id: Uuid::new_v4(),
        path: "notes/port.md".into(),
        content: "---\ntype: note\ntitle: Port\n---\nA harbour\0master runs it.\n".into(),
    };
    assert_eq!(
        strip_decision(&[], written.clone()).unwrap().content,
        "---\ntype: note\ntitle: Port\n---\nA harbour master runs it.\n"
    );
    // One published before keeps its exact bytes: a decided record may not change on the way.
    let base = vec![(
        written.id,
        written.path.clone(),
        written.content.clone(),
        object(),
    )];
    assert_eq!(
        strip_decision(&base, written.clone()).unwrap().content,
        written.content
    );
}

fn chain_graph(length: usize) -> (Vec<Uuid>, graph::Graph) {
    let ids: Vec<Uuid> = (0..=length).map(|_| Uuid::new_v4()).collect();
    let files = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let link = ids
                .get(i + 1)
                .map(|next| format!("  links:\n    - rel: depends_on\n      target: {next}\n"))
                .unwrap_or_default();
            (
                *id,
                format!("components/c{i}.md"),
                format!(
                    "---\ntype: Component\ntitle: Component {i}\nsupabuild:\n{link}---\nPart {i}.\n"
                ),
            )
        })
        .collect();
    (ids, graph::Graph::build(Uuid::new_v4(), files))
}

fn concept(kind: &str, title: &str, extension: &str) -> String {
    format!("---\ntype: {kind}\ntitle: {title:?}\nsupabuild:\n{extension}---\n{title}.\n")
}

struct Corpus {
    graph: graph::Graph,
    feature: Uuid,
    ledger: Uuid,
    component_rule: Uuid,
    referenced: Uuid,
    keyed: Vec<Uuid>,
    general_method: Uuid,
    billing_method: Uuid,
    mobile_method: Uuid,
    old_rule: Uuid,
    new_rule: Uuid,
    pending: Uuid,
    control: Uuid,
}

/// CONTEXT-02 shape: a billing feature whose binding constraint shares no words
/// with the request, more than eight keyed decisions, scoped methods, supersession,
/// a pending replacement, an unreadable linked document and an unrelated control.
fn billing_corpus(with_hidden_link: bool) -> Corpus {
    let id = Uuid::new_v4;
    let (feature, component, ledger, component_rule, referenced) = (id(), id(), id(), id(), id());
    let (general_method, billing_method, mobile_method) = (id(), id(), id());
    let (old_rule, new_rule, pending, control) = (id(), id(), id(), id());
    let keyed: Vec<Uuid> = (0..11).map(|_| id()).collect();
    let hidden = if with_hidden_link {
        "    - rel: constrained_by\n      target: ../decisions/legal-hold.md\n"
    } else {
        ""
    };
    let mut files = vec![
        (
            feature,
            "features/invoice-export.md".to_string(),
            concept(
                "Feature",
                "Invoice CSV export",
                &format!(
                    "  applies_to: [billing-export]\n  links:\n    - rel: constrained_by\n      target: ../decisions/ledger.md\n    - rel: depends_on\n      target: ../components/exporter.md\n    - rel: references\n      target: ../decisions/report-cadence.md\n    - rel: constrained_by\n      target: ../decisions/old-rounding.md\n{hidden}"
                ),
            ),
        ),
        (
            component,
            "components/exporter.md".into(),
            concept(
                "Component",
                "Exporter service",
                "  links:\n    - rel: constrained_by\n      target: ../decisions/streaming.md\n",
            ),
        ),
        (
            ledger,
            "decisions/ledger.md".into(),
            concept(
                "Decision",
                "Monetary amounts are integers of minor units",
                "  status: accepted\n",
            ),
        ),
        (
            component_rule,
            "decisions/streaming.md".into(),
            concept(
                "Decision",
                "Large responses stream with backpressure",
                "  status: accepted\n",
            ),
        ),
        (
            referenced,
            "decisions/report-cadence.md".into(),
            concept("Decision", "Monthly report cadence", "  status: accepted\n"),
        ),
        (
            general_method,
            "methods/general.md".into(),
            concept(
                "Method",
                "Validate every change with real tests",
                "  status: accepted\n",
            ),
        ),
        (
            billing_method,
            "methods/billing.md".into(),
            concept(
                "Method",
                "Reconcile exported totals against the ledger",
                "  status: accepted\n  applies_to: [billing-export]\n",
            ),
        ),
        (
            mobile_method,
            "methods/mobile.md".into(),
            concept(
                "Method",
                "Test on two device sizes",
                "  status: accepted\n  applies_to: [mobile-app]\n",
            ),
        ),
        (
            old_rule,
            "decisions/old-rounding.md".into(),
            concept("Decision", "Round half up", "  status: superseded\n"),
        ),
        (
            new_rule,
            "decisions/new-rounding.md".into(),
            concept(
                "Decision",
                "Round half to even",
                &format!("  status: accepted\n  supersedes: {old_rule}\n"),
            ),
        ),
        (
            pending,
            "decisions/rounding-proposal.md".into(),
            concept(
                "Decision",
                "Round toward zero",
                &format!("  status: proposed\n  supersedes: {new_rule}\n"),
            ),
        ),
        (
            control,
            "decisions/spelling.md".into(),
            concept(
                "Decision",
                "Release notes use British spelling",
                "  status: accepted\n",
            ),
        ),
    ];
    for (i, k) in keyed.iter().enumerate() {
        files.push((
            *k,
            format!("decisions/billing-{i}.md"),
            concept(
                "Decision",
                &format!("Billing export rule {i}"),
                "  status: accepted\n  applies_to: [billing-export]\n",
            ),
        ));
    }
    Corpus {
        graph: graph::Graph::build(Uuid::new_v4(), files),
        feature,
        ledger,
        component_rule,
        referenced,
        keyed,
        general_method,
        billing_method,
        mobile_method,
        old_rule,
        new_rule,
        pending,
        control,
    }
}

fn select_from(c: &Corpus, request: &str) -> selection::Selection {
    let seeds = [selection::Seed {
        id: c.feature,
        why: json!({"kind":"explicit"}),
    }];
    let terms = graph::tokens(request).into_iter().collect();
    selection::select(&c.graph, &seeds, &terms, &[])
}

#[test]
fn required_guidance_follows_binding_links_and_keys_without_caps() {
    let c = billing_corpus(false);
    let s = select_from(&c, "Let finance download invoices as a spreadsheet");
    let required: Vec<Uuid> = s.required.iter().map(|r| r.0).collect();
    // The linked constraint shares no words with the request and is still required.
    let ledger = s
        .required
        .iter()
        .find(|r| r.0 == c.ledger)
        .expect("linked constraint");
    assert_eq!(ledger.1[0]["kind"], "link");
    assert_eq!(ledger.1[0]["path"][0]["rel"], "constrained_by");
    // Transitive dependency: feature depends_on component constrained_by rule.
    let transitive = s
        .required
        .iter()
        .find(|r| r.0 == c.component_rule)
        .expect("transitive");
    assert_eq!(transitive.1[0]["path"].as_array().unwrap().len(), 2);
    assert!(
        s.dependencies
            .iter()
            .any(|d| d.1["path"][0]["rel"] == "depends_on")
    );
    // All eleven keyed decisions bind: no eight-record cap.
    for k in &c.keyed {
        assert!(required.contains(k), "keyed decision {k} dropped");
    }
    assert!(required.len() > 8);
    // A superseded link target resolves to its single accepted replacement.
    let replaced = s
        .required
        .iter()
        .find(|r| r.0 == c.new_rule)
        .expect("replacement");
    assert_eq!(replaced.1[0]["kind"], "replacement");
    assert_eq!(replaced.1[0]["replaces"], json!(c.old_rule));
    assert!(!required.contains(&c.old_rule) && !required.contains(&c.pending));
    // An ordinary reference is not policy; the unrelated control stays out.
    assert!(!required.contains(&c.referenced), "reference became policy");
    assert!(!required.contains(&c.control), "unrelated control leaked");
    assert!(s.complete(), "{:?}", s.unresolved);
}

#[test]
fn methods_are_selected_by_scope_not_order() {
    let c = billing_corpus(false);
    let s = select_from(&c, "Let finance download invoices");
    let methods: Vec<Uuid> = s.methods.iter().map(|m| m.0).collect();
    assert!(methods.contains(&c.general_method));
    assert!(methods.contains(&c.billing_method));
    assert!(!methods.contains(&c.mobile_method));
    let excluded = s
        .excluded_methods
        .iter()
        .find(|m| m.0 == c.mobile_method)
        .unwrap();
    assert_eq!(excluded.1["appliesTo"], json!(["mobile-app"]));
    let general = s.methods.iter().find(|m| m.0 == c.general_method).unwrap();
    assert_eq!(general.1[0]["kind"], "general");
}

#[test]
fn unreadable_links_and_deep_chains_are_explicit_and_many_records_are_not_a_gap() {
    let c = billing_corpus(true);
    let s = select_from(&c, "Let finance download invoices");
    assert!(!s.complete());
    assert_eq!(s.unresolved[0]["gap"], "missing_or_unreadable");
    assert_eq!(s.unresolved[0]["target"], "../decisions/legal-hold.md");
    // Everything resolvable is still listed alongside the gap.
    assert!(s.required.iter().any(|r| r.0 == c.ledger));

    let (ids, chain) = chain_graph(selection::MAX_DEPTH + 1);
    let seeds = [selection::Seed {
        id: ids[0],
        why: json!({}),
    }];
    let deep = selection::select(&chain, &seeds, &Default::default(), &[]);
    assert_eq!(deep.unresolved[0]["gap"], "traversal_incomplete");

    let many: Vec<_> = (0..=selection::MAX_BOUND)
        .map(|i| {
            (
                Uuid::new_v4(),
                format!("d/{i}.md"),
                concept(
                    "Decision",
                    &format!("Rule {i}"),
                    "  status: accepted\n  applies_to: [wide]\n",
                ),
            )
        })
        .collect();
    let wide = graph::Graph::build(Uuid::new_v4(), many);
    let over = selection::select(
        &wide,
        &[],
        &graph::tokens("wide").into_iter().collect(),
        &[],
    );
    assert_eq!(
        over.required.len(),
        selection::MAX_BOUND + 1,
        "nothing is dropped"
    );
    // However much guidance applies, the selection is complete: delivery binds the most
    // relevant and reads the rest on demand.
    assert!(over.complete(), "{:?}", over.unresolved);
}

#[test]
fn linked_records_without_effective_guidance_are_unresolved() {
    let (feature, gone, a, b) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let graph = graph::Graph::build(
        Uuid::new_v4(),
        vec![
            (
                feature,
                "f.md".into(),
                concept(
                    "Feature",
                    "F",
                    &format!("  links:\n    - rel: constrained_by\n      target: {gone}\n"),
                ),
            ),
            (
                gone,
                "old.md".into(),
                concept("Decision", "Old", "  status: superseded\n"),
            ),
            (
                a,
                "a.md".into(),
                concept(
                    "Decision",
                    "A",
                    &format!("  status: accepted\n  supersedes: {gone}\n"),
                ),
            ),
            (
                b,
                "b.md".into(),
                concept(
                    "Decision",
                    "B",
                    &format!("  status: accepted\n  supersedes: {gone}\n"),
                ),
            ),
        ],
    );
    let seeds = [selection::Seed {
        id: feature,
        why: json!({}),
    }];
    let s = selection::select(&graph, &seeds, &Default::default(), &[]);
    assert_eq!(s.unresolved[0]["gap"], "multiple_replacements");
    let rejected = graph::Graph::build(
        Uuid::new_v4(),
        vec![
            (
                feature,
                "f.md".into(),
                concept(
                    "Feature",
                    "F",
                    &format!("  links:\n    - rel: constrained_by\n      target: {gone}\n"),
                ),
            ),
            (
                gone,
                "old.md".into(),
                concept("Decision", "Old", "  status: rejected\n"),
            ),
        ],
    );
    let s = selection::select(&rejected, &seeds, &Default::default(), &[]);
    assert_eq!(s.unresolved[0]["gap"], "no_effective_guidance");
}

fn stored_object() -> ObjectRef {
    serde_json::from_value(json!({"store":"s3","key":"k","version":"v","sha256":"0"}))
        .expect("object reference")
}

fn okf(title: &str) -> String {
    format!("---\ntype: note\ntitle: {title}\n---\n# {title}\n")
}

#[test]
fn a_delta_applies_changes_and_removals_to_its_base() {
    let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let base = vec![
        (a, "notes/a.md".to_owned(), okf("A"), stored_object()),
        (b, "notes/b.md".to_owned(), okf("B"), stored_object()),
    ];
    let changed = vec![
        File {
            id: a,
            path: "notes/a.md".into(),
            content: okf("A2"),
        },
        File {
            id: c,
            path: "notes/c.md".into(),
            content: okf("C"),
        },
    ];
    let files = proposed_files(&base, None, Some(changed), Some(vec![b]), true).expect("delta");
    let mut ids: Vec<Uuid> = files.iter().map(|f| f.id).collect();
    ids.sort();
    let mut expected = vec![a, c];
    expected.sort();
    assert_eq!(ids, expected);
    assert!(files.iter().any(|f| f.id == a && f.content == okf("A2")));
}

#[test]
fn a_delta_is_refused_without_a_base_or_when_it_is_inconsistent() {
    let a = Uuid::new_v4();
    let file = File {
        id: a,
        path: "notes/a.md".into(),
        content: okf("A"),
    };
    assert!(proposed_files(&[], None, Some(vec![file.clone()]), None, false).is_err());
    let base = vec![(a, "notes/a.md".to_owned(), okf("A"), stored_object())];
    // Removing a file that is not in the base, or changing one it removes.
    assert!(proposed_files(&base, None, None, Some(vec![Uuid::new_v4()]), true).is_err());
    assert!(proposed_files(&base, None, Some(vec![file.clone()]), Some(vec![a]), true).is_err());
    // A snapshot and a delta together are ambiguous; neither is empty.
    assert!(
        proposed_files(
            &base,
            Some(vec![file.clone()]),
            Some(vec![file]),
            None,
            true
        )
        .is_err()
    );
    assert!(proposed_files(&base, None, None, None, true).is_err());
}

/// A project's knowledge has no limit on the number of documents; only one document's
/// size is limited.
#[test]
fn a_revision_holds_any_number_of_documents_and_limits_only_one_file() {
    let files: Vec<File> = (0..5000)
        .map(|i| File {
            id: Uuid::new_v4(),
            path: format!("notes/n{i}.md"),
            content: okf(&format!("Note {i}")),
        })
        .collect();
    validate(&files).expect("a revision far past the old 2,048-file limit");
    let large = File {
        id: Uuid::new_v4(),
        path: "notes/large.md".into(),
        content: format!("{}{}", okf("Large"), "x".repeat(MAX_FILE_BYTES)),
    };
    let refused = validate(&[large]).unwrap_err().to_string();
    assert!(refused.contains("notes/large.md"), "{refused}");
}

#[test]
fn graph_build_over_fifteen_hundred_files_stays_fast() {
    let files: Vec<(Uuid, String, String)> = (0..1500)
        .map(|i| {
            (
                Uuid::new_v4(),
                format!("features/f{i}.md"),
                format!(
                    "---\ntype: feature\ntitle: Feature {i}\nsupabuild:\n  applies_to: [area-{}]\n---\n# Feature {i}\n\nCohort enrollment, release tracks and promotion rules for area {}.\n",
                    i % 40,
                    i % 40
                ),
            )
        })
        .collect();
    let started = std::time::Instant::now();
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let elapsed = started.elapsed();
    assert!(!graph.search("cohort enrollment", None, &[], 5).is_empty());
    eprintln!("graph build for 1500 files: {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(5));
}

fn term_file(path: &str, status: &str, preferred: &str, aliases: &str, extra: &str) -> File {
    File {
        id: Uuid::new_v4(),
        path: path.into(),
        content: format!(
            "---\ntype: term\ntitle: {preferred}\nsupabuild:\n  status: {status}\n  source: [inventory:repo@abc]\n{extra}  term:\n    preferred: {preferred}\n    aliases: {aliases}\n    definition: A named set of installations that receive one release track.\n---\n# {preferred}\n"
        ),
    }
}

#[test]
fn a_term_must_be_well_formed_and_cite_its_evidence() {
    let good = term_file(
        "vocabulary/cohort.md",
        "proposed",
        "Release cohort",
        "[cohort]",
        "",
    );
    validate(std::slice::from_ref(&good)).expect("valid term");
    let parsed = okf::parse(&good.content).expect("parses");
    assert_eq!(parsed.term.expect("term").aliases, vec!["cohort"]);
    let unsourced = File {
        content: good.content.replace("  source: [inventory:repo@abc]\n", ""),
        ..good.clone()
    };
    assert!(validate(&[unsourced]).is_err());
    let undefined = File {
        content: good.content.replace(
            "    definition: A named set of installations that receive one release track.\n",
            "",
        ),
        ..good.clone()
    };
    assert!(validate(&[undefined]).is_err());
    let too_many = term_file(
        "vocabulary/x.md",
        "proposed",
        "X",
        "[a, b, c, d, e, f, g, h, i, j, k]",
        "",
    );
    assert!(validate(&[too_many]).is_err());
}

#[test]
fn two_current_terms_cannot_silently_share_a_name() {
    let cohort = term_file(
        "vocabulary/cohort.md",
        "accepted",
        "Release cohort",
        "[track]",
        "",
    );
    let track = term_file(
        "vocabulary/track.md",
        "accepted",
        "Release track",
        "[track]",
        "",
    );
    assert!(validate(&[cohort.clone(), track.clone()]).is_err());
    let declared = term_file(
        "vocabulary/track.md",
        "accepted",
        "Release track",
        "[track]",
        "  links:\n    - {rel: ambiguous_with, target: cohort.md}\n",
    );
    validate(&[cohort.clone(), declared]).expect("a declared ambiguity is allowed");
    let revision = term_file(
        "vocabulary/cohort-v2.md",
        "proposed",
        "Release cohort",
        "[cohort]",
        "  supersedes: cohort.md\n",
    );
    validate(&[cohort.clone(), revision]).expect("a superseding revision may reuse names");
    let retired = term_file(
        "vocabulary/old.md",
        "superseded",
        "Release cohort",
        "[]",
        "",
    );
    validate(&[cohort, retired]).expect("historical terms name nothing");
}

fn doc(id: Uuid, path: &str, body: &str) -> (Uuid, String, String) {
    (id, path.to_owned(), body.to_owned())
}

fn vocabulary_corpus(term_status: &str) -> (graph::Graph, Uuid, Uuid, Uuid, Uuid) {
    let (term, rule, keyed, scope) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let files = vec![
        doc(
            term,
            "vocabulary/cohort.md",
            &format!(
                "---\ntype: term\ntitle: Release cohort\nsupabuild:\n  status: {term_status}\n  source: [seed]\n  applies_to: [releases]\n  links:\n    - {{rel: constrained_by, target: {rule}}}\n  term:\n    preferred: Release cohort\n    aliases: [cohort]\n    avoid: [tenant group]\n    definition: A named set of installations that receive one release track together.\n---\n# Release cohort\n"
            ),
        ),
        doc(
            rule,
            "decisions/one-promotion.md",
            "---\ntype: decision\ntitle: One active promotion\nsupabuild:\n  status: accepted\n---\nOnly one promotion runs per track at a time.\n",
        ),
        doc(
            keyed,
            "decisions/cohort-names.md",
            "---\ntype: decision\ntitle: Names are unique\nsupabuild:\n  status: accepted\n  applies_to: [release cohort]\n---\nEach name is unique per catalog.\n",
        ),
        doc(
            scope,
            "scopes/ui.md",
            "---\ntype: scope\ntitle: Settings page\nsupabuild:\n  status: accepted\n---\nA settings page.\n",
        ),
    ];
    (
        graph::Graph::build(Uuid::new_v4(), files),
        term,
        rule,
        keyed,
        scope,
    )
}

/// Foundry, 11 November 2026: all nine records one request was told to follow were the
/// scopes of earlier deliveries, matched by shared words.
#[test]
fn another_deliverys_scope_is_not_required_because_its_words_match() {
    let (bound, earlier, rule) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let graph = graph::Graph::build(
        Uuid::new_v4(),
        vec![
            doc(
                bound,
                "scopes/tabs.md",
                "---\ntype: scope\ntitle: Fix Releases tab switching\nsupabuild:\n  status: accepted\n---\nTabs switch on the Releases page.\n",
            ),
            doc(
                earlier,
                "scopes/layout.md",
                "---\ntype: Scope\ntitle: Releases page layout\nsupabuild:\n  status: accepted\n---\nThe Releases page table scrolls.\n",
            ),
            doc(
                rule,
                "decisions/tabs.md",
                "---\ntype: decision\ntitle: Releases tabs live in the URL\nsupabuild:\n  status: accepted\n---\nThe Releases page keeps its tab in the URL.\n",
            ),
        ],
    );
    let request = "Fix tab switching on the Releases page";
    let terms = graph::tokens(request).into_iter().collect();
    // Both the earlier scope and the decision match the request by their words.
    let relevant = [(earlier, 9.0), (rule, 8.0)];
    let seeds = [selection::Seed {
        id: bound,
        why: json!({"kind":"explicit"}),
    }];
    let required: Vec<Uuid> = selection::select_for(&graph, &seeds, &terms, &relevant, request)
        .required
        .iter()
        .map(|item| item.0)
        .collect();
    // The scope this work is bound to and the matching decision apply; the scope of
    // another delivery does not.
    assert!(
        required.contains(&bound) && required.contains(&rule),
        "{required:?}"
    );
    assert!(!required.contains(&earlier), "{required:?}");
}

fn select_request(graph: &graph::Graph, scope: Uuid, request: &str) -> selection::Selection {
    let seeds = [selection::Seed {
        id: scope,
        why: json!({"kind":"explicit"}),
    }];
    let terms = graph::tokens(request).into_iter().collect();
    selection::select_for(graph, &seeds, &terms, &[], request)
}

#[test]
fn a_named_term_pulls_in_the_rules_linked_to_it_whichever_name_is_used() {
    let (graph, term, rule, keyed, scope) = vocabulary_corpus("accepted");
    for request in [
        "Rename the cohort column",
        "List every tenant group",
        "Show the release cohort",
    ] {
        let s = select_request(&graph, scope, request);
        assert!(s.complete());
        let required: Vec<Uuid> = s.required.iter().map(|r| r.0).collect();
        assert!(
            required.contains(&rule),
            "{request}: linked rule is required"
        );
        assert!(
            required.contains(&keyed),
            "{request}: keyed rule matches through the term"
        );
        assert!(
            !required.contains(&term),
            "terms are vocabulary, not guidance"
        );
        assert_eq!(s.vocabulary.len(), 1);
        assert_eq!(s.vocabulary[0].0, term);
        let link = &s.required.iter().find(|r| r.0 == rule).unwrap().1[0];
        assert_eq!(link["path"][0]["from"], json!(term));
    }
    let keyed_reason = select_request(&graph, scope, "Rename the cohort column")
        .required
        .into_iter()
        .find(|r| r.0 == keyed)
        .unwrap()
        .1;
    assert_eq!(keyed_reason[0]["matched"], "alias");
    assert_eq!(keyed_reason[0]["term"], json!(term));
}

#[test]
fn a_proposed_term_seeds_nothing_and_is_never_vocabulary() {
    let (graph, _, rule, keyed, scope) = vocabulary_corpus("proposed");
    let s = select_request(&graph, scope, "Rename the cohort column");
    let required: Vec<Uuid> = s.required.iter().map(|r| r.0).collect();
    assert!(!required.contains(&rule));
    assert!(!required.contains(&keyed));
    assert!(s.vocabulary.is_empty());
}

#[test]
fn selection_without_terms_is_unchanged_by_request_text() {
    let c = billing_corpus(false);
    let request = "Let finance download invoices as a spreadsheet";
    let seeds = [selection::Seed {
        id: c.feature,
        why: json!({"kind":"explicit"}),
    }];
    let terms = graph::tokens(request).into_iter().collect();
    let plain = selection::select(&c.graph, &seeds, &terms, &[]);
    let read = selection::select_for(&c.graph, &seeds, &terms, &[], request);
    let shape = |s: &selection::Selection| {
        json!({"required":s.required.iter().map(|r| json!([r.0, r.1])).collect::<Vec<_>>(),
            "methods":s.methods.iter().map(|r| json!([r.0, r.1])).collect::<Vec<_>>(),
            "excluded":s.excluded_methods.iter().map(|r| json!([r.0, r.1])).collect::<Vec<_>>(),
            "dependencies":s.dependencies.iter().map(|r| json!([r.0, r.1])).collect::<Vec<_>>(),
            "pending":s.pending_constraints.iter().map(|r| json!([r.0, r.1])).collect::<Vec<_>>(),
            "unresolved":s.unresolved})
        .to_string()
    };
    assert_eq!(shape(&plain), shape(&read));
    assert!(read.vocabulary.is_empty());
    assert!(c.graph.vocabulary().is_empty());
}

#[test]
fn graph_cache_separates_projects_revisions_and_storage() {
    let project = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let cached = graph::cached(project, revision, "store-a", || {
        graph::Graph::build(revision, Vec::new())
    });
    let hit = graph::cached_graph(project, revision, "store-a").unwrap();
    assert!(std::sync::Arc::ptr_eq(&cached, &hit));
    assert!(graph::cached_graph(project, revision, "store-b").is_none());
    assert!(graph::cached_graph(project, Uuid::new_v4(), "store-a").is_none());
    assert!(graph::cached_graph(Uuid::new_v4(), revision, "store-a").is_none());
}

#[test]
fn the_receipt_links_each_changed_document_with_no_revision_pinned() {
    let project = Uuid::new_v4();
    let file = File {
        id: Uuid::new_v4(),
        path: "notes/a.md".into(),
        content: "---\ntype: note\n---\nA\n".into(),
    };
    let links = changed_links(
        "https://studio.example",
        project,
        &[],
        std::slice::from_ref(&file),
    );
    assert_eq!(
        links[0]["studioUrl"],
        format!(
            "https://studio.example/projects/{project}/knowledge/{}",
            file.id
        )
    );
}

/// Lessons apply without an accept: matching ones are lessons to know, newest first, and a
/// rejected, retired or replaced lesson, or one for other work, is not.
#[test]
fn matching_lessons_are_to_know_without_an_accept_and_newest_first() {
    let feature = Uuid::new_v4();
    let older = Uuid::new_v4();
    let newer = Uuid::new_v4();
    let replaced = Uuid::new_v4();
    let replacement = Uuid::new_v4();
    let retired = Uuid::new_v4();
    let elsewhere = Uuid::new_v4();
    let legacy = Uuid::new_v4();
    let accepted = Uuid::new_v4();
    let files = vec![
        (
            feature,
            "features/export.md".into(),
            concept(
                "Feature",
                "Invoice export",
                "  applies_to: [billing-export]\n",
            ),
        ),
        (
            older,
            "lessons/older.md".into(),
            concept(
                "lesson",
                "Exports time out on big ledgers — page them",
                "  applies_to: [billing-export]\n  recorded: 2026-10-01\n",
            ),
        ),
        (
            newer,
            "lessons/newer.md".into(),
            concept(
                "lesson",
                "CSV needs a BOM for Excel — write one",
                "  applies_to: [billing-export]\n  recorded: 2026-11-20\n",
            ),
        ),
        (
            replaced,
            "lessons/replaced.md".into(),
            concept(
                "lesson",
                "Exports run on the web worker",
                "  applies_to: [billing-export]\n",
            ),
        ),
        (
            replacement,
            "lessons/replacement.md".into(),
            concept(
                "lesson",
                "Exports run on the job queue",
                &format!(
                    "  applies_to: [billing-export]\n  supersedes: {replaced}\n  recorded: 2026-11-01\n"
                ),
            ),
        ),
        (
            retired,
            "lessons/retired.md".into(),
            concept(
                "lesson",
                "Exports need a feature flag",
                "  status: retired\n  applies_to: [billing-export]\n",
            ),
        ),
        (
            elsewhere,
            "lessons/mobile.md".into(),
            concept(
                "lesson",
                "Simulators need a reset",
                "  applies_to: [mobile-app]\n",
            ),
        ),
        (
            legacy,
            "notes/lessons/spreadsheet.md".into(),
            concept("note", "Spreadsheet downloads need a filename header", ""),
        ),
        (
            accepted,
            "lessons/accepted.md".into(),
            concept(
                "lesson",
                "Billing exports are checked by finance",
                "  status: accepted\n  applies_to: [billing-export]\n",
            ),
        ),
    ];
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let seeds = [selection::Seed {
        id: feature,
        why: json!({"kind":"explicit"}),
    }];
    let request = "Let finance download invoices as a spreadsheet with a filename header";
    let terms = graph::tokens(request).into_iter().collect();
    let relevant = graph.search(request, None, &[], 50);
    let s = selection::select(&graph, &seeds, &terms, &relevant);
    let lessons: Vec<Uuid> = s.lessons.iter().map(|l| l.0).collect();
    // Keyed lessons first, newest first; then the older kit note the words match.
    assert_eq!(lessons[..3], [newer, replacement, older], "{lessons:?}");
    assert!(
        lessons.contains(&legacy),
        "an older kit lesson note is a lesson"
    );
    assert_eq!(s.lessons[0].1["kind"], "appliesTo");
    for out in [replaced, retired, elsewhere] {
        assert!(!lessons.contains(&out), "{out} is not to know");
    }
    // An accepted lesson still binds as a method, and is not listed twice.
    assert!(s.methods.iter().any(|m| m.0 == accepted));
    assert!(!lessons.contains(&accepted));
    // Lessons never make the selection incomplete.
    assert!(s.complete());
}

/// A note seeded only because the request's words matched it lends its keys to nothing a
/// lesson needs: a lesson sharing its broad key alone is not chosen, the lesson the words match
/// is, and a key the work names itself still chooses one, best word match first.
#[test]
fn lessons_follow_keys_the_work_names_and_its_words_not_keys_of_word_matched_notes() {
    let (note, cards, index, scope, keyed_quiet, keyed_index) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let files = vec![
        (
            note,
            "results/media-routes.md".into(),
            concept(
                "note",
                "Result: MCP routes for media keep the root index short",
                "  applies_to: [system-mcp]\n",
            ),
        ),
        (
            cards,
            "lessons/grok-cards.md".into(),
            concept(
                "lesson",
                "Grok Bot cannot show cards — check its feature gates",
                "  applies_to: [system-mcp]\n  recorded: 2026-11-30\n",
            ),
        ),
        (
            index,
            "lessons/root-index-cap.md".into(),
            concept(
                "lesson",
                "The MCP root index outgrows its character cap when a section is added",
                "  applies_to: [mcp-ontology]\n  recorded: 2026-10-01\n",
            ),
        ),
        (
            scope,
            "scopes/root-index.md".into(),
            concept(
                "scope",
                "Root index size",
                "  applies_to: [mcp-ontology-size]\n",
            ),
        ),
        (
            keyed_quiet,
            "lessons/size-quiet.md".into(),
            concept(
                "lesson",
                "Studio restarts drop open streams",
                "  applies_to: [mcp-ontology-size]\n  recorded: 2026-11-29\n",
            ),
        ),
        (
            keyed_index,
            "lessons/size-index.md".into(),
            concept(
                "lesson",
                "MCP root index over its character cap — count it after every change",
                "  applies_to: [mcp-ontology-size]\n  recorded: 2026-09-01\n",
            ),
        ),
    ];
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let request = "Keep the MCP root index under its character cap";
    let unscoped = super::context::select_guidance(&graph, &[], request);
    assert!(
        unscoped.seeds.iter().any(|s| s.id == note),
        "the note is seeded by words"
    );
    let lessons: Vec<Uuid> = unscoped.selected.lessons.iter().map(|l| l.0).collect();
    assert!(lessons.contains(&index), "{lessons:?}");
    assert!(
        !lessons.contains(&cards),
        "a key of a word-matched note chooses no lesson: {lessons:?}"
    );
    // The thread's own scope names its key: both keyed lessons are chosen, ahead of word
    // matches, the one the words match first although it is older.
    let scoped = super::context::select_guidance(&graph, &[scope], request);
    let lessons: Vec<Uuid> = scoped.selected.lessons.iter().map(|l| l.0).collect();
    assert_eq!(lessons[..2], [keyed_index, keyed_quiet], "{lessons:?}");
    assert!(!lessons.contains(&cards), "{lessons:?}");
}

/// A key the request merely spells out (`threads`, in most requests) chooses a lesson only when
/// the lesson's own words match the request too; Foundry served 8 such lessons to every thread
/// and none was cited. Fewer, or none, is normal.
#[test]
fn a_key_the_request_spells_out_needs_the_lessons_own_words() {
    let broad: Vec<Uuid> = (0..7).map(|_| Uuid::new_v4()).collect();
    let (matching, scope, keyed) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut files: Vec<(Uuid, String, String)> = broad
        .iter()
        .enumerate()
        .map(|(n, id)| {
            (
                *id,
                format!("lessons/broad-{n}.md"),
                concept(
                    "lesson",
                    &format!("Kata sandbox lease {n} expires during a Docker move"),
                    "  applies_to: [threads]\n  recorded: 2026-11-30\n",
                ),
            )
        })
        .collect();
    files.push((
        matching,
        "lessons/tabs-width.md".into(),
        concept(
            "lesson",
            "Signals tabs overflow at phone width when labels do not wrap",
            "  applies_to: [threads]\n  recorded: 2026-10-01\n",
        ),
    ));
    files.push((
        scope,
        "scopes/tabs.md".into(),
        concept("scope", "Tab layout", "  applies_to: [kata-moves]\n"),
    ));
    files.push((
        keyed,
        "lessons/scope-keyed.md".into(),
        concept(
            "lesson",
            "A move keeps its lease",
            "  applies_to: [kata-moves]\n",
        ),
    ));
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let request = "Signals tabs fit at phone width on the threads page";
    let chosen = super::context::select_guidance(&graph, &[], request);
    let lessons: Vec<Uuid> = chosen.selected.lessons.iter().map(|l| l.0).collect();
    assert_eq!(
        lessons,
        [matching],
        "only the lesson its words match: {lessons:?}"
    );
    // A key of the work's own scope still chooses a lesson without its words.
    let scoped = super::context::select_guidance(&graph, &[scope], request);
    let lessons: Vec<Uuid> = scoped.selected.lessons.iter().map(|l| l.0).collect();
    assert!(lessons.contains(&keyed), "{lessons:?}");
}

/// Session-start lessons are capped at [`MAX_SESSION_START_LESSONS`] (strongest
/// [`FULL_LESSONS`] with full excerpts, the rest as one-line hooks), and additional matches
/// are reported in `lessons_truncated` for runtime trigger hooks to deliver on demand.
#[test]
fn every_matching_lesson_is_served_the_strongest_in_full_the_rest_by_one_line() {
    let ids: Vec<Uuid> = (0..25).map(|_| Uuid::new_v4()).collect();
    let mut files: Vec<(Uuid, String, String)> = ids
        .iter()
        .enumerate()
        .map(|(n, id)| {
            (
                *id,
                format!("lessons/export-{n}.md"),
                format!(
                    "---\ntype: lesson\ntitle: \"Invoice export {n} times out\"\nsupabuild:\n  applies_to: [billing-export]\n---\n# Invoice export {n}\n\n**Symptom.** The invoice export {n} times out past 10k rows.\n\nPage the ledger query.\n"
                ),
            )
        })
        .collect();
    // Many other lessons, as a real corpus has, so these 25 stand out among the lessons.
    for n in 0..300 {
        files.push((
            Uuid::new_v4(),
            format!("lessons/other-{n}.md"),
            concept(
                "lesson",
                &format!("Slack card layout {n} wraps"),
                "  applies_to: [slack]\n",
            ),
        ));
    }
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let chosen = super::context::select_guidance(&graph, &[], "Invoice export times out");
    let lessons = &chosen.selected.lessons;
    assert_eq!(lessons.len(), super::selection::MAX_SESSION_START_LESSONS);
    assert_eq!(
        chosen.selected.lessons_truncated,
        25 - super::selection::MAX_SESSION_START_LESSONS
    );
    let served = super::context::lessons(&graph, lessons);
    for (at, lesson) in served.iter().enumerate() {
        let text = lesson["excerpt"].as_str().unwrap();
        if at < super::context::FULL_LESSONS {
            assert!(lesson.get("full").is_none(), "{lesson}");
            assert!(text.contains("Page the ledger query"), "{text}");
        } else {
            assert_eq!(lesson["full"], false);
            assert!(text.starts_with("Symptom. The invoice export"), "{text}");
            assert!(!text.contains('\n'), "one line: {text}");
        }
    }
}

/// A broad topic key carried by many lessons (such as `delivery`) on a thread's seed
/// document no longer floods session-start guidance with unrelated lessons when their own
/// words do not match the request (decision 7fa5b838).
#[test]
fn broad_seed_key_requires_word_match_for_lessons() {
    let scope = Uuid::new_v4();
    let unrelated_ids: Vec<Uuid> = (0..6).map(|_| Uuid::new_v4()).collect();
    let matching = Uuid::new_v4();
    let mut files = vec![(
        scope,
        "scopes/s.md".into(),
        concept(
            "scope",
            "Improve SQLite lock queue retry",
            "  status: accepted\n  applies_to: [delivery]\n",
        ),
    )];
    for (i, id) in unrelated_ids.iter().enumerate() {
        files.push((
            *id,
            format!("lessons/docker-{i}.md"),
            concept(
                "lesson",
                &format!("Kata symlink mount fails in docker image {i}"),
                "  applies_to: [delivery]\n",
            ),
        ));
    }
    files.push((
        matching,
        "lessons/sqlite-lock.md".into(),
        concept(
            "lesson",
            "SQLite lock queue returns database is locked under concurrent writes",
            "  applies_to: [delivery]\n",
        ),
    ));
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let chosen = super::context::select_guidance(
        &graph,
        &[scope],
        "Improve SQLite lock queue retry under concurrent writes",
    );
    let ids: Vec<Uuid> = chosen.selected.lessons.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids,
        vec![matching],
        "broad seed key must not flood unrelated lessons"
    );
}

/// A decision binds by a key the work names itself, never by the key of a note seeded only
/// because the request's words matched it (the MCP root-index thread followed 60 decisions so).
#[test]
fn decisions_bind_by_keys_the_work_names_not_keys_of_word_matched_notes() {
    let (note, broad, scope) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let files = vec![
        (
            note,
            "results/media-routes.md".into(),
            concept(
                "note",
                "Result: MCP routes for media keep the root index short",
                "  applies_to: [system-mcp]\n",
            ),
        ),
        (
            broad,
            "decisions/webhook-batches.md".into(),
            concept(
                "decision",
                "Event deliveries are debounced per receiver",
                "  status: accepted\n  applies_to: [system-mcp]\n",
            ),
        ),
        (
            scope,
            "scopes/webhooks.md".into(),
            concept(
                "scope",
                "Webhook receivers",
                "  status: accepted\n  applies_to: [system-mcp]\n",
            ),
        ),
    ];
    let graph = graph::Graph::build(Uuid::new_v4(), files);
    let request = "Keep the MCP root index under its character cap";
    let unscoped = super::context::select_guidance(&graph, &[], request);
    assert!(
        unscoped.seeds.iter().any(|s| s.id == note),
        "the note is seeded by words"
    );
    assert!(
        !unscoped.selected.required.iter().any(|r| r.0 == broad),
        "a word-matched note's key binds no decision"
    );
    // A scope the work is bound to names the same key: the decision binds.
    let scoped = super::context::select_guidance(&graph, &[scope], request);
    let why = &scoped
        .selected
        .required
        .iter()
        .find(|r| r.0 == broad)
        .expect("bound")
        .1;
    assert_eq!(why[0]["matched"], "seed");
}

#[test]
fn filtered_graph_matches_rebuilt_graph_and_never_leaks_restricted_docs() {
    let rev = Uuid::new_v4();
    let (pub_a, pub_b, pub_root_plan, restricted_secret, restricted_local_plan, restricted_term) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let all_files = vec![
        (
            pub_a,
            "decisions/public-a.md".into(),
            format!(
                "---\ntype: Decision\ntitle: Public caching policy\nsupabuild:\n  status: accepted\n  applies_to: [knowledge, caching]\n  rationale: \"Keep lookups bounded.\"\n  links:\n    - rel: references\n      target: {pub_b}\n    - rel: references\n      target: {restricted_secret}\n    - rel: references\n      target: notes/plan.md\n---\nPublic caching policy body for distributed retrieval.\n"
            ),
        ),
        (
            pub_b,
            "decisions/public-b.md".into(),
            "---\ntype: Feature\ntitle: Retrieval pipeline\nsupabuild:\n  status: accepted\n  applies_to: [retrieval]\n---\nRetrieval pipeline uses bounded graph views.\n".into(),
        ),
        (
            pub_root_plan,
            "notes/plan.md".into(),
            "---\ntype: Note\ntitle: Root public plan\n---\nPublic root plan fallback target.\n".into(),
        ),
        (
            restricted_secret,
            "decisions/secret.md".into(),
            format!(
                "---\ntype: Decision\ntitle: Secret Acquisition Canary\nsupabuild:\n  status: accepted\n  applies_to: [knowledge, caching]\n  rationale: \"CONFIDENTIAL_RATIONALE_TOKEN\"\n  links:\n    - rel: supersedes\n      target: {pub_a}\n    - rel: references\n      target: {pub_b}\n---\nCONFIDENTIAL_BODY_TOKEN distributed retrieval secret plan.\n"
            ),
        ),
        (
            restricted_local_plan,
            "decisions/notes/plan.md".into(),
            "---\ntype: Note\ntitle: Secret local plan\n---\nCONFIDENTIAL_LOCAL_PLAN_TOKEN.\n".into(),
        ),
        (
            restricted_term,
            "terms/secret-term.md".into(),
            "---\ntype: term\ntitle: SecretCodename\nsupabuild:\n  status: accepted\n  term:\n    origin: team\n    preferred: SecretCodename\n    aliases: [CONFIDENTIAL_ALIAS_TOKEN]\n    definition: Restricted glossary entry.\n---\nRestricted glossary entry.\n".into(),
        ),
    ];

    let visible: BTreeSet<Uuid> = [pub_a, pub_b, pub_root_plan].into_iter().collect();
    let visible_files: Vec<_> = all_files
        .iter()
        .filter(|(id, _, _)| visible.contains(id))
        .cloned()
        .collect();

    let full = graph::Graph::build(rev, all_files);
    let filtered = full.filtered(&visible);
    let rebuilt = graph::Graph::build(rev, visible_files);

    // 1. Exact node set & order
    let filtered_ids: Vec<Uuid> = filtered.nodes.keys().copied().collect();
    let rebuilt_ids: Vec<Uuid> = rebuilt.nodes.keys().copied().collect();
    assert_eq!(filtered_ids, rebuilt_ids);
    assert!(!filtered.nodes.contains_key(&restricted_secret));
    assert!(!filtered.nodes.contains_key(&restricted_local_plan));
    assert!(!filtered.nodes.contains_key(&restricted_term));

    // 2. Exact edges & dangling targets (including relative->root path fallback when local is restricted)
    let edge_tuples = |g: &graph::Graph| -> Vec<(Uuid, Uuid, String)> {
        g.edges
            .iter()
            .map(|e| (e.from, e.to, e.rel.clone()))
            .collect()
    };
    assert_eq!(edge_tuples(&filtered), edge_tuples(&rebuilt));
    assert_eq!(filtered.dangling, rebuilt.dangling);
    // pub_a's link to notes/plan.md must fall back to pub_root_plan, never restricted_local_plan.
    assert!(
        filtered
            .outgoing(pub_a)
            .any(|e| e.to == pub_root_plan && e.rel == "references")
    );
    // Restricted doc's supersedes edge to pub_a must not appear in backlinks.
    assert!(filtered.incoming(pub_a).next().is_none());

    // 3. Search: exact scores & results; zero leakage of restricted tokens/docs
    for query in [
        "distributed retrieval",
        "CONFIDENTIAL_BODY_TOKEN",
        "CONFIDENTIAL_RATIONALE_TOKEN",
        "SecretCodename",
        "caching policy",
    ] {
        let f_hits = filtered.search(query, None, &[], 50);
        let r_hits = rebuilt.search(query, None, &[], 50);
        assert_eq!(f_hits.len(), r_hits.len(), "query={query}");
        for ((fid, fscore), (rid, rscore)) in f_hits.iter().zip(&r_hits) {
            assert_eq!(fid, rid, "query={query}");
            assert!(
                (fscore - rscore).abs() < 1e-12,
                "score mismatch for {query}: {fscore} vs {rscore}"
            );
            assert!(visible.contains(fid));
        }
    }

    // 4. Get / links / summary / snippet
    for &id in &visible {
        assert_eq!(filtered.summary(id), rebuilt.summary(id));
        assert_eq!(filtered.links(id), rebuilt.links(id));
        assert_eq!(
            filtered.snippet(id, "distributed retrieval"),
            rebuilt.snippet(id, "distributed retrieval")
        );
    }
    assert!(filtered.summary(restricted_secret).is_null());

    // 5. Neighbors / traverse in all directions
    for direction in ["in", "out", "both"] {
        for &start in &visible {
            let fw = filtered.traverse(start, 3, &[], direction, 50);
            let rw = rebuilt.traverse(start, 3, &[], direction, 50);
            assert_eq!(fw.neighbors, rw.neighbors);
            assert_eq!(fw.limit_reached, rw.limit_reached);
            assert_eq!(fw.depth_reached, rw.depth_reached);
            assert_eq!(fw.complete(), rw.complete());
        }
    }

    // 6. Context selection
    let fg = super::context::select_guidance(&filtered, &[pub_a], "distributed retrieval caching");
    let rg = super::context::select_guidance(&rebuilt, &[pub_a], "distributed retrieval caching");
    assert_eq!(fg.selected.required, rg.selected.required);
    assert_eq!(fg.selected.methods, rg.selected.methods);
    assert_eq!(fg.selected.lessons, rg.selected.lessons);
    assert_eq!(fg.selected.scoped_proposals, rg.selected.scoped_proposals);

    // 7. Vocabulary index excludes restricted term
    let fv = filtered.vocabulary();
    let rv = rebuilt.vocabulary();
    assert_eq!(fv.entries.len(), rv.entries.len());
    assert!(!fv.entries.contains_key(&restricted_term));
    assert!(
        fv.scan("SecretCodename CONFIDENTIAL_ALIAS_TOKEN")
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; measures Phase 2C performance"]
async fn postgres_phase2c_knowledge_perf_benchmark() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let scratch = studio_db::test_util::TestSchema::create("knowledge_phase2c_bench", 8).await?;
    let pool = scratch.pool();
    let result = async {
        studio_db::migrate(&pool).await?;
        let state = AppState {
            pool: pool.clone(),
            config: std::sync::Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: url,
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "knowledge-phase2c-bench".into(),
                smoke_token: Some("knowledge-smoke".into()),
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
            authz: std::sync::Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        };
        let storage = Storage::configured()?;
        let (owner, member) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        for (user, name) in [(owner, "Owner"), (member, "Member")] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(user)
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(org)
            .bind(member)
            .execute(&mut *tx)
            .await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Bench','bench')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        crate::authz::test_roles::seed_test_roles(&mut tx, org).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Editor'")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(member)
            .execute(&mut *tx)
            .await?;

        // Create a private thread owned by owner (not shared with member) and 1 restricted doc in it.
        let private_thread = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)")
            .bind(private_thread)
            .bind(org)
            .bind(project)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let restricted_id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
            .bind(restricted_id)
            .bind(org)
            .bind(project)
            .bind(private_thread)
            .bind(owner)
            .bind(json!({"format":"okf","fileId":restricted_id,"projectId":project}))
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, private_thread, owner)
            .await?;
        tx.commit().await?;

        // Build 400 realistic OKF documents (399 public + 1 restricted).
        let mut upserts = Vec::with_capacity(400);
        let mut public_ids = Vec::with_capacity(399);
        for i in 0..399usize {
            let id = Uuid::new_v4();
            public_ids.push(id);
            let link_line = if i > 0 {
                format!("  links:\n    - rel: references\n      target: {}\n", public_ids[i - 1])
            } else {
                String::new()
            };
            let content = format!(
                "---\ntype: Decision\ntitle: \"Architecture guideline {i:03} for distributed caching\"\nsupabuild:\n  status: accepted\n  applies_to: [knowledge, retrieval, caching]\n  rationale: \"Improves throughput and avoids redundant parsing for service {i:03}.\"\n{link_line}---\n\n# Architecture guideline {i:03}\n\nThis document specifies how service {i:03} handles caching, indexing, and incremental updates across object storage and Postgres. Latency budgets remain under ten milliseconds for warm lookups and bounded traversals.\n"
            );
            upserts.push((id, format!("decisions/guideline-{i:03}.md"), content));
        }
        upserts.push((
            restricted_id,
            "decisions/secret-roadmap.md".into(),
            format!(
                "---\ntype: Decision\ntitle: \"Confidential Acquisition Roadmap\"\nsupabuild:\n  status: accepted\n  applies_to: [knowledge, retrieval, caching]\n  links:\n    - rel: references\n      target: {}\n---\n\nTOPSECRET_CANARY_TOKEN_9999 confidential acquisition plan for distributed caching.\n",
                public_ids[0]
            ),
        ));
        let rev0 = apply_system(&state, project, owner, "bench-seed-400", upserts, &storage).await?;

        // Snapshot all 400 original files (ID, path, content, and exact S3 ObjectRef) at rev0
        // so we can assert they remain byte-for-byte intact after incremental delta creates.
        let baseline_snapshot = load_unchecked(&state, project, Some(rev0), &storage).await?;
        assert_eq!(baseline_snapshot.files.len(), 400);
        let baseline_files: std::collections::HashMap<Uuid, (String, String, Value)> =
            baseline_snapshot
                .files
                .into_iter()
                .map(|(id, path, content, object)| {
                    (id, (path, content, serde_json::to_value(&object).unwrap()))
                })
                .collect();

        let member_auth = Authority {
            actor_id: member,
            org_id: org,
            project_id: project,
            grant: None,
            native: None,
        };
        let owner_auth = Authority {
            actor_id: owner,
            org_id: org,
            project_id: project,
            grant: None,
            native: None,
        };

        // Warm published_graph once.
        let _ = retrieval::published_graph(&state, project, Some(rev0), &storage).await?;

        // 1. Measure restricted-corpus graph_at, search, list (20 iterations each).
        let iters = 20usize;
        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            let g = retrieval::graph_at(&state, &member_auth, Some(rev0), &storage).await?;
            assert_eq!(g.nodes.len(), 399);
            assert!(!g.nodes.contains_key(&restricted_id));
        }
        let graph_at_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            let res = retrieval::execute(
                &state,
                &member_auth,
                "knowledge.search",
                &json!({"query": "distributed caching TOPSECRET_CANARY_TOKEN_9999", "revision": rev0}),
                &storage,
            )
            .await?;
            let text = res.to_string();
            assert!(!text.contains("TOPSECRET_CANARY_TOKEN_9999"));
            assert!(!text.contains(&restricted_id.to_string()));
        }
        let search_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            let res = retrieval::execute(
                &state,
                &member_auth,
                "knowledge.list",
                &json!({"revision": rev0, "limit": 500}),
                &storage,
            )
            .await?;
            assert_eq!(res["documents"].as_array().unwrap().len(), 399);
            assert!(!res.to_string().contains(&restricted_id.to_string()));
        }
        let list_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        // 2. Measure create_with_storage S3 reads on 400-doc corpus (cold READ cache, warm graph).
        storage::test_clear_read_cache();
        storage::test_reset_read_counts();
        let new_id = Uuid::new_v4();
        let t0 = std::time::Instant::now();
        let created = studio::create_with_storage(
            &state,
            owner,
            project,
            serde_json::from_value(json!({
                "operationId": "bench-create-1",
                "id": new_id,
                "title": "New incremental document",
                "content": "Added via studio create_with_storage."
            }))?,
            &storage,
        )
        .await?;
        let create_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (create_read_calls, create_store_reads) = storage::test_read_counts();
        let rev1: Uuid = serde_json::from_value(created["revision"].clone())?;

        // 3. Measure stamps() S3 manifest reads on a new revision after 25 publications.
        let mut latest_rev = rev1;
        for step in 0..24usize {
            let doc_id = Uuid::new_v4();
            let res = studio::create_with_storage(
                &state,
                owner,
                project,
                serde_json::from_value(json!({
                    "operationId": format!("bench-hist-{step}"),
                    "id": doc_id,
                    "title": format!("History doc {step}"),
                    "content": format!("Content for history step {step}.")
                }))?,
                &storage,
            )
            .await?;
            latest_rev = serde_json::from_value(res["revision"].clone())?;
        }
        // Warm stamps cache at latest_rev (26 publications total).
        let _ = studio::browse::stamps(&state, project, latest_rev, &storage).await;
        // Publish 1 more revision (27th publication).
        let final_doc = Uuid::new_v4();
        let final_res = studio::create_with_storage(
            &state,
            owner,
            project,
            serde_json::from_value(json!({
                "operationId": "bench-hist-final",
                "id": final_doc,
                "title": "Final history doc",
                "content": "Final content."
            }))?,
            &storage,
        )
        .await?;
        let final_rev: Uuid = serde_json::from_value(final_res["revision"].clone())?;
        // Warm published_graph for final_rev so we measure stamps() manifest reads cleanly.
        let _ = retrieval::published_graph(&state, project, Some(final_rev), &storage).await?;

        storage::test_clear_read_cache();
        storage::test_reset_read_counts();
        let t0 = std::time::Instant::now();
        let st = studio::browse::stamps(&state, project, final_rev, &storage).await;
        let stamps_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (stamps_read_calls, stamps_store_reads) = storage::test_read_counts();
        assert!(st.contains_key(&final_doc));
        assert!(st.contains_key(&public_ids[0]));

        // Verify delta publish integrity: all 400 original files (399 public + 1 restricted)
        // must remain unchanged (same ID, path, content, and S3 ObjectRef/SHA-256) after all 26
        // incremental creates, and the restricted file must remain invisible to `member`.
        storage::test_clear_read_cache();
        let after_snapshot = load_unchecked(&state, project, Some(final_rev), &storage).await?;
        assert_eq!(after_snapshot.files.len(), 426);
        let after_map: std::collections::HashMap<Uuid, (String, String, Value)> = after_snapshot
            .files
            .into_iter()
            .map(|(id, path, content, object)| {
                (id, (path, content, serde_json::to_value(&object).unwrap()))
            })
            .collect();
        for (id, expected) in &baseline_files {
            let actual = after_map
                .get(id)
                .expect("original file must remain present after delta creates");
            assert_eq!(
                actual, expected,
                "original file {id} changed after incremental creates"
            );
        }
        let member_final = retrieval::graph_at(&state, &member_auth, Some(final_rev), &storage).await?;
        assert_eq!(member_final.nodes.len(), 425);
        assert!(!member_final.nodes.contains_key(&restricted_id));
        let owner_final = retrieval::graph_at(&state, &owner_auth, Some(final_rev), &storage).await?;
        assert_eq!(owner_final.nodes.len(), 426);
        assert_eq!(
            owner_final.nodes[&restricted_id].content,
            baseline_files[&restricted_id].1
        );

        println!(
            "BENCH_METRICS graph_at_ms={graph_at_ms:.3} search_ms={search_ms:.3} list_ms={list_ms:.3} create_ms={create_ms:.3} create_read_calls={create_read_calls} create_store_reads={create_store_reads} stamps_ms={stamps_ms:.3} stamps_read_calls={stamps_read_calls} stamps_store_reads={stamps_store_reads}"
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;
    scratch.drop().await?;
    result
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; verifies read authz and stamps edge cases"]
async fn postgres_phase2c_read_authz_and_stamps_edge_cases() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let scratch = studio_db::test_util::TestSchema::create("knowledge_phase2c_review", 8).await?;
    let pool = scratch.pool();
    let result = async {
        studio_db::migrate(&pool).await?;
        let state = AppState {
            pool: pool.clone(),
            config: std::sync::Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: url,
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "knowledge-phase2c-review".into(),
                smoke_token: Some("knowledge-smoke".into()),
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
            authz: std::sync::Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        };
        let storage = Storage::configured()?;
        let (owner, reader, revoked_user, write_only_user, outsider) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let mut tx = pool.begin().await?;
        for (user, name) in [
            (owner, "Owner"),
            (reader, "Reader"),
            (revoked_user, "Revoked"),
            (write_only_user, "WriteOnly"),
            (outsider, "Outsider"),
        ] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(user)
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        for user in [reader, revoked_user, write_only_user, outsider] {
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
                .bind(org)
                .bind(user)
                .execute(&mut *tx)
                .await?;
        }
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Review','review')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        crate::authz::test_roles::seed_test_roles(&mut tx, org).await?;

        // Grant Editor to `reader` and initially to `revoked_user`.
        for user in [reader, revoked_user] {
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Editor'")
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(project)
                .bind(user)
                .execute(&mut *tx)
                .await?;
        }
        // Revoke `revoked_user`'s grant on the project.
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_id=$3")
            .bind(org)
            .bind(project)
            .bind(revoked_user)
            .execute(&mut *tx)
            .await?;

        // Create a write-only custom role (`edit` only, no `read`) and grant it to `write_only_user`.
        let write_only_role = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions,builtin) VALUES($1,$2,'WriteOnly',ARRAY['edit']::text[],false)")
            .bind(write_only_role)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(write_only_user)
            .bind(write_only_role)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let auth = |actor_id: Uuid| Authority {
            actor_id,
            org_id: org,
            project_id: project,
            grant: None,
            native: None,
        };
        let owner_auth = auth(owner);
        let reader_auth = auth(reader);
        let unauthorized = [
            ("revoked_role", auth(revoked_user)),
            ("write_only_role", auth(write_only_user)),
            ("outsider", auth(outsider)),
        ];

        // --- Point 1A: Empty corpus (no publications yet, empty ID list) ---
        assert!(readable_files(&state, &owner_auth, Vec::new()).await?.is_empty());
        for (label, caller) in &unauthorized {
            assert!(
                matches!(
                    readable_files(&state, caller, Vec::new()).await,
                    Err(AppError::Forbidden)
                ),
                "{label} must be refused by readable_files on empty corpus"
            );
        }

        // --- Point 1B: Full corpus path (0 restricted docs) ---
        let (doc_a, doc_b) = (Uuid::new_v4(), Uuid::new_v4());
        let rev_full = apply_system(
            &state,
            project,
            owner,
            "review-full-1",
            vec![
                (
                    doc_a,
                    "decisions/a.md".into(),
                    "---\ntype: Decision\ntitle: Doc A\nsupabuild:\n  status: accepted\n---\nAlpha corpus content.\n".into(),
                ),
                (
                    doc_b,
                    "decisions/b.md".into(),
                    "---\ntype: Decision\ntitle: Doc B\nsupabuild:\n  status: accepted\n---\nBeta corpus content.\n".into(),
                ),
            ],
            &storage,
        )
        .await?;
        // Warm published_graph and verify legitimate reader sees full corpus (2 docs).
        let full_graph = retrieval::graph_at(&state, &reader_auth, Some(rev_full), &storage).await?;
        assert_eq!(full_graph.nodes.len(), 2);

        for (label, caller) in &unauthorized {
            assert!(
                matches!(
                    readable_files(&state, caller, vec![doc_a, doc_b]).await,
                    Err(AppError::Forbidden)
                ),
                "{label} must be refused by readable_files on full corpus"
            );
            assert!(
                matches!(
                    retrieval::graph_at(&state, caller, Some(rev_full), &storage).await,
                    Err(AppError::Forbidden)
                ),
                "{label} must be refused by graph_at on full corpus"
            );
            assert!(
                matches!(
                    retrieval::execute(
                        &state,
                        caller,
                        "knowledge.search",
                        &json!({"query": "Alpha", "revision": rev_full}),
                        &storage,
                    )
                    .await,
                    Err(AppError::Forbidden)
                ),
                "{label} must be refused by knowledge.search on full corpus"
            );
            assert!(
                matches!(
                    retrieval::execute(
                        &state,
                        caller,
                        "knowledge.list",
                        &json!({"revision": rev_full}),
                        &storage,
                    )
                    .await,
                    Err(AppError::Forbidden)
                ),
                "{label} must be refused by knowledge.list on full corpus"
            );
        }

        // --- Point 1C: Filtered corpus path (>=1 restricted doc) ---
        let private_thread = Uuid::new_v4();
        let restricted_doc = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)")
            .bind(private_thread)
            .bind(org)
            .bind(project)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
            .bind(restricted_doc)
            .bind(org)
            .bind(project)
            .bind(private_thread)
            .bind(owner)
            .bind(json!({"format":"okf","fileId":restricted_doc,"projectId":project}))
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, private_thread, owner)
            .await?;
        tx.commit().await?;

        let rev_filtered = apply_system(
            &state,
            project,
            owner,
            "review-filtered-2",
            vec![(
                restricted_doc,
                "decisions/secret.md".into(),
                "---\ntype: Decision\ntitle: Secret Doc\nsupabuild:\n  status: accepted\n---\nSecret content.\n".into(),
            )],
            &storage,
        )
        .await?;
        let reader_filtered =
            retrieval::graph_at(&state, &reader_auth, Some(rev_filtered), &storage).await?;
        assert_eq!(reader_filtered.nodes.len(), 2);
        assert!(!reader_filtered.nodes.contains_key(&restricted_doc));

        for (label, caller) in &unauthorized {
            assert!(
                matches!(
                    readable_files(&state, caller, vec![doc_a, doc_b, restricted_doc]).await,
                    Err(AppError::Forbidden)
                ),
                "{label} must be refused by readable_files on filtered corpus"
            );
            assert!(
                matches!(
                    retrieval::graph_at(&state, caller, Some(rev_filtered), &storage).await,
                    Err(AppError::Forbidden)
                ),
                "{label} must be refused by graph_at on filtered corpus"
            );
            assert!(
                matches!(
                    retrieval::execute(
                        &state,
                        caller,
                        "knowledge.search",
                        &json!({"query": "Alpha", "revision": rev_filtered}),
                        &storage,
                    )
                    .await,
                    Err(AppError::Forbidden)
                ),
                "{label} must be refused by knowledge.search on filtered corpus"
            );
        }

        // --- Point 3: Same-timestamp publications & pruned publication fallback ---
        // Force rev_full and rev_filtered (where rev_filtered.parent_revision == rev_full) to
        // share the exact same `created_at` timestamp, and publish a 3rd revision `rev_3`.
        let shared_ts: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT created_at FROM knowledge_file_publications WHERE project_id=$1 AND revision=$2")
                .bind(project)
                .bind(rev_full)
                .fetch_one(&pool)
                .await?;
        sqlx::query("UPDATE knowledge_file_publications SET created_at=$1 WHERE project_id=$2 AND revision=$3")
            .bind(shared_ts)
            .bind(project)
            .bind(rev_filtered)
            .execute(&pool)
            .await?;

        // Warm stamps at `rev_filtered` (same timestamp as its parent `rev_full`):
        // order_publications must place `rev_filtered` before `rev_full` via parent_revision.
        let st_same_ts = studio::browse::stamps(&state, project, rev_filtered, &storage).await;
        assert_eq!(st_same_ts.len(), 3);
        assert!(st_same_ts.contains_key(&doc_a));
        assert!(st_same_ts.contains_key(&restricted_doc));

        // Publish rev_3 (updating doc_a) and warm stamps cache on [rev_3, rev_filtered, rev_full].
        let rev_3 = apply_system(
            &state,
            project,
            owner,
            "review-stamps-3",
            vec![(
                doc_a,
                "decisions/a.md".into(),
                "---\ntype: Decision\ntitle: Doc A v2\nsupabuild:\n  status: accepted\n---\nAlpha updated content.\n".into(),
            )],
            &storage,
        )
        .await?;
        let st_r3 = studio::browse::stamps(&state, project, rev_3, &storage).await;
        assert_eq!(st_r3.len(), 3);

        // Now prune `rev_filtered` from knowledge_file_publications, then publish `rev_4`.
        // The cached snapshot for `rev_3` has `rev_filtered` in its window, so `stamps()` must
        // detect the pruned row and fall back safely to a full window scan over [rev_4, rev_3, rev_full].
        sqlx::query("DELETE FROM knowledge_file_publications WHERE project_id=$1 AND revision=$2")
            .bind(project)
            .bind(rev_filtered)
            .execute(&pool)
            .await?;
        let doc_c = Uuid::new_v4();
        let rev_4 = apply_system(
            &state,
            project,
            owner,
            "review-stamps-4",
            vec![(
                doc_c,
                "decisions/c.md".into(),
                "---\ntype: Decision\ntitle: Doc C\nsupabuild:\n  status: accepted\n---\nGamma content.\n".into(),
            )],
            &storage,
        )
        .await?;
        let st_r4 = studio::browse::stamps(&state, project, rev_4, &storage).await;
        assert_eq!(st_r4.len(), 4);
        assert!(st_r4.contains_key(&doc_a));
        assert!(st_r4.contains_key(&doc_b));
        assert!(st_r4.contains_key(&doc_c));
        assert!(st_r4.contains_key(&restricted_doc));
        // After pruning rev_filtered, restricted_doc's earliest visible publication in the remaining
        // DB window [rev_4, rev_3, rev_full] is rev_3 (NOT the pruned rev_filtered's shared_ts!).
        assert_eq!(
            st_r4.get(&restricted_doc),
            st_r3.get(&doc_a),
            "pruned publication fallback must recompute stamps from remaining DB window"
        );

        Ok::<(), anyhow::Error>(())
    }
    .await;
    scratch.drop().await?;
    result
}
