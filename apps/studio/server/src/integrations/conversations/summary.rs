//! What a Chief conversation shows in Studio's search and over MCP (`read discovery`): its title
//! and what it produced. Both are written as Studio copies the conversation's events
//! (`transcripts::store`), so a list never reads a transcript. Conversations copied before this
//! existed are summarized by [`backfill_one`], one per idle sync tick.

use crate::error::AppResult;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::HashMap;
use uuid::Uuid;

/// A title's longest first sentence, in characters, before it is cut at a word boundary.
const SENTENCE_LIMIT: usize = 80;
/// The column's own limit (migration 0198).
const TITLE_LIMIT: usize = 200;
/// Events read to title a conversation: its first turn is near the start.
const TITLE_EVENTS: i64 = 400;

/// Something a conversation produced, from its tool results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Output {
    Thread(Uuid),
    Document { id: Uuid, title: String },
}

/// A conversation's title and which rule gave it (`title_source`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Title {
    pub text: String,
    pub source: &'static str,
}

/// The first sentence of `text` on one line, cut at a word boundary after 80 characters.
pub(crate) fn first_sentence(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = line
        .char_indices()
        .find(|(i, c)| matches!(c, '.' | '?' | '!') && line[i + c.len_utf8()..].starts_with(' '))
        .map_or(line.len(), |(i, c)| i + c.len_utf8());
    let sentence = &line[..end];
    if sentence.chars().count() <= SENTENCE_LIMIT {
        return sentence.to_owned();
    }
    let cut: String = sentence.chars().take(SENTENCE_LIMIT).collect();
    let word = cut
        .rfind(' ')
        .filter(|i| *i >= SENTENCE_LIMIT / 2)
        .unwrap_or(cut.len());
    format!("{}…", cut[..word].trim_end())
}

/// A readable title from a published document's path: `notes/release-checklist.md` reads
/// "Release checklist".
pub(crate) fn document_title(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let words = name
        .strip_suffix(".md")
        .unwrap_or(name)
        .replace(['-', '_'], " ");
    let mut chars = words.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Document".to_owned(),
    }
}

fn clip(text: String) -> String {
    if text.chars().count() <= TITLE_LIMIT {
        return text;
    }
    let cut: String = text.chars().take(TITLE_LIMIT - 1).collect();
    format!("{cut}…")
}

/// The threads opened and documents published in `events`, in order, once each.
pub(crate) fn outputs(events: &[Value]) -> Vec<Output> {
    let mut found: Vec<Output> = Vec::new();
    for event in events.iter().filter(|e| e["type"] == "action.result") {
        let result = &event["data"]["result"];
        let output = &result["output"];
        if result["toolName"] == "create_thread" {
            if let Some(id) = output["threadId"]
                .as_str()
                .and_then(|v| Uuid::parse_str(v).ok())
            {
                let thread = Output::Thread(id);
                if !found.contains(&thread) {
                    found.push(thread);
                }
            }
        } else if result["toolName"] == "knowledge_files" {
            for changed in output["publication"]["changed"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let Some(id) = changed["id"].as_str().and_then(|v| Uuid::parse_str(v).ok()) else {
                    continue;
                };
                if !found
                    .iter()
                    .any(|o| matches!(o, Output::Document { id: known, .. } if *known == id))
                {
                    let path = changed["path"].as_str().unwrap_or_default();
                    found.push(Output::Document {
                        id,
                        title: document_title(path),
                    });
                }
            }
        }
    }
    found
}

/// The conversation's title, once its first turn has settled (the turn completed or Chief asked
/// a question): the thread the turn opened, else the document it published, else, when an agent
/// started the conversation, the question Chief asked it, else the first message's first
/// sentence. `None` while the first turn is still running.
pub(crate) fn title(
    events: &[Value],
    started_by: &str,
    thread_title: &dyn Fn(Uuid) -> Option<String>,
) -> Option<Title> {
    let first = events
        .iter()
        .position(|e| e["type"] == "message.received" && e["data"]["kind"].is_null())?;
    let settled = first
        + events[first..]
            .iter()
            .position(|e| e["type"] == "turn.completed" || e["type"] == "input.requested")?;
    let turn = &events[first..=settled];
    let found = outputs(turn);
    if let Some(id) = found.iter().find_map(|o| match o {
        Output::Thread(id) => Some(*id),
        Output::Document { .. } => None,
    }) {
        let name = thread_title(id).unwrap_or_else(|| "a new thread".to_owned());
        return Some(Title {
            text: clip(format!("Opened thread: {name}")),
            source: "thread",
        });
    }
    if let Some(name) = found.iter().find_map(|o| match o {
        Output::Document { title, .. } => Some(title.clone()),
        Output::Thread(_) => None,
    }) {
        return Some(Title {
            text: clip(format!("Published: {name}")),
            source: "document",
        });
    }
    let question = turn
        .iter()
        .filter(|e| e["type"] == "input.requested")
        .flat_map(|e| {
            e["data"]["requests"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .find(|r| r["kind"] == "question")
        .and_then(|r| r["prompt"].as_str().map(first_sentence))
        .filter(|q| !q.is_empty());
    if let (Some(question), false) = (question, started_by == "studio") {
        return Some(Title {
            text: clip(format!("Asked you: {question}")),
            source: "question",
        });
    }
    let message = first_sentence(
        events[first]["data"]["message"]
            .as_str()
            .unwrap_or_default(),
    );
    Some(Title {
        text: clip(if message.is_empty() {
            "Shared files with Chief".to_owned()
        } else {
            message
        }),
        source: "message",
    })
}

async fn thread_titles(conn: &mut PgConnection, ids: &[Uuid]) -> AppResult<HashMap<Uuid, String>> {
    let rows = sqlx::query("SELECT id,title FROM workspace_threads WHERE id=ANY($1)")
        .bind(ids)
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| Some((r.get("id"), r.get::<Option<String>, _>("title")?)))
        .filter(|(_, title): &(Uuid, String)| !title.trim().is_empty())
        .collect())
}

/// Records what newly copied `events` produced and, while the conversation has no title, titles
/// it from its stored events. Runs in the copy's transaction.
pub(crate) async fn record(
    conn: &mut PgConnection,
    conversation: Uuid,
    events: &[Value],
) -> AppResult<()> {
    let found = outputs(events);
    let threads: Vec<Uuid> = found
        .iter()
        .filter_map(|o| match o {
            Output::Thread(id) => Some(*id),
            Output::Document { .. } => None,
        })
        .collect();
    let names = thread_titles(conn, &threads).await?;
    for output in &found {
        let (kind, id, title) = match output {
            Output::Thread(id) => (
                "thread",
                *id,
                names
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| "Thread".to_owned()),
            ),
            Output::Document { id, title } => ("document", *id, title.clone()),
        };
        sqlx::query("INSERT INTO agent_conversation_outputs(conversation_id,kind,target_id,title) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
            .bind(conversation)
            .bind(kind)
            .bind(id)
            .bind(clip(title))
            .execute(&mut *conn)
            .await?;
    }
    let row = sqlx::query("SELECT title,started_by FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(row) = row else { return Ok(()) };
    if row.get::<Option<String>, _>("title").is_some() {
        return Ok(());
    }
    let started_by: String = row.get("started_by");
    let stored: Vec<Value> = sqlx::query_scalar("SELECT event FROM conversation_events WHERE conversation_id=$1 ORDER BY generation,harness_index LIMIT $2")
        .bind(conversation)
        .bind(TITLE_EVENTS)
        .fetch_all(&mut *conn)
        .await?;
    let opened: Vec<Uuid> = outputs(&stored)
        .into_iter()
        .filter_map(|o| match o {
            Output::Thread(id) => Some(id),
            Output::Document { .. } => None,
        })
        .collect();
    let names = thread_titles(conn, &opened).await?;
    if let Some(title) = title(&stored, &started_by, &|id| names.get(&id).cloned()) {
        sqlx::query(
            "UPDATE agent_conversations SET title=$2,title_source=$3 WHERE id=$1 AND title IS NULL",
        )
        .bind(conversation)
        .bind(title.text)
        .bind(title.source)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Summarizes one conversation copied before summaries existed: untitled, with a settled first
/// turn in its stored events. Returns whether there was one.
pub(crate) async fn backfill_one(pool: &PgPool) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let due: Option<Uuid> = sqlx::query_scalar("SELECT c.id FROM agent_conversations c WHERE c.title IS NULL AND EXISTS(SELECT 1 FROM conversation_events e WHERE e.conversation_id=c.id AND e.event->>'type' IN ('turn.completed','input.requested')) ORDER BY c.created_at DESC LIMIT 1 FOR UPDATE SKIP LOCKED")
        .fetch_optional(&mut *tx)
        .await?;
    let Some(conversation) = due else {
        return Ok(false);
    };
    let stored: Vec<Value> = sqlx::query_scalar("SELECT event FROM conversation_events WHERE conversation_id=$1 ORDER BY generation,harness_index")
        .bind(conversation)
        .fetch_all(&mut *tx)
        .await?;
    record(&mut tx, conversation, &stored).await?;
    // A first turn the rules could not title still leaves the queue.
    sqlx::query("UPDATE agent_conversations SET title='Conversation with Chief',title_source='message' WHERE id=$1 AND title IS NULL")
        .bind(conversation)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// Who started a conversation over MCP: the member's own agent connection, named as the
/// member named it. Set once, when the ask creates the conversation.
pub(crate) async fn started_by_agent(
    pool: &PgPool,
    conversation: Uuid,
    connection: Uuid,
) -> AppResult<()> {
    sqlx::query("UPDATE agent_conversations SET started_by='own_agent',started_client=(SELECT left(label,200) FROM agent_connections WHERE id=$2 AND btrim(label)<>'') WHERE id=$1 AND started_client IS NULL")
        .bind(conversation)
        .bind(connection)
        .execute(pool)
        .await?;
    Ok(())
}

/// Which conversations a list returns.
#[derive(Debug, Default)]
pub(crate) struct Filter {
    /// Words that must all appear in the title, the first ask or what it produced.
    pub words: Vec<String>,
    pub started_by: Option<String>,
    /// Only conversations with a question waiting for the member's answer.
    pub waiting: bool,
    pub limit: i64,
}

impl Filter {
    /// `q` as words, each matched literally (`%` and `_` are not patterns).
    pub(crate) fn words(q: Option<&str>) -> Vec<String> {
        q.unwrap_or_default()
            .split_whitespace()
            .take(8)
            .map(|w| {
                w.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            })
            .collect()
    }
}

const STARTED_BY: [&str; 4] = ["studio", "own_agent", "teammate_agent", "automation"];

/// The member's Chief conversations in a project, newest first, as Studio's search and
/// `read discovery` show them. Each item: `invocationId`, `title`, `startedBy`, `client`,
/// `createdAt`, `produced` (threads and documents, with links), `waiting` (questions for the
/// member), `endedQuestions`, `state` (`waiting`, `ended` or `active`) and, for an ask made over
/// MCP, `readWith`.
pub(crate) async fn list(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    filter: &Filter,
    origin: &str,
) -> AppResult<Vec<Value>> {
    if filter
        .started_by
        .as_deref()
        .is_some_and(|s| !STARTED_BY.contains(&s))
    {
        return Err(crate::error::AppError::Invalid(
            "startedBy is one of studio, own_agent, teammate_agent or automation.".into(),
        ));
    }
    let open = super::questions::open();
    let ended = super::questions::ENDED;
    let dismissed = super::questions::DISMISSED;
    let sql = format!(
        "WITH base AS (
           SELECT c.id,c.created_at,c.title,c.started_by,c.started_client,c.creation_operation,
             (SELECT left(b.request->>'text',300) FROM backend_operations b WHERE b.resource_id=c.id AND b.org_id=c.org_id AND b.action='agent_message' AND b.actor_id=c.creator_id ORDER BY b.updated_at,b.operation_id LIMIT 1) AS first_ask,
             coalesce((SELECT jsonb_agg(jsonb_build_object('kind',o.kind,'id',o.target_id,'title',o.title) ORDER BY o.created_at,o.target_id) FROM agent_conversation_outputs o WHERE o.conversation_id=c.id),'[]'::jsonb) AS produced,
             (SELECT count(DISTINCT i.input_request_id) FROM intelligence_native_inputs i WHERE i.conversation_id=c.id AND i.respondent_id=$2 AND i.state='pending' AND i.reply_operation_id IS NULL AND i.native_request->>'kind'='question' AND {open}) AS waiting,
             (SELECT count(DISTINCT i.input_request_id) FROM intelligence_native_inputs i WHERE i.conversation_id=c.id AND i.respondent_id=$2 AND i.reply_operation_id IS NULL AND i.native_request->>'kind'='question' AND {ended} AND NOT {dismissed}) AS ended_questions,
             (SELECT s.state FROM conversation_sessions s WHERE s.conversation_id=c.id ORDER BY s.generation DESC LIMIT 1) AS session
           FROM agent_conversations c
           WHERE c.org_id=$1 AND c.creator_id=$2 AND c.project_id=$3 AND c.thread_id IS NULL AND NOT c.isolated
             AND ($4::text IS NULL OR c.started_by=$4)
             AND authz_permission_valid(c.org_id,$2,c.id,'read',false,ARRAY[]::uuid[])
         )
         SELECT * FROM base
         WHERE NOT EXISTS(SELECT 1 FROM unnest($5::text[]) w WHERE NOT (coalesce(title,'')||' '||coalesce(first_ask,'')||' '||produced::text) ILIKE '%'||w||'%')
           AND (NOT $6 OR waiting>0)
         ORDER BY created_at DESC,id LIMIT $7"
    );
    let rows = sqlx::query(&sql)
        .bind(org)
        .bind(actor)
        .bind(project)
        .bind(filter.started_by.as_deref())
        .bind(&filter.words)
        .bind(filter.waiting)
        .bind(filter.limit.clamp(1, 100))
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let id: Uuid = row.get("id");
            let waiting: i64 = row.get("waiting");
            let ended: i64 = row.get("ended_questions");
            let session: Option<String> = row.get("session");
            let title = row
                .get::<Option<String>, _>("title")
                .or_else(|| {
                    row.get::<Option<String>, _>("first_ask")
                        .map(|t| first_sentence(&t))
                        .filter(|t| !t.is_empty())
                })
                .unwrap_or_else(|| "Conversation with Chief".to_owned());
            let produced: Vec<Value> = row
                .get::<Value, _>("produced")
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|mut o| {
                    let target = o["id"].as_str().unwrap_or_default().to_owned();
                    o["studioUrl"] = json!(if o["kind"] == "thread" {
                        crate::system_mcp::links::thread(origin, &target)
                    } else {
                        crate::system_mcp::links::document(origin, project, &target)
                    });
                    o
                })
                .collect();
            let state = if waiting > 0 {
                "waiting"
            } else if ended > 0 || session.as_deref() == Some("ended") {
                "ended"
            } else {
                "active"
            };
            let mut item = json!({
                "invocationId": id,
                "title": title,
                "startedBy": row.get::<String, _>("started_by"),
                "client": row.get::<Option<String>, _>("started_client"),
                "createdAt": row.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                "firstAsk": row.get::<Option<String>, _>("first_ask"),
                "produced": produced,
                "waiting": waiting,
                "endedQuestions": ended,
                "state": state,
            });
            if row
                .get::<String, _>("creation_operation")
                .starts_with("mcp-invocation-")
            {
                item["readWith"] =
                    json!({"tool":"read","arguments":{"path":format!("discovery/{id}")}});
            }
            item
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn received(text: &str) -> Value {
        json!({"type":"message.received","data":{"message":text}})
    }
    fn completed() -> Value {
        json!({"type":"turn.completed","data":{}})
    }
    fn opened(id: Uuid) -> Value {
        json!({"type":"action.result","data":{"result":{"toolName":"create_thread","output":{"threadId":id}}}})
    }
    fn published(id: Uuid, path: &str) -> Value {
        json!({"type":"action.result","data":{"result":{"toolName":"knowledge_files","output":{"publication":{"changed":[{"id":id,"path":path}]}}}}})
    }
    fn asked(prompt: &str) -> Value {
        json!({"type":"input.requested","data":{"requests":[{"kind":"question","prompt":prompt}]}})
    }
    const NO_THREADS: &dyn Fn(Uuid) -> Option<String> = &|_| None;

    #[test]
    fn a_first_sentence_is_cut_on_a_word_boundary() {
        assert_eq!(
            first_sentence("Catch me up.  Then plan the week."),
            "Catch me up."
        );
        assert_eq!(
            first_sentence("What is version 2.1 about?"),
            "What is version 2.1 about?"
        );
        let long = "word ".repeat(40);
        let cut = first_sentence(&long);
        assert!(
            cut.ends_with('…') && cut.chars().count() <= SENTENCE_LIMIT + 1,
            "{cut}"
        );
    }

    #[test]
    fn a_document_path_reads_as_a_title() {
        assert_eq!(
            document_title("notes/release-checklist-for-the-web-app.md"),
            "Release checklist for the web app"
        );
        assert_eq!(document_title(""), "Document");
    }

    #[test]
    fn no_title_until_the_first_turn_settles() {
        assert_eq!(title(&[received("Hello")], "studio", NO_THREADS), None);
        assert_eq!(title(&[], "studio", NO_THREADS), None);
    }

    #[test]
    fn a_thread_the_first_turn_opened_names_the_conversation() {
        let id = Uuid::new_v4();
        let events = [
            received("Open a record thread please."),
            opened(id),
            completed(),
        ];
        let got = title(&events, "own_agent", &|t| {
            (t == id).then(|| "A quieter thread timeline".to_owned())
        });
        assert_eq!(
            got,
            Some(Title {
                text: "Opened thread: A quieter thread timeline".into(),
                source: "thread"
            })
        );
    }

    #[test]
    fn a_published_document_names_it_when_no_thread_was_opened() {
        let events = [
            received("Publish a checklist."),
            published(Uuid::new_v4(), "notes/release-checklist.md"),
            completed(),
        ];
        assert_eq!(
            title(&events, "own_agent", NO_THREADS).unwrap().text,
            "Published: Release checklist"
        );
    }

    #[test]
    fn an_agents_ask_that_only_asked_you_is_named_by_the_question() {
        let events = [
            received("Ask me with your question tool which name I prefer."),
            asked("Which name do you prefer for the Signals page?"),
        ];
        assert_eq!(
            title(&events, "own_agent", NO_THREADS).unwrap(),
            Title {
                text: "Asked you: Which name do you prefer for the Signals page?".into(),
                source: "question"
            }
        );
        // A person's own ask keeps their words.
        assert_eq!(
            title(&events, "studio", NO_THREADS).unwrap().source,
            "message"
        );
    }

    #[test]
    fn otherwise_the_first_message_names_it() {
        let events = [
            received("What changed today? And what blocks the release?"),
            completed(),
        ];
        assert_eq!(
            title(&events, "studio", NO_THREADS).unwrap().text,
            "What changed today?"
        );
    }

    #[test]
    fn outputs_list_each_thread_and_document_once() {
        let thread = Uuid::new_v4();
        let doc = Uuid::new_v4();
        let events = [
            opened(thread),
            opened(thread),
            published(doc, "a/b-c.md"),
            published(doc, "a/b-c.md"),
        ];
        assert_eq!(
            outputs(&events),
            vec![
                Output::Thread(thread),
                Output::Document {
                    id: doc,
                    title: "B c".into()
                }
            ]
        );
    }
}
