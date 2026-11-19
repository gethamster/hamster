// Adam evaluates this before each model call. The package and root admission are resolved
// once for each turn (`guidance::resolve_for_turn`).
adam::dynamic!(skills |ctx: adam::DynamicResolveContext| async move {
    system_agent::guidance::resolve_for_turn(&ctx).await
});
