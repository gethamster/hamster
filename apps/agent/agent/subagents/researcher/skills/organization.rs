adam::dynamic!(skills {
    "session.started": |_event, ctx: adam::DynamicResolveContext| async move {
        system_agent::guidance::resolve(ctx.session.auth.current.as_ref(), &ctx.session.id).await
    },
    "turn.started": |_event, ctx: adam::DynamicResolveContext| async move {
        system_agent::guidance::resolve(ctx.session.auth.current.as_ref(), &ctx.session.id).await
    },
});
