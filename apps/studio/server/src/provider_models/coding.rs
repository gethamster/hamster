//! Which model built-in coding uses: the coding session a delivery runs when no Claude, Codex
//! or Cursor subscription is connected. It is the instance's Default (`system`) with the
//! connection saved there, and with no Default the installation's model.
//!
//! It never reads the Discovery choice (Chief's model) or a person's own choice. A Default
//! that cannot write code is refused with a sentence for the thread: no other model takes its
//! place, because the team chose who is paid.
//!
//! This module answers only "which model". What runs the coding loop on it is the agent's.
use super::*;
use crate::model_access::denied;
use selection::{Selection, from_row, hosted_provider_unusable_reason};

/// The work a coding selection serves, and the name of it in `model.selection` (`job`). It is not
/// a setting.
pub(crate) const ROLE: &str = "coding";
/// The smallest context the coding loop works in without shortening its history to it: the
/// history is trimmed to 128 KiB at the least (about 44,000 tokens of code), and each call asks
/// for 16,384 tokens of output. A model from the list below this is refused. A team's own
/// server is not: small tasks fit in it, and an agent that says `smallContextCapable` shortens
/// the history to the size the server states.
const MIN_CONTEXT_TOKENS: u64 = 64_000;

// Each page is named by its full path, which becomes a link where the thread shows the sentence
// (`system_mcp::links::linkify_settings`).
const CHOOSE: &str = "Ask an instance administrator to choose another Default model in Settings → Instance → Inference → Models, or connect a coding subscription in Settings → Personal → Inference → Connections.";
/// A disconnected connection is gone from the Connections page, and connecting the provider again
/// makes a new one, so the Default is always chosen again.
const DISCONNECTED: &str = "Built-in coding uses the instance’s Default model, and the provider of that model is disconnected. Ask an instance administrator to choose another Default model in Settings → Instance → Inference → Models. To keep the same model, they first connect its provider again in Settings → Instance → Inference → Connections, then choose the model again. You can also connect a coding subscription in Settings → Personal → Inference → Connections.";
const REPLACED: &str = "Your own provider connection takes the place of the team’s in this thread, so built-in coding cannot use the team’s Default model. Disconnect yours in Settings → Personal → Inference → Connections, or connect a coding subscription there.";
const NOT_CHOSEN: &str = "Built-in coding has no model. Ask an instance administrator to connect a provider in Settings → Instance → Inference → Connections and choose a Default model in Settings → Instance → Inference → Models, or connect a coding subscription in Settings → Personal → Inference → Connections.";

/// What the team's settings say about built-in coding.
enum Choice {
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

/// The team's current choice, read through `conn` alone.
async fn choice(conn: &mut sqlx::PgConnection, context: &ExecutionContext) -> AppResult<Choice> {
    if !selection::registry(conn).await? {
        return Ok(Choice::Installation);
    }
    let Some(row) = sqlx::query("SELECT d.connection_id,d.model_id,d.scope AS chosen_scope,p.tenant_id,p.library_id,p.public_config,p.slot,p.provider_name,p.state,p.selected,p.revision,p.scope FROM provider_model_defaults d JOIN provider_connections p ON p.id=d.connection_id WHERE d.tenant_id=$1 AND d.scope='instance' AND d.role='system'")
        .bind(tenant()?)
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
    if compatible(&library) == Some(ModelProvider::ChatGpt) {
        return Ok(unusable(
            "The instance’s Default model runs on a ChatGPT sign-in, which built-in coding cannot use.",
        ));
    }
    if !compatible(&library).is_some_and(codes) {
        return Ok(unusable(
            "Built-in coding cannot run on the provider of the instance’s Default model.",
        ));
    }
    if !selection::model_for_library(&library, &model) {
        return Ok(unusable(format!(
            "The provider does not take the model {model}."
        )));
    }
    if let Some(reason) = hosted_provider_unusable_reason(&library)? {
        return Ok(unusable(reason.message()));
    }
    if !hosted_transport()? && !sandbox_holds(conn, context, &row, &library).await? {
        return Ok(Choice::Unusable(REPLACED.into()));
    }
    match from_row(&row) {
        Ok(selection) => Ok(Choice::Selected(Selection {
            work: ROLE,
            ..selection
        })),
        Err(AppError::Invalid(why)) => Ok(unusable(why)),
        Err(AppError::Forbidden) => Ok(unusable(
            "The endpoint of the instance’s Default model cannot be reached from a thread.",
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
    Ok(match choice(conn, context).await? {
        Choice::Selected(selection) => Some(selection),
        Choice::Installation | Choice::Unusable(_) => None,
    })
}

/// Why a model cannot write code here, from what the model index says about it. A model the
/// index does not list is allowed: the provider then answers for it.
async fn unsuitable(
    provider: ModelProvider,
    model: &str,
    window: catalog::Window,
) -> Option<String> {
    if catalog::advertised_tools(provider.as_str(), model).await == Some(false) {
        return Some(format!(
            "The model {model} cannot call tools, so it cannot write code. {CHOOSE}"
        ));
    }
    too_small(provider, model, window)
}

/// Why a model reads too little to write code here. A team's own server is never too small.
fn too_small(provider: ModelProvider, model: &str, window: catalog::Window) -> Option<String> {
    let window = window
        .tokens()
        .filter(|window| *window < MIN_CONTEXT_TOKENS)?;
    (provider != ModelProvider::OpenAiCompatible).then(|| {
        format!(
            "The model {model} reads {window} tokens at once, and built-in coding needs {MIN_CONTEXT_TOKENS}. {CHOOSE}"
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
    let choice = choice(&mut conn, context).await?;
    drop(conn);
    let mut answer = match choice {
        Choice::Installation => installation().await?,
        Choice::Unusable(why) => json!({ "refusal": why }),
        Choice::Selected(selection) => {
            let window = selection::window(state, context.actor_id, &selection).await;
            chosen(selection, window, args).await?
        }
    };
    answer["job"] = json!(ROLE);
    if args["webSearchCapable"] == true {
        answer["webSearch"] = json!(crate::web_research::builtin_enabled(state).await?);
    }
    Ok(answer)
}

/// The size a coding session is told. An agent from before `smallContextCapable` would refuse
/// its own calls under a small one, so it is told none and works as it did.
fn told(window: catalog::Window, args: &Value) -> catalog::Window {
    match window.tokens() {
        Some(tokens) if tokens < MIN_CONTEXT_TOKENS && args["smallContextCapable"] != true => {
            catalog::Window::Unlisted
        }
        _ => window,
    }
}

async fn chosen(selection: Selection, window: catalog::Window, args: &Value) -> AppResult<Value> {
    if selection.provider == ModelProvider::OpenAiCompatible
        && let Err(AppError::Invalid(why)) = endpoints::require().await
    {
        return Ok(json!({ "refusal": why }));
    }
    if let Some(why) = unsuitable(selection.provider, &selection.model_id, window).await {
        return Ok(json!({ "refusal": why }));
    }
    let window = told(window, args);
    Ok(json!({"selection": Selection {
        context_window_tokens: window.tokens(),
        context_window_unavailable: window.unreadable(),
        ..selection
    }}))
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
            "provider": provider, "modelId": model, "contextWindowTokens": window.tokens(),
            "contextWindowUnavailable": window.unreadable()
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
    let choice = choice(&mut conn, context).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A team's own server may be small: small tasks fit, so it is not refused. Every other
    /// provider keeps the 64,000 rule.
    #[test]
    fn only_a_teams_own_server_may_be_small() {
        let small = catalog::Window::Tokens(32_000);
        assert_eq!(
            too_small(ModelProvider::OpenAiCompatible, "model", small),
            None
        );
        for provider in [
            ModelProvider::OpenRouter,
            ModelProvider::OpenAi,
            ModelProvider::Anthropic,
        ] {
            let why = too_small(provider, "model", small).unwrap();
            assert!(why.contains("reads 32000 tokens"), "{why}");
            assert_eq!(
                too_small(provider, "model", catalog::Window::Tokens(64_000)),
                None
            );
            assert_eq!(
                too_small(provider, "model", catalog::Window::Unlisted),
                None
            );
        }
    }

    #[test]
    fn an_older_agent_is_not_told_a_small_size() {
        use catalog::Window::{Tokens, Unlisted, Unreadable};
        let (older, newer) = (json!({}), json!({"smallContextCapable":true}));
        assert_eq!(told(Tokens(32_000), &older), Unlisted);
        assert_eq!(told(Tokens(32_000), &newer), Tokens(32_000));
        for window in [Tokens(64_000), Tokens(131_072), Unlisted, Unreadable] {
            assert_eq!(told(window, &older), window);
            assert_eq!(told(window, &newer), window);
        }
    }

    /// Every page a sentence names opens that page, and none is left as plain words.
    #[test]
    fn each_page_a_refusal_names_becomes_a_link_to_it() {
        const MODELS: &str = "](https://studio.example/#settings/instance-inference?tab=models)";
        const PROVIDERS: &str =
            "](https://studio.example/#settings/instance-inference?tab=connections)";
        const OWN: &str = "](https://studio.example/#settings/personal-inference?tab=connections)";
        for (sentence, pages) in [
            (CHOOSE, vec![MODELS, OWN]),
            (DISCONNECTED, vec![MODELS, PROVIDERS, OWN]),
            (REPLACED, vec![OWN]),
            (NOT_CHOSEN, vec![PROVIDERS, MODELS, OWN]),
        ] {
            let shown =
                crate::system_mcp::links::linkify_settings(sentence, "https://studio.example");
            for page in &pages {
                assert!(shown.contains(page), "{page}: {shown}");
            }
            assert_eq!(shown.matches("](").count(), pages.len(), "{shown}");
            assert_eq!(
                sentence.matches("Settings").count(),
                pages.len(),
                "{sentence}"
            );
        }
        // The Connections page does not list a disconnected connection.
        assert!(!DISCONNECTED.contains("reconnect"));
    }
}
