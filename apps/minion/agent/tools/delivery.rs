use system_agent::capabilities::{Capabilities, Effect, ToolGroup};

// Delivery ceiling: shared thread status/progress/questions and read-only scope.
// System's minion capability allowlist enforces the same limit server-side.
adam::dynamic!(tools {
    "turn.started": |_event, ctx: adam::DynamicResolveContext| async move {
        let auth = ctx.session.auth.current.as_ref()
            .ok_or_else(|| anyhow::anyhow!("Verified Foundry session is required"))?;
        system_agent::capabilities::native_tools(auth, &ctx.session.id,
            Capabilities::new([ToolGroup::Collaboration, ToolGroup::Artifacts])
                .restrict(ToolGroup::Collaboration, [Effect::Read, Effect::Write])
                .restrict(ToolGroup::Artifacts, [Effect::Read]),
            None).await
    },
});
