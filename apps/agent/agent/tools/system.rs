use system_agent::capabilities::{Capabilities, ToolGroup};

// Tools lead the cached prompt, so Chief resolves them once per session from its
// role. Adam re-resolves on a new runtime revision or a cold process; live grants
// are enforced when a tool is called.
adam::dynamic!(tools {
    "session.started": |_event, ctx: adam::DynamicResolveContext| async move {
        let auth = ctx.session.auth.current.as_ref()
            .ok_or_else(|| anyhow::anyhow!("Verified Studio session is required"))?;
        system_agent::capabilities::native_tools(auth, &ctx.session.id, Capabilities::new([
            ToolGroup::Orientation, ToolGroup::Organization, ToolGroup::Goals, ToolGroup::Artifacts,
            ToolGroup::Research, ToolGroup::Collaboration, ToolGroup::Delivery,
            ToolGroup::Releases, ToolGroup::Signals, ToolGroup::Routines,
            ToolGroup::Skills, ToolGroup::Connections,
        ]), None).await
    },
});
