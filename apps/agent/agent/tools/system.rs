use system_agent::capabilities::{Capabilities, ToolGroup, ToolScope};

// Tools lead the cached prompt, so Chief's come from its role and stay the same for a
// session. Adam evaluates this before each model call: Chief's catalog needs no network
// call, and a thread minion's Studio lookup is kept for the session. Live grants are
// enforced when a tool is called.
adam::dynamic!(tools |ctx: adam::DynamicResolveContext| async move {
    let auth = ctx.session.auth.current.as_ref()
        .ok_or_else(|| anyhow::anyhow!("Verified Studio session is required"))?;
    system_agent::capabilities::native_tools_for(&ctx, auth, ToolScope::Session, Capabilities::new([
        ToolGroup::Orientation, ToolGroup::Organization, ToolGroup::Goals,
        ToolGroup::Artifacts, ToolGroup::Research, ToolGroup::Collaboration,
        ToolGroup::Signals, ToolGroup::Connections,
    ])).await
});
