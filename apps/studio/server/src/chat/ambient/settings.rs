//! Which decision model an organization's channels use (feature note §12.1): the stored choice,
//! the admin API, and building the provider from them. The default, with no row, is Jev through
//! the model broker on the platform OpenRouter key, billed to the instance's credits. A row picks
//! one decision provider with its model, thresholds and, for a bring-your-own key, a reference
//! into the secret store (as the chat app tokens do). Jev's own key is the team's OpenRouter key,
//! which the broker uses instead of the platform key; the team pays OpenRouter. With no Jev key
//! of its own, the key the Decisions job chose in Settings → Instance → Inference serves (the broker's own
//! key, or an instance OpenRouter connection: `provider_models::decisions`); with nothing
//! chosen, the OpenRouter connection saved in Settings → Instance → Inference does
//! (`provider_models::saved_openrouter`). There is no
//! fallback: a row that cannot be built or read fails the decision, and the channel stays
//! silent. It never falls back to Jev.
use super::decide::Thresholds;
use super::provider::{
    DecisionProvider, Kind, foundry,
    gemini::Gemini,
    jev::{self, Jev},
    openai::Openai,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
    variables::secret_store,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;
use zeroize::Zeroizing;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/organizations/{org}/chat/decisions",
            get(status).put(save).delete(remove),
        )
        .route(
            "/api/v1/admin/organizations/{org}/chat/decisions/cooldown",
            put(save_cooldown),
        )
}

/// Minutes the bot stays quiet in a channel after an unprompted post or reaction, when the
/// organization sets nothing.
pub(super) const DEFAULT_COOLDOWN_MINUTES: i32 = 30;
const MAX_COOLDOWN_MINUTES: i32 = 1440;

/// The organization's cooldown in minutes: its row, else the default. 0 is off.
pub(in crate::chat) async fn cooldown_minutes(pool: &sqlx::PgPool, org: Uuid) -> AppResult<i32> {
    let stored: Option<i32> =
        sqlx::query_scalar("SELECT cooldown_minutes FROM chat_ambient_settings WHERE org_id=$1")
            .bind(org)
            .fetch_optional(pool)
            .await?;
    Ok(stored.unwrap_or(DEFAULT_COOLDOWN_MINUTES))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveCooldown {
    cooldown_minutes: i32,
}

async fn save_cooldown(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<SaveCooldown>,
) -> AppResult<Json<Value>> {
    authorize(&state, &user, org).await?;
    if !(0..=MAX_COOLDOWN_MINUTES).contains(&input.cooldown_minutes) {
        return Err(invalid(
            "The cooldown must be from 0 to 1440 minutes. 0 turns it off.",
        ));
    }
    sqlx::query(
        "INSERT INTO chat_ambient_settings(org_id,cooldown_minutes,updated_by) VALUES($1,$2,$3) \
         ON CONFLICT (org_id) DO UPDATE SET cooldown_minutes=$2,updated_by=$3,updated_at=now()",
    )
    .bind(org)
    .bind(input.cooldown_minutes)
    .bind(user.user_id)
    .execute(&state.pool)
    .await?;
    Ok(Json(json!({"cooldownMinutes": input.cooldown_minutes})))
}

/// A stored choice, as the table keeps it.
#[derive(Debug, Clone)]
pub(super) struct Choice {
    pub id: Uuid,
    pub provider: String,
    pub model: String,
    pub endpoint: Option<String>,
    pub secret_reference: Option<String>,
    pub engage: Option<f64>,
    pub reply: Option<f64>,
    pub addressee: Option<f64>,
}

/// A provider ready to ask, with the key it sends.
pub(crate) struct Resolved {
    pub provider: Box<dyn DecisionProvider>,
    pub key: Option<Zeroizing<String>>,
}

/// Why a decision could not start, with what is known of the provider for the log.
pub(crate) struct Failure {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub message: String,
}

fn invalid(message: &str) -> AppError {
    AppError::Invalid(message.into())
}

fn threshold(value: Option<f64>, name: &str) -> Result<Option<f64>, String> {
    match value {
        Some(v) if !v.is_finite() || !(0.0..=1.0).contains(&v) => Err(format!(
            "The {name} threshold must be a number from 0 to 1."
        )),
        other => Ok(other),
    }
}

/// Builds the adapter a row names, or says why it cannot. Pure: no key, no network.
///
/// Jev may leave thresholds empty and use its tuned starting settings. Any other provider must
/// state all three: Jev's numbers are tuned to Jev 1.14 and mean nothing to another model.
pub(super) fn build_provider(row: &Choice) -> Result<Box<dyn DecisionProvider>, String> {
    let kind = Kind::parse(&row.provider).ok_or("The decision provider is not known.")?;
    if !kind.enabled() {
        return Err(format!(
            "{} is not verified against its published API and is turned off on this instance.",
            kind.label()
        ));
    }
    if !kind.model_ok(&row.model) {
        return Err(format!(
            "{} is not a model {} accepts.",
            row.model,
            kind.label()
        ));
    }
    let engage = threshold(row.engage, "engage")?;
    let reply = threshold(row.reply, "reply")?;
    let addressee = threshold(row.addressee, "addressee")?;
    let thresholds = match kind {
        Kind::Typesafe => Thresholds {
            engage: engage.unwrap_or(jev::DEFAULT_THRESHOLDS.engage),
            reply: reply.unwrap_or(jev::DEFAULT_THRESHOLDS.reply),
            addressee: addressee.unwrap_or(jev::DEFAULT_THRESHOLDS.addressee),
        },
        _ => match (engage, reply, addressee) {
            (Some(engage), Some(reply), Some(addressee)) => Thresholds {
                engage,
                reply,
                addressee,
            },
            _ => {
                return Err(format!(
                    "{} needs its own engage, reply and addressee thresholds.",
                    kind.label()
                ));
            }
        },
    };
    if kind != Kind::AzureFoundry && row.endpoint.is_some() {
        return Err(format!(
            "{} has a fixed address and takes no endpoint.",
            kind.label()
        ));
    }
    Ok(match kind {
        // Jev runs only through the model broker, with the team's OpenRouter key when stored.
        Kind::Typesafe => Box::new(Jev {
            model: row.model.clone(),
            thresholds,
        }),
        Kind::Gemini => Box::new(Gemini { thresholds }),
        Kind::Openai => Box::new(Openai { thresholds }),
        Kind::AzureFoundry => Box::new(foundry::Foundry {
            model: row.model.clone(),
            origin: foundry::endpoint_origin(row.endpoint.as_deref().unwrap_or_default())?,
            thresholds,
        }),
    })
}

/// Jev with no stored choice, always through the model broker. There is no direct path: an
/// installation without a broker authority fails the call with `not_configured`.
fn default_resolved() -> Resolved {
    Resolved {
        provider: Box::new(Jev {
            model: jev::MODEL.into(),
            thresholds: jev::DEFAULT_THRESHOLDS,
        }),
        key: None,
    }
}

fn row_of(r: &sqlx::postgres::PgRow) -> Choice {
    Choice {
        id: r.get("id"),
        provider: r.get("provider"),
        model: r.get("model"),
        endpoint: r.get("endpoint"),
        secret_reference: r.get("secret_reference"),
        engage: r.get("engage_threshold"),
        reply: r.get("reply_threshold"),
        addressee: r.get("addressee_threshold"),
    }
}

const COLUMNS: &str = "id,provider,model,endpoint,secret_reference,engage_threshold,reply_threshold,addressee_threshold";

/// The row for exactly this scope: the project's own, or (`None`) the organization's.
async fn stored(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Option<Uuid>,
) -> AppResult<Option<Choice>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM chat_decision_providers WHERE org_id=$1 AND project_id IS NOT DISTINCT FROM $2"
    );
    Ok(sqlx::query(&sql)
        .bind(org)
        .bind(project)
        .fetch_optional(pool)
        .await?
        .map(|r| row_of(&r)))
}

/// The provider for a burst: the project's row, else the organization's, else the default.
/// Jev with no key of its own uses, in order: the key the Decisions job chose in Settings >
/// Models (the broker's own key, or an instance OpenRouter connection); with nothing chosen,
/// the OpenRouter key saved in Settings → Instance → Inference (`provider_models::saved_openrouter`);
/// else the broker's own key.
pub(crate) async fn resolve(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Option<Uuid>,
) -> Result<Resolved, Failure> {
    let (resolved, from_row) = resolve_choice(pool, org, project).await?;
    if resolved.key.is_some() || resolved.provider.kind() != Kind::Typesafe {
        return Ok(resolved);
    }
    let failed = |message: String| Failure {
        provider: Some(Kind::Typesafe.as_str().into()),
        model: Some(resolved.provider.model().into()),
        message,
    };
    match chosen_key(pool).await.map_err(failed)? {
        Some((model, key)) => {
            // A stored row names its own model; only the default takes the job's.
            let provider = if from_row {
                resolved.provider
            } else {
                Box::new(Jev {
                    model,
                    thresholds: jev::DEFAULT_THRESHOLDS,
                })
            };
            Ok(Resolved { provider, key })
        }
        None => match crate::provider_models::saved_openrouter::key(pool, org).await {
            Ok(key) => Ok(Resolved { key, ..resolved }),
            Err(error) => {
                // The broker then uses its own key, as with no saved connection.
                tracing::warn!(%org, %error, "chat decision: the saved OpenRouter key cannot be read");
                Ok(resolved)
            }
        },
    }
}

/// Whether someone chose a decision model, for a project, its organization or the instance. A
/// choice that cannot be read counts: `not_configured` is then a fault, not a missing setup.
pub(crate) async fn is_chosen(pool: &sqlx::PgPool, org: Uuid, project: Option<Uuid>) -> bool {
    !matches!(resolve_choice(pool, org, project).await, Ok((_, false)))
        || !matches!(
            crate::provider_models::decisions::chosen(pool).await,
            Ok(None)
        )
}

/// The model and key the Decisions job chose, `None` when nothing is chosen. A chosen key
/// that cannot be read is an error: the decision fails and the channel stays silent, rather
/// than spending the platform's credits the team chose not to use.
async fn chosen_key(
    pool: &sqlx::PgPool,
) -> Result<Option<(String, Option<Zeroizing<String>>)>, String> {
    use crate::provider_models::decisions::{self, KeySource};
    let Some(chosen) = decisions::chosen(pool)
        .await
        .map_err(|e| format!("settings: {e}"))?
    else {
        return Ok(None);
    };
    let key = match chosen.key {
        KeySource::Platform => None,
        KeySource::Connection(name) => {
            let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
                .map_err(|_| "credential: model settings are unavailable".to_string())?;
            Some(
                crate::provider_models::saved_openrouter::export_named(&tenant, &name)
                    .await
                    .map_err(|e| {
                        format!("credential: the chosen OpenRouter key cannot be read: {e}")
                    })?,
            )
        }
    };
    Ok(Some((chosen.model, key)))
}

async fn resolve_choice(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Option<Uuid>,
) -> Result<(Resolved, bool), Failure> {
    let unknown = |message: String| Failure {
        provider: None,
        model: None,
        message,
    };
    let mut row = None;
    if let Some(project) = project {
        row = stored(pool, org, Some(project))
            .await
            .map_err(|e| unknown(format!("settings: {e}")))?;
    }
    if row.is_none() {
        row = stored(pool, org, None)
            .await
            .map_err(|e| unknown(format!("settings: {e}")))?;
    }
    let Some(row) = row else {
        return Ok((default_resolved(), false));
    };
    let failed = |message: String| Failure {
        provider: Some(row.provider.clone()),
        model: Some(row.model.clone()),
        message,
    };
    let provider = build_provider(&row).map_err(failed)?;
    let key = match &row.secret_reference {
        None if row.provider == Kind::Typesafe.as_str() => None,
        Some(reference) => Some(Zeroizing::new(
            secret_store::read(row.id, reference)
                .await
                .map_err(|_| failed("credential: the stored key cannot be read".into()))?,
        )),
        None => return Err(failed("credential: no key is stored".into())),
    };
    Ok((Resolved { provider, key }, true))
}

// ---- Admin API ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    project: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    project_id: Option<Uuid>,
    provider: String,
    model: String,
    endpoint: Option<String>,
    /// Taken once and kept in the secret store. Never returned and never logged: this type has
    /// no `Debug`.
    api_key: Option<String>,
    engage: Option<f64>,
    reply: Option<f64>,
    addressee: Option<f64>,
}

async fn authorize(state: &AppState, user: &CurrentUser, org: Uuid) -> AppResult<()> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await
        .map(|_| ())
}

async fn project_in(state: &AppState, org: Uuid, project: Option<Uuid>) -> AppResult<()> {
    let Some(project) = project else {
        return Ok(());
    };
    let found: Option<i32> = sqlx::query_scalar("SELECT 1 FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project)
        .bind(org)
        .fetch_optional(&state.pool)
        .await?;
    found.map(|_| ()).ok_or(AppError::NotFound)
}

fn view(row: &Choice) -> Value {
    // The effective thresholds, so the admin sees what runs.
    let t = build_provider(row).ok().map(|p| p.thresholds());
    json!({
        "provider": row.provider,
        "model": row.model,
        "endpoint": row.endpoint,
        "hasKey": row.secret_reference.is_some(),
        "engage": t.map(|t| t.engage).or(row.engage),
        "reply": t.map(|t| t.reply).or(row.reply),
        "addressee": t.map(|t| t.addressee).or(row.addressee),
        "usable": t.is_some(),
    })
}

fn catalog() -> Value {
    Value::Array(
        Kind::ALL
            .iter()
            .map(|k| {
                json!({
                    "id": k.as_str(),
                    "label": k.label(),
                    "verified": k.verified(),
                    "enabled": k.enabled(),
                    "needsEndpoint": *k == Kind::AzureFoundry,
                    "needsThresholds": *k != Kind::Typesafe,
                })
            })
            .collect(),
    )
}

async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Query(scope): Query<Scope>,
) -> AppResult<Json<Value>> {
    authorize(&state, &user, org).await?;
    project_in(&state, org, scope.project).await?;
    let organization = stored(&state.pool, org, None).await?;
    let project = match scope.project {
        Some(p) => stored(&state.pool, org, Some(p)).await?,
        None => None,
    };
    Ok(Json(json!({
        "available": secret_store::available(),
        "default": {
            "provider": Kind::Typesafe.as_str(),
            "model": jev::MODEL,
            "engage": jev::DEFAULT_THRESHOLDS.engage,
            "reply": jev::DEFAULT_THRESHOLDS.reply,
            "addressee": jev::DEFAULT_THRESHOLDS.addressee,
        },
        "providers": catalog(),
        "cooldownMinutes": cooldown_minutes(&state.pool, org).await?,
        "defaultCooldownMinutes": DEFAULT_COOLDOWN_MINUTES,
        "organization": organization.as_ref().map(view),
        "project": project.as_ref().map(view),
    })))
}

async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<Save>,
) -> AppResult<Json<Value>> {
    authorize(&state, &user, org).await?;
    project_in(&state, org, input.project_id).await?;
    let existing = stored(&state.pool, org, input.project_id).await?;
    let id = existing.as_ref().map_or_else(Uuid::new_v4, |r| r.id);
    let key = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());
    if key.is_some_and(|k| k.len() > 8192) {
        return Err(invalid("The API key is too long."));
    }
    // A key already stored stays when the provider is the same and no new key comes.
    let kept = existing
        .as_ref()
        .filter(|r| r.provider == input.provider)
        .and_then(|r| r.secret_reference.clone());
    let candidate = Choice {
        id,
        provider: input.provider.clone(),
        model: input.model.trim().to_owned(),
        endpoint: input
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(String::from),
        secret_reference: key.map(|_| String::new()).or(kept.clone()),
        engage: input.engage,
        reply: input.reply,
        addressee: input.addressee,
    };
    let provider = build_provider(&candidate).map_err(AppError::Invalid)?;
    if provider.kind() != Kind::Typesafe && candidate.secret_reference.is_none() {
        return Err(invalid("This provider needs an API key."));
    }
    if key.is_some() && !secret_store::available() {
        return Err(AppError::Unavailable(
            "Credential storage is not set up on this instance, so the key cannot be saved.".into(),
        ));
    }
    let new_reference = match key {
        Some(key) => Some(secret_store::store(id, Uuid::new_v4(), key).await?),
        None => None,
    };
    let reference = new_reference.clone().or(kept);
    let endpoint = match provider.kind() {
        Kind::AzureFoundry => candidate
            .endpoint
            .as_deref()
            .map(foundry::endpoint_origin)
            .transpose()
            .map_err(AppError::Invalid)?,
        _ => None,
    };
    let saved = write(
        &state.pool,
        org,
        input.project_id,
        user.user_id,
        &Choice {
            secret_reference: reference.clone(),
            endpoint,
            ..candidate
        },
        existing.is_some(),
    )
    .await;
    if let Err(error) = saved {
        if let Some(r) = &new_reference {
            revoke(id, r).await;
        }
        return Err(error);
    }
    // The key this save replaced or dropped is deleted once the new row is in place.
    if let Some(old) = existing.and_then(|r| r.secret_reference)
        && reference.as_ref() != Some(&old)
    {
        revoke(id, &old).await;
    }
    status_after(&state, org, input.project_id, user).await
}

async fn status_after(
    state: &AppState,
    org: Uuid,
    project: Option<Uuid>,
    user: CurrentUser,
) -> AppResult<Json<Value>> {
    status(
        State(state.clone()),
        user,
        Path(org),
        Query(Scope { project }),
    )
    .await
}

async fn write(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Option<Uuid>,
    user: Uuid,
    row: &Choice,
    update: bool,
) -> AppResult<()> {
    let sql = if update {
        "UPDATE chat_decision_providers SET provider=$4,model=$5,endpoint=$6,secret_reference=$7,engage_threshold=$8,reply_threshold=$9,addressee_threshold=$10,updated_by=$11,updated_at=now() WHERE id=$1 AND org_id=$2 AND project_id IS NOT DISTINCT FROM $3"
    } else {
        "INSERT INTO chat_decision_providers(id,org_id,project_id,provider,model,endpoint,secret_reference,engage_threshold,reply_threshold,addressee_threshold,updated_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)"
    };
    sqlx::query(sql)
        .bind(row.id)
        .bind(org)
        .bind(project)
        .bind(&row.provider)
        .bind(&row.model)
        .bind(&row.endpoint)
        .bind(&row.secret_reference)
        .bind(row.engage)
        .bind(row.reply)
        .bind(row.addressee)
        .bind(user)
        .execute(pool)
        .await?;
    Ok(())
}

/// A deleted or replaced key that cannot be revoked leaves an unused secret, logged by owner only.
async fn revoke(owner: Uuid, reference: &str) {
    if let Err(error) = secret_store::revoke(owner, reference).await {
        tracing::warn!(%owner, %error, "could not delete a decision provider key");
    }
}

async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Query(scope): Query<Scope>,
) -> AppResult<StatusCode> {
    authorize(&state, &user, org).await?;
    project_in(&state, org, scope.project).await?;
    let removed = sqlx::query(
        "DELETE FROM chat_decision_providers WHERE org_id=$1 AND project_id IS NOT DISTINCT FROM $2 RETURNING id,secret_reference",
    )
    .bind(org)
    .bind(scope.project)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(r) = removed
        && let Some(reference) = r.get::<Option<String>, _>("secret_reference")
    {
        revoke(r.get("id"), &reference).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(provider: &str, model: &str) -> Choice {
        Choice {
            id: Uuid::nil(),
            provider: provider.into(),
            model: model.into(),
            endpoint: None,
            secret_reference: Some("ref".into()),
            engage: None,
            reply: None,
            addressee: None,
        }
    }

    fn tuned(mut r: Choice) -> Choice {
        r.engage = Some(0.6);
        r.reply = Some(0.9);
        r.addressee = Some(0.5);
        r
    }

    #[test]
    fn jev_uses_its_starting_thresholds_unless_set() {
        let p = build_provider(&row("typesafe", "jev-1.14.0")).unwrap();
        assert_eq!(p.thresholds(), jev::DEFAULT_THRESHOLDS);
        let mut r = row("typesafe", "jev-1.14.0");
        r.reply = Some(0.9);
        let t = build_provider(&r).unwrap().thresholds();
        assert_eq!((t.engage, t.reply, t.addressee), (0.75, 0.9, 0.70));
    }

    #[test]
    fn another_provider_must_state_all_three_thresholds() {
        let e = build_provider(&row("gemini", "gemini-decision-1"))
            .err()
            .unwrap();
        assert!(e.contains("thresholds"), "{e}");
        let mut partial = row("openai", "gpt-6-luna");
        partial.engage = Some(0.7);
        assert!(build_provider(&partial).is_err());
        let t = build_provider(&tuned(row("openai", "gpt-6-luna")))
            .unwrap()
            .thresholds();
        assert_eq!((t.engage, t.reply, t.addressee), (0.6, 0.9, 0.5));
    }

    #[test]
    fn thresholds_out_of_range_or_not_finite_are_refused() {
        for bad in [1.5, -0.1, f64::NAN, f64::INFINITY] {
            let mut r = tuned(row("gemini", "gemini-decision-1"));
            r.engage = Some(bad);
            assert!(build_provider(&r).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_decision_models_are_accepted() {
        for (p, m) in [
            ("typesafe", "jev-latest"),
            ("typesafe", "gpt-6-luna"),
            ("gemini", "gemini-2.5-pro"),
            ("openai", "gpt-5"),
            ("openai", "gpt-6-luna/../x"),
            ("unknown", "x"),
            // Studio never calls OpenRouter itself: only the model broker does.
            ("openrouter", "typesafe/jev-1.14"),
        ] {
            assert!(build_provider(&tuned(row(p, m))).is_err(), "{p} {m}");
        }
    }

    #[test]
    fn a_fixed_address_provider_takes_no_endpoint() {
        let mut r = tuned(row("gemini", "gemini-decision-1"));
        r.endpoint = Some("https://evil.example.com".into());
        assert!(build_provider(&r).is_err());
    }

    #[test]
    fn the_unverified_provider_is_off_by_default() {
        let mut r = tuned(row("azure_foundry", "my-deploy"));
        r.endpoint = Some("https://res.services.ai.azure.com".into());
        let e = build_provider(&r).err().unwrap();
        assert!(e.contains("not verified"), "{e}");
        assert!(!Kind::AzureFoundry.enabled() && Kind::Openai.enabled());
    }

    #[test]
    fn jev_with_no_key_goes_through_the_broker() {
        let mut r = row("typesafe", "jev-1.14.0");
        r.secret_reference = None;
        let p = build_provider(&r).unwrap();
        let route = p.request("s", &[]).unwrap().route;
        assert!(matches!(
            route,
            super::super::provider::Route::Broker { .. }
        ));
        // With the team's own OpenRouter key, Jev still goes through the broker.
        let own = build_provider(&row("typesafe", "jev-1.14.0")).unwrap();
        assert!(matches!(
            own.request("s", &[]).unwrap().route,
            super::super::provider::Route::Broker { .. }
        ));
    }

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_the_decisions_job_picks_the_key_and_fails_closed() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("ambient_decisions_job", 4).await?;
        let result = decisions_job(scratch.pool()).await;
        scratch.drop().await?;
        result
    }

    async fn decisions_job(pool: sqlx::PgPool) -> anyhow::Result<()> {
        studio_db::migrate(&pool).await?;
        // No tenant (local dev): nothing is chosen and the broker's own key serves, as before.
        unsafe {
            std::env::remove_var("STUDIO_SANDBOX_ACCESS_TENANT");
        }
        let resolved = resolve(&pool, Uuid::new_v4(), None)
            .await
            .ok()
            .expect("no tenant");
        assert!(resolved.key.is_none());
        unsafe {
            std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "decisions-test");
            // A relay that cannot be read: any attempt to export a key fails.
            std::env::set_var(
                "STUDIO_PROVIDER_CREDENTIALS_CONFIG",
                "/nonexistent/relay.json",
            );
        }
        let (_state, _app, _cookie, session) =
            crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let connection = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'decisions-test','openrouter','api-key','openrouter','instance',$2,'Team','team','team','active',true)")
            .bind(connection).bind(actor).execute(&pool).await?;
        let choose = async |connection: Option<Uuid>| {
            sqlx::query("DELETE FROM provider_model_defaults WHERE role='decisions'")
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES('decisions-test','instance',NULL,'decisions',$1,$2,$3)")
                .bind(connection).bind(jev::MODEL).bind(actor).execute(&pool).await
        };
        // Nothing chosen: the saved key cannot be read, so the broker's own key serves, as before.
        let resolved = resolve(&pool, org, None)
            .await
            .ok()
            .expect("implicit order unchanged");
        assert!(resolved.key.is_none());
        // The platform choice never looks for a saved key.
        choose(None).await?;
        let resolved = resolve(&pool, org, None).await.ok().expect("platform");
        assert!(resolved.key.is_none());
        assert_eq!(resolved.provider.model(), jev::MODEL);
        // A chosen connection whose key cannot be read fails the decision. It is never the platform key.
        choose(Some(connection)).await?;
        let failure = resolve(&pool, org, None).await.err().expect("fails closed");
        assert!(
            failure.message.starts_with("credential:"),
            "{}",
            failure.message
        );
        // So does one that was revoked.
        sqlx::query("UPDATE provider_connections SET state='revoked',selected=false WHERE id=$1")
            .bind(connection)
            .execute(&pool)
            .await?;
        assert!(resolve(&pool, org, None).await.is_err());
        Ok(())
    }
}
