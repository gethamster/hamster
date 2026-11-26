//! An estimate of what a thread adds to the account's bill: its hosted model calls and its
//! sandbox time, from records Studio already stores.
//!
//! Only an instance the account site provisioned (federation `Tenant` mode) is billed: the
//! account site bills every organization it hosts, and no other installation. Elsewhere the
//! thread carries no `spend`.
//!
//! Models: every model call a thread's agents make (the supervising agent's and the
//! built-in coding session's) holds a permit in the thread conversation's budget window,
//! and its completion records the provider's tokens. The broker bills a call it claims on a
//! platform-owned connection that is not a member's Provider Library choice (`stream.rs`
//! `platform_funded`). A native call, which Studio sends itself, never reaches the broker's
//! billing. A call on the customer's own provider, API key or subscription, is not billed
//! here and is left out.
//!
//! Sandbox: the thread's sandbox is billed for each hour it is allocated, idle or not. Each
//! of the thread's delivery bindings spans one allocation: it starts with the sandbox and is
//! revoked when the sandbox pauses or ends. The billing authority meters the pod itself, a
//! little before and after its binding, so this is an estimate.
use super::*;

/// The hosted billing authority's prices, oss-dashboard `cmd/dashboard/migrations/0014_billing.sql`
/// (price version 1), also served by its `GET /api/v1/instance-sizes`: inference per million
/// input plus output tokens, whatever the model; sandbox per allocated vCPU-hour and GiB-hour.
// ponytail: copies of the authority's prices; read them from that route if they change.
const HOSTED_USD_PER_MILLION: f64 = 0.15;
const SANDBOX_USD_PER_VCPU_HOUR: f64 = 0.05;
const SANDBOX_USD_PER_GIB_HOUR: f64 = 0.015;
/// The thread sandbox's default shape, as the sandbox runtime reserves it
/// (oss-openshell-kata `src/kubernetes/billing.rs`). An installation can size it differently.
// ponytail: assumed shape; read the pod's resources if installations change it.
const SANDBOX_VCPUS: f64 = 2.0;
const SANDBOX_GIB: f64 = 4.0;

/// A federation setting: the configured value, else the variable the account site's tenant
/// manager sets. A hosted instance signs in through its own identity installation, which
/// leaves `FederationConfig` at its defaults (`FederationConfig::from_env`), so its
/// federation variables are read here directly, as the System MCP does for the account origin.
fn federation(
    configured: Option<&str>,
    name: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    configured
        .map(str::to_owned)
        .or_else(|| env(name))
        .filter(|value| !value.trim().is_empty())
}

fn env(name: &str) -> Option<String> {
    studio_core::env::var(name).ok()
}

/// Whether the account site manages and bills this instance: a dollar figure means anything,
/// and an organization owns the instance and its billing.
pub(crate) fn billed(state: &AppState) -> bool {
    is_billed(&state.config.federation, env)
}

fn is_billed(
    config: &crate::auth::federation::config::FederationConfig,
    env: impl Fn(&str) -> Option<String>,
) -> bool {
    config.mode == crate::auth::federation::config::Mode::Tenant
        || env("STUDIO_FEDERATION_MODE").as_deref() == Some("tenant")
}

/// This instance's settings on the account site, where its size is changed (oss-dashboard
/// `/tenants/{id}/settings`), or nothing outside a hosted instance.
pub(crate) fn instance_settings_page(state: &AppState) -> Option<String> {
    instance_settings_from(&state.config.federation, env)
}

fn instance_settings_from(
    config: &crate::auth::federation::config::FederationConfig,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let origin = federation(
        config.dashboard_origin.as_deref(),
        "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
        &env,
    )?;
    let tenant = federation(
        config.tenant_id.as_deref(),
        "STUDIO_FEDERATION_TENANT_ID",
        &env,
    )?;
    Some(format!(
        "{}/tenants/{tenant}/settings",
        origin.trim_end_matches('/')
    ))
}

/// The account site page with this instance's balance, auto top-up and monthly limit: its
/// organization's Billing page (oss-dashboard `pages/TenantBilling.tsx`), else the account
/// site's organization list without a tenant id, or nothing without an account site.
pub(super) fn billing_page(state: &AppState) -> Option<String> {
    billing_page_from(&state.config.federation, env)
}

fn billing_page_from(
    config: &crate::auth::federation::config::FederationConfig,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let origin = federation(
        config.dashboard_origin.as_deref(),
        "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
        &env,
    )?;
    let origin = origin.trim_end_matches('/');
    Some(
        match federation(
            config.tenant_id.as_deref(),
            "STUDIO_FEDERATION_TENANT_ID",
            &env,
        ) {
            Some(tenant) => format!("{origin}/tenants/{tenant}/billing"),
            None => format!("{origin}/accounts"),
        },
    )
}

/// The billed dollars of hosted `tokens` and sandbox `seconds`: (models, sandbox).
pub(super) fn price(tokens: i64, seconds: f64) -> (f64, f64) {
    let hourly = SANDBOX_VCPUS * SANDBOX_USD_PER_VCPU_HOUR + SANDBOX_GIB * SANDBOX_USD_PER_GIB_HOUR;
    (
        tokens.max(0) as f64 * HOSTED_USD_PER_MILLION / 1e6,
        seconds.max(0.0) / 3600.0 * hourly,
    )
}

/// The `spend` a thread status carries for its hosted `tokens` and sandbox `seconds`, or
/// `None` with neither.
fn summarize(tokens: i64, seconds: f64) -> Option<Value> {
    if tokens <= 0 && seconds <= 0.0 {
        return None;
    }
    let (models, sandbox) = price(tokens, seconds);
    Some(json!({
        "billedUsd": models + sandbox,
        "modelUsd": models,
        "sandboxUsd": sandbox,
        "tokens": tokens.max(0),
        "sandboxSeconds": seconds.max(0.0).round() as i64,
    }))
}

/// Puts the thread's estimated cost as `spend` on its `status`. A failed read is logged and
/// leaves the status without it, so spend never stops the thread from loading.
pub(crate) async fn add_spend(state: &AppState, thread: Uuid, status: &mut Value) {
    if !billed(state) {
        return;
    }
    // Permits are reached through the conversation's budget windows, and bindings by
    // thread; all indexed.
    let read = sqlx::query_as::<_, (Option<i64>, Option<f64>)>(
        "SELECT (SELECT sum((p.completion->>'input_tokens')::bigint \
                 + (p.completion->>'output_tokens')::bigint)::bigint \
           FROM team_work w \
           JOIN model_interactive_budgets b ON b.org_id=w.org_id AND b.conversation_id=w.conversation_id \
           JOIN model_call_permits p ON p.interactive_budget_id=b.id \
           JOIN model_connections c ON c.id=p.connection_id \
           WHERE w.thread_id=$1 AND c.ownership='platform' AND p.provider_connection_id IS NULL \
             AND NOT p.native_call), \
         (SELECT sum(extract(epoch FROM COALESCE(revoked_at, now()) - created_at))::float8 \
           FROM team_delivery_bindings WHERE thread_id=$1)",
    )
    .bind(thread)
    .fetch_one(&state.pool)
    .await;
    match read {
        Ok((tokens, seconds)) => {
            if let Some(spend) = summarize(tokens.unwrap_or(0), seconds.unwrap_or(0.0)) {
                status["spend"] = spend;
            }
        }
        Err(error) => tracing::warn!(%thread, %error, "Thread spend could not be read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosted_instance_reads_federation_from_its_environment() {
        use crate::auth::federation::config::FederationConfig;
        let hosted = |name: &str| {
            match name {
                "STUDIO_FEDERATION_MODE" => Some("tenant"),
                "STUDIO_FEDERATION_DASHBOARD_ORIGIN" => Some("https://account.example/"),
                "STUDIO_FEDERATION_TENANT_ID" => Some("t-1"),
                _ => None,
            }
            .map(str::to_owned)
        };
        // A hosted instance's identity installation leaves the federation config at defaults.
        let defaults = FederationConfig::default();
        assert!(is_billed(&defaults, hosted));
        assert_eq!(
            billing_page_from(&defaults, hosted).as_deref(),
            Some("https://account.example/tenants/t-1/billing")
        );
        let standalone = |_: &str| None;
        assert!(!is_billed(&defaults, standalone));
        assert_eq!(billing_page_from(&defaults, standalone), None);
        assert_eq!(
            instance_settings_from(&defaults, hosted).as_deref(),
            Some("https://account.example/tenants/t-1/settings")
        );
        assert_eq!(instance_settings_from(&defaults, standalone), None);
        let no_tenant = |name: &str| {
            (name == "STUDIO_FEDERATION_DASHBOARD_ORIGIN")
                .then(|| "https://account.example".to_owned())
        };
        assert_eq!(
            billing_page_from(&defaults, no_tenant).as_deref(),
            Some("https://account.example/accounts")
        );
    }

    fn close(value: &Value, expected: f64) -> bool {
        value.as_f64().is_some_and(|v| (v - expected).abs() < 1e-9)
    }

    #[test]
    fn adds_hosted_tokens_and_sandbox_hours_at_the_billed_prices() {
        assert_eq!(summarize(0, 0.0), None);
        // 2M tokens at 0.15 per million; 3 hours at 2 × 0.05 + 4 × 0.015 = 0.16 an hour.
        let spend = summarize(2_000_000, 3.0 * 3600.0).unwrap();
        assert!(close(&spend["modelUsd"], 0.3), "{spend}");
        assert!(close(&spend["sandboxUsd"], 0.48), "{spend}");
        assert!(close(&spend["billedUsd"], 0.78), "{spend}");
        assert_eq!(spend["tokens"], 2_000_000);
        assert_eq!(spend["sandboxSeconds"], 10_800);
        // A thread coded on the team's own provider still pays for its sandbox.
        let spend = summarize(0, 3600.0).unwrap();
        assert!(close(&spend["billedUsd"], 0.16), "{spend}");
    }
}
