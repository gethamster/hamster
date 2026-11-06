// Turns in progress hold off the idle suspension of a thread with previews.
adam::hook! {
    "turn.started": |_event: adam_protocol::StreamEvent, ctx: adam::HookContext| async move {
        system_agent::preview_runtime::turn_started(ctx.session.session());
        Ok::<(), anyhow::Error>(())
    },
    "turn.completed": |_event: adam_protocol::StreamEvent, ctx: adam::HookContext| async move {
        system_agent::preview_runtime::turn_ended(ctx.session.session());
        Ok::<(), anyhow::Error>(())
    },
    "turn.failed": |_event: adam_protocol::StreamEvent, ctx: adam::HookContext| async move {
        system_agent::preview_runtime::turn_ended(ctx.session.session());
        Ok::<(), anyhow::Error>(())
    },
    "turn.cancelled": |_event: adam_protocol::StreamEvent, ctx: adam::HookContext| async move {
        system_agent::preview_runtime::turn_ended(ctx.session.session());
        Ok::<(), anyhow::Error>(())
    },
}
