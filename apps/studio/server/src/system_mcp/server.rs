//! The MCP server: the official `rmcp` SDK handles the protocol (both the 2026-07-28 stateless
//! envelope and the connection-era revisions), and each tool runs as its Studio operation.
use super::{Access, tools};
use crate::{AppState, integrations::external_agents};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use serde_json::Value;

/// Sent in the handshake: what System offers and how to use it.
pub const INSTRUCTIONS: &str = concat!(
    "Your team's System. Ask the Discovery agent with discovery_ask: it researches, drafts and publishes team knowledge and starts delivery threads. ",
    "Keep the returned invocationId and poll discovery_status, waiting pollAfterMs, until status is completed or failed. ",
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
                tools::outcome(
                    external_agents::perform(
                        &self.state,
                        guard,
                        &access.grant,
                        tool.operation,
                        &arguments,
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
}

fn definitions() -> Vec<Tool> {
    tools::definitions()
        .into_iter()
        .map(|definition| serde_json::from_value(definition).expect("static System MCP tool"))
        .collect()
}
