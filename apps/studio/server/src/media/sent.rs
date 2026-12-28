//! Which readers of a thread see an item sent in one of its messages.
//!
//! The composer attaches a message's images and videos to the thread, wherever on the thread
//! the message was written. A message in a discussion or on a document can have fewer readers
//! than the thread, and its media has the same ones: an item sent only in such messages shows
//! to people who may read at least one of those places. An item that was also sent on the
//! thread itself, or put there in another way, shows to everyone who reads the thread.
//!
//! The places come from the messages themselves (`provenance.mediaIds` and `context_id`), so
//! nothing else is stored. A message and its attachments are written in one transaction.
use super::{Source, Target, TargetRef};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use sqlx::PgConnection;
use std::collections::HashSet;
use uuid::Uuid;

/// Live composer attachments of the items `$1` that the thread's own conversation does not
/// hold, in a message or a comment: the item, its thread, and the discussions and documents it
/// was sent in. No place at all means that nothing says any more who it was for, such as after
/// its message was deleted, so nobody gets it. Each thread's messages and comments are read once,
/// however many items are asked about.
const PLACES: &str = "WITH asked AS (\
       SELECT a.media_id,CASE WHEN a.target_kind='thread' THEN a.target_id::uuid END AS thread_id \
       FROM media_attachments a \
       WHERE a.media_id=ANY($1) AND a.target_kind='thread' AND a.source='composer' AND a.removed_at IS NULL), \
     threads AS (SELECT DISTINCT thread_id FROM asked), \
     held AS (\
       SELECT m.thread_id,m.context_id,item.id FROM threads JOIN workspace_messages m ON m.thread_id=threads.thread_id \
         CROSS JOIN LATERAL jsonb_array_elements_text(CASE WHEN jsonb_typeof(m.provenance->'mediaIds')='array' THEN m.provenance->'mediaIds' END) AS item(id) \
       UNION ALL \
       SELECT e.thread_id,NULL::uuid,item.id FROM threads JOIN thread_activity e ON e.thread_id=threads.thread_id AND e.kind='comment' AND e.subject_kind IS NULL \
         CROSS JOIN LATERAL jsonb_array_elements_text(CASE WHEN jsonb_typeof(e.data->'mediaIds')='array' THEN e.data->'mediaIds' END) AS item(id)) \
     SELECT asked.media_id,asked.thread_id,\
       COALESCE(array_agg(DISTINCT held.context_id) FILTER (WHERE held.context_id IS NOT NULL),'{}'::uuid[]) AS places \
     FROM asked LEFT JOIN held ON held.thread_id=asked.thread_id AND held.id=asked.media_id::text \
     GROUP BY asked.media_id,asked.thread_id \
     HAVING count(*) FILTER (WHERE held.id IS NOT NULL AND held.context_id IS NULL)=0";

/// Whom a thread's media is shown to.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Readers<'a> {
    /// Each of these members.
    Members(&'a [Uuid]),
    /// Everyone who may read the thread: a shared channel, or the thread's delivery agent.
    Thread,
}

/// The items among `media` that `readers` may not all see on a thread, each with that thread.
pub(crate) async fn withheld(
    state: &AppState,
    org: Uuid,
    media: &[Uuid],
    readers: Readers<'_>,
) -> AppResult<HashSet<(Uuid, Uuid)>> {
    let mut withheld = HashSet::new();
    if media.is_empty() {
        return Ok(withheld);
    }
    let sent: Vec<(Uuid, Uuid, Vec<Uuid>)> = sqlx::query_as(PLACES)
        .bind(media)
        .fetch_all(&state.pool)
        .await?;
    if sent.is_empty() {
        return Ok(withheld);
    }
    match readers {
        Readers::Members(members) => {
            let mut places: Vec<Uuid> = sent
                .iter()
                .flat_map(|(_, _, places)| places)
                .copied()
                .collect();
            places.sort_unstable();
            places.dedup();
            for member in members {
                let mut open: HashSet<Uuid> = HashSet::new();
                for chunk in places.chunks(500) {
                    open.extend(
                        state
                            .authz
                            .filter_visible(*member, org, chunk.to_vec(), "read")
                            .await?,
                    );
                }
                withheld.extend(
                    sent.iter()
                        .filter(|(_, _, places)| !places.iter().any(|place| open.contains(place)))
                        .map(|(media, thread, _)| (*media, *thread)),
                );
            }
        }
        Readers::Thread => {
            let mut conn = state.pool.acquire().await?;
            for (media, thread, places) in sent {
                let mut open = false;
                for place in places {
                    if follows_thread(state, &mut conn, org, place, thread).await? {
                        open = true;
                        break;
                    }
                }
                if !open {
                    withheld.insert((media, thread));
                }
            }
        }
    }
    Ok(withheld)
}

/// Whether everyone who reads `thread` may read `place` on it. A plain read: it takes no lock.
async fn follows_thread(
    state: &AppState,
    conn: &mut PgConnection,
    org: Uuid,
    place: Uuid,
    thread: Uuid,
) -> AppResult<bool> {
    match state
        .authz
        .ensure_audience_subset_in_tx(conn, org, place, thread)
        .await
    {
        Ok(()) => Ok(true),
        Err(AppError::Conflict(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// An item already on `target` is put there again; whether that can change who sees it. A
/// message can give it more places. Someone who puts it on the thread itself shows it to every
/// reader from now on, as anything else put there does.
pub(super) async fn again(
    conn: &mut PgConnection,
    media: Uuid,
    target: &Target,
) -> AppResult<bool> {
    let TargetRef::Thread(thread) = &target.target else {
        return Ok(false);
    };
    if target.source == Source::Composer {
        return Ok(true);
    }
    let opened = sqlx::query(&format!(
        "UPDATE media_attachments SET source=$3 WHERE media_id=ANY($1) AND target_kind='thread' AND target_id=$2::uuid::text \
           AND removed_at IS NULL AND source='composer' \
           AND EXISTS(SELECT 1 FROM ({PLACES}) sent WHERE sent.thread_id=$2::uuid)"
    ))
    .bind(&[media][..])
    .bind(thread)
    .bind(target.source.as_str())
    .execute(conn)
    .await?;
    Ok(opened.rows_affected() > 0)
}
