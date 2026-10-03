use system_agent::capabilities::{Capabilities, ToolGroup};

adam::dynamic!(tools {
    "turn.started": |_event, ctx: adam::DynamicResolveContext| async move {
        let auth = ctx.session.auth.current.as_ref()
            .ok_or_else(|| anyhow::anyhow!("Verified Foundry session is required"))?;
        system_agent::capabilities::native_tools(auth, &ctx.session.id, Capabilities::new([
            ToolGroup::Orientation, ToolGroup::Organization, ToolGroup::Goals, ToolGroup::Artifacts,
            ToolGroup::Research, ToolGroup::Collaboration, ToolGroup::Delivery,
            ToolGroup::Releases, ToolGroup::Signals, ToolGroup::Routines,
            ToolGroup::Skills, ToolGroup::Connections,
        ]), None).await
    },
});
