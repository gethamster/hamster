//! Every lesson carries its topic (decision 73f6eecd): its `applies_to` keys, which let a
//! lesson reach later work by what it is about instead of by chance words.
//!
//! - A lesson published on a thread without keys takes the thread's topic (`of_thread`):
//!   the keys of the scope its delivery was bound to and of the scope and decision documents
//!   on it, or, since scopes rarely carry keys, the team's accepted terms that both the
//!   thread's scope text and the lesson name.
//! - A lesson with no keys and nothing to take them from is refused (`guard`), with a
//!   recovery that asks for them. A delivery sandbox, which cannot name keys yet, is not.
//! - Existing lessons without keys get topic proposals a person accepts (`lesson_topics.rs`).
use super::graph::Graph;
use super::okf::{self, Status};
use super::selection;
use super::*;
use serde_yaml::Value as Yaml;
use std::collections::BTreeSet;

/// Most keys an inferred topic carries.
pub(super) const MAX_KEYS: usize = 6;

/// An inferred topic and where it came from: `scope` (the keys of the thread's scope and
/// decisions), `terms` (team terms the lesson names) or `links` (keys of documents it links).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Topic {
    pub keys: Vec<String>,
    pub from: &'static str,
}

impl Topic {
    pub(super) fn receipt(&self) -> Value {
        json!({"appliesTo": self.keys, "from": self.from})
    }

    /// Why these keys, in a sentence for a person deciding the proposal.
    pub(super) fn reason(&self) -> String {
        let from = match self.from {
            "scope" => "the scope and decisions of the thread it was learned on",
            "terms" => "the team's terms that both its thread and the lesson name",
            "links" => "the documents it links to",
            _ => "the team's terms the lesson names",
        };
        format!(
            "Adds the topic {} from {from}, so the lesson reaches work by topic.",
            self.keys.join(", ")
        )
    }
}

/// Whether `content` at `path` is a lesson without `applies_to`.
pub(super) fn lacks_topic(path: &str, content: &str) -> bool {
    okf::parse(content).is_ok_and(|c| {
        okf::is_lesson(&okf::effective_kind(path, &c.kind))
            && c.applies_to.iter().all(|key| key.trim().is_empty())
    })
}

/// `keys` without blanks or repeats (case-insensitive), in order, at most [`MAX_KEYS`].
fn distinct(keys: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    keys.into_iter()
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty() && seen.insert(selection::normalize(key)))
        .take(MAX_KEYS)
        .collect()
}

fn keys_of(graph: &Graph, ids: &[Uuid]) -> Vec<String> {
    distinct(ids.iter().flat_map(|id| {
        graph
            .nodes
            .get(id)
            .and_then(|n| n.concept.as_ref())
            .map(|c| c.applies_to.clone())
            .unwrap_or_default()
    }))
}

/// The accepted terms `text` names, by their preferred names, as `(term, name)`.
fn terms(graph: &Graph, text: &str) -> Vec<(Uuid, String)> {
    let vocabulary = graph.vocabulary();
    selection::named_terms(graph, text)
        .into_iter()
        .filter_map(|(id, _, _)| {
            let entry = vocabulary.entries.get(&id)?;
            Some((id, entry.spec.preferred.clone()))
        })
        .collect()
}

/// A lesson's own words, for naming terms.
pub(super) fn lesson_text(content: &str) -> String {
    okf::parse(content)
        .map(|c| format!("{}\n{}", c.title, c.body))
        .unwrap_or_default()
}

/// The topic a thread gives a lesson: the keys of `seeds` (the thread's scope and decisions),
/// else the accepted terms that both `thread_text` (title, brief, scope text) and `lesson`
/// name. `None` when neither gives one.
pub(super) fn of_thread(
    graph: &Graph,
    seeds: &[Uuid],
    thread_text: &str,
    lesson: &str,
) -> Option<Topic> {
    let keys = keys_of(graph, seeds);
    if !keys.is_empty() {
        return Some(Topic {
            keys,
            from: "scope",
        });
    }
    let named: BTreeSet<Uuid> = terms(graph, lesson).into_iter().map(|t| t.0).collect();
    let keys = distinct(
        terms(graph, thread_text)
            .into_iter()
            .filter(|(id, _)| named.contains(id))
            .map(|t| t.1),
    );
    (!keys.is_empty()).then_some(Topic {
        keys,
        from: "terms",
    })
}

/// The topic a lesson with no thread topic gets for a proposal: the keys of the documents it
/// links to, else the accepted terms it names.
pub(super) fn of_lesson(graph: &Graph, id: Uuid, lesson: &str) -> Option<Topic> {
    let linked: Vec<Uuid> = graph
        .outgoing(id)
        .filter(|e| e.rel != okf::REVISES)
        .map(|e| e.to)
        .collect();
    let keys = keys_of(graph, &linked);
    if !keys.is_empty() {
        return Some(Topic {
            keys,
            from: "links",
        });
    }
    let keys = distinct(terms(graph, lesson).into_iter().map(|t| t.1));
    (!keys.is_empty()).then_some(Topic {
        keys,
        from: "named",
    })
}

/// What a thread offers a lesson's topic: its seeds (the bound scope, then the scope and
/// decision documents on it) and its scope text (title, brief and the bound scope's text).
pub(super) struct ThreadScope {
    pub seeds: Vec<Uuid>,
    pub text: String,
}

pub(super) async fn thread_scope(
    state: &AppState,
    graph: &Graph,
    thread: Uuid,
) -> AppResult<ThreadScope> {
    let row = sqlx::query("SELECT t.title,t.brief,w.scope_binding FROM workspace_threads t LEFT JOIN team_work w ON w.thread_id=t.id WHERE t.id=$1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    let title: String = row.get("title");
    let brief: String = row.get("brief");
    let binding: Option<Value> = row.get("scope_binding");
    let scope = binding
        .as_ref()
        .and_then(|b| b["scope"]["fileId"].as_str())
        .and_then(|id| id.parse::<Uuid>().ok());
    let on_thread: Vec<Uuid> = sqlx::query_scalar(
        "SELECT document_id FROM workspace_artifacts WHERE thread_id=$1 ORDER BY created_at,document_id",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    let guiding = |id: &Uuid| {
        graph
            .nodes
            .get(id)
            .and_then(|n| n.concept.as_ref())
            .is_some_and(|c| {
                okf::is_scope(&c.kind)
                    || (c.kind.eq_ignore_ascii_case("decision")
                        && matches!(c.status, Some(Status::Proposed | Status::Accepted)))
            })
    };
    let mut seeds: Vec<Uuid> = scope
        .into_iter()
        .filter(|id| graph.nodes.contains_key(id))
        .collect();
    for id in on_thread.into_iter().filter(guiding) {
        if !seeds.contains(&id) {
            seeds.push(id);
        }
    }
    let scope_text = scope
        .and_then(|id| graph.nodes.get(&id))
        .and_then(|n| n.concept.as_ref())
        .map(|c| format!("{}\n{}", c.title, c.body))
        .unwrap_or_default();
    Ok(ThreadScope {
        seeds,
        text: format!("{title}\n{brief}\n{scope_text}"),
    })
}

/// `content` with `keys` as its `supabuild.applies_to`; the body is unchanged.
pub(super) fn with_keys(content: &str, keys: &[String]) -> AppResult<String> {
    let (mut meta, body) = okf::split(content).map_err(invalid)?;
    let mut extension = match meta.remove(okf::EXTENSION) {
        Some(Yaml::Mapping(extension)) => extension,
        _ => serde_yaml::Mapping::new(),
    };
    extension.insert(
        "applies_to".into(),
        Yaml::Sequence(keys.iter().map(|k| Yaml::String(k.clone())).collect()),
    );
    meta.insert(okf::EXTENSION.into(), Yaml::Mapping(extension));
    okf::compose(&meta, &body).map_err(invalid)
}

/// The refusal for a lesson with no topic to take, naming the lesson and the one fix.
pub(super) fn missing(title: &str, on_thread: bool) -> AppError {
    let why = if on_thread {
        "has no applies_to, and its thread gives no topic: no scope or decision on it has keys, and no team term is named by both"
    } else {
        "has no applies_to"
    };
    AppError::ConflictWithRecovery {
        message: format!("Lesson \"{title}\" {why}. A lesson needs a topic so later work on it finds it. Nothing was published."),
        recovery: "Add applies_to under supabuild with the scope or component keys the lesson is about (search knowledge/context with the lesson's subject lists the keys in use), then publish again with the same key.".into(),
    }
}

/// Refuses a publication that adds a lesson without `applies_to` (rule 3).
pub(super) fn guard(base: &[(Uuid, String, String, ObjectRef)], files: &[File]) -> AppResult<()> {
    refuse_new(&base.iter().map(|b| b.0).collect(), files)
}

fn refuse_new(before: &BTreeSet<Uuid>, files: &[File]) -> AppResult<()> {
    match files
        .iter()
        .filter(|f| !before.contains(&f.id))
        .find(|f| lacks_topic(&f.path, &f.content))
    {
        Some(file) => Err(missing(
            &okf::parse(&file.content)
                .map(|c| c.title)
                .unwrap_or_default(),
            false,
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(files: &[(Uuid, &str, &str)]) -> Graph {
        Graph::build(
            Uuid::nil(),
            files
                .iter()
                .map(|(id, path, content)| (*id, (*path).to_owned(), (*content).to_owned()))
                .collect(),
        )
    }

    fn term(name: &str) -> String {
        format!(
            "---\ntype: term\ntitle: {name}\nsupabuild:\n  status: accepted\n  source: [seed]\n  term:\n    preferred: {name}\n    definition: The {name} of the product.\n---\n{name}.\n"
        )
    }

    const LESSON: &str = "---\ntype: lesson\ntitle: 'Slack cards show twice — dedupe by key'\n---\nSlack posts a card twice when retried.\n";

    #[test]
    fn a_lesson_without_keys_is_found_and_keys_are_written_under_supabuild() {
        assert!(lacks_topic("lessons/a.md", LESSON));
        assert!(lacks_topic(
            "notes/lessons/a.md",
            "---\ntype: note\ntitle: A\n---\nB\n"
        ));
        assert!(!lacks_topic(
            "notes/a.md",
            "---\ntype: note\ntitle: A\n---\nB\n"
        ));
        let filled = with_keys(LESSON, &["slack".into(), "chat".into()]).unwrap();
        assert!(!lacks_topic("lessons/a.md", &filled));
        assert_eq!(
            okf::parse(&filled).unwrap().applies_to,
            vec!["slack".to_owned(), "chat".to_owned()]
        );
        assert!(filled.ends_with("Slack posts a card twice when retried.\n"));
    }

    #[test]
    fn a_thread_gives_its_scope_keys_else_the_terms_both_name() {
        let (scope, decision, slack, chief) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let keyed = "---\ntype: scope\ntitle: Cards\nsupabuild:\n  applies_to: [slack, Chat]\n---\nCards.\n";
        let decided = "---\ntype: decision\ntitle: D\nsupabuild:\n  status: accepted\n  applies_to: [chat, cards]\n---\nD.\n";
        let g = graph(&[
            (scope, "scopes/cards.md", keyed),
            (decision, "decisions/d.md", decided),
            (slack, "vocabulary/slack.md", &term("Slack")),
            (chief, "vocabulary/chief.md", &term("Chief")),
        ]);
        let lesson = lesson_text(LESSON);
        assert_eq!(
            of_thread(&g, &[scope, decision], "", &lesson),
            Some(Topic {
                keys: vec!["slack".into(), "Chat".into(), "cards".into()],
                from: "scope"
            })
        );
        // A scope without keys: the terms the thread and the lesson both name.
        assert_eq!(
            of_thread(&g, &[], "Chief answers Slack cards", &lesson),
            Some(Topic {
                keys: vec!["Slack".into()],
                from: "terms"
            })
        );
        assert_eq!(of_thread(&g, &[], "Chief answers", &lesson), None);
        // A lesson outside threads: what it links to, else the terms it names.
        assert_eq!(
            of_lesson(&g, Uuid::new_v4(), &lesson),
            Some(Topic {
                keys: vec!["Slack".into()],
                from: "named"
            })
        );
    }

    #[test]
    fn a_new_lesson_without_keys_is_refused_with_a_recovery_and_an_old_one_is_not() {
        let old = Uuid::new_v4();
        let file = |id, content: &str| File {
            id,
            path: "lessons/a.md".into(),
            content: content.into(),
        };
        let base = BTreeSet::from([old]);
        assert!(refuse_new(&base, &[file(old, LESSON)]).is_ok());
        let refused = refuse_new(&base, &[file(old, LESSON), file(Uuid::new_v4(), LESSON)]);
        assert!(
            matches!(&refused, Err(AppError::ConflictWithRecovery { recovery, .. }) if recovery.contains("applies_to")),
            "{refused:?}"
        );
        let keyed = with_keys(LESSON, &["slack".into()]).unwrap();
        assert!(refuse_new(&base, &[file(old, LESSON), file(Uuid::new_v4(), &keyed)]).is_ok());
    }
}
