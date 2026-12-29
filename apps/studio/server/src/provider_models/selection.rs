use super::*;
use crate::model_access::Wire;
use serde::Serialize;
/// The agent's name for a selected model's provider. `compatible` reads it from a saved
/// library and refuses any other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelProvider {
    OpenRouter,
    Tuara,
    OpenAi,
    Anthropic,
    ChatGpt,
    Vertex,
    OpenAiCompatible,
}
impl ModelProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::Tuara => "tuara",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::ChatGpt => "chatgpt",
            Self::Vertex => "vertex",
            Self::OpenAiCompatible => "openai-compatible",
        }
    }
}
impl Serialize for ModelProvider {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Selection {
    pub provider: ModelProvider,
    pub model_id: String,
    /// The base URL a sandboxed agent calls, for a provider whose endpoint comes from its
    /// connection (`openai-compatible`). Absent for every fixed-host provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// The window the model advertises; absent when no catalog advertises one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u64>,
    /// The model list could not be read. The agent then keeps the last limit it saw.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub context_window_unavailable: bool,
    pub connection_id: Uuid,
    pub connection_revision: i64,
    /// The work this selection serves (`discovery`, `delivery`, `system` or `coding`). The saved row
    /// can be Default's while the work is Chief's.
    #[serde(skip)]
    pub work: &'static str,
    /// Whether the person's own choices apply to this work.
    #[serde(skip)]
    pub personal: bool,
    /// The connection is a person's own, not the team's.
    #[serde(skip)]
    pub personal_connection: bool,
    /// The person's own default chose the model, on their connection or the team's.
    #[serde(skip)]
    pub personal_model: bool,
    /// The reasoning level a call names; absent leaves the model on its own default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// The output one call asks for, sized for the reasoning level in effect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
}
impl Selection {
    /// The wire this model's calls use.
    pub fn wire(&self) -> Wire {
        match self.provider {
            ModelProvider::OpenRouter => Wire::OpenRouter,
            ModelProvider::Tuara => Wire::Tuara,
            ModelProvider::OpenAi => Wire::OpenAiResponses,
            ModelProvider::Anthropic => Wire::Anthropic,
            ModelProvider::ChatGpt => Wire::Codex,
            // The connection names its wire API; older connections default to Chat Completions.
            ModelProvider::OpenAiCompatible => match self.transport.as_deref() {
                Some("responses") => Wire::OpenAiResponses,
                _ => Wire::OpenAiChat,
            },
            ModelProvider::Vertex => Wire::Vertex,
        }
    }
    pub fn wire_provider(&self) -> &'static str {
        self.wire().as_str()
    }
}
/// Chief starts a delivery under the requesting member's grant. The model belongs to
/// that member from placement, including while the sandbox is still requested.
/// The binding check separately restricts callbacks to the current serving generation.
async fn thread_work(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
) -> AppResult<(bool, bool)> {
    Ok(sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM team_work WHERE conversation_id=$1),
                EXISTS(SELECT 1 FROM team_work w
                       JOIN team_delivery_environments e ON e.thread_id=w.thread_id
                       WHERE w.conversation_id=$1 AND w.org_id=$2
                         AND w.actor_id=$3 AND w.grant_id=$4
                         AND e.phase IN ('requested','starting','active','suspend_requested','quiesced'))",
    )
    .bind(context.conversation_id)
    .bind(context.organization_id)
    .bind(context.actor_id)
    .bind(context.external_grant_id)
    .fetch_one(&mut *conn)
    .await?)
}
/// Whether this is a call of a Chief conversation's turn, whose model is its sender's own
/// choice: the starter's in their conversation, and a participant's in someone else's shared
/// one (`conversations::readers`), so each turn runs on its sender's model access and never
/// on another member's personal provider. Admission checked the sender may take the turn.
async fn personal_chief(
    conn: &mut sqlx::PgConnection,
    conversation: Option<Uuid>,
    organization: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations c WHERE c.id=$1 AND c.org_id=$2 AND c.application_id='system-agent' AND c.thread_id IS NULL AND NOT c.isolated AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions n WHERE n.conversation_id=c.id))")
        .bind(conversation).bind(organization).fetch_one(&mut *conn).await?)
}

/// Whether `actor`'s own model choice serves their next turn in `conversation`, by the rule
/// [`work_scope`] applies to a call: their thread's delivery, and their Chief where calls go
/// through the hosted transport. Everything else runs on the instance's choice.
pub(super) async fn own_choice_serves(
    pool: &sqlx::PgPool,
    conversation: Uuid,
    actor: Uuid,
) -> AppResult<bool> {
    let mut conn = pool.acquire().await?;
    let delivery: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_work w
                       JOIN team_delivery_environments e ON e.thread_id=w.thread_id
                       WHERE w.conversation_id=$1 AND w.actor_id=$2)",
    )
    .bind(conversation)
    .bind(actor)
    .fetch_one(&mut *conn)
    .await?;
    if delivery || !hosted_transport()? {
        return Ok(delivery);
    }
    let organization: Option<Uuid> = sqlx::query_scalar(
        "SELECT c.org_id FROM agent_conversations c
         JOIN memberships m ON m.org_id=c.org_id AND m.user_id=$2 AND m.active
         WHERE c.id=$1",
    )
    .bind(conversation)
    .bind(actor)
    .fetch_optional(&mut *conn)
    .await?;
    match organization {
        Some(organization) => personal_chief(&mut conn, Some(conversation), organization).await,
        None => Ok(false),
    }
}

/// Whether model calls go through the hosted transport (the broker) instead of credentials
/// placed in the sandbox.
pub(crate) fn hosted_transport() -> AppResult<bool> {
    let vertex = crate::model_access::vertex::from_env()?;
    Ok(vertex.as_ref().is_some_and(|cfg| cfg.brokered)
        || (vertex.is_none() && crate::model_access::config::from_env()?.is_some()))
}

/// Whether a delivery thread may use the built-in coding session (`hostedCoding` in its
/// desired environment). Two installations admit it:
/// - the hosted transport with the installation's Bedrock or Vertex binding, so calls can reserve
///   the coding budget class;
/// - no hosted transport at all (a self-hosted install with its own provider keys or a
///   local model), where the session calls its model with the credential placed in the
///   sandbox.
///
/// Which model it calls is the team's choice (`coding`), never Chief's.
///
/// Native Vertex (sandbox credentials) and a broker without an installation binding admit none.
/// A model configuration Studio cannot read admits no coding session; it does not fail the
/// owner's whole desired-state read.
/// Off while the operator's off-switch (`model_access::coding::SWITCH`) is off.
pub(crate) fn hosted_coding() -> bool {
    match crate::model_access::platform::from_env() {
        Ok(Some(_)) => return crate::model_access::coding::switched_on(),
        Err(error) => {
            tracing::error!(%error, "hosted coding is off: invalid installation model configuration");
            return false;
        }
        Ok(None) => {}
    }
    crate::model_access::coding::switched_on()
        && hosted_coding_from(crate::model_access::vertex::from_env(), || {
            crate::model_access::config::from_env().map(|broker| broker.is_some())
        })
}

fn hosted_coding_from(
    vertex: AppResult<Option<crate::model_access::vertex::Config>>,
    broker: impl FnOnce() -> AppResult<bool>,
) -> bool {
    let vertex = match vertex {
        Ok(vertex) => vertex,
        Err(error) => {
            tracing::error!(%error, "hosted coding is off: Studio cannot read the Vertex configuration");
            return false;
        }
    };
    match broker() {
        Ok(broker) => hosted_coding_with(vertex.as_ref(), broker),
        Err(error) => {
            tracing::error!(%error, "hosted coding is off: Studio cannot read the hosted model configuration");
            false
        }
    }
}

fn hosted_coding_with(vertex: Option<&crate::model_access::vertex::Config>, broker: bool) -> bool {
    match vertex {
        Some(cfg) => cfg.brokered,
        None => !broker,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostedProviderUnusableReason {
    ProviderNotSupportedOnHostedTransport,
    HostedProviderTransportNotConfigured,
}

impl HostedProviderUnusableReason {
    fn refusal(self) -> ModelRefusal {
        match self {
            Self::ProviderNotSupportedOnHostedTransport => {
                ModelRefusal::ProviderNotSupportedOnHostedTransport
            }
            Self::HostedProviderTransportNotConfigured => {
                ModelRefusal::HostedProviderTransportNotConfigured
            }
        }
    }

    pub(super) fn code(self) -> &'static str {
        self.refusal().code()
    }

    pub(super) fn message(self) -> &'static str {
        self.refusal().sentence()
    }

    pub(super) fn error(self) -> AppError {
        self.refusal().into()
    }
}

pub(super) fn hosted_provider_unusable_reason(
    library: &str,
) -> AppResult<Option<HostedProviderUnusableReason>> {
    if !hosted_transport()? {
        return Ok(None);
    }
    if !matches!(library, "openrouter" | "tuara" | "openai" | "anthropic")
        && !(library == "openai-compatible" && endpoints::enabled())
    {
        return Ok(Some(
            HostedProviderUnusableReason::ProviderNotSupportedOnHostedTransport,
        ));
    }
    if !credential_source::available() {
        return Ok(Some(
            HostedProviderUnusableReason::HostedProviderTransportNotConfigured,
        ));
    }
    Ok(None)
}

/// The public installation fallback, from the same validated native configuration.
pub(super) fn installation_default() -> AppResult<Option<Value>> {
    if let Some(config) = crate::model_access::platform::from_env()? {
        return Ok(Some(
            json!({"provider":config.name(),"modelId":config.binding.model_id,"source":"installation"}),
        ));
    }
    Ok(crate::model_access::vertex::from_env()?.map(|config| {
        json!({"provider":"vertex","modelId":config.binding.model_id,"source":"installation"})
    }))
}

/// Delivery is a thread's work, Discovery is all other agent work in a project (Chief). Both
/// run on the Discovery model ([`settings_role`]), which falls back to Default (`system`).
pub(crate) async fn selected(
    state: &AppState,
    context: &ExecutionContext,
) -> AppResult<Option<Selection>> {
    let mut conn = state.pool.acquire().await?;
    selected_on(&mut conn, context).await
}

async fn work_scope(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
) -> AppResult<(&'static str, bool)> {
    let (thread, delivery) = thread_work(conn, context).await?;
    // A personal provider reaches the owner's Chief only through the hosted transport,
    // which resolves its credential per call. Without it, Chief runs in the project's
    // shared workspace, which never carries personal credentials, so the choice could
    // never run there: use the instance default instead.
    let private = delivery
        || (hosted_transport()?
            && personal_chief(conn, context.conversation_id, context.organization_id).await?);
    // System has two agents, Chief and a thread's delivery agent.
    let role = if delivery {
        "delivery"
    } else if thread {
        // A thread's work that is not a delivery here, such as work started before thread
        // environments existed, is not Chief's: it keeps Default.
        "system"
    } else {
        "discovery"
    };
    Ok((role, private))
}

/// The Settings job whose saved model serves `work`. A thread's delivery agent has no job of
/// its own: it runs on the Discovery model, so a saved Delivery row (from before the job was
/// removed) is never read. Its reasoning level and budget still follow the work.
pub(crate) fn settings_role(work: &'static str) -> &'static str {
    match work {
        "delivery" => "discovery",
        other => other,
    }
}

async fn selected_with_scope(
    state: &AppState,
    context: &ExecutionContext,
) -> AppResult<(Option<Selection>, &'static str, bool)> {
    let mut conn = state.pool.acquire().await?;
    let (role, private) = work_scope(&mut conn, context).await?;
    let selection = for_scope(&mut conn, context, private, settings_role(role))
        .await?
        .map(|selection| Selection {
            work: role,
            personal: private,
            ..selection
        });
    Ok((selection, role, private))
}

/// [`selected`], read through `conn` alone. A caller that holds a transaction passes its
/// connection: it then waits for no second connection of the pool while it holds rows that
/// other model calls wait for.
pub(crate) async fn selected_on(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
) -> AppResult<Option<Selection>> {
    let (role, private) = work_scope(conn, context).await?;
    Ok(for_scope(conn, context, private, settings_role(role))
        .await?
        .map(|selection| Selection {
            work: role,
            personal: private,
            ..selection
        }))
}
/// Whether this installation keeps model settings. Saved choices that no longer have a tenant
/// to read them for are an error, never an unset choice.
pub(super) async fn registry(conn: &mut sqlx::PgConnection) -> AppResult<bool> {
    if studio_core::env::var_os("STUDIO_SANDBOX_ACCESS_TENANT").is_some() {
        return Ok(true);
    }
    let configured: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_model_defaults)")
            .fetch_one(&mut *conn)
            .await?;
    if configured {
        return Err(AppError::Unavailable(
            "Model settings are unavailable. Try again in a few minutes.".into(),
        ));
    }
    Ok(false)
}
pub(super) async fn for_scope(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    private: bool,
    role: &str,
) -> AppResult<Option<Selection>> {
    if !registry(conn).await? {
        return Ok(None);
    }
    let rows=sqlx::query("SELECT d.role,d.connection_id,d.model_id,d.scope AS chosen_scope,p.tenant_id,p.library_id,p.public_config,p.slot,p.provider_name,p.state,p.selected,p.revision,p.scope,p.owner_user_id FROM provider_model_defaults d JOIN provider_connections p ON p.id=d.connection_id WHERE d.tenant_id=$1 AND d.role IN ($2,'system') AND (d.scope='instance' OR (d.scope='personal' AND d.owner_user_id=$3 AND $4)) ORDER BY CASE d.scope WHEN 'personal' THEN 0 ELSE 1 END,CASE WHEN d.role=$2 THEN 0 ELSE 1 END")
        .bind(tenant()?).bind(role).bind(context.actor_id).bind(private).fetch_all(&mut *conn).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let tenant = tenant()?;
    let allowed = crate::providers::selected_on(
        &mut *conn,
        context.organization_id,
        private.then_some(context.actor_id),
    )
    .await?;
    let brokered = hosted_transport()?;
    // Saved rows are not updated when their provider is disconnected, replaced or
    // deselected. A removed or changed provider never blocks the work: an unusable row
    // gives way to the next choice (the person's, then the instance's; this work's, then
    // Default's), and with none left the installation default serves. A thread without one
    // is refused (`native`).
    for row in rows {
        let saved = row.get::<String, _>("tenant_id") == tenant
            && row.get::<String, _>("state") == "active"
            && row.get::<bool, _>("selected")
            && model_for_library(
                &row.get::<String, _>("library_id"),
                &row.get::<String, _>("model_id"),
            );
        // The broker calls the chosen connection itself, so there the row's own connection
        // must be the one in effect. A sandbox calls with the key it holds.
        let usable = saved
            && if brokered {
                allowed.get(&row.get::<String, _>("slot"))
                    == Some(&row.get::<String, _>("provider_name"))
            } else {
                sandbox_serves(&mut *conn, &allowed, &row).await?
            };
        if usable {
            return from_row(&row).map(Some);
        }
        tracing::info!(connection_id = %row.get::<Uuid, _>("connection_id"), role = %row.get::<String, _>("role"), "saved model choice unavailable; using the next choice");
    }
    Ok(None)
}

/// The keys a sandbox holds, by slot: the connection's provider name
/// (`crate::providers::selected_on`).
pub(super) type Held = std::collections::BTreeMap<String, String>;

/// Without the hosted transport a thread's sandbox holds one key per provider, and a member's
/// own takes the place of the team's. The same provider still serves the model a row names, on
/// the key the sandbox holds. An endpoint of the member's own does not, and neither does a key
/// for another provider that shares the slot (`openai` and `openai-compatible`).
pub(super) async fn sandbox_serves(
    conn: &mut sqlx::PgConnection,
    held: &Held,
    row: &PgRow,
) -> AppResult<bool> {
    let slot: String = row.get("slot");
    if held.get(&slot) == Some(&row.get::<String, _>("provider_name")) {
        return Ok(true);
    }
    let library: String = row.get("library_id");
    Ok(library != "openai-compatible" && holds(conn, held, &slot, &library).await?)
}

/// Whether the key a sandbox holds in `slot` is for the provider `library`.
async fn holds(
    conn: &mut sqlx::PgConnection,
    held: &Held,
    slot: &str,
    library: &str,
) -> AppResult<bool> {
    let Some(name) = held.get(slot) else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE tenant_id=$1 AND provider_name=$2 AND library_id=$3)")
        .bind(tenant()?).bind(name).bind(library).fetch_one(&mut *conn).await?)
}

/// Whether a delivery with no chosen model may run the model its agent was packaged with.
/// With the hosted transport or an installation model, that model has its access. Without them
/// the installation can give the sandbox a key of its own, which only the agent sees, so the
/// agent says whether it has none (`packagedKeyMissing`). An older agent says nothing and is
/// never refused.
async fn packaged_serves(
    state: &AppState,
    context: &ExecutionContext,
    args: &Value,
) -> AppResult<bool> {
    let Some(missing) = args["packagedKeyMissing"].as_bool() else {
        return Ok(true);
    };
    if hosted_transport()? || installation_default()?.is_some() {
        return Ok(true);
    }
    let mut conn = state.pool.acquire().await?;
    if !registry(&mut conn).await? {
        return Ok(true);
    }
    // The slot and the library of these connections have the same name. A packaged ChatGPT
    // model signs in with a file of the host, never with a sign-in the sandbox holds.
    let library = match args["model"]["provider"].as_str() {
        Some(name @ ("openrouter" | "tuara" | "openai" | "anthropic" | "bedrock")) => name,
        Some("vertex") => "gcp",
        _ => return Ok(!missing),
    };
    let held =
        crate::providers::selected_on(&mut conn, context.organization_id, Some(context.actor_id))
            .await?;
    // A connection in the slot takes the place of the installation's own key there
    // (`installation_model_provider` of the sandbox owner), so it alone decides.
    if held.contains_key(library) {
        return holds(&mut conn, &held, library, library).await;
    }
    Ok(!missing)
}

/// The model a saved choice names, from its row joined with its connection.
pub(super) fn from_row(row: &PgRow) -> AppResult<Selection> {
    let library: String = row.get("library_id");
    let model: String = row.get("model_id");
    if let Some(reason) = hosted_provider_unusable_reason(&library)? {
        return Err(reason.error());
    }
    let provider = compatible(&library).ok_or_else(|| {
        invalid("This saved model provider is not supported. Choose a connected model provider.")
    })?;
    let config: Value = row.get("public_config");
    let transport = if library == "openai-compatible" {
        let models = endpoints::configured_models(&config)?;
        if !models.is_empty() && !models.iter().any(|entry| entry["id"] == model) {
            return Err(invalid(
                "The selected model is no longer configured for this endpoint. Choose a model in Settings.",
            ));
        }
        Some(endpoints::transport(&config)?.to_owned())
    } else {
        None
    };
    let base_url = if library == "openai-compatible" {
        let endpoint = config["endpoint"].as_str().unwrap_or_default();
        Some(
            system_provider_library::sandbox_base_url(
                endpoint,
                crate::providers::endpoint_reach()?,
            )
            .ok_or(AppError::Forbidden)?,
        )
    } else {
        None
    };
    Ok(Selection {
        provider,
        base_url,
        transport,
        context_window_tokens: None,
        context_window_unavailable: false,
        model_id: model,
        connection_id: row.get("connection_id"),
        connection_revision: row.get("revision"),
        work: "system",
        personal: false,
        personal_connection: row.get::<String, _>("scope") == "personal",
        personal_model: row.get::<String, _>("chosen_scope") == "personal",
        reasoning_effort: None,
        max_output_tokens: None,
    })
}
/// The context window of a chosen model: what its own server states for a compatible one, else
/// what the model list advertises.
pub(super) async fn window(
    state: &AppState,
    user: Uuid,
    selection: &Selection,
) -> super::catalog::Window {
    if selection.provider == ModelProvider::OpenAiCompatible {
        return endpoints::window(state, user, selection).await;
    }
    super::catalog::advertised_window(selection.provider.as_str(), &selection.model_id).await
}
async fn resolve_reasoning(
    state: &AppState,
    context: &ExecutionContext,
    work: &str,
    personal: bool,
    provider: &str,
    model_id: &str,
) -> AppResult<super::reasoning::Applied> {
    let advertised = super::catalog::advertised_reasoning(provider, model_id).await;
    let saved = if work == "discovery" {
        let mut conn = state.pool.acquire().await?;
        super::reasoning::saved(&mut conn, context.actor_id, personal).await?
    } else {
        None
    };
    super::reasoning::resolve_for_call(
        work,
        saved,
        &advertised,
        context.conversation_id,
        |conversation_id| super::reasoning::classify_session(state, context, conversation_id),
    )
    .await
}

fn packaged_response(
    window: Option<u64>,
    unavailable: bool,
    applied: Option<super::reasoning::Applied>,
    web_search: Option<bool>,
) -> Value {
    let mut response = json!({"selection":null,"contextWindowTokens":window});
    if unavailable {
        response["contextWindowUnavailable"] = json!(true);
    }
    if let Some(applied) = applied {
        if let Some(effort) = applied.effort {
            response["reasoningEffort"] = json!(effort);
        }
        response["maxOutputTokens"] = json!(applied.max_output_tokens);
    }
    if let Some(enabled) = web_search {
        response["webSearch"] = json!(enabled);
    }
    response
}

pub(crate) async fn native(
    state: &AppState,
    context: &ExecutionContext,
    args: &Value,
) -> AppResult<Value> {
    if !matches!(
        args["role"].as_str(),
        Some("system" | "discovery" | "delivery")
    ) {
        return Err(AppError::Forbidden);
    }
    // A Studio from before the coding job ignores `job` and answers for the thread.
    if args["job"] == coding::ROLE {
        return coding::answer(state, context, args).await;
    }
    let (mut selection, work, personal) = selected_with_scope(state, context).await?;
    if let Some(selected) = &mut selection {
        if selected.provider == ModelProvider::OpenAiCompatible
            && (hosted_transport()? || selected.transport.as_deref() == Some("responses"))
        {
            if args["endpointCapable"] != true {
                return Err(invalid(
                    "This agent cannot use the selected endpoint yet. Choose another model until the instance is updated.",
                ));
            }
            endpoints::require().await?;
        }
        let window = window(state, context.actor_id, selected).await;
        selected.context_window_tokens = window.tokens();
        selected.context_window_unavailable = window.unreadable();
        let applied = resolve_reasoning(
            state,
            context,
            selected.work,
            selected.personal,
            selected.provider.as_str(),
            &selected.model_id,
        )
        .await?;
        selected.reasoning_effort = applied.effort;
        selected.max_output_tokens = Some(applied.max_output_tokens);
    }
    // A signed AWS definition may have been compiled with Bedrock. Returning
    // no selection would run that frozen fallback even when Studio will only
    // admit the installation's OpenRouter model. Leave provider credentials
    // and budget authorization with the platform, as for any packaged call.
    if selection.is_none()
        && let Some(config) = crate::model_access::platform::from_env()?
        && config.provider() == crate::model_access::platform::ROUTER
    {
        let provider = config.name();
        let model = config.binding.model_id;
        let applied = resolve_reasoning(state, context, work, personal, provider, &model).await?;
        let window = super::catalog::advertised_window(provider, &model).await;
        let mut response = json!({"selection": {
            "provider": provider, "modelId": model, "contextWindowTokens": window.tokens(),
            "contextWindowUnavailable": window.unreadable(),
            "reasoningEffort": applied.effort, "maxOutputTokens": applied.max_output_tokens
        }});
        if args["webSearchCapable"] == true {
            response["webSearch"] = json!(crate::web_research::builtin_enabled(state).await?);
        }
        return Ok(response);
    }
    // An agent names its packaged model so the window (and reasoning when opt-in) follows
    // what that model advertises when no Settings choice applies.
    let packaged = &args["model"];
    if selection.is_none() && work == "delivery" && !packaged_serves(state, context, args).await? {
        return Err(ModelRefusal::ThreadHasNoModel.into());
    }
    if selection.is_none()
        && let (Some(provider), Some(model)) =
            (packaged["provider"].as_str(), packaged["modelId"].as_str())
        && compatible_provider(provider)
        && valid_model(model)
    {
        let window = super::catalog::advertised_window(provider, model).await;
        let applied = if args["packagedReasoningCapable"] == true {
            Some(resolve_reasoning(state, context, work, personal, provider, model).await?)
        } else {
            None
        };
        let web_search = if args["webSearchCapable"] == true {
            Some(crate::web_research::builtin_enabled(state).await?)
        } else {
            None
        };
        // An older agent refuses a reply with a field it does not know.
        let unavailable = args["contextWindowStateCapable"] == true && window.unreadable();
        return Ok(packaged_response(
            window.tokens(),
            unavailable,
            applied,
            web_search,
        ));
    }
    let mut response = json!({"selection":selection});
    if args["webSearchCapable"] == true {
        response["webSearch"] = json!(crate::web_research::builtin_enabled(state).await?);
    }
    Ok(response)
}
pub(super) fn compatible_provider(provider: &str) -> bool {
    matches!(
        provider,
        "openrouter" | "tuara" | "openai" | "anthropic" | "chatgpt" | "vertex" | "bedrock"
    )
}
pub(super) fn model_for_library(library: &str, model: &str) -> bool {
    valid_model(model)
        && if library == "openai-compatible" {
            // A local server names its own models, such as `qwen2.5:1.5b` or `org/model`.
            true
        } else if matches!(library, "openrouter" | "tuara") {
            model.split('/').count() <= 2
        } else {
            model.len() <= 128
                && !model.contains('/')
                && !model.contains(':')
                && (library != "gcp"
                    || studio_core::model_access_vertex_config::supports_model(model))
        }
}

/// The current choice for the work a call was reserved for: built-in coding has its own.
async fn current_for(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    coding: bool,
) -> AppResult<Option<Selection>> {
    let current = if coding {
        coding::selected_on(conn, context).await
    } else {
        selected_on(conn, context).await
    };
    current.map_err(authorization_error)
}

/// Recheck the same selection and lock its credential record through admission. Every read
/// is on `conn`, the admission's own transaction.
pub(crate) async fn authorize_selected(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    expected: &Selection,
) -> AppResult<()> {
    let current = current_for(&mut *conn, context, expected.work == coding::ROLE).await?;
    if current.as_ref().is_none_or(|c| {
        c.connection_id != expected.connection_id
            || c.connection_revision != expected.connection_revision
            || c.model_id != expected.model_id
            || c.provider != expected.provider
    }) {
        return Err(crate::model_access::denied(
            "selection: current model selection differs from the reserved one",
        ));
    }
    let live: bool = sqlx::query_scalar("SELECT tenant_id=$3 AND state='active' AND selected AND revision=$2 FROM provider_connections WHERE id=$1 FOR SHARE")
        .bind(expected.connection_id).bind(expected.connection_revision).bind(tenant()?).fetch_one(conn).await?;
    if !live {
        return Err(crate::model_access::denied(
            "selection: provider connection is not active and selected",
        ));
    }
    Ok(())
}

/// The call's stored selection is still the current one and its connection is live. Every
/// read is on `conn`.
pub(crate) async fn authorize_call(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    row: &PgRow,
) -> AppResult<()> {
    let coding = row.get::<String, _>("class") == coding::ROLE;
    let current = current_for(&mut *conn, context, coding)
        .await?
        .ok_or(AppError::Forbidden)?;
    if row.get::<String, _>("tenant_id") != super::budgets::hosted_config()?.tenant
        || Some(current.connection_id) != row.get::<Option<Uuid>, _>("provider_connection_id")
        || current.connection_revision != row.get::<i64, _>("connection_revision")
        || current.wire_provider() != row.get::<String, _>("provider")
        || current.model_id != row.get::<String, _>("model_id")
    {
        return Err(AppError::Forbidden);
    }
    let live: bool = sqlx::query_scalar("SELECT tenant_id=$3 AND state='active' AND selected AND revision=$2 FROM provider_connections WHERE id=$1 FOR SHARE")
        .bind(current.connection_id).bind(current.connection_revision).bind(tenant()?).fetch_one(conn).await?;
    if !live {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

fn authorization_error(error: AppError) -> AppError {
    match error {
        AppError::Unavailable(_) => AppError::Forbidden,
        other => other,
    }
}

#[cfg(test)]
mod hosted_coding_tests {
    use super::hosted_coding_with;
    use crate::model_access::vertex::{Binding, Config, MODEL};

    fn vertex(brokered: bool) -> Config {
        let policy: studio_core::model_access_config::Policy = serde_json::from_str(
            r#"{"max_calls":12,"duration_seconds":600,"max_input_bytes":1048576,"max_output_bytes":524288,"max_output_tokens":2048,"aggregate":{"max_calls":100,"max_input_bytes":16777216,"max_output_bytes":8388608,"window_seconds":3600}}"#,
        )
        .unwrap();
        let mut cfg = Config::new(
            "tenant-fixture".into(),
            Binding {
                project_id: "system-test".into(),
                location: "global".into(),
                model_id: MODEL.into(),
                service_account: "test-vertex@system-test.iam.gserviceaccount.com".into(),
            },
            "isolated-hosted-coding-authority-0000000000".into(),
            policy,
        )
        .unwrap();
        cfg.brokered = brokered;
        cfg
    }

    /// The hosted transport with a Vertex binding admits the built-in coding session, and
    /// so does an install with no hosted transport, where the session runs with the sandbox's credential. Native Vertex (sandbox credentials) and a
    /// broker without a Vertex binding admit none.
    #[test]
    fn hosted_coding_needs_the_brokered_vertex_binding_or_no_hosted_transport() {
        assert!(hosted_coding_with(Some(&vertex(true)), true));
        assert!(!hosted_coding_with(Some(&vertex(false)), false));
        assert!(!hosted_coding_with(None, true));
        assert!(hosted_coding_with(None, false));
    }

    /// A model configuration Studio cannot read turns the session off; it is no error.
    #[test]
    fn unreadable_model_configuration_means_no_hosted_coding() {
        use super::hosted_coding_from;
        let invalid = || crate::error::AppError::Invalid("Invalid Vertex transport.".into());
        assert!(!hosted_coding_from(Err(invalid()), || Ok(false)));
        assert!(!hosted_coding_from(Ok(None), || Err(invalid())));
        assert!(hosted_coding_from(Ok(Some(vertex(true))), || Ok(true)));
        assert!(!hosted_coding_from(Ok(None), || Ok(true)));
        assert!(hosted_coding_from(Ok(None), || Ok(false)));
    }

    #[test]
    fn packaged_response_gates_top_level_reasoning_fields() {
        use super::packaged_response;
        use crate::provider_models::reasoning::Applied;
        use serde_json::json;

        // Without opt-in (`applied: None`), older agents never see unknown top-level fields.
        let legacy = packaged_response(Some(1_048_576), false, None, Some(false));
        assert_eq!(
            legacy,
            json!({"selection": null, "contextWindowTokens": 1_048_576, "webSearch": false})
        );
        assert!(legacy.get("reasoningEffort").is_none());
        assert!(legacy.get("maxOutputTokens").is_none());
        let unreadable = packaged_response(None, true, None, None);
        assert_eq!(
            unreadable,
            json!({"selection": null, "contextWindowTokens": null, "contextWindowUnavailable": true})
        );

        // With opt-in and an explicit/auto effort, both fields are emitted.
        let capable = packaged_response(
            Some(1_048_576),
            false,
            Some(Applied {
                effort: Some("low".into()),
                max_output_tokens: 12_288,
            }),
            Some(true),
        );
        assert_eq!(
            capable,
            json!({
                "selection": null,
                "contextWindowTokens": 1_048_576,
                "reasoningEffort": "low",
                "maxOutputTokens": 12_288,
                "webSearch": true
            })
        );

        // With opt-in and no resolved effort (e.g. model default), only `maxOutputTokens` is emitted.
        let default_only = packaged_response(
            Some(1_048_576),
            false,
            Some(Applied {
                effort: None,
                max_output_tokens: 32_768,
            }),
            None,
        );
        assert_eq!(
            default_only,
            json!({
                "selection": null,
                "contextWindowTokens": 1_048_576,
                "maxOutputTokens": 32_768
            })
        );
        assert!(default_only.get("reasoningEffort").is_none());
    }
}
