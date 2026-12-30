//! Reads what Home shows, as the member: their decisions and questions, the comments and
//! messages that wait for them, the project's changes, the threads they can read, and what
//! merged. Every list keeps the member's own
//! read rights; nothing here is shared between people.
use super::charts::Kind;
use super::model::{Person, Primary, Row, Snapshot, Teammate, thread_status, thread_step};
use crate::chat::status::Status;
use crate::{
    AppState,
    agent_access::Grant,
    chat::{
        prompts::{headline, summary_open},
        worker,
    },
    error::{AppError, AppResult},
    system_mcp::links,
    thread_conversation::readers,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

/// How far back Building, Shipped and the team strip look.
pub(super) const DAYS: i64 = 14;

fn word(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn uuid(value: &Value) -> Option<Uuid> {
    word(value)?.parse().ok()
}

fn time(value: &Value) -> Option<DateTime<Utc>> {
    word(value)?.parse::<DateTime<Utc>>().ok()
}

/// A merged change, for Shipped and the charts.
#[derive(Clone, Debug)]
pub(super) struct Merge {
    pub(super) thread: Uuid,
    pub(super) title: String,
    pub(super) author: Person,
    pub(super) at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub(super) struct Read {
    pub(super) snapshot: Snapshot,
    pub(super) merges: Vec<Merge>,
}

struct HydratedThreads {
    project: Vec<Value>,
    personal: Vec<Value>,
}

/// Splits unified thread summaries back into project threads (14d cutoff) and personal threads
/// (no 14d cutoff, with `joinedLocally` attached), preserving each list's order and preventing
/// older personal threads from leaking into project-wide views (`building`, `team`).
fn split_threads(
    summaries: Vec<Value>,
    project_ids: &[Uuid],
    personal_rows: &[(Uuid, bool)],
) -> HydratedThreads {
    let by_id: HashMap<Uuid, Value> = summaries
        .into_iter()
        .filter_map(|t| Some((uuid(&t["id"])?, t)))
        .collect();
    let project = project_ids
        .iter()
        .filter_map(|id| by_id.get(id).cloned())
        .collect();
    let personal = personal_rows
        .iter()
        .filter_map(|(id, joined)| {
            let mut thread = by_id.get(id)?.clone();
            thread["joinedLocally"] = json!(*joined);
            Some(thread)
        })
        .collect();
    HydratedThreads { project, personal }
}

/// Readable threads of the project touched in the last [`DAYS`] and the member's own threads
/// (without the [`DAYS`] cutoff), hydrated in one repeatable-read transaction so
/// `summaries_in_tx` and `team_work::status::add_to_summaries` run once on their union.
async fn hydrate_threads(state: &AppState, grant: &Grant) -> AppResult<HydratedThreads> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    let personal_rows: Vec<(Uuid, bool)> = sqlx::query_as(
        "WITH mine AS MATERIALIZED (
            SELECT r.id,r.updated_at, EXISTS(SELECT 1 FROM audit_events e
                WHERE e.org_id=$1 AND e.actor_id=$2 AND e.resource_id=r.id AND e.action='local_session'
                AND e.created_at>now()-make_interval(days=>$4)) AS joined
            FROM resources r JOIN workspace_thread_members m ON m.thread_id=r.id AND m.user_id=$2
            WHERE r.org_id=$1 AND r.project_id=$3
        ) SELECT id,joined FROM mine WHERE id IN (
            SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT id FROM mine),'read') allowed(id)
        ) ORDER BY updated_at DESC,id LIMIT 60",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(grant.project_id)
    .bind(crate::workspace::overlap::ACTIVE_DAYS)
    .fetch_all(&mut *tx)
    .await?;
    let project_ids: Vec<Uuid> = sqlx::query_scalar(
        "WITH recent AS MATERIALIZED (
            SELECT r.id,r.updated_at FROM resources r JOIN workspace_threads t ON t.id=r.id
            WHERE r.org_id=$1 AND r.project_id=$3 AND r.updated_at>now()-make_interval(days=>$4)
        ) SELECT id FROM recent WHERE id IN (
            SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT id FROM recent),'read') allowed(id)
        ) ORDER BY updated_at DESC,id LIMIT 80",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(grant.project_id)
    .bind(DAYS as i32)
    .fetch_all(&mut *tx)
    .await?;
    let mut seen = HashSet::with_capacity(project_ids.len() + personal_rows.len());
    let mut union_ids = Vec::with_capacity(project_ids.len() + personal_rows.len());
    for id in project_ids
        .iter()
        .copied()
        .chain(personal_rows.iter().map(|(id, _)| *id))
    {
        if seen.insert(id) {
            union_ids.push(id);
        }
    }
    let mut summaries =
        crate::workspace::summaries_in_tx(state, &mut tx, grant.actor_id, &union_ids).await?;
    tx.commit().await?;
    crate::team_work::status::add_to_summaries(state, grant.actor_id, &mut summaries).await;
    Ok(split_threads(summaries, &project_ids, &personal_rows))
}

/// Changes merged in the last [`DAYS`] on threads the member can read.
async fn merges(state: &AppState, grant: &Grant) -> AppResult<Vec<Merge>> {
    let rows: Vec<(Uuid, String, Uuid, String, DateTime<Utc>)> = sqlx::query_as(
        "WITH merged AS MATERIALIZED (
            SELECT s.thread_id,s.requested_by,s.updated_at FROM source_submissions s
            WHERE s.project_id=$3 AND s.state='merged' AND s.updated_at>now()-make_interval(days=>$4)
        ) SELECT m.thread_id,t.title,u.id,u.name,m.updated_at FROM merged m
          JOIN workspace_threads t ON t.id=m.thread_id JOIN users u ON u.id=m.requested_by
          WHERE m.thread_id IN (
            SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT thread_id FROM merged),'read') allowed(id))
          ORDER BY m.updated_at DESC",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(grant.project_id)
    .bind(DAYS as i32)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(thread, title, author, name, at)| Merge {
            thread,
            title,
            author: Person {
                id: Some(author),
                name,
            },
            at,
        })
        .collect())
}

/// The latest validation run of each thread: did its checks pass?
async fn checks(state: &AppState, threads: &[Uuid]) -> AppResult<HashMap<Uuid, (usize, usize)>> {
    let rows: Vec<(Uuid, i64, i64)> = sqlx::query_as(
        "SELECT thread_id, count(*) FILTER (WHERE exit_code=0), count(*) FROM (
            SELECT DISTINCT ON (thread_id, command) thread_id, exit_code FROM team_validation_runs
            WHERE thread_id=ANY($1) ORDER BY thread_id, command, recorded_at DESC) latest
         GROUP BY thread_id",
    )
    .bind(threads)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(t, passed, all)| (t, (passed as usize, all as usize)))
        .collect())
}

/// How many media items are attached to each thread or its changes (evidence): media on the
/// thread itself, on its Our Git submissions, and on the other changes Home lists for it
/// (`changes`, thread and change id, such as a GitHub pull request). An item on both the
/// thread and a change counts once.
async fn evidence(
    pool: &sqlx::PgPool,
    threads: &[Uuid],
    changes: &[(Uuid, String)],
) -> AppResult<HashMap<Uuid, usize>> {
    let (change_threads, change_ids): (Vec<Uuid>, Vec<String>) = changes.iter().cloned().unzip();
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "WITH targets(thread, kind, target) AS (
             SELECT t, 'thread', t::text FROM unnest($1::uuid[]) t
             UNION ALL
             SELECT s.thread_id, 'change', 'submission:' || s.id FROM source_submissions s
              WHERE s.thread_id = ANY($1)
             UNION ALL
             SELECT c.thread, 'change', c.change FROM unnest($2::uuid[], $3::text[]) AS c(thread, change)
         )
         SELECT t.thread, count(DISTINCT a.media_id) FROM targets t
           JOIN media_attachments a ON a.target_kind = t.kind AND a.target_id = t.target
          WHERE a.removed_at IS NULL
          GROUP BY t.thread",
    )
    .bind(threads)
    .bind(&change_threads)
    .bind(&change_ids)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| {
        tracing::info!(%error, "Slack Home shows no evidence counts");
        Vec::new()
    });
    Ok(rows.into_iter().map(|(t, n)| (t, n as usize)).collect())
}

/// Comments that name the member and loop-ins that say why, on this project's threads they can
/// read, in the last [`DAYS`]. One leaves when their agent picks it up, when they write on the
/// thread by hand after it, or when they reply to it, also from its direct-message card.
async fn mentions(state: &AppState, origin: &str, grant: &Grant) -> AppResult<Vec<Row>> {
    #[derive(sqlx::FromRow)]
    struct Entry {
        id: Uuid,
        thread_id: Uuid,
        title: String,
        author: Uuid,
        name: String,
        kind: String,
        body: Option<String>,
        reason: Option<String>,
        created_at: DateTime<Utc>,
        /// The documents it names, in the shape `thread_conversation::readers` reads.
        names: Value,
    }
    let entries: Vec<Entry> = sqlx::query_as(
        "WITH named AS MATERIALIZED (
            SELECT e.id,e.thread_id,e.actor_id,e.kind,e.body,e.data->>'reason' AS reason,e.created_at,
              jsonb_build_object('about',jsonb_build_object('kind',e.subject_kind,'id',e.subject_id),'data',
                jsonb_build_object('documentId',e.data->'documentId','previousDocumentId',e.data->'previousDocumentId')) AS names
            FROM thread_activity e JOIN resources r ON r.id=e.thread_id AND r.org_id=$1 AND r.project_id=$3
            WHERE e.org_id=$1 AND e.kind IN ('comment','participant_added')
              AND e.created_at>now()-make_interval(days=>$4)
              AND $2=ANY(e.addressed) AND e.actor_id<>$2
              AND (e.kind='comment' OR btrim(coalesce(e.data->>'reason',''))<>'')
              AND NOT EXISTS(SELECT 1 FROM thread_activity p WHERE p.org_id=e.org_id AND p.kind='picked_up'
                AND p.subject_kind='entry' AND p.subject_id=e.id::text AND p.actor_id=$2)
              AND NOT EXISTS(SELECT 1 FROM thread_activity a WHERE a.thread_id=e.thread_id AND a.kind='comment'
                AND a.actor_id=$2 AND a.created_at>e.created_at
                AND (a.data->>'via' IN ('studio','slack') OR a.data->'replyTo'->>'entryId'=e.id::text))
              AND NOT EXISTS(SELECT 1 FROM chat_links l JOIN chat_prompts c ON c.install_id=l.install_id AND c.external_user_id=l.external_user_id
                WHERE l.actor_id=$2 AND c.kind='comment_mention' AND c.request_id=e.id::text AND c.state='answered')
        ) SELECT n.id,n.thread_id,t.title,u.id AS author,u.name,n.kind,n.body,n.reason,n.created_at,n.names
          FROM named n JOIN workspace_threads t ON t.id=n.thread_id JOIN users u ON u.id=n.actor_id
          WHERE n.thread_id IN (
            SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT DISTINCT thread_id FROM named),'read') allowed(id))
          ORDER BY n.created_at DESC,n.id LIMIT 30",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(grant.project_id)
    .bind(DAYS as i32)
    .fetch_all(&state.pool)
    .await?;
    // A comment on a document they may no longer read is not theirs to see.
    let names: Vec<Value> = entries.iter().map(|entry| entry.names.clone()).collect();
    let documents = readers::documents(&names);
    let allowed = if documents.is_empty() {
        HashSet::new()
    } else {
        let mut conn = state.pool.acquire().await?;
        readers::readable(
            &state.authz,
            &mut conn,
            grant.actor_id,
            grant.org_id,
            Some(grant.project_id),
            &documents,
        )
        .await
    };
    Ok(entries
        .into_iter()
        .filter(|entry| !readers::keep(vec![entry.names.clone()], &allowed).is_empty())
        .map(|entry| {
            let mention = entry.kind == "comment";
            let said = if mention { &entry.body } else { &entry.reason };
            let said = said
                .as_deref()
                .map(|text| headline(text.trim_start_matches(['>', ' ', '\n'])).0)
                .filter(|text| !text.is_empty());
            let url = links::thread(origin, &entry.thread_id.to_string());
            let mut row = Row::new(
                format!("m:{}", entry.id),
                Kind::Message,
                said.as_deref().unwrap_or(&entry.title),
                url.clone(),
            );
            row.thread = Some(entry.thread_id);
            row.person = Some(Person {
                id: Some(entry.author),
                name: entry.name,
            });
            row.role = if mention {
                "mentioned you"
            } else {
                "looped you in"
            };
            row.tag = (!mention).then_some("looped you in");
            row.at = Some(entry.created_at);
            if said.is_some() {
                row.facts
                    .push(format!("on {}", super::super::cut(&entry.title, 60)));
            }
            row.on = Some((entry.title, url));
            row.primary = Some(Primary::Reply);
            row
        })
        .collect())
}

/// Most messages Needs you reads, folded ones included.
const MESSAGES: i64 = 100;

/// Marks seen the member's granted access requests. Home never waits for a connection for this
/// step: with none free it skips it, and a failure is logged. Either way Home goes on, and the
/// Needs you filter hides a granted request anyway; the next read settles it.
async fn settle_granted(pool: &sqlx::PgPool, grant: &Grant) {
    let Some(mut conn) = pool.try_acquire() else {
        tracing::debug!(
            "Slack Home skipped marking granted access requests seen: no free connection"
        );
        return;
    };
    if let Err(error) =
        crate::team_messages::settle_granted(&mut conn, grant.org_id, grant.actor_id).await
    {
        tracing::warn!(%error, "Slack Home could not mark granted access requests seen");
    }
}

/// Teammates' messages that wait for the member, from every project of the organization they can
/// read: a message is for its member, not a project. Home is the member's own view, so a row
/// shows the first line of what was written to them. Studio marks a message replied when the
/// member writes back to its sender in the same project, on the same thread (or directly, when
/// neither names a thread), so a pending one still waits; one older than [`DAYS`] is folded. Mark all seen reads this same list.
/// An access request stays pending after a reply and leaves the list once its sender holds the
/// access it asks for in its project, or is no longer a member; its button opens that project's
/// access page for them.
pub(super) async fn messages(
    pool: &sqlx::PgPool,
    origin: &str,
    grant: &Grant,
) -> AppResult<Vec<Row>> {
    use sqlx::Row as _;
    // A granted access request is marked seen here; the filter below stays as a fallback.
    settle_granted(pool, grant).await;
    let waiting = sqlx::query(
        "WITH waiting AS MATERIALIZED (
            SELECT t.id,t.project_id,t.thread_id,t.sender_id,t.created_at,t.body,t.body_sealed,t.key_version,t.kind
            FROM team_message_recipients r JOIN team_messages t ON t.id=r.message_id
            WHERE r.recipient_id=$2 AND r.state='pending' AND t.org_id=$1
        ) SELECT w.id,w.project_id,w.thread_id,w.created_at,w.body,w.body_sealed,w.key_version,w.kind,u.id AS sender,u.name,wt.title
          FROM waiting w JOIN users u ON u.id=w.sender_id LEFT JOIN workspace_threads wt ON wt.id=w.thread_id
          WHERE (w.kind='message' OR (authz_member_valid($1,w.sender_id)
              AND NOT authz_permission_valid($1,w.sender_id,w.project_id,split_part(w.kind,':',2),false,ARRAY[]::uuid[])))
            AND w.project_id IN (
            SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT DISTINCT project_id FROM waiting),'read') allowed(id))
            AND (w.thread_id IS NULL OR w.thread_id IN (
              SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT DISTINCT thread_id FROM waiting WHERE thread_id IS NOT NULL),'read') allowed(id)))
          ORDER BY w.created_at DESC,w.id LIMIT $3",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(MESSAGES)
    .fetch_all(pool)
    .await?;
    let restore = studio_core::restored::Restore::read_from(pool, None).await?;
    let cutoff = Utc::now() - chrono::Duration::days(DAYS);
    Ok(waiting
        .iter()
        .map(|found| {
            let id: Uuid = found.get("id");
            let thread: Option<Uuid> = found.get("thread_id");
            let name: String = found.get("name");
            let at: DateTime<Utc> = found.get("created_at");
            let body = crate::team_messages::body(id, found, &restore).unwrap_or_else(|error| {
                tracing::info!(%error, "Slack Home shows a message without its words");
                String::new()
            });
            let first = body
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            let title = if first.is_empty() {
                format!("Message from {name}")
            } else {
                first.to_owned()
            };
            let read = json!({"messageId": id, "thread": {"threadId": thread}});
            let mut row = Row::new(
                format!("i:{id}"),
                Kind::Message,
                &title,
                summary_open(origin, &[read]),
            );
            row.person = Some(Person {
                id: Some(found.get("sender")),
                name,
            });
            row.role = "wrote to you";
            row.at = Some(at);
            row.older = at < cutoff;
            row.thread = thread;
            let access = found.get::<String, _>("kind") != crate::team_messages::PLAIN;
            match (thread, found.get::<Option<String>, _>("title")) {
                _ if access => {
                    row.tag = Some("asks for access");
                    row.url = give_access(origin, found.get("project_id"), found.get("sender"));
                    row.primary = Some(Primary::Link(GIVE_ACCESS));
                }
                (Some(thread), title) => {
                    row.on = Some((
                        title.unwrap_or_else(|| "a thread".to_owned()),
                        links::thread(origin, &thread.to_string()),
                    ));
                    row.primary = Some(Primary::Reply);
                }
                (None, _) => {
                    row.tag = Some("FYI");
                    row.primary = Some(Primary::GotIt);
                }
            }
            row
        })
        .collect())
}

/// The button an access request's row carries.
pub(super) const GIVE_ACCESS: &str = "Give access";

/// The project's access page, with the person who asked chosen in its Add access form.
fn give_access(origin: &str, project: Uuid, member: Uuid) -> String {
    let page = links::project_settings(origin, project, links::ProjectSettingsPage::Access);
    format!("{page}?member={member}")
}

/// Who a review row names: the change's author, who raised it, not the owner of its thread.
/// The owner stands in only for a change that names no author.
fn change_author(change: &Value, owner: Option<Person>) -> Option<Person> {
    let Some(name) = word(&change["author"]) else {
        return owner;
    };
    // The change names its author by name; the owner's id is kept only when it is that person.
    let id = owner.filter(|o| o.name == name).and_then(|o| o.id);
    Some(Person {
        id,
        name: name.to_owned(),
    })
}

fn owner(thread: &Value) -> Option<Person> {
    Some(Person {
        id: uuid(&thread["creatorId"]),
        name: word(&thread["creator"])?.to_owned(),
    })
}

/// The latest moment a thread visibly moved.
fn moved(thread: &Value) -> Option<DateTime<Utc>> {
    [
        time(&thread["updatedAt"]),
        time(&thread["lastMessage"]["at"]),
    ]
    .into_iter()
    .flatten()
    .max()
}

/// Whether the thread waits only on decisions Needs you already lists.
fn waits_on(thread: &Value, documents: &HashSet<Uuid>) -> bool {
    let waiting = &thread["teamWork"]["attention"]["waitingFor"];
    waiting["kind"] == "knowledge_acceptance"
        && waiting["documentIds"].as_array().is_some_and(|ids| {
            !ids.is_empty()
                && ids
                    .iter()
                    .all(|id| uuid(id).is_some_and(|id| documents.contains(&id)))
        })
}

fn closed(thread: &Value) -> bool {
    thread["teamWork"]["attention"]["status"]["key"] == "closed"
}

/// Closed, or its work is over: nobody waits on it.
fn ended(thread: &Value) -> bool {
    closed(thread) || thread["state"] == "Done"
}

/// Work under way: a running or queued delivery, or a thread in its build or review steps.
fn in_flight(thread: &Value) -> bool {
    if ended(thread) {
        return false;
    }
    let activity = word(&thread["teamWork"]["activity"]["kind"]);
    if matches!(activity, Some("active" | "starting" | "queued")) || thread["state"] == "Working" {
        return true;
    }
    let (stage, _) = thread_step(thread);
    (1..=2).contains(&stage) && thread["state"] == "Needs you"
}

fn thread_row(origin: &str, thread: &Value, kind: Kind) -> Option<Row> {
    let id = uuid(&thread["id"])?;
    let title = word(&thread["title"])?;
    let mut row = Row::new(
        format!("t:{id}"),
        kind,
        title,
        links::thread(origin, &id.to_string()),
    );
    let stage_words = word(&thread["stage"]).unwrap_or("Open");
    let (stage, stalled) = thread_step(thread);
    // A thread that ended is Live once merged; no other badge is true of it.
    row.stage = Some(stage).filter(|stage| *stage == 3 || !ended(thread));
    row.status = thread_status(thread, stage, stalled);
    row.thread = Some(id);
    row.person = owner(thread);
    row.at = moved(thread);
    row.primary = Some(Primary::Review);
    if !matches!(stage_words, "Open" | "Merged" | "In progress") {
        row.facts.push(stage_words.to_owned());
    }
    Some(row)
}

/// "checks ✓ 3/3", "checks ⚠️ 1 failing", and "evidence 📎 2".
fn change_facts(passed_all: Option<&(usize, usize)>, media: Option<&usize>) -> Vec<String> {
    let mut facts = Vec::new();
    match passed_all {
        Some((passed, all)) if passed == all => {
            facts.push(format!("checks {} {passed}/{all}", Status::Done.icon()))
        }
        Some((passed, all)) => facts.push(format!(
            "checks {} {} failing",
            Status::Attention.icon(),
            all - passed
        )),
        None => facts.push("checks none yet".to_owned()),
    }
    match media {
        Some(n) if *n > 0 => facts.push(format!("evidence 📎 {n}")),
        _ => facts.push("no evidence yet".to_owned()),
    }
    facts
}

/// The change list when it could not be read. A member who may not see changes has none to miss.
fn unread_changes(error: &AppError) -> Value {
    match error {
        AppError::Forbidden | AppError::NotFound => json!({"changes":[],"errors":[]}),
        _ => json!({"changes":[],"errors":["Changes could not be loaded."]}),
    }
}

/// Whether the decisions and every change list answered.
fn complete(decisions: &Value, changes: &Value) -> bool {
    decisions["mine"]["complete"] == true && changes["errors"].as_array().is_none_or(Vec::is_empty)
}

/// Reads the member's unsnoozed Home data (snooze filtering is applied dynamically at render time).
pub(super) async fn read(state: &AppState, grant: &Grant) -> AppResult<Read> {
    let origin = state.config.origin();
    let project = grant.project_id;
    let (decisions, hydrated, changes, merged, mentions, messages) = tokio::try_join!(
        worker::run(
            state,
            grant,
            "collaboration.decisions",
            json!({"group":"mine","limit":30})
        ),
        hydrate_threads(state, grant),
        async {
            let mut changes = crate::source::changes_as_member(state, grant, &[], Some(40), None)
                .await
                .unwrap_or_else(|error| {
                    tracing::info!(%error, "Slack Home shows no changes");
                    unread_changes(&error)
                });
            crate::source::read_listed_checks(state, grant, &mut changes).await;
            Ok(changes)
        },
        merges(state, grant),
        mentions(state, origin, grant),
        messages(&state.pool, origin, grant),
    )?;
    let (mut threads, mut personal) = (hydrated.project, hydrated.personal);
    crate::team_work::name_listed_checks(
        state,
        grant.actor_id,
        &changes,
        threads.iter_mut().chain(&mut personal),
    )
    .await;
    let all_threads: Vec<Uuid> = threads
        .iter()
        .chain(&personal)
        .filter_map(|t| uuid(&t["id"]))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let listed: Vec<(Uuid, String)> = changes["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some((uuid(&c["threadId"])?, word(&c["id"])?.to_owned())))
        .collect();
    let (checks, evidence) = tokio::try_join!(
        checks(state, &all_threads),
        evidence(&state.pool, &all_threads, &listed)
    )?;
    let by_id: HashMap<Uuid, &Value> = threads
        .iter()
        .chain(&personal)
        .filter_map(|t| Some((uuid(&t["id"])?, t)))
        .collect();

    let (mut needs, mut covered, documents) = asked(origin, project, &decisions, &by_id);
    for change in changes["changes"].as_array().into_iter().flatten() {
        let state_word = word(&change["state"]).unwrap_or("");
        if change["canApprove"] != true || matches!(state_word, "merged" | "rejected" | "closed") {
            continue;
        }
        let (Some(id), Some(title)) = (word(&change["id"]), word(&change["title"])) else {
            continue;
        };
        let thread = uuid(&change["threadId"]);
        let mut row = Row::new(
            format!("c:{}", super::super::cut(id, 140)),
            Kind::Change,
            title,
            links::change(origin, project, id),
        );
        row.change = Some(id.to_owned());
        row.can_reject = change["canReject"] == true;
        row.thread = thread;
        let t = thread.and_then(|t| by_id.get(&t));
        row.person = change_author(change, t.and_then(|t| owner(t)));
        row.at = t.and_then(|t| moved(t));
        row.stage = Some(2);
        row.facts = change_facts(
            thread.and_then(|t| checks.get(&t)),
            thread.and_then(|t| evidence.get(&t)),
        );
        if let (Some(branch), Some(base)) = (word(&change["branch"]), word(&change["baseBranch"])) {
            row.facts
                .push(format!("{} → {base}", super::super::cut(branch, 40)));
        }
        if let (Some(added), Some(removed)) =
            (change["additions"].as_u64(), change["deletions"].as_u64())
        {
            row.facts.insert(0, format!("+{added} −{removed}"));
        }
        row.head = word(&change["headSha"]).map(str::to_owned);
        row.primary = Some(Primary::Review);
        covered.extend(thread);
        needs.push(row);
    }
    needs.extend(waiting(origin, &personal, &covered, &documents));
    needs.extend(mentions);
    needs.extend(messages);
    // Grouped, and newest first within a group.
    needs.sort_by_key(|r| (super::model::Group::of(r.kind), std::cmp::Reverse(r.at)));

    let mut building: Vec<Row> = threads
        .iter()
        .filter(|t| in_flight(t))
        .filter_map(|t| thread_row(origin, t, Kind::Build))
        .collect();
    building.sort_by_key(|r| std::cmp::Reverse(r.at));
    for row in &mut building {
        if let Some(t) = row.thread {
            row.facts.extend(
                checks
                    .get(&t)
                    .map(|c| change_facts(Some(c), None).remove(0)),
            );
        }
    }

    let titles: HashMap<Uuid, String> = changes["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["state"] == "merged")
        .filter_map(|c| Some((uuid(&c["threadId"])?, word(&c["title"])?.to_owned())))
        .collect();
    let shipped = shipped(origin, &merged, &titles);

    let mut mine: Vec<Row> = personal
        .iter()
        .filter_map(|t| {
            let kind = if in_flight(t) {
                Kind::Build
            } else {
                Kind::Thread
            };
            let mut row = thread_row(origin, t, kind)?;
            if let Some(label) = crate::team_work::status::closed_label(&t["teamWork"]["attention"])
            {
                row.facts.insert(0, label.to_owned());
            }
            row.closable = (t["closure"]["canClose"] == true).then(|| closed(t));
            Some(row)
        })
        .collect();
    // Open threads first, newest first; closed ones after.
    mine.sort_by_key(|r| (r.closable == Some(true), std::cmp::Reverse(r.at)));

    let team = team(&threads, &merged);
    let attach_evidence = |rows: Vec<Row>| {
        rows.into_iter()
            .map(|mut r| {
                r.evidence = r
                    .thread
                    .and_then(|t| evidence.get(&t).copied())
                    .unwrap_or(0);
                r
            })
            .collect::<Vec<_>>()
    };
    Ok(Read {
        snapshot: Snapshot {
            needs: attach_evidence(needs),
            building: attach_evidence(building),
            shipped: attach_evidence(shipped),
            mine: attach_evidence(mine),
            team,
            complete: complete(&decisions, &changes),
        },
        merges: merged,
    })
}

/// Proposed decisions and pending questions for the member, with the threads they already
/// cover and the decisions they list: a thread waiting on one of them gets no row of its own.
fn asked(
    origin: &str,
    project: Uuid,
    decisions: &Value,
    by_id: &HashMap<Uuid, &Value>,
) -> (Vec<Row>, HashSet<Uuid>, HashSet<Uuid>) {
    let mut needs = Vec::new();
    let mut covered = HashSet::new();
    let mut documents = HashSet::new();
    for item in decisions["mine"]["items"].as_array().into_iter().flatten() {
        let Some(title) = word(&item["title"]) else {
            continue;
        };
        if item["kind"] == "decision" && item["standing"] == "proposed" {
            let (Some(doc), Some(revision)) = (uuid(&item["id"]), uuid(&item["revision"])) else {
                continue;
            };
            let mut row = Row::new(
                format!("d:{doc}:{revision}"),
                Kind::Decision,
                title,
                links::document(origin, project, &doc.to_string()),
            );
            row.document = Some((doc, revision));
            row.person = word(&item["recordedBy"]["actor"]).map(|name| Person {
                id: uuid(&item["recordedBy"]["actorId"]),
                name: name.to_owned(),
            });
            row.role = "proposed";
            row.at = time(&item["recordedBy"]["at"]).or_else(|| time(&item["at"]));
            if item["canDecide"] != true {
                row.facts.push("you can't decide this one".to_owned());
            }
            row.primary = Some(Primary::Decide);
            // The decision's thread waits on the same answer: one row, not two.
            covered.extend(uuid(&item["threadId"]).or_else(|| uuid(&item["thread"]["threadId"])));
            documents.insert(doc);
            needs.push(row);
        } else if item["kind"] == "question" && item["state"] == "pending" {
            let prompt = title.lines().next().unwrap_or(title);
            let thread = uuid(&item["threadId"]);
            let url = thread
                .map(|t| links::thread(origin, &t.to_string()))
                .or_else(|| word(&item["studioUrl"]).map(str::to_owned))
                .unwrap_or_else(|| origin.to_owned());
            let key = word(&item["id"]).unwrap_or(prompt);
            let mut row = Row::new(
                format!("q:{}", super::super::cut(key, 120)),
                Kind::Question,
                prompt,
                url,
            );
            row.thread = thread;
            if let Some(t) = thread.and_then(|t| by_id.get(&t)) {
                row.person = owner(t);
                row.role = "asked";
                row.at = moved(t);
                row.facts.push(format!(
                    "on {}",
                    super::super::cut(word(&t["title"]).unwrap_or("a thread"), 60)
                ));
            } else {
                row.facts.push("from Hamster".to_owned());
            }
            row.primary = Some(Primary::Link("Answer"));
            covered.extend(thread);
            needs.push(row);
        }
    }
    (needs, covered, documents)
}

/// The member's own threads that wait on them for something no other row already shows.
fn waiting(
    origin: &str,
    personal: &[Value],
    covered: &HashSet<Uuid>,
    documents: &HashSet<Uuid>,
) -> Vec<Row> {
    let mut needs = Vec::new();
    for thread in personal {
        let Some(id) = uuid(&thread["id"]) else {
            continue;
        };
        if thread["state"] != "Needs you"
            || closed(thread)
            || covered.contains(&id)
            || waits_on(thread, documents)
        {
            continue;
        }
        if let Some(mut row) = thread_row(origin, thread, Kind::Thread) {
            row.role = "waiting";
            needs.push(row);
        }
    }
    needs
}

/// One Shipped card per thread, newest merge first: a thread merged more than once shows
/// once, with its latest merge and how many of its changes merged. A thread with one merge
/// keeps that change's title from `titles`; several merges take the thread's own title.
fn shipped(origin: &str, merged: &[Merge], titles: &HashMap<Uuid, String>) -> Vec<Row> {
    let mut order: Vec<Uuid> = Vec::new();
    let mut by_thread: HashMap<Uuid, (&Merge, usize)> = HashMap::new();
    for m in merged {
        let entry = by_thread.entry(m.thread).or_insert_with(|| {
            order.push(m.thread);
            (m, 0)
        });
        if m.at > entry.0.at {
            entry.0 = m;
        }
        entry.1 += 1;
    }
    let mut rows: Vec<Row> = order
        .into_iter()
        .map(|thread| {
            let (latest, count) = by_thread[&thread];
            let title = match (count, titles.get(&thread)) {
                (1, Some(title)) => title.as_str(),
                _ => latest.title.as_str(),
            };
            let mut row = Row::new(
                format!("s:{thread}"),
                Kind::Shipped,
                title,
                links::thread(origin, &thread.to_string()),
            );
            row.thread = Some(thread);
            row.person = Some(latest.author.clone());
            row.role = "merged";
            row.at = Some(latest.at);
            if count > 1 {
                row.facts.push(format!("{count} changes merged"));
            }
            row.primary = Some(Primary::Review);
            row
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.at));
    rows
}

/// Who is on what: owners of the project's threads and authors of its merges.
fn team(threads: &[Value], merged: &[Merge]) -> Vec<Teammate> {
    fn entry(people: &mut BTreeMap<String, Teammate>, person: Person) -> &mut Teammate {
        people.entry(person.name.clone()).or_insert(Teammate {
            person,
            building: 0,
            reviewing: 0,
            shipped: 0,
        })
    }
    let mut people = BTreeMap::new();
    for thread in threads.iter().filter(|t| in_flight(t)) {
        let Some(person) = owner(thread) else {
            continue;
        };
        let (stage, _) = thread_step(thread);
        let mate = entry(&mut people, person);
        if stage == 2 {
            mate.reviewing += 1;
        } else {
            mate.building += 1;
        }
    }
    for merge in merged {
        entry(&mut people, merge.author.clone()).shipped += 1;
    }
    let mut team: Vec<Teammate> = people.into_values().collect();
    team.sort_by_key(|m| std::cmp::Reverse((m.building + m.reviewing) * 10 + m.shipped));
    team
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_threads_preserves_order_joined_locally_and_14d_cutoff() {
        let shared = Uuid::new_v4();
        let recent_only = Uuid::new_v4();
        let old_personal = Uuid::new_v4();
        let summaries = vec![
            json!({"id": old_personal, "title": "Old personal"}),
            json!({"id": shared, "title": "Shared"}),
            json!({"id": recent_only, "title": "Recent project"}),
        ];
        let project_ids = [recent_only, shared];
        let personal_rows = [(shared, true), (old_personal, false)];

        let hydrated = split_threads(summaries, &project_ids, &personal_rows);

        let project_out: Vec<Uuid> = hydrated
            .project
            .iter()
            .filter_map(|t| uuid(&t["id"]))
            .collect();
        assert_eq!(project_out, vec![recent_only, shared]);
        assert!(
            hydrated
                .project
                .iter()
                .all(|t| t.get("joinedLocally").is_none()),
            "project threads must not get personal joinedLocally flags"
        );

        let personal_out: Vec<(Uuid, bool)> = hydrated
            .personal
            .iter()
            .filter_map(|t| Some((uuid(&t["id"])?, t["joinedLocally"].as_bool()?)))
            .collect();
        assert_eq!(personal_out, vec![(shared, true), (old_personal, false)]);
    }

    #[test]
    fn a_thread_that_ended_reads_as_neither_waiting_nor_building() {
        use super::super::blocks::{Art, Room, Tab, VIEW_BYTES, drawn, list};
        let now = Utc::now();
        let said = |stage: &str, state: &str, status: &str| {
            let thread = json!({"id":Uuid::new_v4(),"title":"T","stage":stage,"state":state,
                "updatedAt":now - chrono::Duration::days(5),
                "teamWork":{"attention":{"status":{"key":status}}}});
            assert!(!in_flight(&thread));
            let row = thread_row("https://h.test", &thread, Kind::Thread).unwrap();
            let room = Room {
                blocks: 100,
                bytes: VIEW_BYTES,
            };
            let blocks = list(&[row], false, &Art::default(), now, Tab::Mine, true, room);
            let text = drawn(&blocks)[0]["text"]["text"].as_str().unwrap();
            text.split_once('\n').unwrap().1.to_owned()
        };
        for (stage, state, status, want) in [
            (
                "Execution complete",
                "Done",
                "done",
                "Thread  ·  updated 5 d ago  ·  Execution complete",
            ),
            (
                "Execution stopped",
                "Done",
                "done",
                "Thread  ·  updated 5 d ago  ·  Execution stopped",
            ),
            (
                "Execution failed",
                "Needs you",
                "closed",
                "Thread  ·  updated 5 d ago  ·  Execution failed",
            ),
            (
                "Merged",
                "Done",
                "done",
                "✓ *Live*   Thread  ·  updated 5 d ago",
            ),
            (
                "Merged",
                "Done",
                "closed",
                "✓ *Live*   Thread  ·  updated 5 d ago",
            ),
            (
                "Shape the idea",
                "Needs you",
                "needs_you",
                "💬 *Shape*   Thread  ·  updated 5 d ago  ·  Shape the idea",
            ),
            (
                "Shape the idea",
                "Open",
                "open",
                "*Shape*   Thread  ·  updated 5 d ago  ·  Shape the idea",
            ),
        ] {
            assert_eq!(said(stage, state, status), want);
        }
    }

    #[test]
    fn a_thread_waiting_only_on_a_listed_decision_is_not_listed_again() {
        let doc = Uuid::new_v4();
        let waiting = |ids: Vec<Uuid>| {
            json!({"teamWork":{"attention":{"waitingFor":
            {"kind":"knowledge_acceptance","documentIds":ids}}}})
        };
        let listed: HashSet<Uuid> = [doc].into();
        assert!(waits_on(&waiting(vec![doc]), &listed));
        assert!(
            !waits_on(&waiting(vec![doc, Uuid::new_v4()]), &listed),
            "another decision still waits"
        );
        assert!(!waits_on(&waiting(vec![]), &listed));
        assert!(!waits_on(&json!({}), &listed));
    }

    #[test]
    fn a_decision_or_question_and_its_thread_give_one_row_each() {
        let (doc, rev, on_decision, on_question) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let decisions = json!({"mine":{"items":[
            {"kind":"decision","standing":"proposed","id":doc,"revision":rev,"title":"Ship it"},
            {"kind":"question","state":"pending","id":"q1","title":"Which host?","threadId":on_question},
        ]}});
        let thread = |id: Uuid, waiting: Value| json!({"id":id,"title":"T","state":"Needs you","teamWork":{"attention":{"waitingFor":waiting}}});
        let personal = vec![
            thread(
                on_decision,
                json!({"kind":"knowledge_acceptance","documentIds":[doc]}),
            ),
            thread(on_question, json!({"kind":"question"})),
        ];
        let by_id: HashMap<Uuid, &Value> = personal
            .iter()
            .filter_map(|t| Some((uuid(&t["id"])?, t)))
            .collect();
        let (rows, covered, documents) = asked("https://h", Uuid::new_v4(), &decisions, &by_id);
        assert_eq!(
            rows.iter().map(|r| r.kind).collect::<Vec<_>>(),
            [Kind::Decision, Kind::Question]
        );
        assert!(
            waiting("https://h", &personal, &covered, &documents).is_empty(),
            "neither thread gets a second row"
        );
    }

    #[test]
    fn the_team_counts_builds_reviews_and_merges_per_person() {
        let threads = vec![
            json!({"id":Uuid::new_v4(),"title":"A","creator":"Ava","stage":"In progress","state":"Working"}),
            json!({"id":Uuid::new_v4(),"title":"B","creator":"Ava","stage":"Review the change","state":"Needs you"}),
            json!({"id":Uuid::new_v4(),"title":"C","creator":"Noah","stage":"Merged","state":"Done"}),
        ];
        let merged = vec![Merge {
            thread: Uuid::new_v4(),
            title: "C".into(),
            author: Person {
                id: None,
                name: "Noah".into(),
            },
            at: Utc::now(),
        }];
        let team = team(&threads, &merged);
        assert_eq!(team[0].person.name, "Ava");
        assert_eq!(
            (team[0].building, team[0].reviewing, team[0].shipped),
            (1, 1, 0)
        );
        assert_eq!((team[1].person.name.as_str(), team[1].shipped), ("Noah", 1));
    }

    #[test]
    fn shipped_shows_a_thread_merged_twice_once_with_its_latest_merge() {
        let twice = Uuid::new_v4();
        let once = Uuid::new_v4();
        let now = Utc::now();
        let merge = |thread, title: &str, name: &str, hours| Merge {
            thread,
            title: title.into(),
            author: Person {
                id: None,
                name: name.into(),
            },
            at: now - chrono::Duration::hours(hours),
        };
        let merged = vec![
            merge(twice, "Support AWS networking", "Ava", 1),
            merge(once, "Fix the login page", "Noah", 3),
            merge(twice, "Support AWS networking", "Noah", 5),
        ];
        let titles = HashMap::from([
            (twice, "Second AWS change".to_owned()),
            (once, "Login page fix".to_owned()),
        ]);
        let rows = shipped("https://hamster.test", &merged, &titles);
        assert_eq!(rows.len(), 2, "one card per thread");
        assert_eq!(rows[0].key, format!("s:{twice}"));
        assert_eq!(rows[0].title, "Support AWS networking");
        assert_eq!(rows[0].at, Some(now - chrono::Duration::hours(1)));
        assert_eq!(
            rows[0].person.as_ref().map(|p| p.name.as_str()),
            Some("Ava")
        );
        assert_eq!(rows[0].facts, vec!["2 changes merged".to_owned()]);
        assert_eq!(rows[1].title, "Login page fix");
        assert!(rows[1].facts.is_empty());
    }

    #[test]
    fn in_flight_covers_running_and_review_but_not_done_or_shaping() {
        assert!(in_flight(&json!({"stage":"In progress","state":"Working"})));
        assert!(in_flight(
            &json!({"stage":"Review the change","state":"Needs you"})
        ));
        assert!(in_flight(
            &json!({"stage":"Shape the idea","state":"Open","teamWork":{"activity":{"kind":"queued"}}})
        ));
        assert!(!in_flight(
            &json!({"stage":"Shape the idea","state":"Open"})
        ));
        assert!(!in_flight(&json!({"stage":"Merged","state":"Done"})));
    }

    #[test]
    fn home_is_complete_only_when_every_change_list_answered() {
        let decisions = json!({"mine":{"complete":true}});
        let listed = json!({"changes":[],"errors":[]});
        assert!(complete(&decisions, &listed));
        assert!(!complete(&json!({"mine":{"complete":false}}), &listed));
        // One repository did not answer; the others did.
        let partly = json!({"changes":[{"id":"submission:1"}],
            "errors":["Changes for a/b could not be loaded."]});
        assert!(!complete(&decisions, &partly));
        let failed = AppError::Unavailable("GitHub did not answer.".into());
        assert!(!complete(&decisions, &unread_changes(&failed)));
        for denied in [AppError::Forbidden, AppError::NotFound] {
            assert!(complete(&decisions, &unread_changes(&denied)));
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_evidence_counts_media_on_a_threads_changes() -> anyhow::Result<()> {
        studio_db::test_util::isolated("home_evidence", |pool| async move {
            let owner = Uuid::new_v4();
            let authz = crate::authz::Authorization::new(pool.clone()).await?;
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')").bind(owner).execute(&mut *tx).await?;
            let org = authz.bootstrap_org_in_tx(&mut tx, owner).await?;
            tx.commit().await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Home','home')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
                .bind(project).bind(org).bind(owner).execute(&pool).await?;
            let thread = crate::media::tests::thread(&pool, org, project, owner).await;
            let quiet = crate::media::tests::thread(&pool, org, project, owner).await;
            let repo = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
                .bind(repo).bind(format!("source-{repo}")).bind(org).bind(owner)
                .bind(json!({"remote":"https://forge.example/org/repo.git"})).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'org/repo','main',true)")
                .bind(repo).bind(project).execute(&pool).await?;
            let submission = Uuid::new_v4();
            sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,'a','b','c',$5)")
                .bind(submission).bind(project).bind(thread).bind(repo).bind(owner).execute(&pool).await?;
            let object = json!({"store":"s3","key":"k","version":"v","sha256":"a".repeat(64)});
            let attach = |kind: &'static str, target: String| {
                let (pool, object) = (pool.clone(), object.clone());
                async move {
                    let media = Uuid::new_v4();
                    sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'image','image/png',1024,$5,'shot',$6,'ready',now())")
                        .bind(media).bind(org).bind(project).bind(owner).bind("a".repeat(64)).bind(&object).execute(&pool).await?;
                    sqlx::query("INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) VALUES($1,$2,$3,$4,'upload',$5)")
                        .bind(Uuid::new_v4()).bind(media).bind(kind).bind(target).bind(owner).execute(&pool).await?;
                    anyhow::Ok(())
                }
            };
            // Media only on the change, none on the thread itself.
            attach("change", format!("submission:{submission}")).await?;
            attach("change", "github:7:12".to_owned()).await?;
            let counts = evidence(&pool, &[thread, quiet], &[(thread, "github:7:12".to_owned())]).await?;
            assert_eq!(counts.get(&thread), Some(&2));
            assert_eq!(counts.get(&quiet), None);
            attach("thread", thread.to_string()).await?;
            let counts = evidence(&pool, &[thread], &[]).await?;
            assert_eq!(counts.get(&thread), Some(&2), "the thread and its submission, not the unlisted pull request");
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod limits_tests;
