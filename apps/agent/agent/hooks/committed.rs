adam::hook! {
    "*": |event: adam_protocol::StreamEvent, ctx: adam::HookContext| async move {
        system_agent::channels::committed_event(event, ctx).await
    },
}
