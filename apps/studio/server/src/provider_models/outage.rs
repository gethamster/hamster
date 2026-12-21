//! One Slack DM to each linked instance admin per team-model outage, sent as a `notice` in
//! `chat_prompts`. The outage is named by the connection whose call failed and the last call
//! that completed on it before the failure: every failure of one outage names the same notice,
//! so `chat_prompts_once` keeps it to one DM per admin, and the next success on that connection
//! starts a new outage. A call on any other connection (someone's personal provider, another
//! job's team provider) changes nothing. A page read never sends.

use super::fallback::long_lasting_reason;
use crate::{AppState, error::AppResult};
use serde_json::json;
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

/// The admin DM: what failed and since when; its button opens the Models page.
pub(crate) fn admin_dm(error: &str, since: &str, origin: &str) -> serde_json::Value {
    let text = format!(
        "The team's model failed: {error}. Since: {since}. Choose another provider in {}.",
        models_label()
    );
    json!({
        "text": text,
        "link": models_url(origin),
        "options": [],
        "freeform": false,
        "notice": true,
        "card": {
            "kind": "notice",
            "context": "The team's model is down",
            "title": format!("The team's model failed: {error}."),
            "body": text,
            "open": super::fallback::CHOOSE_ANOTHER,
        },
    })
}

fn error_plain(reason: &str) -> &'static str {
    match reason {
        "team_model_out_of_credit" => "the team's model account is out of credit",
        "team_model_key_invalid" => "the team's model key no longer works",
        "team_model_not_offered" => "the team's chosen model is no longer offered",
        _ => "I can't reach the team's model",
    }
}

/// One outage: the connection whose call failed, and the notice key for it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Outage {
    pub connection: Uuid,
    pub request: String,
    /// The failed call ran on someone's personal provider: not the team's model.
    pub personal: bool,
}

/// The outage `conversation`'s latest unfinished or failed model call belongs to: its
/// connection and the last call that completed on that connection before it.
pub(crate) async fn outage_of(pool: &sqlx::PgPool, conversation: Uuid) -> AppResult<Outage> {
    let row = sqlx::query(
        "SELECT f.connection, \
                (SELECT ok.call_id FROM model_call_permits ok \
                 WHERE COALESCE(ok.provider_connection_id, ok.connection_id)=f.connection \
                   AND ok.completion->>'outcome'='completed' AND ok.created_at<f.created_at \
                 ORDER BY ok.created_at DESC LIMIT 1) AS since_call, \
                EXISTS(SELECT 1 FROM provider_connections pc \
                       WHERE pc.id=f.connection AND pc.scope='personal') AS personal \
         FROM (SELECT COALESCE(provider_connection_id, connection_id) AS connection, created_at \
               FROM model_call_permits \
               WHERE conversation_id=$1 \
                 AND completion->>'outcome' IS DISTINCT FROM 'completed' \
               ORDER BY created_at DESC LIMIT 1) f",
    )
    .bind(conversation)
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some(row) => {
            let since: Option<Uuid> = row.get("since_call");
            Outage {
                connection: row.get::<Option<Uuid>, _>("connection").unwrap_or_default(),
                request: format!(
                    "model-outage:{}",
                    since.map_or_else(|| "first".into(), |id| id.to_string())
                ),
                personal: row.get("personal"),
            }
        }
        // ponytail: no call recorded (the failure came before a permit); one outage per day.
        None => Outage {
            connection: Uuid::nil(),
            request: format!("model-outage:{}", chrono::Utc::now().format("%Y-%m-%d")),
            personal: false,
        },
    })
}

/// The copy for this viewer. Reads the sent notices and does not send a DM.
/// `admin_only` says only the viewer sees the copy; elsewhere an admin gets the member copy,
/// so the Settings link never reaches a non-admin.
pub(crate) async fn notice_for(
    state: &AppState,
    conversation: Uuid,
    viewer: Uuid,
    reason: &str,
    slack: bool,
    admin_only: bool,
) -> AppResult<Option<String>> {
    if !long_lasting_reason(reason) {
        return Ok(None);
    }
    let outage = outage_of(&state.pool, conversation).await?;
    if outage.personal {
        return Ok(None);
    }
    let admin = admin_only
        && crate::auth::identity::installation_administrator(&state.pool, viewer)
            .await
            .unwrap_or(false);
    if admin {
        return Ok(Some(admin_line(slack, state.config.origin())));
    }
    let told = told_names(&state.pool, &outage).await.unwrap_or_default();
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

/// After newly stored transcript events, queue the outage's DM to each linked instance admin.
/// A notice already queued for this outage is not queued again.
pub(crate) async fn note_stored_failure(
    state: &AppState,
    conversation: Uuid,
    reason: Option<String>,
) {
    let Some(reason) = reason else {
        return;
    };
    if let Err(error) = notify_admins(state, conversation, &reason).await {
        tracing::warn!(%error, %conversation, "team-model outage DM not queued");
    }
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

/// The admins whose DM for `outage` was posted.
pub(crate) async fn told_names(pool: &sqlx::PgPool, outage: &Outage) -> AppResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT DISTINCT COALESCE(NULLIF(btrim(u.name), ''), 'an admin') \
         FROM chat_prompts p \
         JOIN chat_links l ON l.install_id=p.install_id AND l.external_user_id=p.external_user_id \
           AND l.revoked_at IS NULL \
         JOIN users u ON u.id=l.actor_id \
         WHERE p.kind='notice' AND p.target_id=$1 AND p.request_id=$2 \
           AND p.message_ts IS NOT NULL \
         ORDER BY 1",
    )
    .bind(outage.connection)
    .bind(&outage.request)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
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

/// Queues the outage's notice for each instance admin linked to Slack in the conversation's
/// organization. The Slack prompt poster sends it.
async fn notify_admins(state: &AppState, conversation: Uuid, reason: &str) -> AppResult<()> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(());
    };
    let outage = outage_of(&state.pool, conversation).await?;
    if outage.personal {
        return Ok(());
    }
    let since = chrono::Utc::now()
        .format("%-d %b %Y, %H:%M UTC")
        .to_string();
    let item = crate::chat::prompts::Item {
        kind: "notice",
        target: outage.connection,
        request: outage.request,
        detail: admin_dm(error_plain(reason), &since, state.config.origin()),
    };
    let rows = sqlx::query(
        "SELECT DISTINCT l.install_id, l.external_user_id \
         FROM agent_conversations c \
         JOIN chat_installs i ON i.org_id=c.org_id AND i.provider='slack' AND i.revoked_at IS NULL \
         JOIN chat_links l ON l.install_id=i.id AND l.revoked_at IS NULL \
         JOIN users u ON u.id=l.actor_id AND u.active \
         JOIN external_identities e ON e.user_id=u.id AND e.issuer=$2 \
         JOIN identity_administrators a ON a.identity_id=e.id \
         WHERE c.id=$1",
    )
    .bind(conversation)
    .bind(&config.issuer)
    .fetch_all(&state.pool)
    .await?;
    for row in rows {
        let install: Uuid = row.get("install_id");
        let user: String = row.get("external_user_id");
        crate::chat::prompts::insert(&state.pool, install, &user, &item).await?;
    }
    Ok(())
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
        let text = dm["text"].as_str().unwrap_or_default();
        assert!(text.contains("out of credit"), "{dm}");
        assert!(text.contains(models_label()), "{dm}");
        assert_eq!(dm["link"], models.as_str(), "{dm}");
        assert_eq!(dm["card"]["open"], "Choose another provider", "{dm}");
        assert_eq!(dm["card"]["kind"], "notice", "{dm}");
        let all = dm.to_string();
        assert!(!all.contains("@"), "{dm}");
        assert!(!all.contains("personal-inference"), "{dm}");
        assert!(!all.contains("foundry.tryhamster.com"), "{dm}");
    }

    /// Runs `sql` with foreign keys off, for fixture rows only.
    async fn fixture(pool: &sqlx::PgPool, sql: &str, binds: &[Uuid]) -> anyhow::Result<()> {
        let mut conn = pool.acquire().await?;
        sqlx::query("SET session_replication_role = replica")
            .execute(&mut *conn)
            .await?;
        let mut query = sqlx::query(sql);
        for bind in binds {
            query = query.bind(*bind);
        }
        query.execute(&mut *conn).await?;
        sqlx::query("RESET session_replication_role")
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// A model call of `conversation` on connection `connection`, `completed` or still open.
    async fn call(
        pool: &sqlx::PgPool,
        conversation: Uuid,
        connection: Uuid,
        completed: bool,
    ) -> anyhow::Result<()> {
        let completion = if completed {
            "'{\"outcome\":\"completed\"}'::jsonb"
        } else {
            "NULL"
        };
        fixture(pool, &format!("INSERT INTO model_call_permits(aggregate_budget_id,call_id,tenant_id,org_id,actor_id,conversation_id,session_id,scope,interactive_budget_id,connection_revision,provider,model_id,request_hash,permit_hash,permit_expires_at,deadline,input_reserved,output_reserved,max_output_tokens,provider_connection_id,completion,created_at) VALUES(gen_random_uuid(),gen_random_uuid(),'outage',gen_random_uuid(),$1,$1,'s','{{}}'::jsonb,gen_random_uuid(),1,'openrouter.chat','m',repeat('a',64),md5(gen_random_uuid()::text)||md5(gen_random_uuid()::text),now()+interval '1 hour',now()+interval '1 hour',1024,1024,1024,$2,{completion},clock_timestamp())"), &[conversation, connection]).await
    }

    /// A call on someone's personal provider or on another team connection keeps the outage,
    /// so its DM is not sent again; a success on the connection that failed starts a new one.
    /// Members read the names of the admins whose DM was posted; an admin in a channel reads
    /// that they got a DM.
    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_only_a_success_on_the_failed_connection_ends_the_outage() -> anyhow::Result<()>
    {
        let scratch = studio_db::test_util::TestSchema::create("model_outage", 4).await?;
        let pool = scratch.pool();
        let result = async {
            let (failed, other_team, personal) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            let (asker, member) = (Uuid::new_v4(), Uuid::new_v4());
            call(&pool, asker, failed, true).await?;
            call(&pool, asker, failed, false).await?;
            let outage = outage_of(&pool, asker).await?;
            assert_eq!(outage.connection, failed);

            call(&pool, member, personal, true).await?;
            call(&pool, member, other_team, true).await?;
            call(&pool, member, failed, false).await?;
            assert_eq!(outage_of(&pool, member).await?, outage, "another connection ended the outage");

            // Ada's DM for this outage was posted; Lin's is still queued.
            let (ada, lin, install) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            fixture(&pool, "INSERT INTO users(id,name) VALUES($1,'Ada'),($2,'Lin')", &[ada, lin]).await?;
            fixture(&pool, "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES(gen_random_uuid(),$3,'UADA',$1,gen_random_uuid()),(gen_random_uuid(),$3,'ULIN',$2,gen_random_uuid())", &[ada, lin, install]).await?;
            for (user, posted) in [("UADA", "'1.1'"), ("ULIN", "NULL")] {
                fixture(&pool, &format!("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,message_ts) VALUES(gen_random_uuid(),$1,'{user}','notice',$2,'{}',{posted})", outage.request), &[install, failed]).await?;
            }
            assert_eq!(told_names(&pool, &outage).await?, vec!["Ada".to_owned()]);
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let shown = notice_for(&state, member, Uuid::new_v4(), "team_model_out_of_credit", true, false)
                .await?
                .unwrap_or_default();
            assert_eq!(shown, format!("{TOLD_PREFIX}Ada."));
            let own = notice_for(&state, member, ada, "team_model_out_of_credit", true, false)
                .await?
                .unwrap_or_default();
            assert_eq!(own, TOLD_YOU);

            // A member's own provider failing is not the team's outage: no copy, no DM.
            let owner = Uuid::new_v4();
            fixture(&pool, "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,label,provider_name,profile_name) VALUES($1,'outage','anthropic','api-key','inference','personal',$2,'Mine','anthropic','p')", &[personal, owner]).await?;
            let mine = Uuid::new_v4();
            call(&pool, mine, personal, false).await?;
            assert!(outage_of(&pool, mine).await?.personal);
            assert_eq!(notice_for(&state, mine, owner, "team_model_key_invalid", true, false).await?, None);

            call(&pool, member, failed, true).await?;
            call(&pool, member, failed, false).await?;
            let next = outage_of(&pool, member).await?;
            assert_eq!(next.connection, failed);
            assert_ne!(next.request, outage.request, "a success on the failed connection kept the outage");
            assert!(told_names(&pool, &next).await?.is_empty());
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
