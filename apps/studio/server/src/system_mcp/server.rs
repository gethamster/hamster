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
    "Your team's System. Ask the Discovery agent with discovery_ask: it researches, drafts and publishes team knowledge and starts delivery threads. ",
    "discovery_ask waits for the answer and usually returns it directly as completed, failed or input_required. ",
    "Only if it returns status working (a long turn), keep the invocationId and poll discovery_status, waiting pollAfterMs, until the status changes. ",
    "If status is input_required, answer every request with discovery_reply. ",
    "Reuse the same idempotencyKey to recover a lost response without asking twice. ",
    "Read published knowledge directly with knowledge_search, knowledge_list, knowledge_get, knowledge_links and knowledge_context. ",
    "Follow and steer delivery threads with threads_list and thread_status, thread_steer, thread_answer and thread_retry. ",
    "Your private memory is yours alone: memory_remember, memory_forget, memory_search and memory_recall act on it immediately; memory_dreaming controls background consolidation.",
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
            Err(issues) => tools::invalid_arguments(tool.name, &issues),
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
                let report = |elapsed: std::time::Duration| {
                    let (token, peer) = (token.clone(), peer.clone());
                    async move {
                        if let Some(token) = token {
                            let progress =
                                ProgressNotificationParam::new(token, elapsed.as_secs_f64())
                                    .with_message("The Discovery agent is working.");
                            if let Err(error) = peer.notify_progress(progress).await {
                                tracing::debug!(%error, "System MCP progress notification not sent");
                            }
                        }
                    }
                };
                tools::outcome(
                    external_agents::call(
                        &self.state,
                        guard,
                        &access.grant,
                        tool.operation,
                        &arguments,
                        wait,
                        report,
                    )
                    .await,
                )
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
