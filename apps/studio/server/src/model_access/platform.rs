//! Installation defaults with broker-owned credentials and Studio budgets.
use super::*;
use crate::intelligence::budgets;
use serde::{Deserialize, Serialize};
use sqlx::Row;

pub const PROVIDER: &str = "anthropic.messages";
pub const ROUTER: &str = "openrouter.chat";
const PARTICLE: &str = "particle-ai/particle-1";
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    #[serde(default)]
    pub region: String,
    pub model_id: String,
}
impl Binding {
    fn validate(&self) -> AppResult<()> {
        let parts: Vec<_> = self.region.split('-').collect();
        if parts.len() < 3
            || parts.len() > 4
            || self.region.len() > 32
            || parts[..parts.len() - 1]
                .iter()
                .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_lowercase()))
            || parts
                .last()
                .is_none_or(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
            || self
                .model_id
                .strip_prefix("us.")
                .unwrap_or(&self.model_id)
                .strip_prefix("anthropic.claude-")
                .is_none_or(str::is_empty)
            || self.model_id.len() > 128
            || !self
                .model_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return Err(AppError::Invalid(
                "Invalid Bedrock installation configuration.".into(),
            ));
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    tenant_id: String,
    platform_connection: String,
    binding: Binding,
}
pub struct Config {
    pub binding: Binding,
    pub admission: config::Config,
    /// Set once in [`from_env`]: OpenRouter or Bedrock. Callers do not re-read the region.
    pub(crate) router: bool,
}
impl Config {
    pub fn name(&self) -> &'static str {
        if self.router { "openrouter" } else { "bedrock" }
    }
    pub fn provider(&self) -> &'static str {
        self.wire().as_str()
    }
    pub(super) fn wire(&self) -> Wire {
        if self.router {
            Wire::OpenRouter
        } else {
            Wire::Anthropic
        }
    }
    pub fn value(&self) -> Value {
        if self.router {
            return json!({"kind":"openrouter","model_id":self.binding.model_id});
        }
        json!({"kind":"bedrock", "region":self.binding.region,"model_id":self.binding.model_id})
    }
}
pub fn from_env() -> AppResult<Option<Config>> {
    let invalid = || AppError::Invalid("Invalid hosted model configuration.".into());
    let (raw, router) = match (
        studio_core::env::var_os("STUDIO_BEDROCK_BINDING_JSON"),
        studio_core::env::var_os("STUDIO_OPENROUTER_BINDING_JSON"),
    ) {
        (None, None) => return Ok(None),
        (Some(raw), None) => (raw, false),
        (None, Some(raw)) => (raw, true),
        _ => return Err(invalid()),
    };
    let installation: Installation =
        serde_json::from_str(raw.to_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
    let binding = installation.binding;
    if router {
        if !binding.region.is_empty() || binding.model_id != PARTICLE {
            return Err(invalid());
        }
    } else {
        binding.validate()?;
    }
    if installation.platform_connection != "derived"
        || studio_core::env::var_os("STUDIO_VERTEX_BINDING_JSON").is_some()
    {
        return Err(invalid());
    }
    let admission = config::from_env()?.ok_or_else(|| {
        AppError::Invalid(
            "The installation model requires the hosted model authority and finite policy.".into(),
        )
    })?;
    if admission.tenant != installation.tenant_id {
        return Err(AppError::Invalid(
            "Installation tenant differs from hosted model tenant.".into(),
        ));
    }
    Ok(Some(Config {
        binding,
        admission,
        router,
    }))
}

pub(crate) async fn execute_scoped(
    state: &AppState,
    cfg: &Config,
    capability: &str,
    args: &Value,
    pre_scoped: Option<(&AppState, &crate::intelligence::ExecutionContext)>,
) -> AppResult<Value> {
    if !matches!(capability, "budget.policy" | "budget.reserve")
        || args["provider"] != cfg.provider()
        || args["modelId"] != cfg.binding.model_id
        || (capability == "budget.reserve" && args["hostedBroker"] != true)
    {
        return Err(AppError::Forbidden);
    }
    let owned;
    let (state, context) = if let Some(pair) = pre_scoped {
        pair
    } else {
        owned = budgets::scoped(state, &args["scope"]).await?;
        (&owned.0, &owned.1)
    };
    let policy = admission_pool::when_unlocked(|| policy(state, cfg, context)).await?;
    if capability == "budget.policy" {
        return Ok(policy);
    }
    permits::reserve_platform_scoped(state, &cfg.admission, args, Some((state, context))).await
}

async fn policy(
    state: &AppState,
    cfg: &Config,
    context: &crate::intelligence::ExecutionContext,
) -> AppResult<Value> {
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    let participant = crate::integrations::conversations::readers::model_participant(
        state,
        context.actor_id,
        context.organization_id,
        conversation,
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    admission_pool::bound_waits(&mut tx).await?;
    crate::integrations::conversations::readers::may_use_models(
        state,
        &mut tx,
        context.actor_id,
        context.organization_id,
        conversation,
        participant,
    )
    .await?;
    connections::ensure_platform(
        &mut tx,
        &cfg.admission.tenant,
        cfg.wire(),
        Some(cfg.value()),
        context.organization_id,
    )
    .await?;
    let row = sqlx::query("SELECT id,revision,provider_binding FROM model_connections WHERE org_id=$1 AND tenant_id=$2 AND provider=$3 AND ownership='platform' AND state='active' AND is_default FOR UPDATE")
        .bind(context.organization_id).bind(&cfg.admission.tenant).bind(cfg.provider()).fetch_optional(&mut *tx).await?.ok_or_else(|| no_hosted_connection(cfg.provider()))?;
    if row.get::<Uuid, _>("id")
        != connections::platform_connection_id(
            &cfg.admission.tenant,
            context.organization_id,
            cfg.provider(),
        )
    {
        return Err(connections::operator_refusal());
    }
    let mut stored = row
        .get::<Option<Value>, _>("provider_binding")
        .ok_or_else(connections::operator_refusal)?;
    let old_model = stored["model_id"]
        .as_str()
        .ok_or_else(connections::operator_refusal)?;
    let changed = old_model != cfg.binding.model_id;
    stored["model_id"] = json!(cfg.binding.model_id);
    // A model change keeps the derived identity. A region or provider change does not.
    if stored != cfg.value() {
        return Err(connections::operator_refusal());
    }
    if changed {
        sqlx::query("UPDATE model_connections SET provider_binding=$2,updated_at=now() WHERE id=$1 AND ownership='platform'")
            .bind(row.get::<Uuid,_>("id")).bind(stored).execute(&mut *tx).await?;
    }
    let policy = permits::platform_policy(
        &mut tx,
        &cfg.admission,
        context.organization_id,
        context.conversation_id.ok_or(AppError::Forbidden)?,
        &row,
    )
    .await?;
    tx.commit().await?;
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binding_names_the_region_and_exact_claude_model_without_credentials() {
        let binding = Binding {
            region: "us-west-2".into(),
            model_id: "us.anthropic.claude-sonnet-5-5".into(),
        };
        binding.validate().unwrap();
        for model in [
            "gemini-4-hydrogen",
            "https://example.com",
            "anthropic.claude-x?key=private",
            "",
        ] {
            assert!(
                Binding {
                    model_id: model.into(),
                    ..binding.clone()
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            Binding {
                region: "us-west-2.evil.test".into(),
                ..binding
            }
            .validate()
            .is_err()
        );
        assert!(serde_json::from_value::<Binding>(json!({"region":"us-west-2","model_id":"us.anthropic.claude-sonnet-5-5","access_key":"private"})).is_err());
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_bedrock_first_call_uses_derived_connection_and_bounded_admission()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("bedrock_admission", 4).await?;
    let pool = scratch.pool();
    let result = async {
        let (state, app, cookie, session) = super::smoke::seed(pool.clone()).await?;
        let actor = super::id(&session["user"], "id")?;
        let org = super::id(&session["organizations"][0], "id")?;
        let scope = super::smoke::conversation(&state, actor, org).await?;
        let mut config = Config { binding: Binding { region:"us-west-2".into(), model_id:"us.anthropic.claude-sonnet-5-5".into() }, admission:super::smoke::config(), router: false };
        let args = json!({"hostedBroker":true,"scope":scope,"callId":Uuid::new_v4(),"requestHash":"a".repeat(64),"provider":PROVIDER,"modelId":config.binding.model_id,"inputBytes":500,"requestedOutputTokens":512});
        let permit = execute_scoped(&state, &config, "budget.reserve", &args, None).await?;
        assert!(permit["callPermit"].is_string());
        assert_eq!(permit["connectionId"], json!(connections::platform_connection_id(&config.admission.tenant, org, PROVIDER)));
        let row = sqlx::query("SELECT label,provider_binding,google_subject FROM model_connections WHERE id=$1")
            .bind(connections::platform_connection_id(&config.admission.tenant, org, PROVIDER)).fetch_one(&pool).await?;
        assert_eq!(row.get::<String,_>("label"),"Amazon Bedrock");
        assert_eq!(row.get::<Option<Value>,_>("provider_binding"),Some(config.value()));
        assert!(row.get::<Option<String>,_>("google_subject").is_none());
        let endpoint = format!("/api/v1/organizations/{org}/model-connections/{}", super::id(&permit, "connectionId")?);
        let refused = super::smoke::http(&app, &endpoint, json!({"action":"revoke","revision":1}),
            None, &cookie, super::text(&session, "csrfToken", 128)?).await;
        assert_eq!(refused.status(), axum::http::StatusCode::CONFLICT);
        let mut other = args.clone();
        other["modelId"] = json!("gemini-4-hydrogen");
        assert!(execute_scoped(&state, &config, "budget.reserve", &other, None).await.is_err());
        config.binding.model_id = "us.anthropic.claude-sonnet-4-6".into();
        let mut coding = args;
        coding["modelId"] = json!(config.binding.model_id);
        let updated = execute_scoped(&state, &config, "budget.policy", &coding, None).await?;
        assert_eq!(updated["connectionId"], permit["connectionId"]);
        assert_eq!(updated["connectionRevision"], permit["connectionRevision"]);
        let binding: Value = sqlx::query_scalar("SELECT provider_binding FROM model_connections WHERE id=$1")
            .bind(super::id(&updated, "connectionId")?).fetch_one(&pool).await?;
        assert_eq!(binding, config.value());
        coding["class"] = json!("coding");
        coding["callId"] = json!(Uuid::new_v4());
        assert!(execute_scoped(&state, &config, "budget.reserve", &coding, None).await.is_err(), "a Chief conversation cannot claim a delivery coding budget");
        config.binding = Binding { region: String::new(), model_id: PARTICLE.into() };
        config.router = true;
        coding.as_object_mut().unwrap().remove("class");
        // The Bedrock call holds the entire first conversation's output allowance.
        coding["scope"] = super::smoke::conversation(&state, actor, org).await?;
        coding["provider"] = json!(ROUTER);
        assert!(execute_scoped(&state, &config, "budget.reserve", &coding, None).await.is_err());
        coding["modelId"] = json!(PARTICLE);
        let permit = execute_scoped(&state, &config, "budget.reserve", &coding, None).await?;
        assert_eq!(permit["connectionId"], json!(connections::platform_connection_id(&config.admission.tenant, org, ROUTER)));
        assert!(permit["callPermit"].is_string());
        Ok(())
    }.await;
    scratch.drop().await?;
    result
}
