adam::hook! {
    "session.started": |_event: adam_protocol::StreamEvent, ctx: adam::HookContext| async move {
        system_agent::external_native::admit(&ctx.session.session()).await
    },
}
