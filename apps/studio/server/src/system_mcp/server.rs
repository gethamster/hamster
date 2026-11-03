//! The MCP server: the official `rmcp` SDK handles the protocol (both the 2026-07-28 stateless
//! envelope and the connection-era revisions), and each tool runs as its Studio operation.
use super::{Access, tools};
use crate::{AppState, integrations::external_agents};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CustomRequest, CustomResult,
        Implementation, ListToolsResult, PaginatedRequestParams, ProgressNotificationParam,
        ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use serde_json::Value;

/// Sent in the handshake: what System offers and how to use it.
pub const INSTRUCTIONS: &str = concat!(
    "Your team's System for one project. Orient with knowledge_list (standing accepted is current guidance; an empty list with revision null means nothing is published yet) and threads_list. ",
    "To get anything done, ask the Discovery agent with discovery_ask: it researches, drafts and publishes proposed knowledge, and starts delivery threads (there is no separate tool to create a thread). ",
    "To follow up on an earlier answer, pass its invocationId as continueInvocationId so Discovery keeps that conversation's context. ",
    "discovery_ask usually returns completed, failed or input_required directly. If it returns working, poll discovery_status with the invocationId after pollAfterMs; progress shows lastActivityAt and, when an ask is stalled, what to do. Answer input_required with discovery_reply. ",
    "Read knowledge directly with knowledge_search, knowledge_list, knowledge_get, knowledge_links and knowledge_context. ",
    "Follow and steer delivery threads with thread_status (attention.waitingFor says what a thread needs and whether a person must act), thread_steer, thread_answer and thread_retry. ",
    "Accepting or rejecting a proposal is a person's decision in Studio; no agent or connector can make it for them. Give the person the studioUrl from the result. ",
    "A failed call returns error.code, error.retryable and error.recovery: follow recovery. Retry an uncertain change with the same idempotencyKey or operationId so it applies at most once; a new key is a new request.",
);

/// The first protocol revision that allows any JSON value as structured tool content.
const ANY_STRUCTURED_CONTENT: &str = "2026-07-28";

#[derive(Clone)]
pub struct SystemMcp {
    pub state: AppState,
}

impl ServerHandler for SystemMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("System", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(definitions()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        definitions().into_iter().find(|tool| tool.name == name)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let tool = tools::find(&request.name).ok_or_else(|| {
            ErrorData::invalid_params(
                format!(
                    "Unknown tool {}. Ask the Discovery agent with discovery_ask.",
                    request.name
                ),
                None,
            )
        })?;
        let access = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<Access>())
            .ok_or_else(|| ErrorData::internal_error("Verified agent grant unavailable", None))?;
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let result = match tool.validate(&arguments) {
            Err(issues) => tools::invalid_arguments(tool, &issues),
            Ok(()) => {
                // Reuse the guard taken while authenticating: a second guard for the same
                // grant could queue behind a waiting revocation and deadlock on itself.
                let guard = access.guard.lock().await.take().ok_or_else(|| {
                    ErrorData::internal_error("Verified agent grant unavailable", None)
                })?;
                // A held Discovery ask reports progress on the request's stream when the
                // client asked for it; the SDK then answers over SSE instead of JSON.
                let token = context.meta.get_progress_token();
                // Progress keeps the stream alive, so a client receiving it waits for the answer.
                let wait = if token.is_some() {
                    external_agents::ASK_WAIT_WITH_PROGRESS
                } else {
                    external_agents::ASK_WAIT
                };
                let peer = context.peer.clone();
                let report = |elapsed: std::time::Duration, activity: Option<String>| {
                    let (token, peer) = (token.clone(), peer.clone());
                    async move {
                        if let Some(token) = token {
                            let message = activity
                                .unwrap_or_else(|| "The Discovery agent is working.".to_owned());
                            let progress =
                                ProgressNotificationParam::new(token, elapsed.as_secs_f64())
                                    .with_message(message);
                            if let Err(error) = peer.notify_progress(progress).await {
                                tracing::debug!(%error, "System MCP progress notification not sent");
                            }
                        }
                    }
                };
                let outcome = external_agents::call(
                    &self.state,
                    guard,
                    &access.grant,
                    tool.operation,
                    &arguments,
                    wait,
                    report,
                )
                .await
                .map(|mut value| {
                    super::links::annotate(
                        tool.name,
                        &mut value,
                        &self.state.config.public_origin,
                        access.grant.project_id,
                    );
                    value
                });
                tools::outcome(tool, outcome)
            }
        };
        let modern = context
            .protocol_version()
            .is_some_and(|version| version.as_str() >= ANY_STRUCTURED_CONTENT);
        let result: CallToolResult = serde_json::from_value(tools::for_era(result, modern))
            .map_err(|error| {
                tracing::error!(%error, "System MCP tool result did not serialize");
                ErrorData::internal_error("The server could not complete this tool call.", None)
            })?;
        Ok(result.into())
    }

    /// MCP Events: `events/list`, `events/subscribe` and `events/unsubscribe`.
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        super::events::handle(&self.state, request, context).await
    }
}

fn definitions() -> Vec<Tool> {
    tools::definitions()
        .into_iter()
        .map(|definition| serde_json::from_value(definition).expect("static System MCP tool"))
        .collect()
}
