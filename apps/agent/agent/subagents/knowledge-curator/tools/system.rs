use system_agent::capabilities::{Capabilities, Effect, ToolGroup};
adam::dynamic!(tools {
    "turn.started": |_event, ctx: adam::DynamicResolveContext| async move {
        let auth = ctx.session.auth.current.as_ref()
            .ok_or_else(|| anyhow::anyhow!("Verified Foundry session is required"))?;
        system_agent::capabilities::native_tools(auth, &ctx.session.id, Capabilities::new([ToolGroup::Orientation, ToolGroup::Goals, ToolGroup::Research, ToolGroup::Skills, ToolGroup::Routines, ToolGroup::Connections]).restrict(ToolGroup::Connections, [Effect::Read]), Some("knowledge-curator")).await
    },
});
