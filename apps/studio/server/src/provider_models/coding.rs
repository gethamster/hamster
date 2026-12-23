//! The Built-in coding job: which model a delivery writes code with when no Claude, Codex or
//! Cursor subscription is connected. An administrator chooses it for the whole instance. With
//! no choice of its own it uses the instance's Default (`system`), and with no Default the
//! installation's model.
//!
//! It never reads the Discovery choice (Chief's model) or a person's own choice. A chosen
//! model that cannot be used is refused with a sentence for the thread: no other model takes
//! its place, because the team chose who is paid and which model writes its code.
//!
//! This module answers only "which model". What runs the coding loop on it is the agent's.
use super::*;
use crate::model_access::denied;
use selection::{Selection, from_row, hosted_provider_unusable_reason};

pub(crate) const ROLE: &str = "coding";
/// The smallest context the coding loop works in: its history is trimmed to 128 KiB at the
/// least (about 44,000 tokens of code), and each call asks for 16,384 tokens of output.
pub(super) const MIN_CONTEXT_TOKENS: u64 = 64_000;

const CHOOSE: &str = "An instance administrator can choose another model for built-in coding in Settings → Instance → Inference → Models.";
const DISCONNECTED: &str = "The provider connection chosen for built-in coding is disconnected. An instance administrator can reconnect it in Settings → Instance → Inference, or choose another model for built-in coding.";
const REPLACED: &str = "Your own provider connection takes the place of the team’s in this thread, so built-in coding cannot use the team’s model. Disconnect yours in Settings → Personal → Inference, or connect a coding subscription there.";
const NOT_CHOSEN: &str = "No model is chosen for built-in coding. An instance administrator can choose a Default or a Built-in coding model in Settings → Instance → Inference → Models.";

/// What the team's settings say about built-in coding.
pub(super) enum Choice {
    /// Nothing is chosen: the installation's own model serves.
    Installation,
    Selected(Selection),
    /// A model is chosen and cannot be used. The sentence is for the thread.
    Unusable(String),
}

fn unusable(why: impl std::fmt::Display) -> Choice {
    Choice::Unusable(format!("{why} {CHOOSE}"))
}

/// Whether built-in coding can run on this provider. A ChatGPT sign-in is for Codex, and
/// Vertex is only ever the installation's own.
fn codes(provider: ModelProvider) -> bool {
    match provider {
        ModelProvider::OpenRouter
        | ModelProvider::Tuara
        | ModelProvider::OpenAi
        | ModelProvider::Anthropic
        | ModelProvider::OpenAiCompatible => true,
        ModelProvider::ChatGpt | ModelProvider::Vertex => false,
    }
}

/// The team's current choice, read through `conn` alone. `context` is the thread's work;
/// Settings has none, so it cannot see what a member's own connection changes there.
pub(super) async fn choice(
    conn: &mut sqlx::PgConnection,
    context: Option<&ExecutionContext>,
) -> AppResult<Choice> {
    if !selection::registry(conn).await? {
        return Ok(Choice::Installation);
    }
    let Some(row) = sqlx::query("SELECT d.connection_id,d.model_id,d.scope AS chosen_scope,p.tenant_id,p.library_id,p.public_config,p.slot,p.provider_name,p.state,p.selected,p.revision,p.scope FROM provider_model_defaults d JOIN provider_connections p ON p.id=d.connection_id WHERE d.tenant_id=$1 AND d.scope='instance' AND d.role IN ($2,'system') ORDER BY d.role=$2 DESC LIMIT 1")
        .bind(tenant()?)
        .bind(ROLE)
        .fetch_optional(&mut *conn)
        .await?
    else {
        return Ok(Choice::Installation);
    };
    let library: String = row.get("library_id");
    let model: String = row.get("model_id");
    if row.get::<String, _>("tenant_id") != tenant()?
        || row.get::<String, _>("scope") != "instance"
        || row.get::<String, _>("state") != "active"
        || !row.get::<bool, _>("selected")
    {
        return Ok(Choice::Unusable(DISCONNECTED.into()));
    }
    if !compatible(&library).is_some_and(codes) {
        return Ok(unusable(
            "Built-in coding cannot run on the provider that is chosen for it.",
        ));
    }
    if !selection::model_for_library(&library, &model) {
        return Ok(unusable(format!(
            "The provider does not take the model `{model}`."
        )));
    }
    if let Some(reason) = hosted_provider_unusable_reason(&library)? {
        return Ok(unusable(reason.message()));
    }
    if let Some(context) = context
        && !hosted_transport()?
        && !sandbox_holds(conn, context, &row, &library).await?
    {
        return Ok(Choice::Unusable(REPLACED.into()));
    }
    match from_row(&row) {
        Ok(selection) => Ok(Choice::Selected(Selection {
            work: ROLE,
            ..selection
        })),
        Err(AppError::Invalid(why)) => Ok(unusable(why)),
        Err(AppError::Forbidden) => Ok(unusable(
            "The endpoint chosen for built-in coding cannot be reached from a thread.",
        )),
        Err(error) => Err(error),
    }
}

/// Without the hosted transport a thread's sandbox holds one key per provider, and a member's
/// own takes the place of the team's. The same provider still serves the team's model; an
/// endpoint of the member's own does not.
async fn sandbox_holds(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    row: &PgRow,
    library: &str,
) -> AppResult<bool> {
    let held =
        crate::providers::selected_on(&mut *conn, context.organization_id, Some(context.actor_id))
            .await?;
    let Some(name) = held.get(&row.get::<String, _>("slot")) else {
        return Ok(false);
    };
    if *name == row.get::<String, _>("provider_name") {
        return Ok(true);
    }
    Ok(library != "openai-compatible"
        && sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE tenant_id=$1 AND provider_name=$2 AND library_id=$3)")
            .bind(tenant()?).bind(name).bind(library).fetch_one(&mut *conn).await?)
}

/// The current choice when it can be used, for an admission check that names one already.
pub(super) async fn selected_on(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
) -> AppResult<Option<Selection>> {
    Ok(match choice(conn, Some(context)).await? {
        Choice::Selected(selection) => Some(selection),
        Choice::Installation | Choice::Unusable(_) => None,
    })
}

/// Why a model cannot write code here, from what the model index says about it. A model the
/// index does not list is allowed: the provider then answers for it.
pub(super) async fn unsuitable(provider: ModelProvider, model: &str) -> Option<String> {
    if !codes(provider) {
        return Some(format!(
            "Built-in coding cannot run on this provider. {CHOOSE}"
        ));
    }
    let provider = provider.as_str();
    if catalog::advertised_tools(provider, model).await == Some(false) {
        return Some(format!(
            "The model `{model}` cannot call tools, so it cannot write code. {CHOOSE}"
        ));
    }
    let window = catalog::advertised_window(provider, model).await?;
    (window < MIN_CONTEXT_TOKENS).then(|| {
        format!(
            "The model `{model}` reads {window} tokens at once, and built-in coding needs {MIN_CONTEXT_TOKENS}. {CHOOSE}"
        )
    })
}

/// Answers `model.selection` for the coding job: `job` says that this Studio knows it, then
/// either `selection` (null: the installation's model) or `refusal`, a sentence for the thread.
pub(super) async fn answer(
    state: &AppState,
    context: &ExecutionContext,
    args: &Value,
) -> AppResult<Value> {
    let mut conn = state.pool.acquire().await?;
    let choice = choice(&mut conn, Some(context)).await?;
    drop(conn);
    let mut answer = resolve(choice).await?;
    answer["job"] = json!(ROLE);
    if args["webSearchCapable"] == true {
        answer["webSearch"] = json!(crate::web_research::builtin_enabled(state).await?);
    }
    Ok(answer)
}

/// Why built-in coding cannot start on the current settings, so that Settings says it before
/// a thread does. `None` when it can.
pub(super) async fn problem(state: &AppState) -> AppResult<Option<String>> {
    let mut conn = state.pool.acquire().await?;
    let choice = choice(&mut conn, None).await?;
    drop(conn);
    Ok(resolve(choice).await?["refusal"]
        .as_str()
        .map(str::to_owned))
}

async fn resolve(choice: Choice) -> AppResult<Value> {
    match choice {
        Choice::Installation => installation().await,
        Choice::Unusable(why) => Ok(json!({"refusal": why})),
        Choice::Selected(selection) => chosen(selection).await,
    }
}

async fn chosen(selection: Selection) -> AppResult<Value> {
    if selection.provider == ModelProvider::OpenAiCompatible
        && let Err(AppError::Invalid(why)) = endpoints::require().await
    {
        return Ok(json!({ "refusal": why }));
    }
    if let Some(why) = unsuitable(selection.provider, &selection.model_id).await {
        return Ok(json!({ "refusal": why }));
    }
    let context_window_tokens =
        catalog::advertised_window(selection.provider.as_str(), &selection.model_id).await;
    Ok(json!({"selection": Selection { context_window_tokens, ..selection }}))
}

/// Nothing is chosen. The installation's OpenRouter model is named, because an agent can have
/// been compiled with another; any other installation model is the one the agent names itself.
async fn installation() -> AppResult<Value> {
    if let Some(config) = crate::model_access::platform::from_env()?
        && config.provider() == crate::model_access::platform::ROUTER
    {
        let (provider, model) = (config.name(), config.binding.model_id);
        let window = catalog::advertised_window(provider, &model).await;
        return Ok(json!({"selection": {
            "provider": provider, "modelId": model, "contextWindowTokens": window
        }}));
    }
    if !hosted_transport()? && selection::installation_default()?.is_none() {
        return Ok(json!({ "refusal": NOT_CHOSEN }));
    }
    Ok(json!({ "selection": null }))
}

/// Reserves a coding call on the team's chosen model. `None` leaves it to the installation's
/// model, where admission checks the model it names.
///
/// An agent that reads its model from here says so with `codingModel`. An older one always
/// names the installation's model, so its call goes there as before.
pub(super) async fn reserve(
    state: &AppState,
    args: &Value,
    pre_scoped: Option<(&AppState, &ExecutionContext)>,
) -> AppResult<Option<Value>> {
    let owned;
    let (state, context) = match pre_scoped {
        Some(pair) => pair,
        None => {
            owned = crate::intelligence::budgets::scoped(state, &args["scope"]).await?;
            (&owned.0, &owned.1)
        }
    };
    let mut conn = state.pool.acquire().await?;
    let choice = choice(&mut conn, Some(context)).await?;
    drop(conn);
    let selection = match choice {
        Choice::Installation => return Ok(None),
        Choice::Selected(selection)
            if args["provider"] == selection.wire_provider()
                && args["modelId"] == selection.model_id =>
        {
            selection
        }
        _ if args["codingModel"] != true => return Ok(None),
        _ => return Err(denied("reserve: the model for built-in coding changed")),
    };
    crate::model_access::reserve_selected_scoped(
        state,
        &budgets::hosted_config()?,
        args,
        &selection,
        Some((state, context)),
    )
    .await
    .map(Some)
}
