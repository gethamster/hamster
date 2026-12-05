//! The installation's Bedrock model uses broker-owned IAM credentials and Studio budgets.
use super::*;
use crate::intelligence::budgets;
use serde::{Deserialize, Serialize};
use sqlx::Row;

pub const PROVIDER: &str = "anthropic.messages";
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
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
}
impl Config {
    pub fn value(&self) -> Value {
        json!({"kind":"bedrock", "region":self.binding.region,"model_id":self.binding.model_id})
    }
}
pub fn from_env() -> AppResult<Option<Config>> {
    let raw = match studio_core::env::var("STUDIO_BEDROCK_BINDING_JSON") {
        Ok(raw) => raw,
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(_) => {
            return Err(AppError::Invalid(
                "Invalid Bedrock installation configuration.".into(),
            ));
        }
    };
    let installation: Installation = serde_json::from_str(&raw)
        .map_err(|_| AppError::Invalid("Invalid Bedrock installation configuration.".into()))?;
    let binding = installation.binding;
    binding.validate()?;
    if installation.platform_connection != "derived"
        || studio_core::env::var_os("STUDIO_VERTEX_BINDING_JSON").is_some()
    {
        return Err(AppError::Invalid(
            "Invalid Bedrock installation configuration.".into(),
        ));
    }
    let admission = config::from_env()?.ok_or_else(|| {
        AppError::Invalid("Bedrock requires the hosted model authority and finite policy.".into())
    })?;
    if admission.tenant != installation.tenant_id {
        return Err(AppError::Invalid(
            "Bedrock tenant differs from hosted model tenant.".into(),
        ));
    }
    Ok(Some(Config { binding, admission }))
}

pub(crate) async fn execute_scoped(
    state: &AppState,
    cfg: &Config,
    capability: &str,
    args: &Value,
    pre_scoped: Option<(&AppState, &crate::intelligence::ExecutionContext)>,
) -> AppResult<Value> {
    if capability != "budget.settle"
        && (args["provider"] != PROVIDER || args["modelId"] != cfg.binding.model_id)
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
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            context.actor_id,
            context.organization_id,
            context.conversation_id.ok_or(AppError::Forbidden)?,
            "comment",
        )
        .await?;
    connections::ensure_platform(
        &mut tx,
        &cfg.admission.tenant,
        PROVIDER,
        Some(cfg.value()),
        context.organization_id,
    )
    .await?;
    let row = sqlx::query("SELECT id,revision,provider_binding FROM model_connections WHERE org_id=$1 AND tenant_id=$2 AND provider=$3 AND ownership='platform' AND state='active' AND is_default FOR SHARE")
        .bind(context.organization_id).bind(&cfg.admission.tenant).bind(PROVIDER).fetch_optional(&mut *tx).await?.ok_or_else(|| no_hosted_connection(PROVIDER))?;
    if row.get::<Uuid, _>("id")
        != connections::platform_connection_id(
            &cfg.admission.tenant,
            context.organization_id,
            PROVIDER,
        )
        || row.get::<Option<Value>, _>("provider_binding") != Some(cfg.value())
    {
        return Err(connections::operator_refusal());
    }
    if capability == "budget.policy" {
        let window = permits::interactive_window(
            &mut tx,
            &cfg.admission,
            context.organization_id,
            context.conversation_id.ok_or(AppError::Forbidden)?,
            "FOR SHARE",
        )
        .await?;
        let response = json!({"kind":"bounded_calls","budgetId":window.get::<Uuid,_>("id"),"connectionId":row.get::<Uuid,_>("id"),"connectionRevision":row.get::<i64,_>("revision"),"maxModelCalls":window.get::<i32,_>("max_calls"),"maxInputBytes":cfg.admission.policy.max_input_bytes,"maxOutputBytes":cfg.admission.policy.max_output_bytes,"maxTokens":cfg.admission.policy.max_output_tokens,"deadlineUnixMs":window.get::<chrono::DateTime<chrono::Utc>,_>("deadline").timestamp_millis()});
        tx.commit().await?;
        return Ok(response);
    }
    tx.commit().await?;
    match capability {
        "budget.reserve" => {
            permits::reserve_vertex_scoped(state, &cfg.admission, args, Some((state, context)))
                .await
        }
        _ => Err(AppError::Forbidden),
    }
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
        let (state, _, _, session) = super::smoke::seed(pool.clone()).await?;
        let actor = super::id(&session["user"], "id")?;
        let org = super::id(&session["organizations"][0], "id")?;
        let scope = super::smoke::conversation(&state, actor, org).await?;
        let config = Config { binding: Binding { region:"us-west-2".into(), model_id:"us.anthropic.claude-sonnet-5-5".into() }, admission:super::smoke::config() };
        let args = json!({"hostedBroker":true,"scope":scope,"callId":Uuid::new_v4(),"requestHash":"a".repeat(64),"provider":PROVIDER,"modelId":config.binding.model_id,"inputBytes":500,"requestedOutputTokens":512});
        let permit = execute_scoped(&state, &config, "budget.reserve", &args, None).await?;
        assert!(permit["callPermit"].is_string());
        assert_eq!(permit["connectionId"], json!(connections::platform_connection_id(&config.admission.tenant, org, PROVIDER)));
        let row = sqlx::query("SELECT label,provider_binding,google_subject FROM model_connections WHERE id=$1")
            .bind(connections::platform_connection_id(&config.admission.tenant, org, PROVIDER)).fetch_one(&pool).await?;
        assert_eq!(row.get::<String,_>("label"),"Amazon Bedrock");
        assert_eq!(row.get::<Option<Value>,_>("provider_binding"),Some(config.value()));
        assert!(row.get::<Option<String>,_>("google_subject").is_none());
        let mut other = args.clone();
        other["modelId"] = json!("gemini-4-hydrogen");
        assert!(execute_scoped(&state, &config, "budget.reserve", &other, None).await.is_err());
        let mut coding = args;
        coding["class"] = json!("coding");
        coding["callId"] = json!(Uuid::new_v4());
        assert!(execute_scoped(&state, &config, "budget.reserve", &coding, None).await.is_err(), "a Chief conversation cannot claim a delivery coding budget");
        Ok(())
    }.await;
    scratch.drop().await?;
    result
}
