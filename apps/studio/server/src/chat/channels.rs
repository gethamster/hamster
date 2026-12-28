//! Per-channel ambient policy (features/slack-and-teams-team-bots.md, sections 6 and 7).
//!
//! A channel is `on` unless an operator sets it. `off` keeps the bot out of ambient engagement
//! (no buffering, no decisions); `shadow` runs every decision and records it but posts nothing;
//! `on` posts. A mute does the same as `off` for one channel or one thread, for a while or for
//! good, and each person who mentions the bot there gets one private note per mute. Mentions are
//! answered in every mode, direct messages in every mode and under every mute. Delivery cards
//! (`notice`) post under both.
use super::{Provider, setup};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// SQL for "this burst's channel and thread are not muted", for a query on `chat_ambient_messages m`.
pub(super) const NOT_MUTED: &str = "NOT EXISTS (SELECT 1 FROM chat_mutes x WHERE x.install_id=m.install_id AND x.conversation_id=m.conversation_id \
     AND (x.thread_id='' OR x.thread_id=m.thread_id) AND (x.expires_at IS NULL OR x.expires_at>now()))";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Shadow,
    On,
}

impl Mode {
    pub(crate) fn parse(word: &str) -> Option<Self> {
        match word {
            "off" => Some(Self::Off),
            "shadow" => Some(Self::Shadow),
            "on" => Some(Self::On),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shadow => "shadow",
            Self::On => "on",
        }
    }
}

/// Why a decision must not post, or `None` when it may. Checked before the decision is recorded
/// and again just before the post. `off` and a mute win over `shadow`.
pub(crate) fn suppression(mode: Mode, muted: bool) -> Option<&'static str> {
    match (mode, muted) {
        (Mode::Off, _) => Some("channel_ambient_off"),
        (_, true) => Some("muted"),
        (Mode::Shadow, false) => Some("channel_ambient_shadow"),
        (Mode::On, false) => None,
    }
}

/// The channel's mode. A channel with no row is `on`.
pub(crate) async fn mode(pool: &PgPool, install: Uuid, conversation: &str) -> AppResult<Mode> {
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT ambient FROM chat_channels WHERE install_id=$1 AND conversation_id=$2",
    )
    .bind(install)
    .bind(conversation)
    .fetch_optional(pool)
    .await?;
    Ok(stored.as_deref().and_then(Mode::parse).unwrap_or(Mode::On))
}

pub(crate) async fn set_mode(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
    mode: Mode,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO chat_channels(install_id,conversation_id,ambient) VALUES($1,$2,$3) \
         ON CONFLICT (install_id,conversation_id) DO UPDATE SET ambient=EXCLUDED.ambient, updated_at=now()",
    )
    .bind(install)
    .bind(conversation)
    .bind(mode.as_str())
    .execute(pool)
    .await?;
    Ok(())
}

/// Whether the channel, or the thread in it, is muted now. An expired mute does not count.
pub(crate) async fn muted(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
    thread: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_mutes WHERE install_id=$1 AND conversation_id=$2 \
           AND (thread_id='' OR thread_id=$3) AND (expires_at IS NULL OR expires_at>now()))",
    )
    .bind(install)
    .bind(conversation)
    .bind(thread)
    .fetch_one(pool)
    .await?)
}

/// The live mute that covers this thread, as its own thread id (`""` for the channel) and when it
/// was set. A thread mute and a channel mute may both cover it: the newest is returned.
pub(crate) async fn muting(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
    thread: &str,
) -> AppResult<Option<(String, DateTime<Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT thread_id,created_at FROM chat_mutes WHERE install_id=$1 AND conversation_id=$2 \
           AND (thread_id='' OR thread_id=$3) AND (expires_at IS NULL OR expires_at>now()) \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(install)
    .bind(conversation)
    .bind(thread)
    .fetch_optional(pool)
    .await?)
}

/// Says whether this person already got the unmute note for this mute, and records that they now
/// have. True once per person per mute: a newer mute starts over.
pub(crate) async fn first_mute_note(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
    mute: &(String, DateTime<Utc>),
    user: &str,
) -> AppResult<bool> {
    Ok(sqlx::query(
        "INSERT INTO chat_mute_notes(install_id,conversation_id,thread_id,external_user_id) VALUES($1,$2,$3,$4) \
         ON CONFLICT (install_id,conversation_id,thread_id,external_user_id) DO UPDATE SET noted_at=now() \
           WHERE chat_mute_notes.noted_at < $5",
    )
    .bind(install)
    .bind(conversation)
    .bind(&mute.0)
    .bind(user)
    .bind(mute.1)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Mutes a channel (`thread` is `None`) or one thread until `expires`, or for good.
pub(crate) async fn mute(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
    thread: Option<&str>,
    expires: Option<DateTime<Utc>>,
    by: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO chat_mutes(install_id,conversation_id,thread_id,expires_at,muted_by) VALUES($1,$2,$3,$4,$5) \
         ON CONFLICT (install_id,conversation_id,thread_id) DO UPDATE SET expires_at=EXCLUDED.expires_at, muted_by=EXCLUDED.muted_by, created_at=now()",
    )
    .bind(install)
    .bind(conversation)
    .bind(thread.unwrap_or_default())
    .bind(expires)
    .bind(by)
    .execute(pool)
    .await?;
    if thread.is_none()
        && let Err(error) =
            super::ambient::offer::record_mute_feedback(pool, install, conversation).await
    {
        tracing::warn!(%install, conversation, %error, "could not record mute calibration feedback");
    }
    Ok(())
}

/// Removes a mute. Returns whether there was one.
pub(crate) async fn unmute(
    pool: &PgPool,
    install: Uuid,
    conversation: &str,
    thread: Option<&str>,
) -> AppResult<bool> {
    Ok(sqlx::query(
        "DELETE FROM chat_mutes WHERE install_id=$1 AND conversation_id=$2 AND thread_id=$3",
    )
    .bind(install)
    .bind(conversation)
    .bind(thread.unwrap_or_default())
    .execute(pool)
    .await?
    .rows_affected()
        > 0)
}

/// Sets or clears one person's quiet setting. Turning it on also marks
/// the person's buffered messages that no burst has claimed yet as decided, so none of them gets
/// an unasked reply or reaction; they stay stored as context for other people's bursts.
pub(crate) async fn set_quiet(
    pool: &PgPool,
    install: Uuid,
    user: &str,
    quiet: bool,
) -> AppResult<()> {
    let sql = if quiet {
        "WITH q AS (INSERT INTO chat_quiet(install_id,external_user_id) VALUES($1,$2) ON CONFLICT DO NOTHING) \
         UPDATE chat_ambient_messages SET decided_at=now() WHERE install_id=$1 AND external_user_id=$2 AND decided_at IS NULL"
    } else {
        "DELETE FROM chat_quiet WHERE install_id=$1 AND external_user_id=$2"
    };
    sqlx::query(sql)
        .bind(install)
        .bind(user)
        .execute(pool)
        .await?;
    Ok(())
}

/// Deletes expired mutes.
pub(crate) async fn prune(pool: &PgPool) -> AppResult<()> {
    sqlx::query("DELETE FROM chat_mutes WHERE expires_at<now()")
        .execute(pool)
        .await?;
    Ok(())
}

/// Admin route: read or set one channel's ambient mode, next to the decision review.
pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/chat/{provider}/channels/{conversation}",
        get(show).put(set),
    )
}

#[derive(Deserialize)]
struct ModeInput {
    ambient: String,
}

async fn active_install(pool: &PgPool, org: Uuid, provider: Provider) -> AppResult<Uuid> {
    sqlx::query_scalar(
        "SELECT id FROM chat_installs WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound)
}

async fn view(pool: &PgPool, install: Uuid, conversation: &str) -> AppResult<Value> {
    let mutes = sqlx::query(
        "SELECT thread_id,expires_at FROM chat_mutes WHERE install_id=$1 AND conversation_id=$2 \
         AND (expires_at IS NULL OR expires_at>now()) ORDER BY created_at",
    )
    .bind(install)
    .bind(conversation)
    .fetch_all(pool)
    .await?;
    Ok(json!({
        "conversationId": conversation,
        "ambient": mode(pool, install, conversation).await?.as_str(),
        "mutes": mutes.iter().map(|r| json!({
            "scope": if r.get::<String, _>("thread_id").is_empty() { "channel" } else { "thread" },
            "threadId": Some(r.get::<String, _>("thread_id")).filter(|t| !t.is_empty()),
            "expiresAt": r.get::<Option<DateTime<Utc>>, _>("expires_at"),
        })).collect::<Vec<_>>(),
    }))
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider, conversation)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install = active_install(&state.pool, org, provider).await?;
    view(&state.pool, install, &conversation).await.map(Json)
}

async fn set(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider, conversation)): Path<(Uuid, String, String)>,
    Json(input): Json<ModeInput>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    let install = active_install(&state.pool, org, provider).await?;
    let mode = Mode::parse(&input.ambient)
        .ok_or_else(|| AppError::Invalid("The mode must be off, shadow or on.".into()))?;
    if conversation.is_empty() || conversation.chars().count() > 512 {
        return Err(AppError::Invalid("Give the channel's id.".into()));
    }
    set_mode(&state.pool, install, &conversation, mode).await?;
    view(&state.pool, install, &conversation).await.map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decision_posts_only_in_an_on_channel_that_is_not_muted() {
        assert_eq!(suppression(Mode::On, false), None);
        assert_eq!(
            suppression(Mode::Shadow, false),
            Some("channel_ambient_shadow")
        );
        assert_eq!(suppression(Mode::Off, false), Some("channel_ambient_off"));
        assert_eq!(suppression(Mode::On, true), Some("muted"));
        // Off and a mute win over shadow, so the row says the stronger reason.
        assert_eq!(suppression(Mode::Shadow, true), Some("muted"));
        assert_eq!(suppression(Mode::Off, true), Some("channel_ambient_off"));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_channel_is_on_until_set_and_a_mute_ends_when_it_expires()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_channel_modes", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            assert_eq!(mode(&pool, install, "C1").await?, Mode::On);
            for m in [Mode::Shadow, Mode::Off, Mode::On] {
                set_mode(&pool, install, "C1", m).await?;
                assert_eq!(mode(&pool, install, "C1").await?, m);
            }
            // The column default is 'on' too, for a row made without a mode.
            sqlx::query("INSERT INTO chat_channels(install_id,conversation_id) VALUES($1,'C2')")
                .bind(install)
                .execute(&pool)
                .await?;
            assert_eq!(mode(&pool, install, "C2").await?, Mode::On);
            assert!(
                sqlx::query("UPDATE chat_channels SET ambient='maybe' WHERE conversation_id='C2'")
                    .execute(&pool)
                    .await
                    .is_err()
            );

            let hour = chrono::Duration::hours(1);
            assert!(!muted(&pool, install, "C1", "1.1").await?);
            mute(
                &pool,
                install,
                "C1",
                Some("1.1"),
                Some(Utc::now() + hour),
                "U1",
            )
            .await?;
            assert!(muted(&pool, install, "C1", "1.1").await?);
            assert!(
                !muted(&pool, install, "C1", "2.2").await?,
                "a thread mute covers only its thread"
            );
            assert!(
                !muted(&pool, install, "C2", "1.1").await?,
                "and only its channel"
            );
            mute(&pool, install, "C1", None, None, "U1").await?;
            assert!(
                muted(&pool, install, "C1", "2.2").await?,
                "forever covers the channel"
            );
            // Muting again replaces the mute; an expired one is ignored, then pruned.
            mute(&pool, install, "C1", None, Some(Utc::now() - hour), "U1").await?;
            assert!(!muted(&pool, install, "C1", "2.2").await?);
            assert!(
                muted(&pool, install, "C1", "1.1").await?,
                "the thread mute is still live"
            );
            prune(&pool).await?;
            let left: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_mutes")
                .fetch_one(&pool)
                .await?;
            assert_eq!(left, 1);
            assert!(unmute(&pool, install, "C1", Some("1.1")).await?);
            assert!(!unmute(&pool, install, "C1", Some("1.1")).await?);
            Ok(())
        })
        .await
    }

    #[test]
    fn modes_round_trip_and_unknown_words_are_refused() {
        for mode in [Mode::Off, Mode::Shadow, Mode::On] {
            assert_eq!(Mode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(Mode::parse("maybe"), None);
        assert_eq!(Mode::parse("ON"), None);
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_muted_mention_gets_one_note_per_person_per_mute() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_mute_notes", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            assert!(muting(&pool, install, "C1", "1.1").await?.is_none());
            mute(&pool, install, "C1", None, None, "U9").await?;
            let channel = muting(&pool, install, "C1", "1.1").await?.expect("muted");
            assert_eq!(channel.0, "");
            // A thread mute in another channel does not cover this one.
            mute(&pool, install, "C2", Some("5.5"), None, "U9").await?;
            assert!(muting(&pool, install, "C2", "6.6").await?.is_none());
            assert_eq!(
                muting(&pool, install, "C2", "5.5")
                    .await?
                    .expect("thread")
                    .0,
                "5.5"
            );
            // One note per person per mute.
            assert!(first_mute_note(&pool, install, "C1", &channel, "U1").await?);
            assert!(!first_mute_note(&pool, install, "C1", &channel, "U1").await?);
            assert!(first_mute_note(&pool, install, "C1", &channel, "U2").await?);
            // A newer mute starts over.
            mute(&pool, install, "C1", None, None, "U9").await?;
            let again = muting(&pool, install, "C1", "1.1").await?.expect("muted");
            assert!(first_mute_note(&pool, install, "C1", &again, "U1").await?);
            assert!(!first_mute_note(&pool, install, "C1", &again, "U1").await?);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_quiet_keeps_one_persons_messages_out_of_ambient() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_quiet", |pool| async move {
            let (_, install) = super::super::worker::tests::install(&pool).await?;
            let message = |user: &str| super::super::Message {
                user: user.into(),
                conversation: "C1".into(),
                thread: "1.1".into(),
                in_thread: false,
                text: "some channel talk".into(),
                direct: false,
                mention: false,
                mentions_other: false,
                files: Vec::new(),
            };
            let kept = |pool: PgPool| async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM chat_ambient_messages")
                    .fetch_one(&pool)
                    .await
            };
            set_quiet(&pool, install, "U1", true).await?;
            set_quiet(&pool, install, "U1", true).await?;
            super::super::ambient::keep_for_test(&pool, install, "E1", &message("U1"), "1.1")
                .await?;
            super::super::ambient::keep_for_test(&pool, install, "E2", &message("U2"), "1.2")
                .await?;
            assert_eq!(kept(pool.clone()).await?, 1);
            set_quiet(&pool, install, "U1", false).await?;
            super::super::ambient::keep_for_test(&pool, install, "E3", &message("U1"), "1.3")
                .await?;
            assert_eq!(kept(pool.clone()).await?, 2);
            Ok(())
        })
        .await
    }
}
