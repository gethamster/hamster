adam::dynamic!(skills {
    "session.started": |_event, ctx: adam::DynamicResolveContext| async move {
        system_agent::guidance::resolve(ctx.session.auth.current.as_ref(), &ctx.session.id).await
    },
    "turn.started": |_event, ctx: adam::DynamicResolveContext| async move {
        // Chief's tools resolve once per session; root admission still runs every turn.
        if let Some(auth) = ctx.session.auth.current.as_ref() {
            system_agent::capabilities::admit_root_session(auth, &ctx.session.id).await?;
        }
        system_agent::guidance::resolve(ctx.session.auth.current.as_ref(), &ctx.session.id).await
    },
});
