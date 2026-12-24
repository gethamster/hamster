//! Direct messages between project members, sent from their own agent connections through
//! System MCP. A message goes word for word to one or more teammates; no agent turn runs.
//! Each recipient answers it once: with a reply, which is a new message back to everyone
//! else on it, or with an acknowledgement. Only the sender and the recipients can read a
//! message, and only while they can still read the project it was sent in. A message never
//! reaches a delivery thread or its agent.
//!
//! A message is sent in one project, but it is for a person, not a project: a member reads,
//! answers and hears about their messages from every project they can read, through any of
//! their agent connections in the organization, whatever projects that connection covers.
//!
//! A message may name the thread it is about (`thread=`), and its replies carry the same
//! thread. Naming a thread is a disclosure the sender chooses: the exchange then shows on the
//! thread's conversation (`crate::thread_conversation`) to everyone who can read the thread.
//! It still never reaches the thread's delivery sandbox, and never authorizes an action.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use studio_core::{PRODUCT_NAME, message_seal as seal, restored::Restore};
use uuid::Uuid;

pub(crate) mod delivery;
/// Sealing and digests, for tests that store messages as earlier Studio releases did.
#[cfg(test)]
pub(crate) use studio_core::message_seal::{
    DIGEST_VERSION, VERSION as KEY_VERSION, digest, legacy_digest, seal as seal_body,
};

/// The event a member's connection subscribes to for messages.
pub const EVENT: &str = "message.updated";
/// Recipients one member may reach in an hour: a message to five teammates counts five.
pub const PER_HOUR: i64 = 200;
/// The most teammates one message may go to.
pub const MAX_RECIPIENTS: usize = 20;
const BODY_MAX: usize = 4000;
/// A member of this organization who can read this project, as `$1` org and `$2` project.
const MEMBER: &str = "m.org_id=$1 AND m.active AND u.active AND authz_member_valid($1,u.id) \
    AND authz_permission_valid($1,u.id,$2,'read',false,ARRAY[]::uuid[])";
/// The member `$<n>` can still read the project message `t` was sent in.
fn readable(actor: &str) -> String {
    format!("authz_permission_valid(t.org_id,{actor},t.project_id,'read',false,ARRAY[]::uuid[])")
}

pub(crate) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    // Each item is checked on a connection of its own, so before this one locks anything.
    shown_media(state, grant, &named_media(operation, args)?).await?;
    let mut tx = state.pool.begin().await?;
    let discovery =
        operation == "teammates.list" && args.get("grantors").is_some_and(|value| !value.is_null());
    if discovery {
        // Discovery is advisory: one nonlocking snapshot, never a mutation reservation.
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        if state
            .authz
            .filter_actors_in_tx(
                &mut tx,
                grant.org_id,
                grant.project_id,
                vec![grant.actor_id],
                "read",
            )
            .await?
            .is_empty()
        {
            return Err(AppError::Forbidden);
        }
    } else {
        // Reading shares the organization's row; a send or an answer holds it alone.
        let reads = matches!(
            operation,
            "teammates.list" | "messages.list" | "messages.get"
        );
        let authz = if reads {
            state.authz.sharing_revision()
        } else {
            crate::authz::Authorization::clone(&state.authz)
        };
        authz
            .check_in_tx(
                &mut tx,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                "read",
            )
            .await?;
    }
    let result = match operation {
        "teammates.list" => teammates(state, &mut tx, grant, parse(args)?).await,
        "messages.send" => send(state, &mut tx, grant, parse(args)?).await,
        "messages.list" => list(&mut tx, grant, parse(args)?).await,
        "messages.get" => get(&mut tx, grant, parse::<Get>(args)?.message_id).await,
        "messages.respond" => respond(state, &mut tx, grant, parse(args)?).await,
        _ => Err(AppError::Invalid("Unsupported message operation.".into())),
    }?;
    tx.commit().await?;
    Ok(with_media(state, grant, result).await)
}

/// Adds `media` to each message in a result that shows media: every item the reader can open
/// now, with links issued to them through this connection, so their agent can show it inline.
/// When links cannot be issued just now, the message keeps only its `mediaIds`.
async fn with_media(state: &AppState, grant: &Grant, mut result: Value) -> Value {
    fn collect(value: &Value, ids: &mut Vec<Uuid>) {
        if let Some(media) = value.get("mediaIds").and_then(Value::as_array) {
            ids.extend(
                media
                    .iter()
                    .filter_map(|id| id.as_str()?.parse::<Uuid>().ok()),
            );
        }
        for key in ["messages", "replies"] {
            for item in value[key].as_array().into_iter().flatten() {
                collect(item, ids);
            }
        }
    }
    fn apply(value: &mut Value, shown: &[Value]) {
        if let Some(media) = value.get("mediaIds").and_then(Value::as_array).cloned() {
            let mine: Vec<Value> = media
                .iter()
                .filter_map(|id| shown.iter().find(|item| item["id"] == *id).cloned())
                .collect();
            // Where the words referred to an image, the reader's own preview stands.
            if let Some(body) = value["body"].as_str() {
                value["body"] = json!(crate::thread_conversation::inline_media(body, &mine));
            }
            value["media"] = json!(mine);
        }
        for key in ["messages", "replies"] {
            if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
                for item in items {
                    apply(item, shown);
                }
            }
        }
    }
    let mut ids = Vec::new();
    collect(&result, &mut ids);
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return result;
    }
    match crate::thread_conversation::media_links(state, grant, &ids).await {
        Ok(shown) => apply(
            &mut result,
            shown.as_array().map(Vec::as_slice).unwrap_or(&[]),
        ),
        Err(error) => tracing::warn!(?error, "teammate message media links not issued"),
    }
    result
}

fn parse<T: for<'de> Deserialize<'de>>(args: &Value) -> AppResult<T> {
    serde_json::from_value(args.clone())
        .map_err(|error| AppError::Invalid(format!("These arguments don't fit: {error}.")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Teammates {
    grantors: Option<String>,
}

/// Teammates the member can message: every other member who reads the project.
async fn teammates(
    state: &AppState,
    conn: &mut PgConnection,
    grant: &Grant,
    args: Teammates,
) -> AppResult<Value> {
    if let Some(action) = &args.grantors
        && !["approve", "git_merge"].contains(&action.as_str())
    {
        return Err(AppError::Invalid(
            "grantors must be approve or git_merge.".into(),
        ));
    }
    let Some(action) = args.grantors else {
        let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
            "SELECT u.id FROM users u JOIN memberships m ON m.user_id=u.id \
             WHERE {MEMBER} AND u.id<>$3 ORDER BY u.name,u.id LIMIT 200"
        ))
        .bind(grant.org_id)
        .bind(grant.project_id)
        .bind(grant.actor_id)
        .fetch_all(&mut *conn)
        .await?;
        return Ok(json!({ "teammates": reach(conn, grant.org_id, &ids).await?
            .iter().map(Reach::json).collect::<Vec<_>>() }));
    };
    let roles: Vec<(Uuid, String, Vec<String>)> = sqlx::query_as(
        "SELECT id,name,actions FROM authz_roles WHERE org_id=$1 AND builtin \
         AND tier IS NOT NULL AND $2=ANY(actions) \
         ORDER BY cardinality(actions),name,id",
    )
    .bind(grant.org_id)
    .bind(&action)
    .fetch_all(&mut *conn)
    .await?;
    let (resource_id, kind, project_name): (Uuid, String, String) = sqlx::query_as(
        "SELECT r.id,r.kind,p.name \
         FROM resources r JOIN projects p ON p.id=r.id AND p.org_id=r.org_id \
         WHERE r.org_id=$1 AND r.id=$2",
    )
    .bind(grant.org_id)
    .bind(grant.project_id)
    .fetch_one(&mut *conn)
    .await?;
    let resource = json!({"id": resource_id, "kind": kind, "name": project_name});
    let role_ids: Vec<Uuid> = roles.iter().map(|(id, _, _)| *id).collect();
    let mut own_role = None;
    let mut selected = Vec::new();
    let mut cursor: Option<(String, Uuid)> = None;
    let mut include_own = true;
    // Page readers, not results: an empty answer considers everyone who is messageable.
    loop {
        let page: Vec<(Uuid, String)> = sqlx::query_as(&format!(
            "SELECT u.id,u.name FROM users u JOIN memberships m ON m.user_id=u.id \
             WHERE {MEMBER} AND u.id<>$3 \
             AND ($4::text IS NULL OR (u.name,u.id)>($4,$5)) \
             ORDER BY u.name,u.id LIMIT 200"
        ))
        .bind(grant.org_id)
        .bind(grant.project_id)
        .bind(grant.actor_id)
        .bind(cursor.as_ref().map(|(name, _)| name.as_str()))
        .bind(cursor.as_ref().map(|(_, id)| *id))
        .fetch_all(&mut *conn)
        .await?;
        let mut actors: Vec<Uuid> = page.iter().map(|(id, _)| *id).collect();
        if include_own {
            actors.push(grant.actor_id);
        }
        if actors.is_empty() {
            break;
        }
        let eligible: std::collections::HashSet<(Uuid, Uuid)> = state
            .authz
            .delegable_roles_in_tx(conn, grant.org_id, grant.project_id, &actors, &role_ids)
            .await?
            .into_iter()
            .collect();
        if include_own {
            own_role = roles
                .iter()
                .position(|(id, _, _)| eligible.contains(&(grant.actor_id, *id)));
            include_own = false;
        }
        if page.is_empty() {
            break;
        }
        for (actor, name) in page {
            if let Some(role) = roles
                .iter()
                .position(|(id, _, _)| eligible.contains(&(actor, *id)))
            {
                selected.push((actor, role));
                if selected.len() == 200 {
                    break;
                }
            }
            cursor = Some((name, actor));
        }
        if selected.len() == 200 {
            break;
        }
    }
    let ids: Vec<Uuid> = selected.iter().map(|(id, _)| *id).collect();
    let reachable = reach(conn, grant.org_id, &ids).await?;
    let teammates: Vec<Value> = reachable
        .iter()
        .zip(&selected)
        .map(|(teammate, (_, index))| {
            let (id, name, _) = &roles[*index];
            let mut value = teammate.json();
            value["grant"] = json!({"role": {"id": id, "name": name}, "resource": resource});
            value
        })
        .collect();
    let mut result = json!({ "teammates": teammates });
    if let Some(index) = own_role {
        let (id, name, actions) = &roles[index];
        result["you"] = json!({"grant": {
            "role": {"id": id, "name": name, "actions": actions}, "resource": resource,
        }});
    } else if teammates.is_empty() {
        // The next step belongs where the bot reads that nobody can grant it, as a send's guidance does.
        result["guidance"] = json!(format!(
            "Nobody reachable from {project_name} can grant {action}. An admin of this instance can grant it in Settings > Access. A role change applies at once, without reconnecting."
        ));
    }
    Ok(result)
}

/// Whether a member hears about a message, and if not, why, as the sender may know it.
struct Reach {
    id: Uuid,
    name: String,
    /// A live agent connection in the organization, to any project.
    connected: bool,
    /// One of those connections subscribes to `message.updated`.
    listening: bool,
    /// Every such subscription's latest delivery failed.
    failing: bool,
    /// Where the newest working message subscription delivers: its URL, and whether a client
    /// subscribed itself (MCP Events) or Studio's webhook setting holds it.
    receiver: Option<(String, String)>,
}

impl Reach {
    fn delivery(&self) -> &'static str {
        if !self.listening {
            "none"
        } else if self.failing {
            "failing"
        } else {
            "receiving"
        }
    }

    fn notified(&self) -> bool {
        self.delivery() == "receiving"
    }

    /// Why no alert reaches them. How their client is set up stays theirs: the sender only
    /// learns what they can act on.
    fn reason(&self) -> Option<(&'static str, String)> {
        let name = &self.name;
        if !self.connected {
            Some((
                "not_connected",
                format!(
                    "{name} has no agent connected to {PRODUCT_NAME}, so {name} sees the message only after connecting one."
                ),
            ))
        } else if !self.listening {
            Some((
                "no_message_events",
                format!(
                    "{name} sees the message the next time they use their agent with {PRODUCT_NAME}. To reach them sooner, ask them to have their agent tell them when a teammate messages them."
                ),
            ))
        } else if self.failing {
            Some((
                "delivery_failing",
                format!(
                    "{PRODUCT_NAME} could not reach {name}'s agent recently, so {name} may see the message only the next time they use their agent with {PRODUCT_NAME}."
                ),
            ))
        } else {
            None
        }
    }

    /// What kind of receiver a notified member's message goes to, and what the sender may tell
    /// of it. `notified` means only that this receiver accepted the last event; a person sees
    /// it where that receiver shows things, which differs by receiver.
    fn landing(&self) -> Option<(&'static str, String)> {
        if !self.notified() {
            return None;
        }
        let name = &self.name;
        let (origin, url) = self.receiver.as_ref()?;
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        Some(if origin == "client" {
            (
                "client_events",
                format!(
                    "{name}'s agent subscribed to messages itself, so it hears of the message while it is running; otherwise {name} sees it the next time they use it."
                ),
            )
        } else if origin == crate::system_mcp::events::chat::ORIGIN {
            (
                "chat_direct_message",
                format!(
                    "{name} linked the team's chat app, so the message comes to them as a direct message there, and {name} can answer it there."
                ),
            )
        } else if host == "api.anthropic.com" && url.contains("/routines/") {
            (
                "claude_routine",
                format!(
                    "{name}'s updates go to a Claude routine: the message opens as a run of that routine, which {name} sees in their routines, not in their chat. {name} answers it the next time they use their agent."
                ),
            )
        } else if host.ends_with("x.ai") || host.contains("grok") {
            (
                "grok_automation",
                format!(
                    "{name}'s updates go to a Grok automation, which tells {name} as it is set up to. {name} answers it the next time they use their agent."
                ),
            )
        } else {
            (
                "webhook",
                format!(
                    "{name}'s updates go to a webhook at {host}; it shows the message as that receiver does. {name} answers it the next time they use their agent."
                ),
            )
        })
    }

    fn json(&self) -> Value {
        let mut value = json!({"memberId": self.id, "name": self.name,
            "connected": self.connected, "notified": self.notified()});
        if let Some((reason, tell)) = self.reason() {
            value["reason"] = json!(reason);
            value["tellSender"] = json!(tell);
        }
        if let Some((receiver, tell)) = self.landing() {
            value["receiver"] = json!(receiver);
            value["tellSender"] = json!(tell);
        }
        value
    }
}

/// Each member's reach, in the given order. Any of their connections in the organization
/// hears their messages, whatever project it covers (`changed`), except the incident
/// hand-off's, which no client holds.
async fn reach(conn: &mut PgConnection, org: Uuid, members: &[Uuid]) -> AppResult<Vec<Reach>> {
    delivery_reach(conn, org, members, None).await
}

/// The same reach rules, optionally restricted to one connection.
async fn delivery_reach(
    conn: &mut PgConnection,
    org: Uuid,
    members: &[Uuid],
    connection: Option<Uuid>,
) -> AppResult<Vec<Reach>> {
    const LIVE: &str = "c.actor_id=m.id AND c.org_id=$2 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND EXISTS(SELECT 1 FROM projects home WHERE home.id=c.project_id AND home.archived_at IS NULL) AND c.client_id NOT IN ($5,$6) AND ($4::uuid IS NULL OR c.id=$4)";
    let delivers = crate::system_mcp::events::chat::DELIVERS.as_str();
    let rows = sqlx::query(&format!("SELECT m.id,u.name, \
        EXISTS(SELECT 1 FROM agent_connections c WHERE {LIVE}) AS connected, \
        EXISTS(SELECT 1 FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id WHERE {LIVE} AND s.event=$3 AND {delivers} AND (s.expires_at IS NULL OR s.expires_at>now())) AS listening, \
        NOT EXISTS(SELECT 1 FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id WHERE {LIVE} AND s.event=$3 AND {delivers} AND (s.expires_at IS NULL OR s.expires_at>now()) AND s.last_delivery_error IS NULL) AS failing, \
        (SELECT ARRAY[s.origin,s.url] FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id WHERE {LIVE} AND s.event=$3 AND {delivers} AND (s.expires_at IS NULL OR s.expires_at>now()) AND s.last_delivery_error IS NULL ORDER BY s.last_delivery_at DESC NULLS LAST LIMIT 1) AS receiver \
        FROM unnest($1::uuid[]) WITH ORDINALITY AS m(id,n) JOIN users u ON u.id=m.id ORDER BY m.n"))
        .bind(members).bind(org).bind(EVENT).bind(connection).bind(crate::signal_discovery::HANDOFF_CLIENT).bind(crate::agent_access::WEB_CLIENT)
        .fetch_all(&mut *conn).await?;
    Ok(rows
        .iter()
        .map(|row| Reach {
            id: row.get("id"),
            name: row.get("name"),
            connected: row.get("connected"),
            listening: row.get("listening"),
            failing: row.get("failing"),
            receiver: row
                .get::<Option<Vec<String>>, _>("receiver")
                .and_then(|r| Some((r.first()?.clone(), r.get(1)?.clone()))),
        })
        .collect())
}

/// The caller's own connection and all of their live connections in this organization.
pub(crate) async fn message_delivery(pool: &sqlx::PgPool, grant: &Grant) -> AppResult<Value> {
    let mut conn = pool.acquire().await?;
    let members = [grant.actor_id];
    let member = delivery_reach(&mut conn, grant.org_id, &members, None).await?;
    let connection = delivery_reach(&mut conn, grant.org_id, &members, Some(grant.id)).await?;
    Ok(json!({
        "connection": connection[0].delivery(),
        "member": member[0].delivery(),
    }))
}

/// Pending messages never delivered to a client of the member, and the oldest one's sent
/// time, across readable projects ([`delivery`]).
pub(crate) struct PendingMessages {
    pub count: i64,
    pub oldest_sent_at: Option<DateTime<Utc>>,
}

/// Projects of `org` that `actor` can read, evaluated once per query instead of per message row.
async fn readable_projects(
    conn: &mut PgConnection,
    org: Uuid,
    actor: Uuid,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM authz_permitted_resources($1, $2, ARRAY(SELECT id FROM projects WHERE org_id = $1), 'read') AS allowed(id)",
    )
    .bind(org)
    .bind(actor)
    .fetch_all(&mut *conn)
    .await?)
}

/// Count and date come from the same snapshot. Reads only; `read /` uses [`delivery::tell`].
#[cfg(test)]
pub(crate) async fn pending(pool: &sqlx::PgPool, grant: &Grant) -> AppResult<PendingMessages> {
    delivery::undelivered(pool, grant).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Send {
    operation_id: String,
    body: String,
    member_id: Option<Uuid>,
    recipient_ids: Option<Vec<String>>,
    /// The thread the message is about; its replies carry it too.
    thread_id: Option<Uuid>,
    /// Media already on that thread, shown to each recipient with their own links.
    media_ids: Option<Vec<Uuid>>,
    /// The access in this project the message asks for: `approve` or `git_merge`.
    access: Option<String>,
}

/// A plain message's kind; every message stored before kinds existed has it.
pub(crate) const PLAIN: &str = "message";

/// What a message asks for: a plain message, or an access request for one action in its project.
/// A reply does not handle an access request; granting the access does.
fn kind(access: Option<&str>) -> AppResult<&'static str> {
    match access {
        None => Ok(PLAIN),
        Some("approve") => Ok("access:approve"),
        Some("git_merge") => Ok("access:git_merge"),
        Some(_) => Err(AppError::Invalid(
            "access must be approve or git_merge. Nothing was sent.".into(),
        )),
    }
}

impl Send {
    /// The recipients, sorted and without repeats; exactly one of the two forms is given.
    fn recipients(&self) -> AppResult<Vec<Uuid>> {
        let mut ids: Vec<Uuid> = match (&self.member_id, &self.recipient_ids) {
            (Some(id), None) => vec![*id],
            (None, Some(ids)) => ids
                .iter()
                .map(|id| {
                    Uuid::parse_str(id).map_err(|_| {
                        AppError::Invalid(format!(
                            "{id} in to is not a member ID. Use memberId values from read teammates."
                        ))
                    })
                })
                .collect::<AppResult<_>>()?,
            _ => {
                return Err(AppError::Invalid(
                    "Name the recipients once: teammates/<memberId> or teammates?to=<memberId>,<memberId>.".into(),
                ));
            }
        };
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() || ids.len() > MAX_RECIPIENTS {
            return Err(AppError::Invalid(format!(
                "Send a message to 1 to {MAX_RECIPIENTS} teammates."
            )));
        }
        Ok(ids)
    }

    /// The body as it is stored, and the media it shows. Media is stored by id, never by a
    /// link: a link acts as the sender and expires.
    fn shown(&self) -> (String, Vec<Uuid>) {
        let (body, linked) = crate::thread_conversation::media_references(&self.body);
        let mut media = self.media_ids.clone().unwrap_or_default();
        for id in linked {
            if !media.contains(&id) {
                media.push(id);
            }
        }
        (body, media)
    }
}

/// A new message, or a reply when `reply_to` is set, from the grant's member.
struct Draft<'a> {
    /// The project the message is sent in: the sender's, or the answered message's.
    project_id: Uuid,
    operation_id: &'a str,
    body: &'a str,
    recipients: Vec<Uuid>,
    reply_to: Option<Uuid>,
    /// The thread the message is about.
    thread: Option<Uuid>,
    /// Media on that thread the message shows.
    media: Vec<Uuid>,
    /// [`PLAIN`], or the access request it is.
    kind: &'static str,
}

impl Draft<'_> {
    fn content(&self) -> String {
        let content = self.plain_content();
        // A plain message keeps the digest earlier releases stored.
        if self.kind == PLAIN {
            content
        } else {
            json!([content, self.kind]).to_string()
        }
    }

    fn plain_content(&self) -> String {
        // A reply's recipients follow from the message it answers, so a retry after a member
        // leaves still matches.
        let recipients = self.reply_to.is_none().then_some(&self.recipients);
        // A message that names no thread keeps the digest earlier releases stored.
        match self.thread {
            Some(thread) if self.reply_to.is_none() && self.media.is_empty() => {
                json!([recipients, self.body, self.reply_to, thread]).to_string()
            }
            Some(thread) if self.reply_to.is_none() => {
                json!([recipients, self.body, self.reply_to, thread, self.media]).to_string()
            }
            _ => json!([recipients, self.body, self.reply_to]).to_string(),
        }
    }
}

async fn send(
    state: &AppState,
    conn: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant: &Grant,
    input: Send,
) -> AppResult<Value> {
    let recipients = input.recipients()?;
    let kind = kind(input.access.as_deref())?;
    if recipients.contains(&grant.actor_id) {
        return Err(AppError::Invalid(
            "You cannot send a message to yourself. Remove your own member ID and send again."
                .into(),
        ));
    }
    let (body, media) = input.shown();
    let draft = Draft {
        project_id: grant.project_id,
        operation_id: &input.operation_id,
        body: &body,
        recipients,
        reply_to: None,
        thread: input.thread_id,
        media,
        kind,
    };
    if let Some(thread) = draft.thread {
        on_thread(
            state,
            conn,
            grant,
            draft.project_id,
            thread,
            &draft.recipients,
        )
        .await?;
    }
    deliver(conn, grant, draft).await
}

/// The most media items one message shows.
pub const MEDIA_MAX: usize = 8;

/// The media that this operation's message shows; none for a read.
fn named_media(operation: &str, args: &Value) -> AppResult<Vec<Uuid>> {
    Ok(match operation {
        "messages.send" => parse::<Send>(args)?.shown().1,
        "messages.respond" => parse::<Respond>(args)?
            .body
            .map(|body| crate::thread_conversation::media_references(&body).1)
            .unwrap_or_default(),
        _ => Vec::new(),
    })
}

/// A message shows media its sender can open now: each recipient later opens it with their
/// own links, after their own access check.
async fn shown_media(state: &AppState, grant: &Grant, media: &[Uuid]) -> AppResult<()> {
    if media.len() > MEDIA_MAX {
        return Err(AppError::Invalid(format!(
            "A message shows up to {MEDIA_MAX} media items. Nothing was sent."
        )));
    }
    for id in media {
        crate::media::readable(state, grant.actor_id, *id).await.map_err(|_| {
            AppError::Invalid(format!(
                "Media {id} is not an uploaded item you can open. Nothing was sent. Add it to a thread with create media?target=thread:<threadId> and upload it first."
            ))
        })?;
    }
    Ok(())
}

/// A message may name a thread of its project that its sender and every recipient can read.
async fn on_thread(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant: &Grant,
    project: Uuid,
    thread: Uuid,
    recipients: &[Uuid],
) -> AppResult<()> {
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE id=$1 AND org_id=$2 AND project_id=$3 AND kind='thread')",
    )
    .bind(thread)
    .bind(grant.org_id)
    .bind(project)
    .fetch_one(&mut **tx)
    .await?;
    if !found {
        return Err(AppError::Invalid(
            "thread is not a thread of this project. Nothing was sent. Use a threadId from read threads.".into(),
        ));
    }
    state
        .authz
        .check_in_tx(tx, grant.actor_id, grant.org_id, thread, "read")
        .await
        .map_err(|_| {
            AppError::Invalid(
                "You cannot read that thread, so the message cannot name it. Nothing was sent."
                    .into(),
            )
        })?;
    let readers = state
        .authz
        .filter_actors_in_tx(tx, grant.org_id, thread, recipients.to_vec(), "read")
        .await?;
    if let Some(missing) = recipients.iter().find(|id| !readers.contains(id)) {
        return Err(AppError::Invalid(format!(
            "{missing} cannot read that thread. Nothing was sent. Send it without thread, or to teammates who can read the thread."
        )));
    }
    Ok(())
}

/// Stores a draft once per key and returns its receipt with each recipient's reach.
async fn deliver(conn: &mut PgConnection, grant: &Grant, draft: Draft<'_>) -> AppResult<Value> {
    if draft.body.trim().is_empty() || draft.body.chars().count() > BODY_MAX {
        return Err(AppError::Invalid(format!(
            "Write the message in body, 1 to {BODY_MAX} characters."
        )));
    }
    let content = draft.content();
    let existing: Option<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT id,digest,digest_version FROM team_messages WHERE project_id=$1 AND sender_id=$2 AND operation_id=$3",
    )
    .bind(draft.project_id)
    .bind(grant.actor_id)
    .bind(draft.operation_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((id, stored, version)) = existing {
        if !seal::digest_matches(&stored, version, content.as_bytes())? {
            return Err(AppError::Conflict(
                "This key already sent a different message. Use a new key for a new message."
                    .into(),
            ));
        }
        return receipt(conn, grant, id, &draft.recipients, true).await;
    }
    let members = teammates_among(
        &mut *conn,
        grant.org_id,
        draft.project_id,
        &draft.recipients,
    )
    .await?;
    if let Some(missing) = draft.recipients.iter().find(|id| !members.contains(id)) {
        return Err(AppError::Invalid(format!(
            "{missing} is not a teammate in this project. Nothing was sent. Use memberId values from read teammates."
        )));
    }
    let recent: i64 = sqlx::query_scalar("SELECT count(*) FROM team_messages t JOIN team_message_recipients r ON r.message_id=t.id WHERE t.project_id=$1 AND t.sender_id=$2 AND t.created_at>now()-interval '1 hour'")
        .bind(draft.project_id).bind(grant.actor_id).fetch_one(&mut *conn).await?;
    if recent + draft.recipients.len() as i64 > PER_HOUR {
        return Err(AppError::TooMany(format!(
            "You have reached {PER_HOUR} message recipients in the last hour. Nothing was sent. Send it later."
        )));
    }
    // Only the sealed body is stored; `body` stays NULL.
    let id = Uuid::new_v4();
    let sealed = seal::seal(id, draft.body)?;
    let digest = seal::digest(content.as_bytes())?;
    sqlx::query("INSERT INTO team_messages(id,org_id,project_id,sender_id,reply_to,body_sealed,key_version,operation_id,digest,digest_version,thread_id,media_ids,kind) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(id).bind(grant.org_id).bind(draft.project_id).bind(grant.actor_id).bind(draft.reply_to)
        .bind(&sealed).bind(seal::VERSION).bind(draft.operation_id).bind(&digest).bind(seal::DIGEST_VERSION)
        .bind(draft.thread).bind((!draft.media.is_empty()).then_some(&draft.media)).bind(draft.kind)
        .execute(&mut *conn).await?;
    sqlx::query(
        "INSERT INTO team_message_recipients(message_id,recipient_id) SELECT $1,unnest($2::uuid[])",
    )
    .bind(id)
    .bind(&draft.recipients)
    .execute(&mut *conn)
    .await?;
    answer_earlier(conn, grant, id, &draft).await?;
    if let Some(thread) = draft.thread {
        use crate::thread_conversation::{self as conversation, Reason, Subject};
        conversation::record(
            conn,
            conversation::Entry {
                org: grant.org_id,
                project: Some(draft.project_id),
                thread: Some(thread),
                actor: Some(grant.actor_id),
                kind: "message",
                subject: Some(Subject::Message(id)),
                addressed: draft.recipients.clone(),
                body: None,
                data: json!({"replyTo": draft.reply_to, "mediaIds": draft.media}),
                operation: format!("message:{id}"),
            },
        )
        .await?;
        conversation::subscribe(
            conn,
            grant.org_id,
            thread,
            &[grant.actor_id],
            Reason::Posted,
        )
        .await?;
        conversation::subscribe(
            conn,
            grant.org_id,
            thread,
            &draft.recipients,
            Reason::Addressed,
        )
        .await?;
    }
    receipt(conn, grant, id, &draft.recipients, false).await
}

/// Writing to a teammate answers what they sent you before in the same project, on the same
/// thread, or, with no thread, directly: those move from pending to replied in the same
/// transaction, so every surface (Hamster, MCP, Slack Home, notifications) agrees. An access
/// request stays pending: a reply is not the access it asks for.
async fn answer_earlier(
    conn: &mut PgConnection,
    grant: &Grant,
    sent: Uuid,
    draft: &Draft<'_>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE team_message_recipients r SET state='replied',responded_at=now()
         FROM team_messages t
         WHERE t.id=r.message_id AND r.recipient_id=$2 AND r.state='pending' AND t.id<>$5
           AND t.org_id=$1 AND t.project_id=$6 AND t.sender_id=ANY($3)
           AND t.thread_id IS NOT DISTINCT FROM $4 AND t.kind='message'",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(&draft.recipients)
    .bind(draft.thread)
    .bind(sent)
    .bind(draft.project_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A thread message's words, for the thread's conversation: `None` for a message that names
/// no thread, which stays private to its sender and recipients.
pub(crate) async fn thread_message_body(
    conn: &mut PgConnection,
    id: Uuid,
) -> AppResult<Option<String>> {
    let row = sqlx::query("SELECT t.id,t.body,t.body_sealed,t.key_version,t.created_at FROM team_messages t WHERE t.id=$1 AND t.thread_id IS NOT NULL")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(row) = row else { return Ok(None) };
    let restore = Restore::read(conn, None).await?;
    body(id, &row, &restore).map(Some)
}

/// Which of `ids` a message sent in `project` can reach: members of `org` who can read it.
pub(crate) async fn teammates_among(
    conn: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    ids: &[Uuid],
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT u.id FROM users u JOIN memberships m ON m.user_id=u.id WHERE {MEMBER} AND u.id=ANY($3)"
    ))
    .bind(org)
    .bind(project)
    .bind(ids)
    .fetch_all(conn)
    .await?)
}

async fn receipt(
    conn: &mut PgConnection,
    grant: &Grant,
    id: Uuid,
    recipients: &[Uuid],
    replayed: bool,
) -> AppResult<Value> {
    let reach = reach(conn, grant.org_id, recipients).await?;
    let unalerted: Vec<String> = reach
        .iter()
        .filter_map(|r| r.reason().map(|(_, tell)| tell))
        .collect();
    let recipients: Vec<Value> = reach.iter().map(Reach::json).collect();
    let guidance = if unalerted.is_empty() {
        concat!(studio_core::product_name!(), " sent the message to each recipient's agent. This does not show that they read it. read messages/<messageId> shows each answer.").to_owned()
    } else {
        format!(
            "{PRODUCT_NAME} sent the message. {} read messages/<messageId> shows each answer.",
            unalerted.join(" ")
        )
    };
    Ok(
        json!({"messageId": id, "replayed": replayed, "recipients": recipients, "guidance": guidance}),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct List {
    #[serde(rename = "box")]
    mailbox: Option<String>,
    state: Option<String>,
    /// Words that must appear in the body. Set, the list is the newest 100 in any state
    /// unless `state` is also set, and `offset` is not used.
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

/// Every word of `q` that is at least two characters appears in `body`, ignoring case.
pub(crate) fn body_matches_query(body: &str, q: &str) -> bool {
    let body = body.to_lowercase();
    q.split_whitespace()
        .filter(|word| word.chars().count() >= 2)
        .all(|word| body.contains(&word.to_lowercase()))
}

/// The list asks for the sent box.
fn sent_box(input: &List) -> bool {
    input.mailbox.as_deref() == Some("sent")
}

/// Marks seen each access request waiting for `recipient` whose sender now holds the access it
/// asked for in its project, so every surface agrees it is handled and a later revoke does not
/// bring it back. Needs you and the inbox run it before they read.
pub(crate) async fn settle_granted(
    conn: &mut PgConnection,
    org: Uuid,
    recipient: Uuid,
) -> AppResult<u64> {
    Ok(sqlx::query(
        "UPDATE team_message_recipients r SET state='acknowledged',responded_at=now()
         FROM team_messages t
         WHERE t.id=r.message_id AND r.recipient_id=$2 AND r.state='pending' AND t.org_id=$1
           AND t.kind<>'message'
           AND authz_permission_valid($1,t.sender_id,t.project_id,split_part(t.kind,':',2),false,ARRAY[]::uuid[])",
    )
    .bind(org)
    .bind(recipient)
    .execute(&mut *conn)
    .await?
    .rows_affected())
}

/// The member's received messages (`box=inbox`, the default) or sent ones, newest first, from
/// every project of the organization they can still read.
async fn list(conn: &mut PgConnection, grant: &Grant, input: List) -> AppResult<Value> {
    if !sent_box(&input) {
        settle_granted(conn, grant.org_id, grant.actor_id).await?;
    }
    let sent = match input.mailbox.as_deref() {
        None | Some("inbox") => false,
        Some("sent") => true,
        Some(other) => {
            return Err(AppError::Invalid(format!(
                "box={other} is not a mailbox. Use box=inbox or box=sent."
            )));
        }
    };
    if let Some(state) = input.state.as_deref()
        && !matches!(state, "pending" | "replied" | "acknowledged")
    {
        return Err(AppError::Invalid(format!(
            "state={state} is not a message state. Use pending, replied or acknowledged."
        )));
    }
    let allowed_projects = readable_projects(conn, grant.org_id, grant.actor_id).await?;
    if allowed_projects.is_empty() {
        return Ok(json!({"messages": [], "nextOffset": null}));
    }
    let limit = input.limit.unwrap_or(20);
    let q = input.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    let offset = if q.is_some() {
        0
    } else {
        input.offset.unwrap_or(0)
    };
    let scan = if q.is_some() { 100 } else { limit + 1 };
    // In the sent box, `state` matches a message any recipient left in that state.
    let mine = if sent {
        "t.sender_id=$2 AND ($3::text IS NULL OR EXISTS(SELECT 1 FROM team_message_recipients x WHERE x.message_id=t.id AND x.state=$3))"
    } else {
        "EXISTS(SELECT 1 FROM team_message_recipients x WHERE x.message_id=t.id AND x.recipient_id=$2 AND ($3::text IS NULL OR x.state=$3))"
    };
    let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM team_messages t WHERE t.org_id=$1 AND {mine} AND t.project_id=ANY($6) \
         ORDER BY t.created_at DESC,t.id DESC LIMIT $4 OFFSET $5"
    ))
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(input.state.as_deref())
    .bind(scan)
    .bind(offset)
    .bind(&allowed_projects)
    .fetch_all(&mut *conn)
    .await?;
    let more = q.is_none() && ids.len() as i64 > limit;
    let page_ids: Vec<Uuid> = ids
        .into_iter()
        .take(if q.is_some() { 100 } else { limit as usize })
        .collect();
    let batch = summaries_batch(conn, grant, &page_ids, &allowed_projects).await?;
    let mut messages = Vec::new();
    for message in batch {
        if q.is_some_and(|q| !body_matches_query(message["body"].as_str().unwrap_or_default(), q)) {
            continue;
        }
        messages.push(message);
        if messages.len() as i64 >= limit {
            break;
        }
    }
    let next = more.then(|| offset + limit);
    Ok(json!({"messages": messages, "nextOffset": next}))
}

/// Messages as the member reads them, in the exact order of `ids`, skipping any the member
/// cannot read (missing, outside `allowed_projects`, or neither sender nor recipient).
async fn summaries_batch(
    conn: &mut PgConnection,
    grant: &Grant,
    ids: &[Uuid],
    allowed_projects: &[Uuid],
) -> AppResult<Vec<Value>> {
    if ids.is_empty() || allowed_projects.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT t.id,t.sender_id,s.name AS sender,t.body,t.body_sealed,t.key_version,t.reply_to,t.created_at,\
                p.id AS project_id,p.name AS project,p.slug AS project_slug,t.thread_id,w.title AS thread_title,t.media_ids,t.kind,\
                CASE WHEN t.kind<>'message' AND EXISTS(SELECT 1 FROM team_message_recipients a WHERE a.message_id=t.id AND a.state='acknowledged' AND a.acknowledged_connection IS NULL) \
                     THEN COALESCE(authz_permission_valid(t.org_id,t.sender_id,t.project_id,split_part(t.kind,':',2),false,ARRAY[]::uuid[]),false) ELSE false END AS access_held \
         FROM team_messages t \
         JOIN users s ON s.id=t.sender_id \
         JOIN projects p ON p.id=t.project_id \
         LEFT JOIN workspace_threads w ON w.id=t.thread_id \
         WHERE t.id=ANY($1) AND t.org_id=$2 AND t.project_id=ANY($3)",
    )
    .bind(ids)
    .bind(grant.org_id)
    .bind(allowed_projects)
    .fetch_all(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let found_ids: Vec<Uuid> = rows.iter().map(|row| row.get::<Uuid, _>("id")).collect();
    let recipient_rows = sqlx::query(
        "SELECT r.message_id,r.recipient_id,u.name,r.state,r.responded_at,r.acknowledged_connection,r.delivered_at \
         FROM team_message_recipients r JOIN users u ON u.id=r.recipient_id \
         WHERE r.message_id=ANY($1) ORDER BY r.message_id,u.name,u.id",
    )
    .bind(&found_ids)
    .fetch_all(&mut *conn)
    .await?;
    let mut by_id: std::collections::HashMap<Uuid, sqlx::postgres::PgRow> = rows
        .into_iter()
        .map(|row| (row.get::<Uuid, _>("id"), row))
        .collect();
    let mut recipients_by_message: std::collections::HashMap<Uuid, Vec<sqlx::postgres::PgRow>> =
        std::collections::HashMap::new();
    for recipient in recipient_rows {
        recipients_by_message
            .entry(recipient.get("message_id"))
            .or_default()
            .push(recipient);
    }
    let restore = Restore::read(conn, None).await?;
    let mut out = Vec::with_capacity(ids.len());
    for &id in ids {
        let Some(row) = by_id.remove(&id) else {
            continue;
        };
        let recipients = recipients_by_message.remove(&id).unwrap_or_default();
        let sender: Uuid = row.get("sender_id");
        let yours = recipients
            .iter()
            .find(|r| r.get::<Uuid, _>("recipient_id") == grant.actor_id);
        if sender != grant.actor_id && yours.is_none() {
            continue;
        }
        let access_held: bool = row.get("access_held");
        let to: Vec<Value> = recipients
            .iter()
            .map(|r| {
                recipient_json(
                    r.get("recipient_id"),
                    &r.get::<String, _>("name"),
                    &r.get::<String, _>("state"),
                    r.get("responded_at"),
                    r.get("acknowledged_connection"),
                    access_held,
                )
            })
            .collect();
        let mut message = json!({
            "messageId": id,
            "from": {"memberId": sender, "name": row.get::<String, _>("sender")},
            "to": to,
            "body": body(id, &row, &restore)?,
            "replyTo": row.get::<Option<Uuid>, _>("reply_to"),
            "sentAt": row.get::<DateTime<Utc>, _>("created_at"),
            // `path` is the prefix `read projects` names the message's project by, built from its
            // current slug at each read. It reaches that project only from a connection that covers it.
            "sentIn": {"projectId": row.get::<Uuid, _>("project_id"), "name": row.get::<String, _>("project"),
                       "path": crate::system_mcp::project_path(&row.get::<String, _>("project_slug"))},
        });
        if let Some(access) = row.get::<String, _>("kind").strip_prefix("access:") {
            message["access"] = json!(access);
        }
        if let Some(thread) = row.get::<Option<Uuid>, _>("thread_id") {
            // The thread is named, never its contents: reading it still needs the member's own access.
            message["thread"] = json!({"threadId": thread, "title": row.get::<Option<String>, _>("thread_title"),
                "note": "This exchange shows on the thread's conversation to everyone who can read the thread."});
        }
        // Each reader's own links are added once the read is done (`with_media`).
        if let Some(media) = row
            .get::<Option<Vec<Uuid>>, _>("media_ids")
            .filter(|m| !m.is_empty())
        {
            message["mediaIds"] = json!(media);
        }
        if let Some(yours) = yours {
            message["yourState"] = json!(yours.get::<String, _>("state"));
            // When the message first reached one of the reader's clients; delivered is not answered.
            message["deliveredAt"] = json!(yours.get::<Option<DateTime<Utc>>, _>("delivered_at"));
            if yours.get::<String, _>("state") == "pending" {
                message["answerWith"] = json!({"tool": "update", "arguments": {"path": format!("messages/{id}?key=<key>")}, "description": "Pass a reply as body, or no body to mark it as seen. Offer the person both choices in plain words: reply, or mark it as seen. Send what they say back as the reply. When they only acknowledge it (for example ok, thanks or seen), call this with no body."});
            }
        }
        out.push(message);
    }
    Ok(out)
}

/// One recipient as a message read shows them. `connection` is set only when that
/// connection acknowledged the message. `access_held`: the message is an access request and its
/// sender holds that access now. Such a request acknowledged with no connection was settled by
/// the grant (every acknowledgement a recipient makes records its connection), and
/// `accessGiven` tells the sender so. The connection also reads empty once it is deleted, or on
/// a row acknowledged before connections were recorded; the held access keeps the flag true there.
pub(crate) fn recipient_json(
    member_id: Uuid,
    name: &str,
    state: &str,
    responded_at: Option<DateTime<Utc>>,
    connection: Option<Uuid>,
    access_held: bool,
) -> Value {
    let mut recipient = json!({
        "memberId": member_id,
        "name": name,
        "state": state,
        "respondedAt": responded_at,
    });
    match connection {
        Some(connection) => recipient["connectionId"] = json!(connection),
        None if access_held && state == "acknowledged" => recipient["accessGiven"] = json!(true),
        None => {}
    }
    recipient
}

/// A message's words: opened from `body_sealed`, or the plain `body` of a message stored
/// before bodies were sealed. Words that do not open are replaced by a sentence that says so,
/// so that the message's sender and date, and the messages around it, still show.
pub(crate) fn body(id: Uuid, row: &sqlx::postgres::PgRow, restore: &Restore) -> AppResult<String> {
    let Some(sealed) = row.get::<Option<Vec<u8>>, _>("body_sealed") else {
        return Ok(row.get::<Option<String>, _>("body").unwrap_or_default());
    };
    match seal::open(row.get("key_version"), id, &sealed) {
        Err(AppError::Internal(_)) => {
            let sent: DateTime<Utc> = row.get("created_at");
            let lost = restore.lost("team_messages", sent.timestamp_millis());
            Ok(if lost { LOST_BODY } else { UNREADABLE_BODY }.into())
        }
        opened => opened,
    }
}

/// Shown for a message sealed with a key that the restore of this workspace lost.
pub(crate) const LOST_BODY: &str = "The text of this message could not be restored.";
/// Shown for any other message that does not open. Correcting the service secret brings it back.
const UNREADABLE_BODY: &str = "The text of this message cannot be read right now.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Get {
    message_id: Uuid,
}

/// One message with the replies to it the member can read.
async fn get(conn: &mut PgConnection, grant: &Grant, id: Uuid) -> AppResult<Value> {
    let allowed_projects = readable_projects(conn, grant.org_id, grant.actor_id).await?;
    let mut message = summaries_batch(conn, grant, &[id], &allowed_projects)
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    let replies: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM team_messages WHERE reply_to=$1 AND org_id=$2 ORDER BY created_at,id LIMIT 100",
    )
    .bind(id)
    .bind(grant.org_id)
    .fetch_all(&mut *conn)
    .await?;
    let readable = summaries_batch(conn, grant, &replies, &allowed_projects).await?;
    message["replies"] = json!(readable);
    Ok(message)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Respond {
    operation_id: String,
    message_id: Uuid,
    body: Option<String>,
}

/// A recipient's answer: a reply to everyone else on the message, or, with no body, an
/// acknowledgement. A recipient's state moves once, from pending; later replies still send.
async fn respond(
    state: &AppState,
    conn: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant: &Grant,
    input: Respond,
) -> AppResult<Value> {
    let row = sqlx::query(&format!("SELECT t.sender_id,t.project_id,t.thread_id FROM team_messages t JOIN team_message_recipients r ON r.message_id=t.id AND r.recipient_id=$3 WHERE t.id=$1 AND t.org_id=$2 AND {} FOR UPDATE OF r", readable("$3")))
        .bind(input.message_id).bind(grant.org_id).bind(grant.actor_id)
        .fetch_optional(&mut **conn).await?
        .ok_or(AppError::NotFound)?;
    let rewritten = input
        .body
        .as_deref()
        .map(crate::thread_conversation::media_references);
    let Some((body, reply_media)) = rewritten else {
        sqlx::query("UPDATE team_message_recipients SET state='acknowledged',responded_at=now(),acknowledged_connection=$3 WHERE message_id=$1 AND recipient_id=$2 AND state='pending'")
            .bind(input.message_id).bind(grant.actor_id).bind(grant.id).execute(&mut **conn).await?;
        return get(conn, grant, input.message_id).await;
    };
    let sender: Uuid = row.get("sender_id");
    let project: Uuid = row.get("project_id");
    let thread: Option<Uuid> = row.get("thread_id");
    let others: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT u.id FROM users u JOIN memberships m ON m.user_id=u.id WHERE {MEMBER} AND u.id<>$3 \
         AND (u.id=$4 OR u.id IN (SELECT recipient_id FROM team_message_recipients WHERE message_id=$5)) ORDER BY u.id"
    ))
    .bind(grant.org_id)
    .bind(project)
    .bind(grant.actor_id)
    .bind(sender)
    .bind(input.message_id)
    .fetch_all(&mut **conn)
    .await?;
    // A reply on a thread goes only to those who can still read the thread.
    let others = match thread {
        Some(thread) => {
            state
                .authz
                .filter_actors_in_tx(conn, grant.org_id, thread, others, "read")
                .await?
        }
        None => others,
    };
    if others.is_empty() {
        return Err(AppError::Invalid(
            "Nobody else on this message is still in the project. Send without body to acknowledge it."
                .into(),
        ));
    }
    // The reply is sent in the project of the message it answers.
    let draft = Draft {
        project_id: project,
        operation_id: &input.operation_id,
        body: &body,
        recipients: others,
        reply_to: Some(input.message_id),
        thread,
        media: reply_media,
        kind: PLAIN,
    };
    let receipt = deliver(conn, grant, draft).await?;
    // An access request stays pending after a reply: granting it, or marking it seen, ends it.
    sqlx::query("UPDATE team_message_recipients SET state='replied',responded_at=now() WHERE message_id=$1 AND recipient_id=$2 AND state='pending' AND EXISTS(SELECT 1 FROM team_messages WHERE id=$1 AND kind='message')")
        .bind(input.message_id).bind(grant.actor_id).execute(&mut **conn).await?;
    Ok(receipt)
}

/// Messages whose news for the grant's member is newer than `since`, in every project of the
/// organization the member can still read: sent to them, or acknowledged by a recipient of
/// one they sent. Oldest first, at most `limit`, each as (the grant's project, message, when):
/// the member reads each one through the grant, whatever project it was sent in.
pub(crate) async fn changed(
    pool: &sqlx::PgPool,
    grant: &Grant,
    only: Option<Uuid>,
    since: DateTime<Utc>,
    limit: i64,
) -> AppResult<Vec<(Uuid, Uuid, DateTime<Utc>)>> {
    let rows: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
        "WITH allowed AS (SELECT id FROM authz_permitted_resources($2, $1, ARRAY(SELECT id FROM projects WHERE org_id = $2), 'read') AS allowed(id)) \
         SELECT id, max(at) AS at FROM ( \
             SELECT t.id, t.created_at AS at FROM team_messages t JOIN team_message_recipients r ON r.message_id = t.id WHERE r.recipient_id = $1 AND t.org_id = $2 AND t.created_at > $3 \
             UNION ALL SELECT t.id, r.responded_at FROM team_messages t JOIN team_message_recipients r ON r.message_id = t.id WHERE t.sender_id = $1 AND t.org_id = $2 AND r.state = 'acknowledged' AND r.responded_at > $3 \
         ) changed JOIN team_messages t USING (id) \
         WHERE ($4::uuid IS NULL OR id = $4) AND t.project_id IN (SELECT id FROM allowed) \
         GROUP BY id ORDER BY max(at) LIMIT $5",
    )
    .bind(grant.actor_id)
    .bind(grant.org_id)
    .bind(since)
    .bind(only)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, at)| (grant.project_id, id, at))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{Reach, body_matches_query, recipient_json};
    use serde_json::json;
    use uuid::Uuid;

    fn reach(connected: bool, listening: bool, failing: bool) -> Reach {
        Reach {
            id: Uuid::nil(),
            name: "Bob".into(),
            connected,
            listening,
            failing,
            receiver: None,
        }
    }

    #[test]
    fn the_sender_learns_why_no_alert_goes_out() {
        let reason = |r: Reach| r.reason().map(|(code, _)| code);
        assert_eq!(reason(reach(false, false, true)), Some("not_connected"));
        assert_eq!(reason(reach(true, false, true)), Some("no_message_events"));
        assert_eq!(reason(reach(true, true, true)), Some("delivery_failing"));
        assert_eq!(reason(reach(true, true, false)), None);
        assert!(reach(true, true, false).notified() && !reach(true, true, true).notified());
    }

    /// `notified` means only that a receiver accepted the event: the sender learns where it went.
    #[test]
    fn a_notified_receipt_says_where_the_message_lands() {
        let at = |origin: &str, url: &str| Reach {
            receiver: Some((origin.into(), url.into())),
            ..reach(true, true, false)
        };
        let landing = |r: Reach| r.landing().map(|(kind, _)| kind);
        assert_eq!(
            landing(at(
                "studio",
                "https://api.anthropic.com/v1/claude_code/routines/trig_1/fire"
            )),
            Some("claude_routine")
        );
        assert_eq!(
            landing(at("studio", "https://api.x.ai/hooks/1")),
            Some("grok_automation")
        );
        assert_eq!(
            landing(at("client", "https://chatgpt.com/hook")),
            Some("client_events")
        );
        assert_eq!(
            landing(at("studio", "https://hooks.example/1")),
            Some("webhook")
        );
        assert_eq!(
            landing(at("chat", "chat:00000000-0000-0000-0000-000000000001")),
            Some("chat_direct_message")
        );
        assert_eq!(landing(reach(true, false, false)), None);
        let routine = at(
            "studio",
            "https://api.anthropic.com/v1/claude_code/routines/trig_1/fire",
        );
        assert!(
            routine.json()["tellSender"]
                .as_str()
                .unwrap()
                .contains("not in their chat")
        );
    }

    #[test]
    fn an_acknowledgement_names_the_connection_that_sent_it() {
        let member = Uuid::nil();
        let connection = Uuid::from_u128(7);
        let seen = recipient_json(
            member,
            "Jeremiah",
            "acknowledged",
            None,
            Some(connection),
            false,
        );
        assert_eq!(seen["connectionId"], json!(connection));
        let pending = recipient_json(member, "Jeremiah", "pending", None, None, false);
        assert!(pending.get("connectionId").is_none(), "{pending}");
    }

    #[test]
    fn an_access_request_settled_by_its_grant_says_access_given() {
        let member = Uuid::nil();
        let given = recipient_json(member, "Ana", "acknowledged", None, None, true);
        assert_eq!(given["accessGiven"], true, "{given}");
        assert_eq!(given["state"], "acknowledged", "{given}");
        let dismissed = recipient_json(
            member,
            "Ana",
            "acknowledged",
            None,
            Some(Uuid::from_u128(7)),
            true,
        );
        assert!(dismissed.get("accessGiven").is_none(), "{dismissed}");
        let waiting = recipient_json(member, "Ana", "pending", None, None, true);
        assert!(waiting.get("accessGiven").is_none(), "{waiting}");
        let plain = recipient_json(member, "Ana", "acknowledged", None, None, false);
        assert!(plain.get("accessGiven").is_none(), "{plain}");
    }

    #[test]
    fn a_word_query_matches_the_body_in_any_state() {
        assert!(body_matches_query("Missing from the build", "missing"));
        assert!(body_matches_query(
            "missing from the build",
            "Missing build"
        ));
        assert!(!body_matches_query("missing", "missing build"));
        assert!(body_matches_query("anything", "a"));
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_wave1c_messages_list_get_pending_changed_and_revoked_project_isolation()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("wave1c_team_messages", |pool| async move {
            let _identity = crate::identity_fixture::Fixture::start().await?;
            let state = crate::workspace::join_smoke::state(pool.clone()).await?;
            let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
            let (project_a, project_b) = (Uuid::new_v4(), Uuid::new_v4());
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Alice'),($2,'Bob')")
                .bind(alice)
                .bind(bob)
                .execute(&mut *tx)
                .await?;
            let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(bob)
                .execute(&mut *tx)
                .await?;
            let contributor_role: Uuid = sqlx::query_scalar(
                "SELECT id FROM authz_roles WHERE org_id=$1 AND name='Contributor'",
            )
            .bind(org)
            .fetch_one(&mut *tx)
            .await?;
            for (proj, name, slug) in [(project_a, "Alpha", "alpha"), (project_b, "Beta", "beta")] {
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                    .bind(proj)
                    .bind(org)
                    .bind(name)
                    .bind(slug)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
                )
                .bind(proj)
                .bind(org)
                .bind(alice)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')",
                )
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(proj)
                .bind(bob)
                .bind(contributor_role)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;

            let mk_grant = |actor_id, project_id| crate::agent_access::Grant {
                id: Uuid::new_v4(),
                actor_id,
                org_id: org,
                project_id,
                client_id: "test".into(),
            };
            let alice_a = mk_grant(alice, project_a);
            let alice_b = mk_grant(alice, project_b);
            let bob_a = mk_grant(bob, project_a);

            let before = chrono::Utc::now() - chrono::Duration::seconds(5);
            let sent_a = super::execute(
                &state,
                &alice_a,
                "messages.send",
                &json!({"operationId":"op-a1","memberId":bob,"body":"Alpha release checklist ready"}),
            )
            .await?;
            let id_a: Uuid = serde_json::from_value(sent_a["messageId"].clone())?;
            let sent_b = super::execute(
                &state,
                &alice_b,
                "messages.send",
                &json!({"operationId":"op-b1","memberId":bob,"body":"Beta secret roadmap"}),
            )
            .await?;
            let id_b: Uuid = serde_json::from_value(sent_b["messageId"].clone())?;
            let reply_a = super::execute(
                &state,
                &bob_a,
                "messages.respond",
                &json!({"operationId":"op-reply-a1","messageId":id_a,"body":"Got it on alpha"}),
            )
            .await?;
            let reply_a_id: Uuid = serde_json::from_value(reply_a["messageId"].clone())?;

            // Bob lists inbox across both projects, tests limit/nextOffset, q filter, get, pending, changed.
            let page1 = super::execute(&state, &bob_a, "messages.list", &json!({"limit": 1})).await?;
            assert_eq!(page1["messages"].as_array().unwrap().len(), 1);
            assert_eq!(page1["nextOffset"], json!(1));
            let filtered = super::execute(&state, &bob_a, "messages.list", &json!({"q": "secret"})).await?;
            assert_eq!(filtered["messages"].as_array().unwrap().len(), 1);
            assert_eq!(filtered["messages"][0]["messageId"], json!(id_b));

            let got_a = super::execute(&state, &alice_a, "messages.get", &json!({"messageId": id_a})).await?;
            assert_eq!(got_a["replies"].as_array().unwrap().len(), 1);
            assert_eq!(got_a["replies"][0]["messageId"], json!(reply_a_id));

            let pending_before = super::pending(&pool, &bob_a).await?;
            assert_eq!(pending_before.count, 1, "only project_b message is still pending");
            assert!(pending_before.oldest_sent_at.is_some());
            let changed_before = super::changed(&pool, &bob_a, None, before, 20).await?;
            assert!(changed_before.iter().any(|(_, id, _)| *id == id_b));

            // Revoke Bob's access to project_b!
            sqlx::query(
                "DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_id=$3",
            )
            .bind(org)
            .bind(project_b)
            .bind(bob)
            .execute(&pool)
            .await?;

            // Bob must no longer see project_b in list, get, pending, or changed!
            let list_after = super::execute(&state, &bob_a, "messages.list", &json!({})).await?;
            let list_ids: Vec<&str> = list_after["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m["messageId"].as_str())
                .collect();
            assert!(list_ids.contains(&id_a.to_string().as_str()));
            assert!(!list_ids.contains(&id_b.to_string().as_str()));

            let get_revoked = super::execute(&state, &bob_a, "messages.get", &json!({"messageId": id_b})).await;
            assert!(matches!(get_revoked, Err(crate::error::AppError::NotFound)), "{get_revoked:?}");

            let pending_after = super::pending(&pool, &bob_a).await?;
            assert_eq!(pending_after.count, 0);
            assert!(pending_after.oldest_sent_at.is_none());

            let changed_after = super::changed(&pool, &bob_a, None, before, 20).await?;
            assert!(!changed_after.iter().any(|(_, id, _)| *id == id_b));
            assert!(changed_after.iter().any(|(_, id, _)| *id == id_a));
            Ok(())
        })
        .await
    }
}
