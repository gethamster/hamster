adam::hook! {
    // An error here would end the session. The model choice asks again and is the gate, so a
    // failed first check leaves the session open and the outside agent still not admitted.
    "session.started": |_event: adam_protocol::StreamEvent, ctx: adam::HookContext| async move {
        let _ = system_agent::external_native::admit(ctx.session.session()).await;
        anyhow::Ok(())
    },
}
