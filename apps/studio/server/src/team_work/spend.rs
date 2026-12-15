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
//! revoked when the sandbox pauses, moves up a size, moves to Docker or ends, and records the
//! size and Docker state it started with. Each is priced at its size and the account site's
//! rate without or with Docker (`sandbox_prices.rs`). The billing authority meters the pod
//! itself, a little before and after its binding, so this is an estimate; until the account
//! site charges sandbox time, `sandboxCharging` is false and nothing of it is charged.
use super::*;

/// The hosted billing authority's price for inference (its price version 1), also served
/// by its `GET /api/v1/instance-sizes`: per million input plus output tokens, whatever the model.
// ponytail: a copy of the authority's price; read it from that route if it changes.
const HOSTED_USD_PER_MILLION: f64 = 0.15;

/// A federation setting: the configured value, else the variable the account site's tenant
/// manager sets. A hosted instance signs in through its own identity installation, which
/// leaves `FederationConfig` at its defaults (`FederationConfig::from_env`), so its
/// federation variables are read here directly, as the System MCP does for the account origin.
pub(crate) fn federation(
    configured: Option<&str>,
    name: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    configured
        .map(str::to_owned)
        .or_else(|| env(name))
        .filter(|value| !value.trim().is_empty())
}

pub(crate) fn env(name: &str) -> Option<String> {
    studio_core::env::var(name).ok()
}

/// Resolves the account site's public origin and this instance's tenant id from the
/// federation config, falling back to the raw environment variables when a dedicated
/// identity installation leaves `FederationConfig` at its defaults.
pub(crate) fn hosted_origin_and_tenant(
    config: &crate::auth::federation::config::FederationConfig,
    env: impl Fn(&str) -> Option<String>,
) -> Option<(String, String)> {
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
    Some((origin, tenant))
}

/// The account site's public origin, where its public prices are read, or nothing outside a
/// hosted instance.
pub(super) fn dashboard_origin(state: &AppState) -> Option<String> {
    federation(
        state.config.federation.dashboard_origin.as_deref(),
        "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
        env,
    )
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

/// This instance's settings on the account site, where its size is changed
/// (`/tenants/{id}/settings`), or nothing outside a hosted instance.
pub(crate) fn instance_settings_page(state: &AppState) -> Option<String> {
    instance_settings_from(&state.config.federation, env)
}

fn instance_settings_from(
    config: &crate::auth::federation::config::FederationConfig,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let (origin, tenant) = hosted_origin_and_tenant(config, env)?;
    Some(format!(
        "{}/tenants/{tenant}/settings",
        origin.trim_end_matches('/')
    ))
}

/// The account site page with this instance's balance, auto top-up and monthly limit: its
/// organization's Billing page, else the account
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

/// The billed dollars of hosted `tokens`.
pub(super) fn model_price(tokens: i64) -> f64 {
    tokens.max(0) as f64 * HOSTED_USD_PER_MILLION / 1e6
}

/// Sandbox time of one size and Docker state, as `team_delivery_bindings` records it.
pub(super) struct Allocated {
    pub size: Option<String>,
    pub docker: Option<bool>,
    pub seconds: f64,
}

/// The seconds and estimated dollars of `allocations` at `rates`.
pub(super) fn sandbox_price(
    rates: &sandbox_prices::Rates,
    allocations: &[Allocated],
) -> (f64, f64) {
    allocations.iter().fold((0.0, 0.0), |(seconds, usd), a| {
        let s = a.seconds.max(0.0);
        (
            seconds + s,
            usd + s / 3600.0 * rates.hourly(a.size.as_deref(), a.docker),
        )
    })
}

/// The `spend` a thread status carries for its hosted `tokens` and sandbox `allocations`, or
/// `None` with neither.
fn summarize(
    tokens: i64,
    allocations: &[Allocated],
    rates: &sandbox_prices::Rates,
) -> Option<Value> {
    let (seconds, sandbox) = sandbox_price(rates, allocations);
    if tokens <= 0 && seconds <= 0.0 {
        return None;
    }
    let models = model_price(tokens);
    // Sandbox time is on the bill only once the account site charges it.
    let billed = models + if rates.charging { sandbox } else { 0.0 };
    Some(json!({
        "billedUsd": billed,
        "modelUsd": models,
        "sandboxUsd": sandbox,
        "sandboxCharging": rates.charging,
        "sandboxPricesCurrent": rates.current,
        "tokens": tokens.max(0),
        "sandboxSeconds": seconds.round() as i64,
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
    let tokens = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT sum((p.completion->>'input_tokens')::bigint \
                 + (p.completion->>'output_tokens')::bigint)::bigint \
           FROM team_work w \
           JOIN model_interactive_budgets b ON b.org_id=w.org_id AND b.conversation_id=w.conversation_id \
           JOIN model_call_permits p ON p.interactive_budget_id=b.id \
           JOIN model_connections c ON c.id=p.connection_id \
           WHERE w.thread_id=$1 AND c.ownership='platform' AND p.provider_connection_id IS NULL \
             AND NOT p.native_call",
    )
    .bind(thread)
    .fetch_one(&state.pool)
    .await;
    let allocations = sqlx::query_as::<_, (Option<String>, Option<bool>, f64)>(
        "SELECT sandbox_size, sandbox_docker, \
           sum(extract(epoch FROM COALESCE(revoked_at, now()) - created_at))::float8 \
         FROM team_delivery_bindings WHERE thread_id=$1 GROUP BY 1, 2",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await;
    match tokens.and_then(|tokens| Ok((tokens, allocations?))) {
        Ok((tokens, rows)) => {
            let allocations: Vec<Allocated> = rows
                .into_iter()
                .map(|(size, docker, seconds)| Allocated {
                    size,
                    docker,
                    seconds,
                })
                .collect();
            let rates = sandbox_prices::current(state).await;
            if let Some(spend) = summarize(tokens.unwrap_or(0), &allocations, &rates) {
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
    fn adds_hosted_tokens_and_sandbox_hours_at_each_size_and_docker_rate() {
        use sandbox_prices::{BUILT_IN, Rate};
        let at = |size: Option<&str>, docker: Option<bool>, hours: f64| Allocated {
            size: size.map(str::to_owned),
            docker,
            seconds: hours * 3600.0,
        };
        assert_eq!(summarize(0, &[], &BUILT_IN), None);
        // 2M tokens at 0.15 per million; 3 hours Standard at 4 × 0.05 + 8 × 0.015 = 0.32 an
        // hour, recorded before sizes were.
        let spend = summarize(2_000_000, &[at(None, None, 3.0)], &BUILT_IN).unwrap();
        assert!(close(&spend["modelUsd"], 0.3), "{spend}");
        assert!(close(&spend["sandboxUsd"], 0.96), "{spend}");
        // Not charged yet: the sandbox is estimated but not on the bill.
        assert!(close(&spend["billedUsd"], 0.3), "{spend}");
        assert_eq!(spend["tokens"], 2_000_000);
        assert_eq!(spend["sandboxSeconds"], 10_800);
        assert_eq!(spend["sandboxCharging"], false);
        assert_eq!(spend["sandboxPricesCurrent"], false);
        // A sandbox that stepped up to Large and then moved to Docker, at a Docker premium:
        // 1 h Standard 0.32 + 1 h Large 0.64 + 1 h Large with Docker 8 × 0.1 + 16 × 0.03.
        let premium = sandbox_prices::Rates {
            charging: true,
            current: true,
            with_docker: Rate {
                vcpu_hour: 0.1,
                gib_hour: 0.03,
            },
            ..BUILT_IN
        };
        let spend = summarize(
            0,
            &[
                at(Some("standard"), Some(false), 1.0),
                at(Some("large"), Some(false), 1.0),
                at(Some("large"), Some(true), 1.0),
            ],
            &premium,
        )
        .unwrap();
        assert!(close(&spend["billedUsd"], 0.32 + 0.64 + 1.28), "{spend}");
        assert_eq!(spend["sandboxCharging"], true);
    }
}
