//! One Slack DM to each instance admin for a team-model outage. The send is claimed
//! before the first DM, so two failures at once produce one round of DMs. A page
//! read never sends. The claim records the connection whose call failed; only a call that
//! completes on that same connection after the claim clears it.

use super::fallback::long_lasting_reason;
use crate::{AppState, error::AppResult};
use sqlx::Row;
use uuid::Uuid;

pub(crate) const TOLD_PREFIX: &str =
    "Only an admin can switch the team to another provider. I've told them: ";
pub(crate) const ASK_PREFIX: &str = "Ask ";
/// An admin who asked where others read the reply: they got the DM, so no names and no link.
pub(crate) const TOLD_YOU: &str = "Only an admin can switch the team to another provider. I've sent you a direct message about it.";

fn models_url(origin: &str) -> String {
    crate::system_mcp::links::SettingsPage::instance_models_url(origin)
}

fn models_label() -> &'static str {
    "Settings → Instance → Inference → Models"
}

/// Admin recovery: the Models page, and nothing else.
pub(crate) fn admin_line(slack: bool, origin: &str) -> String {
    let url = models_url(origin);
    if slack {
        format!("<{}|{}>", url, super::fallback::CHOOSE_ANOTHER)
    } else {
        format!("[{}]({})", super::fallback::CHOOSE_ANOTHER, url)
    }
}

/// Non-admin recovery. Names the instance admins. Never links to Settings.
pub(crate) fn member_line(told: bool, names: &str) -> String {
    if told {
        format!("{TOLD_PREFIX}{names}.")
    } else {
        format!("{ASK_PREFIX}{names}.")
    }
}

pub(crate) fn admin_dm(error: &str, since: &str, origin: &str) -> String {
    let url = models_url(origin);
    format!(
        "The team's model failed. {error}. Since: {since}. Choose another provider in <{url}|{}>.",
        models_label()
    )
}

fn error_plain(reason: &str) -> &'static str {
    match reason {
        "team_model_out_of_credit" => "the team's model account is out of credit",
        "team_model_key_invalid" => "the team's model key no longer works",
        "team_model_not_offered" => "the team's chosen model is no longer offered",
        _ => "I can't reach the team's model",
    }
}

/// The copy for this viewer. Reads the recorded send and does not send a DM.
/// `admin_only` says only the viewer sees the copy; elsewhere an admin gets the member copy,
/// so the Settings link never reaches a non-admin.
pub(crate) async fn notice_for(
    state: &AppState,
    org: Uuid,
    viewer: Uuid,
    reason: &str,
    slack: bool,
    admin_only: bool,
) -> AppResult<Option<String>> {
    if !long_lasting_reason(reason) {
        return Ok(None);
    }
    let admin = admin_only
        && crate::auth::identity::installation_administrator(&state.pool, viewer)
            .await
            .unwrap_or(false);
    if admin {
        return Ok(Some(admin_line(slack, state.config.origin())));
    }
    let told = told_names(&state.pool, org).await.unwrap_or_default();
    if !admin_only && !told.is_empty() && told_includes(&state.pool, viewer, &told).await {
        return Ok(Some(TOLD_YOU.into()));
    }
    if !told.is_empty() {
        return Ok(Some(member_line(true, &join_names(&told))));
    }
    let names = admin_names(state)
        .await
        .unwrap_or_else(|_| "an instance admin".into());
    Ok(Some(member_line(false, &names)))
}

/// Claim the outage for the connection whose call in `conversation` failed, and DM linked
/// instance admins once. A later failure sees the claim.
pub(crate) async fn ensure_notified(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    reason: &str,
) -> AppResult<bool> {
    if !long_lasting_reason(reason) {
        return Ok(false);
    }
    if !claim(&state.pool, org, conversation).await? {
        return recorded(&state.pool, org).await;
    }
    let error = error_plain(reason);
    let told = notify_admins(state, org, error).await?;
    if told.is_empty() {
        release(&state.pool, org).await?;
        return Ok(false);
    }
    // A claim that ended meanwhile keeps no names.
    sqlx::query(
        "UPDATE organizations SET model_outage_told=$2 \
         WHERE id=$1 AND model_outage_notified_at IS NOT NULL",
    )
    .bind(org)
    .bind(&told)
    .execute(&state.pool)
    .await?;
    Ok(true)
}

/// A turn of `conversation` completed: end the open outage when one of its model calls
/// completed after the claim on the connection that failed. Another connection (someone's
/// personal provider, another job's team provider) says nothing about the failed one. A claim
/// that found no failed call keeps the narrower rule: any non-personal connection.
pub(crate) async fn end_if_team_success(pool: &sqlx::PgPool, conversation: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE organizations o SET model_outage_notified_at=NULL, model_outage_told=NULL, \
                model_outage_connection=NULL \
         FROM agent_conversations c \
         WHERE c.id=$1 AND o.id=c.org_id AND o.model_outage_notified_at IS NOT NULL \
           AND EXISTS(SELECT 1 FROM model_call_permits p \
                      LEFT JOIN provider_connections pc ON pc.id=p.provider_connection_id \
                      WHERE p.conversation_id=c.id \
                        AND p.completion->>'outcome'='completed' \
                        AND p.created_at>o.model_outage_notified_at \
                        AND CASE WHEN o.model_outage_connection IS NULL \
                                 THEN pc.scope IS DISTINCT FROM 'personal' \
                                 ELSE COALESCE(p.provider_connection_id, p.connection_id) \
                                      = o.model_outage_connection END)",
    )
    .bind(conversation)
    .execute(pool)
    .await?;
    Ok(())
}

/// The long-lasting team-model failure among newly stored events, if any.
pub(crate) fn stored_failure<'a>(
    events: impl DoubleEndedIterator<Item = &'a serde_json::Value>,
) -> Option<String> {
    events.rev().find_map(|event| {
        studio_core::turn_failure::TurnFailure::from_event(event)
            .map(|failure| failure.code)
            .filter(|code| long_lasting_reason(code))
    })
}

/// After newly stored transcript events, DM admins once for a long-lasting team-model failure.
pub(crate) async fn note_stored_failure(
    state: &AppState,
    conversation: Uuid,
    reason: Option<String>,
) {
    let Some(reason) = reason else {
        return;
    };
    let Ok(Some(org)) =
        sqlx::query_scalar::<_, Uuid>("SELECT org_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_optional(&state.pool)
            .await
    else {
        return;
    };
    let _ = ensure_notified(state, org, conversation, &reason).await;
}

/// Whether `viewer`'s own name is among the admins the DM reached.
async fn told_includes(pool: &sqlx::PgPool, viewer: Uuid, told: &[String]) -> bool {
    let name: Option<String> = sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(btrim(name), ''), 'an admin') FROM users WHERE id=$1",
    )
    .bind(viewer)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    name.is_some_and(|name| told.contains(&name))
}

async fn told_names(pool: &sqlx::PgPool, org: Uuid) -> AppResult<Vec<String>> {
    let names: Option<Vec<String>> = sqlx::query_scalar(
        "SELECT model_outage_told FROM organizations \
         WHERE id=$1 AND model_outage_notified_at IS NOT NULL",
    )
    .bind(org)
    .fetch_optional(pool)
    .await?
    .flatten();
    Ok(names.unwrap_or_default())
}

async fn recorded(pool: &sqlx::PgPool, org: Uuid) -> AppResult<bool> {
    sqlx::query_scalar("SELECT model_outage_notified_at IS NOT NULL FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(pool)
        .await
        .map_err(Into::into)
}

/// Claims the outage and records the connection of `conversation`'s latest model call, the
/// one that failed. Names from an earlier outage are cleared.
async fn claim(pool: &sqlx::PgPool, org: Uuid, conversation: Uuid) -> AppResult<bool> {
    let claimed = sqlx::query(
        "UPDATE organizations SET model_outage_notified_at=now(), model_outage_told=NULL, \
                model_outage_connection=(SELECT COALESCE(provider_connection_id, connection_id) \
                    FROM model_call_permits WHERE conversation_id=$2 \
                    ORDER BY created_at DESC LIMIT 1) \
         WHERE id=$1 AND model_outage_notified_at IS NULL",
    )
    .bind(org)
    .bind(conversation)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(claimed == 1)
}

async fn release(pool: &sqlx::PgPool, org: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE organizations SET model_outage_notified_at=NULL, model_outage_told=NULL, model_outage_connection=NULL WHERE id=$1")
        .bind(org)
        .execute(pool)
        .await?;
    Ok(())
}

async fn admin_names(state: &AppState) -> AppResult<String> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok("an instance admin".into());
    };
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT COALESCE(NULLIF(btrim(u.name), ''), 'an admin') \
         FROM identity_administrators a \
         JOIN external_identities e ON e.id=a.identity_id \
         JOIN users u ON u.id=e.user_id AND u.active \
         WHERE e.issuer=$1 \
         ORDER BY 1",
    )
    .bind(&config.issuer)
    .fetch_all(&state.pool)
    .await?;
    Ok(join_names(&rows))
}

fn join_names(names: &[String]) -> String {
    match names {
        [] => "an instance admin".into(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        many => {
            let last = many
                .last()
                .map(String::as_str)
                .unwrap_or("an instance admin");
            let head = many[..many.len() - 1].join(", ");
            format!("{head}, and {last}")
        }
    }
}

/// DMs each linked instance admin and returns the names of those it reached.
async fn notify_admins(state: &AppState, org: Uuid, error: &str) -> AppResult<Vec<String>> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(Vec::new());
    };
    let since = chrono::Utc::now()
        .format("%-d %b %Y, %H:%M UTC")
        .to_string();
    let text = admin_dm(error, &since, state.config.origin());
    let rows = sqlx::query(
        "SELECT DISTINCT l.external_user_id, i.id AS install_id, i.token_reference, \
                COALESCE(NULLIF(btrim(u.name), ''), 'an admin') AS name \
         FROM identity_administrators a \
         JOIN external_identities e ON e.id=a.identity_id \
         JOIN users u ON u.id=e.user_id AND u.active \
         JOIN chat_links l ON l.actor_id=u.id AND l.revoked_at IS NULL \
         JOIN chat_installs i ON i.id=l.install_id AND i.org_id=$1 \
           AND i.provider='slack' AND i.revoked_at IS NULL \
         WHERE e.issuer=$2 \
         ORDER BY l.external_user_id",
    )
    .bind(org)
    .bind(&config.issuer)
    .fetch_all(&state.pool)
    .await?;
    let mut told: Vec<String> = Vec::new();
    for row in rows {
        let slack_user: String = row.get("external_user_id");
        let install: Uuid = row.get("install_id");
        let token_reference: String = row.get("token_reference");
        let token = match crate::variables::secret_store::read(install, &token_reference).await {
            Ok(token) => token,
            Err(error) => {
                tracing::warn!(%error, %install, "could not read Slack token for outage DM");
                continue;
            }
        };
        if let Err(error) =
            crate::chat::slack::api::send_dm_mrkdwn(&token, &slack_user, &text).await
        {
            tracing::warn!(%error, "outage DM to an instance admin failed");
            continue;
        }
        let name: String = row.get("name");
        if !told.contains(&name) {
            told.push(name);
        }
    }
    told.sort();
    Ok(told)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://studio.example";

    #[test]
    fn the_three_copy_variants_and_the_models_link() {
        let models = models_url(ORIGIN);
        assert!(
            models.contains("#settings/instance-inference?tab=models"),
            "{models}"
        );
        assert!(!models.contains("personal-inference"), "{models}");
        let admin = admin_line(false, ORIGIN);
        assert!(
            admin.contains(&format!("[Choose another provider]({models})")),
            "{admin}"
        );
        assert!(!admin.contains("I've told them"), "{admin}");
        assert!(!admin.contains("personal-inference"), "{admin}");
        let slack = admin_line(true, ORIGIN);
        assert!(
            slack.contains(&format!("<{models}|Choose another provider>")),
            "{slack}"
        );
        let told = member_line(true, "Ada and Lin");
        assert_eq!(
            told,
            "Only an admin can switch the team to another provider. I've told them: Ada and Lin."
        );
        assert!(!told.contains("#settings"), "{told}");
        let ask = member_line(false, "Ada");
        assert_eq!(ask, "Ask Ada.");
        assert!(!ask.contains("Choose another provider"), "{ask}");
        let dm = admin_dm(
            "the team's model account is out of credit",
            "21 Dec 2026, 00:05 UTC",
            ORIGIN,
        );
        assert!(dm.contains("out of credit"), "{dm}");
        assert!(
            dm.contains(&format!("<{models}|{}>", models_label())),
            "{dm}"
        );
        assert!(!dm.contains("Provider:"), "{dm}");
        assert!(!dm.contains("@"), "{dm}");
        assert!(!dm.contains("personal-inference"), "{dm}");
        assert!(!dm.contains("foundry.tryhamster.com"), "{dm}");
    }

    /// One org with an open outage claim that told Ada, on the failed connection `failed`, and
    /// a conversation in it. Foreign keys are off for the fixture rows only.
    async fn outage_fixture(pool: &sqlx::PgPool, failed: Uuid) -> anyhow::Result<(Uuid, Uuid)> {
        let (org, conversation) = (Uuid::new_v4(), Uuid::new_v4());
        let mut conn = pool.acquire().await?;
        sqlx::query("SET session_replication_role = replica")
            .execute(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO organizations(id,name,slug,model_outage_notified_at,model_outage_told,model_outage_connection) VALUES($1,'Outage',$1::text,now()-interval '1 minute',ARRAY['Ada'],$2)")
            .bind(org).bind(failed).execute(&mut *conn).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation) VALUES($1,$2,$1,'outage')")
            .bind(conversation).bind(org).execute(&mut *conn).await?;
        sqlx::query("RESET session_replication_role")
            .execute(&mut *conn)
            .await?;
        Ok((org, conversation))
    }

    /// A provider connection of `scope`, with id `connection`.
    async fn connection_of(
        pool: &sqlx::PgPool,
        connection: Uuid,
        scope: &str,
    ) -> anyhow::Result<()> {
        let owner = (scope == "personal").then(Uuid::new_v4);
        let mut conn = pool.acquire().await?;
        sqlx::query("SET session_replication_role = replica")
            .execute(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,label,provider_name,profile_name) VALUES($1,'outage','openrouter','api-key',$1::text,$2,$3,'Outage',$1::text,$1::text)")
            .bind(connection).bind(scope).bind(owner).execute(&mut *conn).await?;
        sqlx::query("RESET session_replication_role")
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// A completed model call of `conversation` on provider connection `connection`.
    async fn completed_call(
        pool: &sqlx::PgPool,
        org: Uuid,
        conversation: Uuid,
        connection: Uuid,
    ) -> anyhow::Result<()> {
        let mut conn = pool.acquire().await?;
        sqlx::query("SET session_replication_role = replica")
            .execute(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO model_call_permits(aggregate_budget_id,call_id,tenant_id,org_id,actor_id,conversation_id,session_id,scope,interactive_budget_id,connection_revision,provider,model_id,request_hash,permit_hash,permit_expires_at,deadline,input_reserved,output_reserved,max_output_tokens,provider_connection_id,completion) VALUES(gen_random_uuid(),gen_random_uuid(),'outage',$1,$2,$2,'s','{}'::jsonb,gen_random_uuid(),1,'openrouter.chat','m',repeat('a',64),md5(gen_random_uuid()::text)||md5(gen_random_uuid()::text),now()+interval '1 hour',now()+interval '1 hour',1024,1024,1024,$3,'{\"outcome\":\"completed\"}'::jsonb)")
            .bind(org).bind(conversation).bind(connection).execute(&mut *conn).await?;
        sqlx::query("RESET session_replication_role")
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// A turn on someone's personal provider, or on another team connection, keeps the claim,
    /// so the outage sends no second round of DMs. A turn on the connection that failed ends
    /// it. A channel reads the member copy with the admins the DM reached.
    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_only_a_team_turn_ends_the_outage() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("model_outage", 4).await?;
        let pool = scratch.pool();
        let result = async {
            let (failed, other_team, personal) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            connection_of(&pool, failed, "instance").await?;
            connection_of(&pool, other_team, "instance").await?;
            connection_of(&pool, personal, "personal").await?;
            let (org, conversation) = outage_fixture(&pool, failed).await?;
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let shown = notice_for(
                &state,
                org,
                Uuid::new_v4(),
                "team_model_out_of_credit",
                true,
                false,
            )
            .await?
            .unwrap_or_default();
            assert_eq!(shown, format!("{TOLD_PREFIX}Ada."));
            assert!(!shown.contains("#settings"), "{shown}");
            // Ada asking in a channel is not told that Ada was told.
            let ada = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Ada')")
                .bind(ada)
                .execute(&pool)
                .await?;
            let own = notice_for(&state, org, ada, "team_model_out_of_credit", true, false)
                .await?
                .unwrap_or_default();
            assert_eq!(own, TOLD_YOU);

            completed_call(&pool, org, conversation, personal).await?;
            end_if_team_success(&pool, conversation).await?;
            assert!(
                recorded(&pool, org).await?,
                "a personal turn cleared the claim"
            );
            completed_call(&pool, org, conversation, other_team).await?;
            end_if_team_success(&pool, conversation).await?;
            assert!(
                recorded(&pool, org).await?,
                "another team connection cleared the claim"
            );
            assert!(
                !claim(&pool, org, conversation).await?,
                "the outage was claimed twice"
            );

            completed_call(&pool, org, conversation, failed).await?;
            end_if_team_success(&pool, conversation).await?;
            assert!(!recorded(&pool, org).await?, "a team turn kept the claim");
            assert!(told_names(&pool, org).await?.is_empty());
            anyhow::Ok(())
        }
        .await;
        scratch.drop().await?;
        result
    }

    #[test]
    fn names_join_without_an_at_mention() {
        assert_eq!(join_names(&[]), "an instance admin");
        assert_eq!(join_names(&["Ada".into()]), "Ada");
        assert_eq!(join_names(&["Ada".into(), "Lin".into()]), "Ada and Lin");
        assert_eq!(
            join_names(&["Ada".into(), "Lin".into(), "Mo".into()]),
            "Ada, Lin, and Mo"
        );
    }
}
