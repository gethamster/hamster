use system_agent::capabilities::{Capabilities, Effect, ToolGroup, ToolScope};

// Delivery ceiling: shared thread status/progress/questions and read-only scope.
// System's minion capability allowlist enforces the same limit server-side.
// Adam evaluates this before each model call. The Studio lookup is kept for the turn.
adam::dynamic!(tools |ctx: adam::DynamicResolveContext| async move {
    let auth = ctx.session.auth.current.as_ref()
        .ok_or_else(|| anyhow::anyhow!("Verified System session is required"))?;
    system_agent::capabilities::native_tools_for(&ctx, auth, ToolScope::Turn,
        Capabilities::new([ToolGroup::Collaboration, ToolGroup::Artifacts])
            .restrict(ToolGroup::Collaboration, [Effect::Read, Effect::Write])
            .restrict(ToolGroup::Artifacts, [Effect::Read])).await
});
