use adam::channels::mcp::{McpChannelInput, mcp_channel_with_tools};

/// System's one MCP surface, at `/mcp` on the host front door: the Discovery agent
/// (which runs in the team workspace), team knowledge and delivery threads.
pub fn __adam_default() -> adam::Export {
    let channel = system_agent::agent_access::guard_channel(mcp_channel_with_tools(
        McpChannelInput {
            auth: vec![system_agent::agent_access::channel_auth()],
            route: Some("/mcp".into()),
            agent_name: "System".into(),
            agent_description: Some("Your team's System: ask the Discovery agent (discovery_ask), read team knowledge (knowledge_*), and follow or steer delivery threads (thread_*).".into()),
            server_version: env!("CARGO_PKG_VERSION").into(),
        },
        None,
        system_agent::mcp_tools::tools(None),
    )
    .expect("System MCP requires authenticated member authorization"));
    system_agent::agent_access::front_door_only(channel).into_export()
}
