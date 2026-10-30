use adam::channels::mcp::{McpChannelInput, mcp_channel_with_tools};

/// System's one MCP surface, at `/mcp` on the host front door. `agent_*` asks Chief,
/// which runs in the team workspace sandbox; `system_workflow` runs direct operations.
pub fn __adam_default() -> adam::Export {
    let channel = system_agent::agent_access::guard_channel(mcp_channel_with_tools(
        McpChannelInput {
            auth: vec![system_agent::agent_access::channel_auth()],
            route: Some("/mcp".into()),
            agent_name: "System".into(),
            agent_description: Some("Chief coordinates your authorized System work and runs in your team's workspace with its knowledge on disk. Use agent_start to ask Chief, then agent_get to follow it. Use system_workflow for direct operations that do not need Chief.".into()),
            server_version: env!("CARGO_PKG_VERSION").into(),
        },
        None,
        vec![system_agent::agent_workflow::workflow_tool(None)],
    )
    .expect("System MCP requires authenticated member authorization"));
    system_agent::agent_access::front_door_only(channel).into_export()
}
