//! Cancellation never recreates a disposed terminal session.
use super::*;
use adam::channel::{invocation::InvocationRuns, route_context::RouteInvocationRuns};

pub(super) async fn cancel_existing(
    args: &RouteHandlerArgs,
    input: &PrewarmRequest,
) -> anyhow::Result<Value> {
    let expected = input
        .session_id
        .as_deref()
        .context("Original native session required")?;
    let session = (args.resolve_session)(&input.address)
        .await
        .map_err(anyhow::Error::from_boxed)?;
    if let Some(session) = session {
        ensure!(session.id == expected, "Native conversation owner changed");
        session
            .cancel(adam_protocol::CancelCommand {
                tasks: Some(true),
                ..Default::default()
            })
            .await
            .map_err(anyhow::Error::from_boxed)?;
        return Ok(json!({"sessionId":session.id}));
    }
    let runs = args
        .extensions
        .get::<RouteInvocationRuns>()
        .context("Native run ownership store unavailable")?;
    terminal_receipt(runs.0.as_ref(), input).await
}

/// An exact immutable terminal owner has no active work to cancel. No runtime command is issued.
pub(super) async fn terminal_receipt(
    runs: &dyn InvocationRuns,
    input: &PrewarmRequest,
) -> anyhow::Result<Value> {
    ensure!(input.action == "cancel", "Cancellation action required");
    let terminal = observation::validate_terminal_owner(runs, input).await?;
    Ok(json!({"sessionId":input.session_id,"nativeTerminal":terminal,"noActiveWork":true}))
}
