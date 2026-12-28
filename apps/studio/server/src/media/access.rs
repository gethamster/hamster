//! Where an item is attached, who may see or change that, and attaching and detaching.
use super::{Item, State, kind};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::Serialize;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// What an item attaches to. Every target is in the item's project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TargetRef {
    Thread(Uuid),
    /// An Our Git submission (`submission:<id>`) or a GitHub change (`github:<repo>:<n>`).
    Change(String),
    /// A Releases build id (64 hexadecimal characters).
    Release(String),
    /// A Chief conversation (`conversation:<id>`). Never accepted by [`TargetRef::parse`].
    Conversation(Uuid),
}

impl TargetRef {
    /// `thread:<id>`, `change:<changeId>` or `release:<buildId>`.
    pub(crate) fn parse(target: &str) -> AppResult<Self> {
        let refused = || {
            AppError::Invalid(
                "Name the target as thread:<id>, change:<changeId> or release:<buildId>.".into(),
            )
        };
        let (kind, id) = target.split_once(':').ok_or_else(refused)?;
        if kind == "conversation" {
            return Err(refused());
        }
        Self::from_parts(kind, id).ok_or_else(refused)
    }

    pub(crate) fn from_parts(kind: &str, id: &str) -> Option<Self> {
        match kind {
            "thread" => id.parse().ok().map(Self::Thread),
            "change" => {
                let parts: Vec<&str> = id.split(':').collect();
                let valid = match parts.as_slice() {
                    ["submission", id] => id.parse::<Uuid>().is_ok(),
                    ["github", repository, number] => {
                        repository.parse::<i64>().is_ok_and(|id| id > 0)
                            && number.parse::<u64>().is_ok_and(|n| n > 0)
                    }
                    _ => false,
                };
                valid.then(|| Self::Change(id.to_owned()))
            }
            "release" => (id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .then(|| Self::Release(id.to_ascii_lowercase())),
            "conversation" => id.parse().ok().map(Self::Conversation),
            _ => None,
        }
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Thread(_) => "thread",
            Self::Change(_) => "change",
            Self::Release(_) => "release",
            Self::Conversation(_) => "conversation",
        }
    }

    pub(crate) fn id(&self) -> String {
        match self {
            Self::Thread(id) | Self::Conversation(id) => id.to_string(),
            Self::Change(id) | Self::Release(id) => id.clone(),
        }
    }
}

impl std::fmt::Display for TargetRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.kind(), self.id())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Side {
    Before,
    After,
}

impl Side {
    pub(crate) fn parse(side: &str) -> AppResult<Self> {
        match side {
            "before" => Ok(Self::Before),
            "after" => Ok(Self::After),
            _ => Err(AppError::Invalid(
                "Set side to before or after, or leave it out.".into(),
            )),
        }
    }
    fn as_str(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::After => "after",
        }
    }
}

/// How an attachment was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Upload,
    Walkthrough,
    Local,
    Composer,
    Chief,
}

impl Source {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Walkthrough => "walkthrough",
            Self::Local => "local",
            Self::Composer => "composer",
            Self::Chief => "chief",
        }
    }
}

/// One attachment to make.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub(crate) target: TargetRef,
    pub(crate) side: Option<Side>,
    pub(crate) pair: Option<String>,
    pub(crate) source: Source,
    /// A walkthrough item's sandbox generation and index (0 to 7).
    pub(crate) walkthrough: Option<(i64, u8)>,
    /// A change's head when the item was attached. Left out, an Our Git submission's
    /// recorded head is used.
    pub(crate) head_sha: Option<String>,
}

impl Target {
    /// A plain attachment, with no side, pair or walkthrough place.
    pub(crate) fn new(target: TargetRef, source: Source) -> Self {
        Self {
            target,
            side: None,
            pair: None,
            source,
            walkthrough: None,
            head_sha: None,
        }
    }
}

/// A live attachment, as reads list it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Attachment {
    pub(crate) id: Uuid,
    pub(crate) media_id: Uuid,
    /// `thread:<id>`, `change:<changeId>` or `release:<buildId>`.
    pub(crate) target: String,
    pub(crate) side: Option<String>,
    pub(crate) pair: Option<String>,
    pub(crate) source: String,
    pub(crate) head_sha: Option<String>,
    pub(crate) attached_by: Uuid,
    pub(crate) attached_at: chrono::DateTime<chrono::Utc>,
}

pub(super) const ATTACHMENT_COLUMNS: &str =
    "id,media_id,target_kind,target_id,side,pair,source,head_sha,attached_by,attached_at";

pub(super) fn attachment(row: &sqlx::postgres::PgRow) -> Attachment {
    Attachment {
        id: row.get("id"),
        media_id: row.get("media_id"),
        target: format!(
            "{}:{}",
            row.get::<String, _>("target_kind"),
            row.get::<String, _>("target_id")
        ),
        side: row.get("side"),
        pair: row.get("pair"),
        source: row.get("source"),
        head_sha: row.get("head_sha"),
        attached_by: row.get("attached_by"),
        attached_at: row.get("attached_at"),
    }
}

/// What someone wants to do with a target's media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// See the target's media.
    Read,
    /// Attach media to the target, or detach any of its media.
    Comment,
}

/// Whether `actor` may `access` the media of `target` in `project`.
///
/// - A thread: `read` or `comment` on the thread, which must be in the project.
/// - A change: what the change's own detail requires to see it; attaching also needs
///   `comment` on the project.
/// - A release build: the Releases page's own rule, `manage_org`.
pub(crate) async fn allows(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    target: &TargetRef,
    access: Access,
) -> AppResult<bool> {
    match target {
        TargetRef::Thread(thread) => {
            let owner: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
                "SELECT org_id,project_id FROM resources WHERE id=$1 AND kind='thread'",
            )
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?;
            if owner != Some((org, Some(project))) {
                return Ok(false);
            }
            let action = match access {
                Access::Read => "read",
                Access::Comment => "comment",
            };
            Ok(state
                .authz
                .permissions(actor, org, *thread, &[action])
                .await?
                .allows(action))
        }
        TargetRef::Change(change) => {
            if !crate::source::changes::readable(state, actor, org, project, change).await? {
                return Ok(false);
            }
            Ok(access == Access::Read
                || state
                    .authz
                    .permissions(actor, org, project, &["comment"])
                    .await?
                    .allows("comment"))
        }
        TargetRef::Release(_) => Ok(state
            .authz
            .permissions(actor, org, org, &["manage_org"])
            .await?
            .allows("manage_org")),
        TargetRef::Conversation(conversation) => {
            let owner: Option<(Uuid, Option<Uuid>, Uuid)> = sqlx::query_as(
                "SELECT org_id,project_id,creator_id FROM agent_conversations WHERE id=$1",
            )
            .bind(conversation)
            .fetch_optional(&state.pool)
            .await?;
            let Some((conv_org, conv_project, creator_id)) = owner else {
                return Ok(false);
            };
            if conv_org != org || conv_project != Some(project) {
                return Ok(false);
            }
            if actor != creator_id {
                // Attaching or detaching conversation media stays strictly creator-only.
                if access != Access::Read {
                    return Ok(false);
                }
                // Only conversations proven shared in an active non-DM Slack channel for the
                // same org may be read by teammates; private DMs (`D…`) and personal Studio
                // Web Chief conversations (no `chat_asks` row) remain creator-only.
                let shared_in_channel: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT 1
                        FROM chat_asks a
                        JOIN chat_installs i ON i.id = a.install_id
                        WHERE a.invocation_id = $1
                          AND i.org_id = $2
                          AND i.revoked_at IS NULL
                          AND i.provider = 'slack'
                          AND LEFT(a.conversation_id, 1) <> 'D'
                    )",
                )
                .bind(conversation)
                .bind(org)
                .fetch_one(&state.pool)
                .await?;
                if !shared_in_channel {
                    return Ok(false);
                }
                // Fail closed unless the reader has an active, non-suspended org membership
                // and `read` permission on the conversation's project.
                let active_member: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT 1
                        FROM memberships
                        WHERE org_id = $1
                          AND user_id = $2
                          AND active
                          AND suspended_at IS NULL
                    )",
                )
                .bind(org)
                .bind(actor)
                .fetch_one(&state.pool)
                .await?;
                if !active_member {
                    return Ok(false);
                }
                return Ok(state
                    .authz
                    .permissions(actor, org, project, &["read"])
                    .await?
                    .allows("read"));
            }
            let action = match access {
                Access::Read => "read",
                Access::Comment => "comment",
            };
            Ok(state
                .authz
                .permissions(actor, org, *conversation, &[action])
                .await?
                .allows(action)
                && state
                    .authz
                    .permissions(actor, org, project, &["read"])
                    .await?
                    .allows("read"))
        }
    }
}

/// The item's live attachments, oldest first.
pub(crate) async fn attachments(state: &AppState, media: Uuid) -> AppResult<Vec<Attachment>> {
    let rows = sqlx::query(&format!(
        "SELECT {ATTACHMENT_COLUMNS} FROM media_attachments WHERE media_id=$1 AND removed_at IS NULL ORDER BY attached_at,id"
    ))
    .bind(media)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows.iter().map(attachment).collect())
}

/// Whether `actor` may see `item`: anyone who can read at least one target it is attached
/// to, or, while it has no attachment, only its uploader. An item a thread has only from a
/// message in a discussion or on a document also needs `read` there ([`super::withheld`]).
pub(crate) async fn can_read(state: &AppState, actor: Uuid, item: &Item) -> AppResult<bool> {
    let targets: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT target_kind,target_id,source FROM media_attachments WHERE media_id=$1 AND removed_at IS NULL ORDER BY (target_kind<>'thread'),attached_at",
    )
    .bind(item.id)
    .fetch_all(&state.pool)
    .await?;
    if targets.is_empty() {
        return Ok(actor == item.uploader);
    }
    for (kind, id, source) in targets {
        let Some(target) = TargetRef::from_parts(&kind, &id) else {
            continue;
        };
        if !allows(state, actor, item.org, item.project, &target, Access::Read).await? {
            continue;
        }
        if let TargetRef::Thread(thread) = target
            && source == Source::Composer.as_str()
            && super::withheld(
                state,
                item.org,
                &[item.id],
                super::Readers::Members(&[actor]),
            )
            .await?
            .contains(&(item.id, thread))
        {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

/// Attaches `item` to `target` for `actor`, who needs [`Access::Comment`] on the target and
/// must be able to see the item (its uploader, or a reader of one of its targets). An item
/// already attached there keeps its attachment, so a retry is safe.
///
/// Attaching to an Our Git submission also attaches the item to the submission's thread
/// when `actor` may comment there, in the same transaction, so the thread's timeline shows
/// it. The result lists the requested attachment first.
pub(crate) async fn attach(
    state: &AppState,
    actor: Uuid,
    media: Uuid,
    target: Target,
) -> AppResult<Vec<Attachment>> {
    let item = super::item(state, media).await?;
    if item.state == State::Deleted
        || !(actor == item.uploader || can_read(state, actor, &item).await?)
    {
        return Err(AppError::NotFound);
    }
    let targets = with_change_thread(state, actor, &item, target).await?;
    let mut tx = state.pool.begin().await?;
    lock_organization(&mut tx, &[media]).await?;
    let mut made = Vec::with_capacity(targets.len());
    // Take the thread quota lock before the media row, as a direct thread attach does, then restore the requested order.
    for target in targets.iter().rev() {
        made.push(attach_in_tx(&mut tx, &item, actor, target).await?);
    }
    made.reverse();
    // An item already `ready` before it is attached to a thread still emits `thread_activity`
    // (`kind='media'`), idempotently (`operation_id = media:<media>:<thread>`), matching `finish`.
    if targets
        .iter()
        .any(|target| matches!(target.target, TargetRef::Thread(_)))
    {
        crate::thread_conversation::record_media(&mut tx, media).await?;
    }
    tx.commit().await?;
    Ok(made)
}

/// `target`, checked for `actor`, and for an Our Git submission its recorded head and,
/// where `actor` may comment, an attachment to its thread.
pub(crate) async fn with_change_thread(
    state: &AppState,
    actor: Uuid,
    item: &Item,
    mut target: Target,
) -> AppResult<Vec<Target>> {
    if !allows(
        state,
        actor,
        item.org,
        item.project,
        &target.target,
        Access::Comment,
    )
    .await?
    {
        // A target the actor cannot see is not found; one they read but may not comment on
        // is forbidden.
        let readable = allows(
            state,
            actor,
            item.org,
            item.project,
            &target.target,
            Access::Read,
        )
        .await?;
        return Err(if readable {
            AppError::Forbidden
        } else {
            AppError::NotFound
        });
    }
    if let Some(pair) = &target.pair {
        kind::pair(pair)?;
    }
    if let Some(sha) = &target.head_sha {
        target.head_sha = Some(kind::head_sha(sha)?);
    }
    if !matches!(target.target, TargetRef::Change(_)) && target.head_sha.is_some() {
        return Err(AppError::Invalid(
            "Only a change takes a head commit.".into(),
        ));
    }
    let mut targets = vec![];
    if let TargetRef::Change(change) = &target.target {
        if let Some(submission) = change
            .strip_prefix("submission:")
            .and_then(|id| id.parse::<Uuid>().ok())
        {
            let recorded: Option<(Uuid, String)> = sqlx::query_as(
                "SELECT thread_id,head_sha FROM source_submissions WHERE id=$1 AND project_id=$2",
            )
            .bind(submission)
            .bind(item.project)
            .fetch_optional(&state.pool)
            .await?;
            if let Some((thread, head)) = recorded {
                if target.head_sha.is_none() {
                    target.head_sha = kind::head_sha(&head).ok();
                }
                let thread = TargetRef::Thread(thread);
                if allows(
                    state,
                    actor,
                    item.org,
                    item.project,
                    &thread,
                    Access::Comment,
                )
                .await?
                {
                    targets.push(Target {
                        target: thread,
                        head_sha: None,
                        ..target.clone()
                    });
                }
            }
        } else if let Some((provider, repo_id, change_id)) = external_change_key(change) {
            let recorded: Option<Uuid> = sqlx::query_scalar(
                "SELECT thread_id FROM thread_external_changes WHERE project_id=$1 AND provider=$2 AND external_repository_id=$3 AND external_change_id=$4",
            )
            .bind(item.project)
            .bind(provider)
            .bind(repo_id)
            .bind(change_id)
            .fetch_optional(&state.pool)
            .await?;
            if let Some(thread) = recorded {
                let thread = TargetRef::Thread(thread);
                if allows(
                    state,
                    actor,
                    item.org,
                    item.project,
                    &thread,
                    Access::Comment,
                )
                .await?
                {
                    targets.push(Target {
                        target: thread,
                        head_sha: None,
                        ..target.clone()
                    });
                }
            }
        }
    }
    targets.insert(0, target);
    Ok(targets)
}

/// Parses an external change id (`<provider>:<repositoryId>:<changeId>`) when its provider is
/// an external Git host.
fn external_change_key(change: &str) -> Option<(&str, &str, &str)> {
    let mut parts = change.split(':');
    let (Some(provider), Some(repo), Some(number), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    (provider == "github" && !repo.is_empty() && !number.is_empty())
        .then_some((provider, repo, number))
}

/// Inserts the attachment (or returns the live one) inside `conn`'s transaction. A thread
/// keeps at most [`kind::THREAD_ITEMS`] live items and [`kind::THREAD_BYTES`] bytes.
pub(crate) async fn attach_in_tx(
    conn: &mut PgConnection,
    item: &Item,
    actor: Uuid,
    target: &Target,
) -> AppResult<Attachment> {
    let (kind_name, id) = (target.target.kind(), target.target.id());
    if let TargetRef::Thread(thread) = &target.target {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("media-thread:{thread}"))
            .execute(&mut *conn)
            .await?;
        let (items, bytes): (i64, i64) = sqlx::query_as(
            "SELECT count(*),COALESCE(sum(m.size),0)::bigint FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE a.target_kind='thread' AND a.target_id=$1 AND a.removed_at IS NULL AND m.state<>'deleted' AND m.id<>$2",
        )
        .bind(&id)
        .bind(item.id)
        .fetch_one(&mut *conn)
        .await?;
        if items >= kind::THREAD_ITEMS || bytes + item.size > kind::THREAD_BYTES {
            return Err(AppError::Invalid(
                "This thread holds its limit of 500 media items or 2 GiB. Remove an item from the thread first.".into(),
            ));
        }
    }
    if let TargetRef::Conversation(conversation) = &target.target {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("media-conversation:{conversation}"))
            .execute(&mut *conn)
            .await?;
        let items: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE a.target_kind='conversation' AND a.target_id=$1 AND a.removed_at IS NULL AND m.state<>'deleted' AND m.id<>$2",
        )
        .bind(&id)
        .bind(item.id)
        .fetch_one(&mut *conn)
        .await?;
        if items >= super::chief::CONVERSATION_ITEMS {
            return Err(AppError::Invalid(
                "This conversation holds its limit of 20 prototypes. Start a new conversation to create more.".into(),
            ));
        }
    }
    let live = sqlx::query(
        "UPDATE media SET expires_at=CASE WHEN state='ready' THEN NULL ELSE expires_at END
         WHERE id=$1 AND state<>'deleted'",
    )
    .bind(item.id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if live == 0 {
        return Err(AppError::NotFound);
    }
    let (generation, index) = target
        .walkthrough
        .map_or((None, None), |(generation, index)| {
            (Some(generation), Some(i64::from(index)))
        });
    let inserted = sqlx::query(&format!(
        "INSERT INTO media_attachments(id,media_id,target_kind,target_id,side,pair,source,generation,walkthrough_index,head_sha,attached_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT (media_id,target_kind,target_id) WHERE removed_at IS NULL DO NOTHING RETURNING {ATTACHMENT_COLUMNS}"
    ))
    .bind(Uuid::new_v4())
    .bind(item.id)
    .bind(kind_name)
    .bind(&id)
    .bind(target.side.map(Side::as_str))
    .bind(target.pair.as_deref())
    .bind(target.source.as_str())
    .bind(generation)
    .bind(index)
    .bind(target.head_sha.as_deref())
    .bind(actor)
    .fetch_optional(&mut *conn)
    .await?;
    let changed = match inserted {
        Some(_) => true,
        None => super::sent::again(conn, item.id, target).await?,
    };
    if changed && item.state == State::Ready {
        super::layout::changed(conn, &[item.id]).await?;
    }
    let row = match inserted {
        Some(row) => row,
        None => sqlx::query(&format!(
            "SELECT {ATTACHMENT_COLUMNS} FROM media_attachments WHERE media_id=$1 AND target_kind=$2 AND target_id=$3 AND removed_at IS NULL"
        ))
        .bind(item.id)
        .bind(kind_name)
        .bind(&id)
        .fetch_one(&mut *conn)
        .await?,
    };
    Ok(attachment(&row))
}

/// The item an attachment belongs to, live or removed, with no access check.
pub(crate) async fn attachment_media(state: &AppState, attachment: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar("SELECT media_id FROM media_attachments WHERE id=$1")
        .bind(attachment)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)
}

/// The outcome of a detach.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Detached {
    pub(crate) attachment_id: Uuid,
    pub(crate) media_id: Uuid,
    /// The item lost its last attachment: it is deleted now, every link to it stops working,
    /// and the sweeper deletes its stored files within 24 hours.
    pub(crate) media_deleted: bool,
}

/// Locks the organization row of each of `ids` as a foreign key check does (`FOR KEY SHARE`),
/// before the transaction locks a media row, a thread's media quota or a project's clock.
///
/// A second update of a media row in one transaction checks its organization again, which
/// waits for a guarded change (`check_in_tx`, `FOR UPDATE`). A guarded change may itself attach
/// or detach media, so every writer takes the organization first and neither waits for the
/// other's later locks.
pub(super) async fn lock_organization(conn: &mut PgConnection, ids: &[Uuid]) -> AppResult<()> {
    sqlx::query("SELECT 1 FROM organizations WHERE id IN (SELECT org_id FROM media WHERE id=ANY($1)) ORDER BY id FOR KEY SHARE")
        .bind(ids)
        .execute(conn)
        .await?;
    Ok(())
}

/// Removes `media`'s live attachments, or only `attachment`, and deletes the item when none is
/// left. Returns what it was detached from.
async fn remove(
    conn: &mut PgConnection,
    actor: Uuid,
    media: Uuid,
    attachment: Option<Uuid>,
) -> AppResult<Vec<TargetRef>> {
    lock_organization(conn, &[media]).await?;
    // Lock separately so the next statement sees attachments committed while this one waits.
    sqlx::query("SELECT state FROM media WHERE id=$1 FOR UPDATE")
        .bind(media)
        .execute(&mut *conn)
        .await?;
    let removed: Vec<(String, String)> = sqlx::query_as(
        "UPDATE media_attachments SET removed_at=now(),removed_by=$2 WHERE media_id=$1 AND ($3::uuid IS NULL OR id=$3) AND removed_at IS NULL RETURNING target_kind,target_id",
    )
    .bind(media)
    .bind(actor)
    .bind(attachment)
    .fetch_all(&mut *conn)
    .await?;
    let deleted = sqlx::query(
        "UPDATE media SET state='deleted',deleted_at=now(),expires_at=NULL WHERE id=$1 AND state<>'deleted' AND NOT EXISTS(SELECT 1 FROM media_attachments WHERE media_id=$1 AND removed_at IS NULL)",
    )
    .bind(media)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0;
    super::layout::changed(conn, &[media]).await?;
    if deleted {
        tracing::info!(%media, "A media item loses its last attachment and is deleted");
    }
    Ok(removed
        .iter()
        .filter_map(|(kind, id)| TargetRef::from_parts(kind, id))
        .collect())
}

/// Detaches `media` from everything inside `conn`'s transaction, which deletes it, for a
/// caller that replaces it and has checked `actor`'s access. A [`detach`] here would run on a
/// second connection and wait for the locks this transaction holds. Once committed, the caller
/// passes what this returns to [`after_detach`].
pub(crate) async fn detach_all_in_tx(
    conn: &mut PgConnection,
    actor: Uuid,
    media: Uuid,
) -> AppResult<Vec<TargetRef>> {
    remove(conn, actor, media, None).await
}

/// Follows a committed detach of `media` from `targets`: a copy of it in Slack goes too.
pub(crate) fn after_detach(state: &AppState, media: Uuid, targets: &[TargetRef]) {
    for target in targets {
        if let TargetRef::Thread(thread) = target {
            crate::chat::thread_list::spawn_media_cleanup(state, *thread, media);
        }
    }
}

/// Removes one attachment, for the item's uploader or anyone who may comment on the
/// target. When the last attachment goes, the item is deleted at once. Removing an
/// attachment already removed answers the same, so a retry is safe.
pub(crate) async fn detach(state: &AppState, actor: Uuid, attachment: Uuid) -> AppResult<Detached> {
    let row = sqlx::query(
        "SELECT a.media_id,a.target_kind,a.target_id,a.removed_at IS NOT NULL AS removed FROM media_attachments a WHERE a.id=$1",
    )
    .bind(attachment)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let media: Uuid = row.get("media_id");
    let item = super::item(state, media).await?;
    let target = TargetRef::from_parts(row.get("target_kind"), row.get("target_id"))
        .ok_or(AppError::NotFound)?;
    if actor != item.uploader
        && !allows(
            state,
            actor,
            item.org,
            item.project,
            &target,
            Access::Comment,
        )
        .await?
    {
        return Err(
            if allows(state, actor, item.org, item.project, &target, Access::Read).await? {
                AppError::Forbidden
            } else {
                AppError::NotFound
            },
        );
    }
    let mut tx = state.pool.begin().await?;
    remove(&mut tx, actor, media, Some(attachment)).await?;
    let gone: bool = sqlx::query_scalar("SELECT state='deleted' FROM media WHERE id=$1")
        .bind(media)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    after_detach(state, media, &[target]);
    Ok(Detached {
        attachment_id: attachment,
        media_id: media,
        media_deleted: gone,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_name_a_thread_change_or_release_build() {
        let thread = Uuid::new_v4();
        assert_eq!(
            TargetRef::parse(&format!("thread:{thread}")).unwrap(),
            TargetRef::Thread(thread)
        );
        let submission = format!("change:submission:{thread}");
        assert_eq!(
            TargetRef::parse(&submission).unwrap().to_string(),
            submission
        );
        assert_eq!(
            TargetRef::parse("change:github:12:7").unwrap(),
            TargetRef::Change("github:12:7".into())
        );
        let build = "AB".repeat(32);
        assert_eq!(
            TargetRef::parse(&format!("release:{build}")).unwrap(),
            TargetRef::Release(build.to_ascii_lowercase())
        );
        for bad in [
            "thread:nope",
            "change:thread:1",
            "change:github:0:1",
            "change:submission:x",
            "release:abc",
            "issue:1",
            "thread",
        ] {
            assert!(TargetRef::parse(bad).is_err(), "{bad}");
        }
    }
}
