use adam::channels::mcp::{McpChannelInput, mcp_channel_with_tools};

pub fn __adam_default() -> adam::Export {
    system_agent::agent_access::guard_channel(mcp_channel_with_tools(
        McpChannelInput {
            auth: vec![system_agent::agent_access::channel_auth()],
            route: None,
            agent_name: "System".into(),
            agent_description: Some("Chief coordinates your authorized System work. Use system_workflow for owning workspace operations or agent_start for native durable conversation.".into()),
            server_version: env!("CARGO_PKG_VERSION").into(),
        },
        None,
        vec![system_agent::agent_workflow::workflow_tool(None)],
    )
    .expect("System MCP requires authenticated member authorization"))
    .into_export()
}
