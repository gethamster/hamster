//! One Slack DM to each linked instance admin per team-model outage, sent as a `notice` in
//! `chat_prompts`. The outage is named by the connection whose call failed and the first failed
//! call of that model on it since the model last completed there: every failure of one outage
//! names the same notice, so `chat_prompts_once` keeps it to one DM per admin. A dead key or
//! used-up credit is one outage for the whole connection, and it ends when the model it was
//! told for completes again: another model that still answers (a cheaper one on low credit)
//! does not end it. A retired model is an outage of that model alone. A call on any other
//! connection changes nothing, a person's own provider or model never sends a DM, and a page
//! read never sends.

use super::fallback::long_lasting_reason;
use crate::{AppState, error::AppResult, system_mcp::links::SettingsPage};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

pub(crate) const TOLD_PREFIX: &str =
    "Only an admin can switch the team to another provider. I've told them: ";
pub(crate) const ASK_PREFIX: &str = "Ask ";
/// An admin who asked where others read the reply: they got the DM, so no names and no link.
pub(crate) const TOLD_YOU: &str = "Only an admin can switch the team to another provider. I've sent you a direct message about it.";
/// An admin with no name in their profile.
const UNNAMED: &str = "an admin";

/// The organization has no credit left for hosted models: the broker's own billing refused
/// the call before it reached the provider.
const NO_CREDIT: &str = "installation_model_billing";

/// The step after used-up credit: the Billing page for a person who may open it, and for
/// anyone else whom to ask.
fn credit_line(page: Option<&str>, slack: bool) -> String {
    match page {
        Some(url) => format!(
            "Add credit on the {} to continue.",
            link(slack, "Billing page", url)
        ),
        None => "Ask an organization admin to add credit.".into(),
    }
}

/// Billing has ended for this instance, so the broker refused the call.
const BILLING_ENDED: &str = "installation_billing_ended";

/// The step after ended billing: the operator starts it again, and a person who may open the
/// instance's page on the account site gets its link. A resume there also starts billing, but
/// the copy does not say so: a resume of an archived instance can come back empty.
fn ended_line(page: Option<&str>, slack: bool) -> String {
    match page {
        Some(url) => format!(
            "Ask the people who run this {} installation to start billing again for {}.",
            studio_core::product_name!(),
            link(slack, "this instance", url)
        ),
        None => "Ask an organization admin to get billing started again.".into(),
    }
}

fn models_url(origin: &str) -> String {
    SettingsPage::InstanceInference.tab_url(origin, "models")
}

fn models_label() -> &'static str {
    "Settings → Instance → Inference → Models"
}

/// Admin recovery: the Models page, and nothing else.
pub(crate) fn admin_line(slack: bool, origin: &str) -> String {
    link(slack, super::fallback::CHOOSE_ANOTHER, &models_url(origin))
}

fn link(slack: bool, label: &str, url: &str) -> String {
    if slack {
        format!("<{url}|{label}>")
    } else {
        format!("[{label}]({url})")
    }
}

/// Whether the failure is of a person's own provider or model choice, never the team's.
fn personal_reason(reason: &str) -> bool {
    reason.starts_with("personal_model_")
}

/// Recovery for a person's own provider or model: the person it belongs to gets the link to
/// their own settings, and everyone else learns that only that person can fix it.
fn personal_line(reason: &str, owner: bool, slack: bool, origin: &str) -> String {
    let page = SettingsPage::PersonalInference;
    match (reason == "personal_model_not_offered", owner) {
        (true, true) => format!(
            "This is your own choice. {}.",
            link(
                slack,
                "Choose another model in your Inference settings",
                &page.tab_url(origin, "models")
            )
        ),
        (true, false) => "Only the person who chose it can change it.".into(),
        (false, true) => format!(
            "This is your own provider. {}.",
            link(
                slack,
                "Fix it in your Inference settings",
                &page.tab_url(origin, "connections")
            )
        ),
        (false, false) => "Only the person who connected it can fix it.".into(),
    }
}

/// Non-admin recovery. Names the instance admins. Never links to Settings.
pub(crate) fn member_line(told: bool, names: &str) -> String {
    if told {
        format!("{TOLD_PREFIX}{names}.")
    } else {
        format!("{ASK_PREFIX}{names} to choose another provider.")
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
    /// Whose call failed.
    pub actor: Option<Uuid>,
}

/// The outage `conversation`'s latest unfinished or failed model call belongs to: its
/// connection and the notice key for it. The key is the one already claimed by a notice for
/// this outage, so failures that finish in any order share it. With no claim yet, it is the
/// first failed call of that model on that connection with no completed call of it started
/// between the two. Ordering is by start: a call that started before the outage and finished
/// during it does not move the key. A retired model has its own keys, so its notice never
/// hides a dead key on the same connection. A notice also ends for a model that completed a
/// call made after it: the model it was told for may never be called again.
pub(crate) async fn outage_of(
    pool: &sqlx::PgPool,
    conversation: Uuid,
    reason: &str,
) -> AppResult<Outage> {
    let retired = reason.ends_with("_not_offered");
    let prefix = if retired {
        "model-retired"
    } else {
        "model-outage"
    };
    let row = sqlx::query(
        "SELECT f.connection, f.actor_id, \
                COALESCE(claim.request_id, \
                         $3 || ':' || COALESCE(first.call_id, f.call_id)::text) AS request, \
                EXISTS(SELECT 1 FROM provider_connections pc \
                       WHERE pc.id=f.connection AND pc.scope='personal') AS personal \
         FROM (SELECT COALESCE(provider_connection_id, connection_id) AS connection, \
                      call_id, model_id, actor_id, created_at \
               FROM model_call_permits \
               WHERE conversation_id=$1 \
                 AND completion->>'outcome' IS DISTINCT FROM 'completed' \
               ORDER BY created_at DESC LIMIT 1) f \
         CROSS JOIN LATERAL (SELECT COALESCE((SELECT ok.created_at FROM model_call_permits ok \
                WHERE COALESCE(ok.provider_connection_id, ok.connection_id)=f.connection \
                  AND ok.model_id=f.model_id \
                  AND ok.completion->>'outcome'='completed' AND ok.created_at<=f.created_at \
                ORDER BY ok.created_at DESC LIMIT 1), '-infinity') AS since) ok \
         LEFT JOIN LATERAL (SELECT first.call_id FROM model_call_permits first \
                WHERE COALESCE(first.provider_connection_id, first.connection_id)=f.connection \
                  AND first.model_id=f.model_id \
                  AND first.completion->>'outcome'='failed' \
                  AND first.created_at<=f.created_at AND first.created_at>ok.since \
                ORDER BY first.created_at LIMIT 1) first ON true \
         LEFT JOIN LATERAL (SELECT p.request_id FROM chat_prompts p \
                JOIN model_call_permits keyed ON keyed.call_id = CASE \
                  WHEN p.request_id ~ ('^' || $3 || ':[0-9a-f-]{36}$') \
                  THEN split_part(p.request_id, ':', 2)::uuid END \
                WHERE p.kind='notice' AND p.target_id=f.connection \
                  AND (NOT $2 OR keyed.model_id=f.model_id) \
                  AND NOT EXISTS(SELECT 1 FROM model_call_permits ended \
                    WHERE COALESCE(ended.provider_connection_id, ended.connection_id)=f.connection \
                      AND ended.model_id=keyed.model_id \
                      AND ended.completion->>'outcome'='completed' \
                      AND ended.created_at>keyed.created_at AND ended.created_at<=f.created_at) \
                  AND NOT EXISTS(SELECT 1 FROM model_call_permits again \
                    WHERE COALESCE(again.provider_connection_id, again.connection_id)=f.connection \
                      AND again.model_id=f.model_id \
                      AND again.completion->>'outcome'='completed' \
                      AND again.created_at>p.created_at AND again.created_at<=f.created_at) \
                ORDER BY p.created_at LIMIT 1) claim ON true",
    )
    .bind(conversation)
    .bind(retired)
    .bind(prefix)
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some(row) => Outage {
            connection: row.get::<Option<Uuid>, _>("connection").unwrap_or_default(),
            request: row.get("request"),
            personal: row.get("personal"),
            actor: row.get("actor_id"),
        },
        // ponytail: no call recorded (the failure came before a permit); one outage per day.
        None => Outage {
            connection: Uuid::nil(),
            request: format!("{prefix}:{}", chrono::Utc::now().format("%Y-%m-%d")),
            personal: false,
            actor: None,
        },
    })
}

/// The copy for this viewer, and whether it is the admin copy. Reads the queued notices and
/// does not send a DM. `admin_only` says only the viewer sees the copy; elsewhere an admin gets
/// the member copy, so the Settings link never reaches a non-admin.
pub(crate) async fn notice_for(
    state: &AppState,
    conversation: Uuid,
    viewer: Uuid,
    reason: &str,
    slack: bool,
    admin_only: bool,
) -> AppResult<Option<(String, bool)>> {
    if matches!(reason, NO_CREDIT | BILLING_ENDED) {
        let linked = admin_only && administrator(state, viewer).await;
        let (page, line): (_, fn(Option<&str>, bool) -> String) = if reason == NO_CREDIT {
            (crate::team_work::spend::billing_page(state), credit_line)
        } else {
            (crate::team_work::instance_settings_page(state), ended_line)
        };
        let page = page.filter(|_| linked);
        return Ok(Some((line(page.as_deref(), slack), page.is_some())));
    }
    if !long_lasting_reason(reason) {
        return Ok(None);
    }
    let outage = outage_of(&state.pool, conversation, reason).await?;
    if personal_reason(reason) {
        let owner = outage.actor == Some(viewer);
        let line = personal_line(reason, owner, slack, state.config.origin());
        return Ok(Some((line, false)));
    }
    // An agent from before the personal reasons names the team's for a person's provider.
    if outage.personal {
        return Ok(None);
    }
    if admin_only && administrator(state, viewer).await {
        return Ok(Some((admin_line(slack, state.config.origin()), true)));
    }
    let told = told(&state.pool, &outage).await.unwrap_or_default();
    if !admin_only && told.iter().any(|(actor, _)| *actor == viewer) {
        return Ok(Some((TOLD_YOU.into(), false)));
    }
    if !told.is_empty() {
        let mut names: Vec<String> = told.into_iter().map(|(_, name)| name).collect();
        names.dedup_by(|a, b| a == b && a == UNNAMED);
        return Ok(Some((member_line(true, &join_names(&names)), false)));
    }
    let names = admin_names(state)
        .await
        .unwrap_or_else(|_| "an instance admin".into());
    Ok(Some((member_line(false, &names), false)))
}

/// A failed check reads as a member.
async fn administrator(state: &AppState, viewer: Uuid) -> bool {
    crate::auth::identity::installation_administrator(&state.pool, viewer)
        .await
        .unwrap_or(false)
}

/// The long-lasting team-model failure among newly stored events, if any. A failure of a
/// person's own provider or model is theirs to fix, so it is not one.
pub(crate) fn stored_failure<'a>(
    events: impl DoubleEndedIterator<Item = &'a serde_json::Value>,
) -> Option<String> {
    events.rev().find_map(|event| {
        studio_core::turn_failure::TurnFailure::from_event(event)
            .map(|failure| failure.code)
            .filter(|code| long_lasting_reason(code) && !personal_reason(code))
    })
}

/// After newly stored transcript events, queue the outage's DM to each linked instance admin,
/// before the stored failure wakes a waiting reply, so that reply already names them.
/// A notice already queued for this outage is not queued again.
pub(crate) async fn note_stored_failure(
    pool: &sqlx::PgPool,
    origin: &str,
    conversation: Uuid,
    reason: Option<String>,
) {
    let Some(reason) = reason else {
        return;
    };
    let queued = match crate::auth::identity::IdentityConfig::from_env() {
        Ok(Some(config)) => {
            notify_admins(pool, origin, &config.issuer, conversation, &reason).await
        }
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = queued {
        tracing::warn!(%error, %conversation, "team-model outage DM not queued");
    }
}

/// The admins (actor id, name) whose DM for `outage` is posted or queued to post. A notice
/// past the hourly cap is `quiet`, never posted, so it does not count.
async fn told(pool: &sqlx::PgPool, outage: &Outage) -> AppResult<Vec<(Uuid, String)>> {
    let rows = sqlx::query(
        "SELECT DISTINCT u.id, COALESCE(NULLIF(btrim(u.name), ''), 'an admin') AS name \
         FROM chat_prompts p \
         JOIN chat_links l ON l.install_id=p.install_id AND l.external_user_id=p.external_user_id \
           AND l.revoked_at IS NULL \
         JOIN users u ON u.id=l.actor_id \
         WHERE p.kind='notice' AND p.target_id=$1 AND p.request_id=$2 \
           AND NOT p.detail ? 'quiet' \
         ORDER BY 2, 1",
    )
    .bind(outage.connection)
    .bind(&outage.request)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.get("id"), row.get("name")))
        .collect())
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
async fn notify_admins(
    pool: &sqlx::PgPool,
    origin: &str,
    issuer: &str,
    conversation: Uuid,
    reason: &str,
) -> AppResult<()> {
    let outage = outage_of(pool, conversation, reason).await?;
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
        detail: admin_dm(error_plain(reason), &since, origin),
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
    .bind(issuer)
    .fetch_all(pool)
    .await?;
    for row in rows {
        let install: Uuid = row.get("install_id");
        let user: String = row.get("external_user_id");
        crate::chat::prompts::insert(pool, install, &user, &item).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://studio.example";

    /// Only a person who may open Billing gets its link.
    #[test]
    fn used_up_credit_links_to_billing_or_names_whom_to_ask() {
        let page = "https://account.example/tenants/t/billing";
        assert_eq!(
            credit_line(Some(page), false),
            format!("Add credit on the [Billing page]({page}) to continue.")
        );
        assert_eq!(
            credit_line(Some(page), true),
            format!("Add credit on the <{page}|Billing page> to continue.")
        );
        for slack in [false, true] {
            assert_eq!(
                credit_line(None, slack),
                "Ask an organization admin to add credit."
            );
        }
        // The outage DM is for the team's own provider, never for credit or ended billing.
        for reason in [NO_CREDIT, BILLING_ENDED] {
            let event = json!({"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED",
                "details":{"personFacingReason":reason}}});
            assert_eq!(stored_failure([&event].into_iter()), None);
        }
    }

    /// Ended billing never asks for credit and never tells anyone to resume. Only a person who
    /// may open the instance's page gets its link.
    #[test]
    fn ended_billing_links_to_the_instance_or_names_whom_to_ask() {
        let page = "https://account.example/tenants/t/settings";
        let ask = "Ask the people who run this Hamster installation to start billing again for";
        assert_eq!(
            ended_line(Some(page), false),
            format!("{ask} [this instance]({page}).")
        );
        assert_eq!(
            ended_line(Some(page), true),
            format!("{ask} <{page}|this instance>.")
        );
        for slack in [false, true] {
            assert_eq!(
                ended_line(None, slack),
                "Ask an organization admin to get billing started again."
            );
        }
    }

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
        assert_eq!(ask, "Ask Ada to choose another provider.");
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

    /// A person's own failing provider or model names whose it is and links to that person's
    /// own settings, never the team's key and never "add a key"; it is not a team failure.
    #[test]
    fn a_personal_failure_points_the_owner_at_their_own_settings() {
        for (reason, label, tab) in [
            (
                "personal_model_out_of_credit",
                "Fix it in your Inference settings",
                "connections",
            ),
            (
                "personal_model_key_invalid",
                "Fix it in your Inference settings",
                "connections",
            ),
            (
                "personal_model_not_offered",
                "Choose another model in your Inference settings",
                "models",
            ),
        ] {
            let url = format!("{ORIGIN}/#settings/personal-inference?tab={tab}");
            let web = personal_line(reason, true, false, ORIGIN);
            assert!(web.contains(&format!("[{label}]({url})")), "{web}");
            let slack = personal_line(reason, true, true, ORIGIN);
            assert!(slack.contains(&format!("<{url}|{label}>")), "{slack}");
            let other = personal_line(reason, false, false, ORIGIN);
            assert!(!other.contains("#settings"), "{other}");
            for text in [&web, &slack, &other] {
                assert!(!text.contains("team") && !text.contains("add"), "{text}");
            }
            let failed = |code: &str| {
                json!({"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED",
                    "message":"The model did not answer.",
                    "details":{"personFacingReason":code,"retryable":false}}})
            };
            assert_eq!(stored_failure([failed(reason)].iter()), None);
            assert!(stored_failure([failed("team_model_key_invalid")].iter()).is_some());
        }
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

    /// One model call in `conversation` on `connection`; `outcome` is `completed`, `failed`
    /// or `""` (still running). Returns its call id.
    async fn call(
        pool: &sqlx::PgPool,
        conversation: Uuid,
        connection: Uuid,
        outcome: &str,
    ) -> anyhow::Result<Uuid> {
        call_model(pool, conversation, connection, "m", outcome).await
    }

    async fn call_model(
        pool: &sqlx::PgPool,
        conversation: Uuid,
        connection: Uuid,
        model: &str,
        outcome: &str,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        let completion = if outcome.is_empty() {
            "NULL".to_owned()
        } else {
            format!("'{{\"outcome\":\"{outcome}\"}}'::jsonb")
        };
        fixture(pool, &format!("INSERT INTO model_call_permits(aggregate_budget_id,call_id,tenant_id,org_id,actor_id,conversation_id,session_id,scope,interactive_budget_id,connection_revision,provider,model_id,request_hash,permit_hash,permit_expires_at,deadline,input_reserved,output_reserved,max_output_tokens,provider_connection_id,completion,created_at) VALUES(gen_random_uuid(),$3,'outage',gen_random_uuid(),$1,$1,'s','{{}}'::jsonb,gen_random_uuid(),1,'openrouter.chat','{model}',repeat('a',64),md5(gen_random_uuid()::text)||md5(gen_random_uuid()::text),now()+interval '1 hour',now()+interval '1 hour',1024,1024,1024,$2,{completion},clock_timestamp())"), &[conversation, connection, id]).await?;
        Ok(id)
    }

    async fn notices(pool: &sqlx::PgPool) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM chat_prompts WHERE kind='notice'")
                .fetch_one(pool)
                .await?,
        )
    }

    /// A call on someone's personal provider or on another team connection keeps the outage,
    /// so its DM is not sent again; a success on the connection that failed starts a new one.
    /// Members read the names of the admins whose DM is posted or queued; an admin in a channel
    /// reads that they got a DM. A member's own provider failing sends nothing.
    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_only_a_success_on_the_failed_connection_ends_the_outage() -> anyhow::Result<()>
    {
        let scratch = studio_db::test_util::TestSchema::create("model_outage", 4).await?;
        let pool = scratch.pool();
        let result = async {
            let (failed, other_team, personal) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            let (asker, member) = (Uuid::new_v4(), Uuid::new_v4());
            call(&pool, asker, failed, "completed").await?;
            // Started before the outage, finishes during it: must not move the outage key.
            let slow = call(&pool, asker, failed, "").await?;
            call(&pool, asker, failed, "failed").await?;
            let credit = "team_model_out_of_credit";
            let outage = outage_of(&pool, asker, credit).await?;
            assert_eq!(outage.connection, failed);
            fixture(&pool, "UPDATE model_call_permits SET completion='{\"outcome\":\"completed\"}' WHERE call_id=$1", &[slow]).await?;

            call(&pool, member, personal, "completed").await?;
            call(&pool, member, other_team, "completed").await?;
            call(&pool, member, failed, "failed").await?;
            assert_eq!(outage_of(&pool, member, credit).await?.request, outage.request, "another connection or a late finish ended the outage");

            // The DM reaches admins through their Slack link to the conversation's org.
            let (org, install, ada, lin, mo) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            fixture(&pool, "INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation) VALUES($1,$2,$1,'op')", &[member, org]).await?;
            fixture(&pool, "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','UAPP','ref',1)", &[install, org]).await?;
            fixture(&pool, "INSERT INTO users(id,name) VALUES($1,'Ada'),($2,'Lin'),($3,'Ada')", &[ada, lin, mo]).await?;
            fixture(&pool, "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES(gen_random_uuid(),$4,'UADA',$1,gen_random_uuid()),(gen_random_uuid(),$4,'ULIN',$2,gen_random_uuid()),(gen_random_uuid(),$4,'UMO',$3,gen_random_uuid())", &[ada, lin, mo, install]).await?;
            fixture(&pool, "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$1,'iss','ada'),($2,$2,'iss','lin')", &[ada, lin]).await?;
            fixture(&pool, "INSERT INTO identity_administrators(identity_id) VALUES($1),($2)", &[ada, lin]).await?;
            notify_admins(&pool, ORIGIN, "iss", member, "team_model_out_of_credit").await?;
            notify_admins(&pool, ORIGIN, "iss", asker, "team_model_out_of_credit").await?;
            assert_eq!(notices(&pool).await?, 2, "one queued DM per linked admin, not per failure");

            // Queued DMs count as told, before the poster sends them; a capped (quiet) one does not.
            fixture(&pool, "UPDATE chat_prompts SET detail=detail||'{\"quiet\":true}' WHERE external_user_id='ULIN'", &[]).await?;
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let shown = notice_for(&state, member, Uuid::new_v4(), "team_model_out_of_credit", true, false).await?;
            assert_eq!(shown, Some((format!("{TOLD_PREFIX}Ada."), false)));
            let own = notice_for(&state, member, ada, "team_model_out_of_credit", true, false).await?;
            assert_eq!(own, Some((TOLD_YOU.to_owned(), false)));
            // Mo shares Ada's name but was not told.
            let namesake = notice_for(&state, member, mo, "team_model_out_of_credit", true, false).await?;
            assert_eq!(namesake, Some((format!("{TOLD_PREFIX}Ada."), false)));

            // A member's own provider failing is not the team's outage: their own copy, no DM.
            let owner = Uuid::new_v4();
            fixture(&pool, "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,label,provider_name,profile_name) VALUES($1,'outage','anthropic','api-key','inference','personal',$2,'Mine','anthropic','p')", &[personal, owner]).await?;
            let mine = Uuid::new_v4();
            fixture(&pool, "INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation) VALUES($1,$2,$1,'op')", &[mine, org]).await?;
            call(&pool, mine, personal, "failed").await?;
            assert!(outage_of(&pool, mine, credit).await?.personal);
            // An earlier agent names the team's reason for it: no copy.
            assert_eq!(notice_for(&state, mine, owner, "team_model_key_invalid", true, false).await?, None);
            // The fixture's caller is the conversation id.
            let (theirs, _) = notice_for(&state, mine, mine, "personal_model_key_invalid", false, false).await?.unwrap();
            assert!(theirs.contains("#settings/personal-inference?tab=connections"), "{theirs}");
            let other = notice_for(&state, mine, ada, "personal_model_key_invalid", false, true).await?;
            assert_eq!(other, Some(("Only the person who connected it can fix it.".into(), false)));
            notify_admins(&pool, ORIGIN, "iss", mine, "team_model_key_invalid").await?;
            assert_eq!(notices(&pool).await?, 2, "a personal failure queued an admin DM");

            call(&pool, member, failed, "completed").await?;
            call(&pool, member, failed, "failed").await?;
            let next = outage_of(&pool, member, credit).await?;
            assert_eq!(next.connection, failed);
            assert_ne!(next.request, outage.request, "a success on the failed connection kept the outage");
            assert!(told(&pool, &next).await?.is_empty());
            notify_admins(&pool, ORIGIN, "iss", member, "team_model_out_of_credit").await?;
            assert_eq!(notices(&pool).await?, 4, "a new outage DMs again");
            anyhow::Ok(())
        }
        .await;
        scratch.drop().await?;
        result
    }

    /// Two calls fail on one connection and are stored out of start order: the later call's
    /// failure queues the DM first, and the earlier call's failure keeps that key.
    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_failures_stored_out_of_order_send_one_dm() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("model_outage_order", 4).await?;
        let pool = scratch.pool();
        let result = async {
            let (failed, early, late) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            let (org, install, ada) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            for conversation in [early, late] {
                fixture(&pool, "INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation) VALUES($1,$2,$1,'op')", &[conversation, org]).await?;
            }
            fixture(&pool, "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','UAPP','ref',1)", &[install, org]).await?;
            fixture(&pool, "INSERT INTO users(id,name) VALUES($1,'Ada')", &[ada]).await?;
            fixture(&pool, "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES(gen_random_uuid(),$2,'UADA',$1,gen_random_uuid())", &[ada, install]).await?;
            fixture(&pool, "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$1,'iss','ada')", &[ada]).await?;
            fixture(&pool, "INSERT INTO identity_administrators(identity_id) VALUES($1)", &[ada]).await?;
            call(&pool, early, failed, "completed").await?;
            let first = call(&pool, early, failed, "").await?;
            call(&pool, late, failed, "failed").await?;
            notify_admins(&pool, ORIGIN, "iss", late, "team_model_out_of_credit").await?;
            fixture(&pool, "UPDATE model_call_permits SET completion='{\"outcome\":\"failed\"}' WHERE call_id=$1", &[first]).await?;
            let credit = "team_model_out_of_credit";
            assert_eq!(outage_of(&pool, early, credit).await?.request, outage_of(&pool, late, credit).await?.request);
            notify_admins(&pool, ORIGIN, "iss", early, "team_model_out_of_credit").await?;
            assert_eq!(notices(&pool).await?, 1, "an earlier call's failure DMed again");

            // Another model completing between two failures of one model does not end its
            // outage, whether credit ran out or the model was retired.
            for (reason, connection) in [(credit, Uuid::new_v4()), ("team_model_not_offered", Uuid::new_v4())] {
                let before = notices(&pool).await?;
                call_model(&pool, early, connection, "y", "failed").await?;
                notify_admins(&pool, ORIGIN, "iss", early, reason).await?;
                for _ in 0..3 {
                    call_model(&pool, late, connection, "x", "completed").await?;
                    call_model(&pool, early, connection, "y", "failed").await?;
                    notify_admins(&pool, ORIGIN, "iss", early, reason).await?;
                }
                assert_eq!(notices(&pool).await?, before + 1, "{reason}: another model's success DMed again");
                // The other model answered after that notice, so its own failure is a new outage.
                call_model(&pool, late, connection, "x", "failed").await?;
                notify_admins(&pool, ORIGIN, "iss", late, "team_model_key_invalid").await?;
                let expected = before + 2;
                assert_eq!(notices(&pool).await?, expected, "{reason}: then a dead key");
                // The model that failed completing ends it.
                call_model(&pool, early, connection, "y", "completed").await?;
                call_model(&pool, early, connection, "y", "failed").await?;
                notify_admins(&pool, ORIGIN, "iss", early, reason).await?;
                assert_eq!(notices(&pool).await?, expected + 1, "{reason}: a new outage");
            }

            // A dead key fails every model: one notice. Once a model has answered again, its
            // next failure is a new outage, though the told model was never called again.
            let connection = Uuid::new_v4();
            let before = notices(&pool).await?;
            for model in ["x", "y", "z", "x"] {
                call_model(&pool, early, connection, model, "failed").await?;
                notify_admins(&pool, ORIGIN, "iss", early, "team_model_key_invalid").await?;
            }
            assert_eq!(notices(&pool).await?, before + 1, "one dead key on three models");
            call_model(&pool, late, connection, "y", "completed").await?;
            for _ in 0..2 {
                call_model(&pool, late, connection, "y", "failed").await?;
                notify_admins(&pool, ORIGIN, "iss", late, "team_model_key_invalid").await?;
            }
            assert_eq!(notices(&pool).await?, before + 2, "a later outage on another model");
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
