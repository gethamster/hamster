//! Topic proposals for lessons published before every lesson carried its topic (decision
//! 73f6eecd, rule 5). `create knowledge/lesson-topics` proposes a topic for each effective
//! lesson without `applies_to`: a pending version of the lesson with the keys added, put on the
//! lesson's own thread when it has one, for a person to accept or reject. Nothing changes a
//! lesson until a person accepts; accepting folds the keys into it (`acceptance`), and it stays
//! reference text. Running it again proposes only for lessons still without a topic and with no
//! proposal decided or waiting.
use super::graph::Graph;
use super::okf::{self, Status};
use super::selection::lesson_effective;
use super::topics::{self, Topic};
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Propose {
    operation_id: String,
}

/// One lesson's proposal before it is published.
struct Planned {
    lesson: Uuid,
    title: String,
    thread: Option<Uuid>,
    topic: Topic,
    file: File,
}

/// The lesson's thread, if it was put on one.
async fn thread_of(state: &AppState, lesson: Uuid) -> AppResult<Option<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT thread_id FROM workspace_artifacts WHERE document_id=$1")
            .bind(lesson)
            .fetch_optional(&state.pool)
            .await?,
    )
}

/// Why a lesson without a topic gets no new proposal, if it doesn't: a proposal for it is
/// waiting, or a person already decided one.
fn decided_or_waiting(graph: &Graph, lesson: Uuid) -> Option<&'static str> {
    let statuses: Vec<Option<Status>> = graph
        .incoming(lesson)
        .filter(|e| e.rel == okf::REVISES)
        .map(|e| graph.status(e.from))
        .collect();
    if statuses.contains(&Some(Status::Proposed)) {
        Some("A topic proposal for it is waiting for a person.")
    } else if statuses.contains(&Some(Status::Rejected)) {
        Some("A person rejected its topic proposal.")
    } else {
        None
    }
}

/// The lessons that lack a topic, as (id, path, content), oldest path first.
fn without_topic(graph: &Graph) -> Vec<(Uuid, String, String)> {
    let mut found: Vec<(Uuid, String, String)> = graph
        .nodes
        .values()
        .filter(|n| topics::lacks_topic(&n.path, &n.content))
        .filter(|n| n.concept.as_ref().is_some_and(|c| c.status.is_none()))
        .filter(|n| lesson_effective(graph, n.id))
        .map(|n| (n.id, n.path.clone(), n.content.clone()))
        .collect();
    found.sort_by(|a, b| a.1.cmp(&b.1));
    found
}

/// The pending version of `content` with `topic`'s keys, keyed per lesson so a rerun after a
/// failure proposes the same document.
fn pending(
    project: Uuid,
    lesson: Uuid,
    path: &str,
    content: &str,
    topic: &Topic,
) -> AppResult<File> {
    let with = topics::with_keys(content, &topic.keys)?;
    let (mut meta, body) = okf::split(&with).map_err(invalid)?;
    super::amend::noted(content, &mut meta, Some(&topic.reason()));
    super::amend::pending_version(
        project,
        &format!("lesson-topic:{lesson}"),
        lesson,
        path,
        meta,
        &body,
    )
}

pub(super) async fn propose(
    state: &AppState,
    grant: &Authority<'_>,
    input: Propose,
    storage: &Storage,
) -> AppResult<Value> {
    authorize(state, grant, "edit").await?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let Some(head) = head(state, grant.project_id).await? else {
        return Ok(
            json!({"proposed": [], "skipped": [], "detail": "This project has no published knowledge yet."}),
        );
    };
    let base = load_unchecked(state, grant.project_id, Some(head), storage)
        .await?
        .files;
    let graph = Graph::build(
        head,
        base.iter()
            .map(|(id, path, content, _)| (*id, path.clone(), content.clone()))
            .collect(),
    );
    let mut planned: Vec<Planned> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    for (lesson, path, content) in without_topic(&graph) {
        let title = okf::parse(&content).map(|c| c.title).unwrap_or_default();
        if let Some(why) = decided_or_waiting(&graph, lesson) {
            skipped.push(json!({"lesson": lesson, "title": title, "why": why}));
            continue;
        }
        let words = topics::lesson_text(&content);
        let thread = thread_of(state, lesson).await?;
        let from_thread = match thread {
            Some(thread) => {
                let scope = topics::thread_scope(state, &graph, thread).await?;
                topics::of_thread(&graph, &scope.seeds, &scope.text, &words)
            }
            None => None,
        };
        let Some(topic) = from_thread.or_else(|| topics::of_lesson(&graph, lesson, &words)) else {
            skipped.push(json!({"lesson": lesson, "title": title, "why": "Nothing gives it a topic: no thread scope, linked document or team term. A person adds applies_to by hand."}));
            continue;
        };
        let file = pending(grant.project_id, lesson, &path, &content, &topic)?;
        planned.push(Planned {
            lesson,
            title,
            thread,
            topic,
            file,
        });
    }
    if planned.is_empty() {
        return Ok(json!({"revision": head, "proposed": [], "skipped": skipped}));
    }
    let publication = Publish {
        operation_id: input.operation_id,
        expected_revision: Some(head),
        files: None,
        changed: Some(planned.iter().map(|p| p.file.clone()).collect()),
        removed: None,
        topic_optional: false,
    };
    let published = publish(state, grant, publication, storage).await?;
    let mut proposed = Vec::with_capacity(planned.len());
    for plan in planned {
        // On the lesson's thread, where its followers decide it; one that can't go there still
        // waits in outstanding decisions.
        let on_thread = match plan.thread {
            Some(thread) => super::thread::attach(state, grant, thread, plan.file.id)
                .await
                .inspect_err(|error| tracing::info!(%thread, %error, "A lesson's topic proposal stays off its thread"))
                .is_ok(),
            None => false,
        };
        proposed.push(json!({
            "lesson": plan.lesson,
            "title": plan.title,
            "proposal": plan.file.id,
            "appliesTo": plan.topic.keys,
            "from": plan.topic.from,
            "thread": plan.thread.filter(|_| on_thread),
        }));
    }
    Ok(json!({
        "revision": published["revision"],
        "proposed": proposed,
        "skipped": skipped,
        "detail": "Each proposal waits for a person: accepting adds the topic to the lesson, rejecting leaves it as it is.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lesson_gets_a_pending_version_with_its_topic_and_a_note() {
        let (project, lesson) = (Uuid::new_v4(), Uuid::new_v4());
        let content = "---\ntype: lesson\ntitle: 'Slack cards show twice — dedupe'\nsupabuild:\n  rationale: Learned on a thread.\n---\nBody.\n";
        let topic = Topic {
            keys: vec!["slack".into()],
            from: "terms",
        };
        let file = pending(project, lesson, "lessons/slack.md", content, &topic).unwrap();
        let concept = okf::parse(&file.content).unwrap();
        assert_eq!(concept.applies_to, vec!["slack".to_owned()]);
        assert_eq!(concept.status, Some(Status::Proposed));
        assert!(file.path.starts_with("lessons/slack-pending-"));
        assert!(file.content.contains(&format!("revises: {lesson}")));
        assert!(file.content.contains("Adds the topic slack"));
        assert_eq!(
            file.id,
            pending(project, lesson, "lessons/slack.md", content, &topic)
                .unwrap()
                .id,
            "a rerun proposes the same document"
        );
        // The pending version is a proposal, so it is not served beside the lesson, and the
        // lesson with a waiting proposal is not proposed for again.
        let g = Graph::build(
            Uuid::nil(),
            vec![
                (lesson, "lessons/slack.md".into(), content.into()),
                (file.id, file.path.clone(), file.content.clone()),
            ],
        );
        assert!(!lesson_effective(&g, file.id));
        assert!(lesson_effective(&g, lesson));
        assert!(decided_or_waiting(&g, lesson).is_some());
        assert_eq!(without_topic(&g).len(), 1);
    }
}
