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
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

mod seal;
/// Sealing and digests, for tests that store messages as earlier Studio releases did.
#[cfg(test)]
pub(crate) use seal::{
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
        state
            .authz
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
        "messages.send" => send(&mut tx, grant, parse(args)?).await,
        "messages.list" => list(&mut tx, grant, parse(args)?).await,
        "messages.get" => get(&mut tx, grant, parse::<Get>(args)?.message_id).await,
        "messages.respond" => respond(&mut tx, grant, parse(args)?).await,
        _ => Err(AppError::Invalid("Unsupported message operation.".into())),
    }?;
    tx.commit().await?;
    Ok(result)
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
                    "{name} has no agent connected to Supabuild, so {name} sees the message only after connecting one."
                ),
            ))
        } else if !self.listening {
            Some((
                "no_message_events",
                format!(
                    "{name} sees the message the next time they use their agent with Supabuild. To reach them sooner, ask them to have their agent tell them when a teammate messages them."
                ),
            ))
        } else if self.failing {
            Some((
                "delivery_failing",
                format!(
                    "Supabuild could not reach {name}'s agent recently, so {name} may see the message only the next time they use their agent with Supabuild."
                ),
            ))
        } else {
            None
        }
    }

    fn json(&self) -> Value {
        let mut value = json!({"memberId": self.id, "name": self.name,
            "connected": self.connected, "notified": self.notified()});
        if let Some((reason, tell)) = self.reason() {
            value["reason"] = json!(reason);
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
    const LIVE: &str = "c.actor_id=m.id AND c.org_id=$2 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND c.client_id<>$5 AND ($4::uuid IS NULL OR c.id=$4)";
    let rows = sqlx::query(&format!("SELECT m.id,u.name, \
        EXISTS(SELECT 1 FROM agent_connections c WHERE {LIVE}) AS connected, \
        EXISTS(SELECT 1 FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id WHERE {LIVE} AND s.event=$3 AND (s.expires_at IS NULL OR s.expires_at>now())) AS listening, \
        NOT EXISTS(SELECT 1 FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id WHERE {LIVE} AND s.event=$3 AND (s.expires_at IS NULL OR s.expires_at>now()) AND s.last_delivery_error IS NULL) AS failing \
        FROM unnest($1::uuid[]) WITH ORDINALITY AS m(id,n) JOIN users u ON u.id=m.id ORDER BY m.n"))
        .bind(members).bind(org).bind(EVENT).bind(connection).bind(crate::signal_discovery::HANDOFF_CLIENT)
        .fetch_all(&mut *conn).await?;
    Ok(rows
        .iter()
        .map(|row| Reach {
            id: row.get("id"),
            name: row.get("name"),
            connected: row.get("connected"),
            listening: row.get("listening"),
            failing: row.get("failing"),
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

/// Pending answers and the oldest message's sent time, across readable projects.
pub(crate) struct PendingMessages {
    pub count: i64,
    pub oldest_sent_at: Option<DateTime<Utc>>,
}

/// Count and date come from the same pending-message snapshot.
pub(crate) async fn pending(pool: &sqlx::PgPool, grant: &Grant) -> AppResult<PendingMessages> {
    let row = sqlx::query(&format!("SELECT count(*) AS count,min(t.created_at) AS oldest_sent_at FROM team_message_recipients r JOIN team_messages t ON t.id=r.message_id WHERE r.recipient_id=$1 AND r.state='pending' AND t.org_id=$2 AND {}", readable("$1")))
        .bind(grant.actor_id).bind(grant.org_id)
        .fetch_one(pool).await?;
    Ok(PendingMessages {
        count: row.get("count"),
        oldest_sent_at: row.get("oldest_sent_at"),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Send {
    operation_id: String,
    body: String,
    member_id: Option<Uuid>,
    recipient_ids: Option<Vec<String>>,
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
}

/// A new message, or a reply when `reply_to` is set, from the grant's member.
struct Draft<'a> {
    /// The project the message is sent in: the sender's, or the answered message's.
    project_id: Uuid,
    operation_id: &'a str,
    body: &'a str,
    recipients: Vec<Uuid>,
    reply_to: Option<Uuid>,
}

impl Draft<'_> {
    fn content(&self) -> String {
        // A reply's recipients follow from the message it answers, so a retry after a member
        // leaves still matches.
        let recipients = self.reply_to.is_none().then_some(&self.recipients);
        json!([recipients, self.body, self.reply_to]).to_string()
    }
}

async fn send(conn: &mut PgConnection, grant: &Grant, input: Send) -> AppResult<Value> {
    let recipients = input.recipients()?;
    if recipients.contains(&grant.actor_id) {
        return Err(AppError::Invalid(
            "You cannot send a message to yourself. Remove your own member ID and send again."
                .into(),
        ));
    }
    let draft = Draft {
        project_id: grant.project_id,
        operation_id: &input.operation_id,
        body: &input.body,
        recipients,
        reply_to: None,
    };
    deliver(conn, grant, draft).await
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
    sqlx::query("INSERT INTO team_messages(id,org_id,project_id,sender_id,reply_to,body_sealed,key_version,operation_id,digest,digest_version) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(id).bind(grant.org_id).bind(draft.project_id).bind(grant.actor_id).bind(draft.reply_to)
        .bind(&sealed).bind(seal::VERSION).bind(draft.operation_id).bind(&digest).bind(seal::DIGEST_VERSION)
        .execute(&mut *conn).await?;
    sqlx::query(
        "INSERT INTO team_message_recipients(message_id,recipient_id) SELECT $1,unnest($2::uuid[])",
    )
    .bind(id)
    .bind(&draft.recipients)
    .execute(&mut *conn)
    .await?;
    receipt(conn, grant, id, &draft.recipients, false).await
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
        "Supabuild sent the message to each recipient's agent. This does not show that they read it. read messages/<messageId> shows each answer.".to_owned()
    } else {
        format!(
            "Supabuild sent the message. {} read messages/<messageId> shows each answer.",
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
    limit: Option<i64>,
    offset: Option<i64>,
}

/// The member's received messages (`box=inbox`, the default) or sent ones, newest first, from
/// every project of the organization they can still read.
async fn list(conn: &mut PgConnection, grant: &Grant, input: List) -> AppResult<Value> {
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
    let limit = input.limit.unwrap_or(20);
    let offset = input.offset.unwrap_or(0);
    // In the sent box, `state` matches a message any recipient left in that state.
    let mine = if sent {
        "t.sender_id=$2 AND ($3::text IS NULL OR EXISTS(SELECT 1 FROM team_message_recipients x WHERE x.message_id=t.id AND x.state=$3))"
    } else {
        "EXISTS(SELECT 1 FROM team_message_recipients x WHERE x.message_id=t.id AND x.recipient_id=$2 AND ($3::text IS NULL OR x.state=$3))"
    };
    let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM team_messages t WHERE t.org_id=$1 AND {mine} AND {} \
         ORDER BY t.created_at DESC,t.id DESC LIMIT $4 OFFSET $5",
        readable("$2")
    ))
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(input.state.as_deref())
    .bind(limit + 1)
    .bind(offset)
    .fetch_all(&mut *conn)
    .await?;
    let more = ids.len() as i64 > limit;
    let mut messages = Vec::new();
    for id in ids.into_iter().take(limit as usize) {
        messages.push(summary(conn, grant, id).await?);
    }
    let next = more.then(|| offset + limit);
    Ok(json!({"messages": messages, "nextOffset": next}))
}

/// One message as the member reads it: who sent it to whom, its words, and each answer.
async fn summary(conn: &mut PgConnection, grant: &Grant, id: Uuid) -> AppResult<Value> {
    let row = sqlx::query(&format!("SELECT t.id,t.sender_id,s.name AS sender,t.body,t.body_sealed,t.key_version,t.reply_to,t.created_at,p.id AS project_id,p.name AS project,p.slug AS project_slug FROM team_messages t JOIN users s ON s.id=t.sender_id JOIN projects p ON p.id=t.project_id WHERE t.id=$1 AND t.org_id=$2 AND {}", readable("$3")))
        .bind(id).bind(grant.org_id).bind(grant.actor_id)
        .fetch_optional(&mut *conn).await?.ok_or(AppError::NotFound)?;
    let recipients = sqlx::query("SELECT r.recipient_id,u.name,r.state,r.responded_at FROM team_message_recipients r JOIN users u ON u.id=r.recipient_id WHERE r.message_id=$1 ORDER BY u.name,u.id")
        .bind(id).fetch_all(&mut *conn).await?;
    let sender: Uuid = row.get("sender_id");
    let yours = recipients
        .iter()
        .find(|r| r.get::<Uuid, _>("recipient_id") == grant.actor_id);
    if sender != grant.actor_id && yours.is_none() {
        return Err(AppError::NotFound);
    }
    let to: Vec<Value> = recipients
        .iter()
        .map(|r| {
            json!({"memberId": r.get::<Uuid, _>("recipient_id"), "name": r.get::<String, _>("name"),
                   "state": r.get::<String, _>("state"),
                   "respondedAt": r.get::<Option<DateTime<Utc>>, _>("responded_at")})
        })
        .collect();
    let mut message = json!({
        "messageId": id,
        "from": {"memberId": sender, "name": row.get::<String, _>("sender")},
        "to": to,
        "body": body(id, &row)?,
        "replyTo": row.get::<Option<Uuid>, _>("reply_to"),
        "sentAt": row.get::<DateTime<Utc>, _>("created_at"),
        // `path` is the prefix `read projects` names the message's project by, built from its
        // current slug at each read. It reaches that project only from a connection that covers it.
        "sentIn": {"projectId": row.get::<Uuid, _>("project_id"), "name": row.get::<String, _>("project"),
                   "path": crate::system_mcp::project_path(&row.get::<String, _>("project_slug"))},
    });
    if let Some(yours) = yours {
        message["yourState"] = json!(yours.get::<String, _>("state"));
        if yours.get::<String, _>("state") == "pending" {
            message["answerWith"] = json!({"tool": "update", "arguments": {"path": format!("messages/{id}?key=<key>")}, "description": "Pass a reply as body, or no body to mark it as seen. Offer the person both choices in plain words: reply, or mark it as seen. Send what they say back as the reply. When they only acknowledge it (for example ok, thanks or seen), call this with no body."});
        }
    }
    Ok(message)
}

/// A message's words: opened from `body_sealed`, or the plain `body` of a message stored
/// before bodies were sealed.
fn body(id: Uuid, row: &sqlx::postgres::PgRow) -> AppResult<String> {
    match row.get::<Option<Vec<u8>>, _>("body_sealed") {
        Some(sealed) => seal::open(row.get("key_version"), id, &sealed),
        None => Ok(row.get::<Option<String>, _>("body").unwrap_or_default()),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Get {
    message_id: Uuid,
}

/// One message with the replies to it the member can read.
async fn get(conn: &mut PgConnection, grant: &Grant, id: Uuid) -> AppResult<Value> {
    let mut message = summary(conn, grant, id).await?;
    let replies: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM team_messages WHERE reply_to=$1 AND org_id=$2 ORDER BY created_at,id LIMIT 100",
    )
    .bind(id)
    .bind(grant.org_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut readable = Vec::new();
    for reply in replies {
        match summary(conn, grant, reply).await {
            Ok(reply) => readable.push(reply),
            Err(AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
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
async fn respond(conn: &mut PgConnection, grant: &Grant, input: Respond) -> AppResult<Value> {
    let row = sqlx::query(&format!("SELECT t.sender_id,t.project_id FROM team_messages t JOIN team_message_recipients r ON r.message_id=t.id AND r.recipient_id=$3 WHERE t.id=$1 AND t.org_id=$2 AND {} FOR UPDATE OF r", readable("$3")))
        .bind(input.message_id).bind(grant.org_id).bind(grant.actor_id)
        .fetch_optional(&mut *conn).await?
        .ok_or(AppError::NotFound)?;
    let Some(body) = input.body.as_deref() else {
        sqlx::query("UPDATE team_message_recipients SET state='acknowledged',responded_at=now() WHERE message_id=$1 AND recipient_id=$2 AND state='pending'")
            .bind(input.message_id).bind(grant.actor_id).execute(&mut *conn).await?;
        return get(conn, grant, input.message_id).await;
    };
    let sender: Uuid = row.get("sender_id");
    let project: Uuid = row.get("project_id");
    let others: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT u.id FROM users u JOIN memberships m ON m.user_id=u.id WHERE {MEMBER} AND u.id<>$3 \
         AND (u.id=$4 OR u.id IN (SELECT recipient_id FROM team_message_recipients WHERE message_id=$5)) ORDER BY u.id"
    ))
    .bind(grant.org_id)
    .bind(project)
    .bind(grant.actor_id)
    .bind(sender)
    .bind(input.message_id)
    .fetch_all(&mut *conn)
    .await?;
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
        body,
        recipients: others,
        reply_to: Some(input.message_id),
    };
    let receipt = deliver(conn, grant, draft).await?;
    sqlx::query("UPDATE team_message_recipients SET state='replied',responded_at=now() WHERE message_id=$1 AND recipient_id=$2 AND state='pending'")
        .bind(input.message_id).bind(grant.actor_id).execute(&mut *conn).await?;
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
    let rows: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(&format!("SELECT id,max(at) AS at FROM ( \
        SELECT t.id,t.created_at AS at FROM team_messages t JOIN team_message_recipients r ON r.message_id=t.id WHERE r.recipient_id=$1 AND t.org_id=$2 AND t.created_at>$3 \
        UNION ALL SELECT t.id,r.responded_at FROM team_messages t JOIN team_message_recipients r ON r.message_id=t.id WHERE t.sender_id=$1 AND t.org_id=$2 AND r.state='acknowledged' AND r.responded_at>$3 \
        ) changed JOIN team_messages t USING (id) WHERE ($4::uuid IS NULL OR id=$4) AND {} GROUP BY id ORDER BY max(at) LIMIT $5", readable("$1")))
        .bind(grant.actor_id).bind(grant.org_id).bind(since).bind(only).bind(limit)
        .fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|(id, at)| (grant.project_id, id, at))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::Reach;
    use uuid::Uuid;

    fn reach(connected: bool, listening: bool, failing: bool) -> Reach {
        Reach {
            id: Uuid::nil(),
            name: "Bob".into(),
            connected,
            listening,
            failing,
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
}
