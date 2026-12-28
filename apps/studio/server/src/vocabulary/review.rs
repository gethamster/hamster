//! The daily review of a project with no new text, done by Studio itself.
//!
//! Without new text nothing can be learned: creating, changing, merging or relating terms must
//! cite text of the same run. What is left are facts Studio works out anyway: a code link that
//! two scans did not find, and a term nobody used for 90 days or whose text was all withdrawn.
//! So no run starts and no model is asked. The changes pass the same checks, stand in the feed
//! and can be undone like those of a run.
use super::{
    dreaming::{self, Writer},
    verify::{self, MAX_OPERATIONS, Operation, Proposal, RunContext},
};
use crate::{AppState, error::AppResult, knowledge_files::okf::Origin};
use uuid::Uuid;

/// Reviews the terms `review` of a project. They are left for a later review when knowledge
/// moved meanwhile.
pub(super) async fn run(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    review: &[Uuid],
) -> AppResult<()> {
    let id = Uuid::new_v4();
    let (context, graph) = dreaming::context(state, org, project, review, id).await?;
    let (context, verification) = tokio::task::spawn_blocking(move || {
        let findings = findings(&context, id);
        let verification = verify::verify(&context, &findings);
        (context, verification)
    })
    .await
    .map_err(anyhow::Error::from)?;
    let verified = match verification {
        Ok(verified) => verified,
        Err(refusals) => {
            tracing::warn!(%project, ?refusals, "A vocabulary review without a run found nothing it may do");
            return Ok(());
        }
    };
    let mut tx = state.pool.begin().await?;
    let head: Option<Uuid> =
        sqlx::query_scalar("SELECT revision FROM knowledge_file_heads WHERE project_id=$1")
            .bind(project)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    if head.unwrap_or(Uuid::nil()) != graph.revision {
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now() WHERE project_id=$1")
            .bind(project)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    let writer = Writer {
        run: None,
        operation: &format!("vocabulary-review:{id}"),
        note: "Changed by the daily vocabulary review.",
    };
    let applied = dreaming::apply(
        &mut tx, org, project, &writer, &graph, &context, &verified, head,
    )
    .await?;
    dreaming::mark_reviewed(&mut tx, project, &verified.reviewed, &applied).await?;
    tx.commit().await?;
    tracing::info!(%project, reviewed = verified.reviewed.len(), changes = applied.len(), "Vocabulary reviewed without a run");
    Ok(())
}

/// What a review without new text changes. A term with a code link left is never retired here:
/// its links go first, once two scans missed them. A term people made is never retired.
fn findings(context: &RunContext, id: Uuid) -> Proposal {
    let mut operations = Vec::new();
    for term in context.review.iter().filter_map(|t| context.terms.get(t)) {
        let unused = context.quiet.contains(&term.id) || context.withdrawn.contains(&term.id);
        let mut found: Vec<Operation> =
            if unused && term.spec.represents.is_empty() && term.spec.origin != Origin::Human {
                vec![Operation::RetireTerm {
                    target: term.id,
                    expected_sha: term.sha.clone(),
                    reason: "Unused".into(),
                }]
            } else {
                let missing = context.dangling_twice.get(&term.id).into_iter().flatten();
                missing
                    .take(MAX_OPERATIONS - 1)
                    .map(|anchor| Operation::DropAnchor {
                        target: term.id,
                        expected_sha: term.sha.clone(),
                        anchor: anchor.clone(),
                    })
                    .collect()
            };
        found.push(Operation::Reviewed { term: term.id });
        // What does not fit stays the least recently reviewed, so the next review starts there.
        if operations.len() + found.len() > MAX_OPERATIONS {
            break;
        }
        operations.append(&mut found);
    }
    Proposal {
        run_id: id,
        operations,
        no_change: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{knowledge_files::okf::TermSpec, vocabulary::verify::Current};

    fn term(preferred: &str, origin: Origin, represents: &[&str]) -> Current {
        Current {
            id: Uuid::new_v4(),
            path: format!("vocabulary/{preferred}.md"),
            sha: format!("sha-{preferred}"),
            spec: TermSpec {
                origin,
                preferred: preferred.into(),
                aliases: Vec::new(),
                avoid: Vec::new(),
                definition: format!("The {preferred}."),
                identity: None,
                states: Vec::new(),
                represents: represents.iter().map(|a| (*a).to_owned()).collect(),
                relations: Vec::new(),
                instruction: None,
            },
            sources: Vec::new(),
        }
    }

    fn reviewing(terms: &[&Current]) -> RunContext {
        RunContext {
            terms: terms.iter().map(|t| (t.id, (*t).clone())).collect(),
            review: terms.iter().map(|t| t.id).collect(),
            ..RunContext::default()
        }
    }

    #[test]
    fn a_review_without_text_changes_only_what_studio_can_prove() {
        let unused = term("Unused", Origin::Learned, &[]);
        let withdrawn = term("Withdrawn", Origin::Learned, &[]);
        let made = term("Made", Origin::Human, &[]);
        let linked = term("Linked", Origin::Learned, &["table:gone", "table:kept"]);
        let used = term("Used", Origin::Learned, &[]);
        let mut context = reviewing(&[&unused, &withdrawn, &made, &linked, &used]);
        context.quiet = [unused.id, made.id, linked.id].into();
        context.withdrawn = [withdrawn.id].into();
        context.dangling_twice = [(linked.id, ["table:gone".to_owned()].into())].into();

        let verified = verify::verify(&context, &findings(&context, Uuid::new_v4())).unwrap();

        assert!(verified.dropped.is_empty(), "{:?}", verified.dropped);
        assert_eq!(verified.reviewed.len(), 5);
        let changed = |id: Uuid| verified.outcomes.iter().find(|o| o.id == id);
        assert!(changed(unused.id).unwrap().retired);
        assert_eq!(changed(unused.id).unwrap().summary["why"], "unused_90_days");
        assert_eq!(changed(withdrawn.id).unwrap().summary["why"], "withdrawn");
        assert!(changed(made.id).is_none(), "people's terms stay");
        assert!(changed(used.id).is_none());
        let kept = changed(linked.id).unwrap();
        assert!(!kept.retired, "a term with a code link left stays");
        assert_eq!(kept.spec.represents, ["table:kept"]);
    }

    #[test]
    fn a_review_without_text_stays_within_one_batch() {
        let anchors: Vec<String> = (0..12).map(|n| format!("table:gone_{n}")).collect();
        let written: Vec<&str> = anchors.iter().map(String::as_str).collect();
        let (one, two) = (
            term("One", Origin::Learned, &written),
            term("Two", Origin::Learned, &written),
        );
        let mut context = reviewing(&[&one, &two]);
        for id in [one.id, two.id] {
            context
                .dangling_twice
                .insert(id, anchors.iter().cloned().collect());
        }
        let verified = verify::verify(&context, &findings(&context, Uuid::new_v4())).unwrap();
        assert_eq!(
            verified.reviewed.len(),
            1,
            "the other waits for the next one"
        );
        assert_eq!(verified.outcomes.len(), 1);
        assert!(verified.outcomes[0].spec.represents.is_empty());
        assert!(verified.dropped.is_empty());
    }
}
