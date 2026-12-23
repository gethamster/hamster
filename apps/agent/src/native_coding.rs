//! The built-in coding session: a coding loop on the installation's own model, so a delivery
//! thread can change code when no member has a coding subscription connected. It runs on the
//! hosted model where the installation has one, and otherwise on the thread's Delivery model
//! (an API key or a local model), as the delivery agent does ([`Route`]).
//!
//! The coding supervisor (`coding::Harness::Native`) launches it as
//! `system-agent coding-exec native (--session-id|--resume) <id> --state <dir> [--scope <json>] [--model <json>] -- <task>`,
//! like the other harnesses: one process per turn, Claude-style JSONL events on stdout
//! (`coding::summarize` reads them), a session ID the supervisor assigns, and a new process
//! with `--resume` for every later turn.
//!
//! It is a small loop of its own on Adam's model layer, not Adam's tool-loop harness. Adam's
//! harness reserves through the Adam turn's context and stores its session in the runtime;
//! this process has no Adam turn, reserves in Studio's `coding` budget class
//! (`model_broker::coding_stream`) and must resume from a file a killed process left. The
//! model layer still does the provider work: Gemini's request format, several tool calls in
//! one response, and thought signatures, which travel in each part's provider options.
//!
//! Resume guarantee. The transcript (`<state>/transcript.json`) is written atomically after
//! every model response and before and after every tool call. A process that stops at any
//! point continues from the last write:
//! - a model call whose response was not written is sent again (it changes no file);
//! - a tool call whose result was written is never run again;
//! - the one tool call that had started and has no result is not run again: the model is
//!   told it was interrupted and its effect is unknown;
//! - tool calls of the same response that had not started are not run: the model is told so
//!   and decides whether they are still needed.
//!
//! So every tool call runs at most once.
mod events;
mod history;
pub(crate) mod hosted;
pub(crate) mod tools;
mod transcript;
mod turn;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use turn::tests_support;

use anyhow::{Context, bail, ensure};
use serde_json::Value;
use std::path::PathBuf;

pub(crate) use tools::{RELAY_ONLY, SESSION_ONLY, shell_environment};

/// The command line the supervisor gives a session's process.
#[derive(Debug, PartialEq)]
struct Arguments {
    session: String,
    resume: bool,
    state: PathBuf,
    scope: Option<Value>,
    /// The thread's Delivery model on the [`Route::Delivery`] route, as the supervisor read it.
    model: Option<Value>,
    prompt: String,
}

/// Where the session's model calls go, as the delivery agent's own calls go in this sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// The hosted model through the sandbox relay, reserved in Studio's coding class.
    Relay,
    /// The hosted Vertex model through OpenShell's Vertex provider (hosted instances).
    Gateway,
    /// The thread's Delivery model with the credential the sandbox holds for it: a
    /// self-hosted install's OpenRouter, Anthropic, OpenAI or OpenAI-compatible connection.
    Delivery,
}

/// The route of this sandbox, from the agent's environment (`read`).
pub(crate) fn route(read: impl Fn(&str) -> Option<String>) -> Route {
    if read("SYSTEM_AGENT_MODEL_BROKER_RELAY").as_deref() == Some("1") {
        Route::Relay
    } else if read("SYSTEM_AGENT_MODEL_PROVIDER").as_deref() == Some("vertex")
        && read("GOOGLE_VERTEX_AI_TOKEN").is_some_and(|token| !token.is_empty())
    {
        Route::Gateway
    } else {
        Route::Delivery
    }
}

fn parse(args: &[String]) -> anyhow::Result<Arguments> {
    let mut session = None;
    let mut resume = false;
    let mut state = None;
    let mut scope = None;
    let mut model = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--session-id" | "--resume" => {
                ensure!(session.is_none(), "Name the session once");
                resume = arg == "--resume";
                session = Some(rest.next().context("--session-id needs a value")?.clone());
            }
            "--state" => state = Some(PathBuf::from(rest.next().context("--state needs a value")?)),
            "--scope" => {
                scope = Some(serde_json::from_str(
                    rest.next().context("--scope needs a value")?,
                )?)
            }
            "--model" => {
                model = Some(serde_json::from_str(
                    rest.next().context("--model needs a value")?,
                )?)
            }
            "--" => break,
            other => bail!("Unknown argument {other}"),
        }
    }
    let prompt = rest.cloned().collect::<Vec<_>>().join(" ");
    let session = session.context("Name the session with --session-id or --resume")?;
    ensure!(
        uuid::Uuid::parse_str(&session).is_ok(),
        "The session ID is not a UUID"
    );
    ensure!(!prompt.trim().is_empty(), "The session needs a task");
    let state = state.context("Name the session's directory with --state")?;
    ensure!(
        state.is_absolute(),
        "The session's directory must be absolute"
    );
    Ok(Arguments {
        session,
        resume,
        state,
        scope,
        model,
        prompt,
    })
}

// ponytail: the session stays dumpable. OpenShell's network broker reads each connect's
// address from the caller's memory and refuses the connect when it cannot, so a
// non-dumpable session (PR_SET_DUMPABLE 0) reached no host, loopback relay included. Off
// the relay the session holds no secret (`RELAY_ONLY`); on it, it holds what the
// supervisor, also dumpable, already holds. Revisit if OpenShell checks connects without
// reading guest memory.
/// `system-agent coding-exec native …`: runs one turn and returns the process's exit code.
pub fn main(args: &[String]) -> i32 {
    let events = events::Events::stdout();
    let arguments = match parse(args) {
        Ok(arguments) => arguments,
        Err(error) => {
            events.failed(
                None,
                &format!("The built-in coding session could not start: {error:#}."),
            );
            return 2;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            events.failed(
                Some(&arguments.session),
                &format!("The built-in coding session could not start: {error}."),
            );
            return 2;
        }
    };
    runtime.block_on(run(arguments, events))
}

async fn run(arguments: Arguments, events: events::Events) -> i32 {
    let started = async {
        let relay = hosted::from_environment(arguments.scope.as_ref(), arguments.model.as_ref())?;
        let workspace = std::env::current_dir().context("The session has no working directory")?;
        let tools = tools::Tools::new(workspace, shell_environment(std::env::vars()));
        anyhow::Ok((relay, tools))
    }
    .await;
    let (relay, tools) = match started {
        Ok(started) => started,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "the built-in coding session could not start");
            events.failed(
                Some(&arguments.session),
                "The built-in coding session could not reach this thread's model (the Discovery \
                 model). Connect a coding subscription in Settings → Personal → Inference, or ask an \
                 organization admin to check the Discovery model in Settings → Instance → Inference → Models.",
            );
            return 1;
        }
    };
    let cancel = adam::CancelToken::new();
    stop_on_signal(cancel.clone());
    let outcome = turn::Session {
        hosted: &relay,
        tools: &tools,
        state: &arguments.state,
        events: &events,
        cancel,
    }
    .run(&arguments.session, arguments.resume, &arguments.prompt)
    .await;
    if outcome == turn::Outcome::Stopped {
        tools.stop();
    }
    outcome.exit_code()
}

/// SIGTERM or SIGINT stops the turn at its next step; the transcript stays resumable.
fn stop_on_signal(cancel: adam::CancelToken) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut interrupt)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        tracing::warn!("the coding session cannot watch for stop signals");
        return;
    };
    tokio::spawn(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = interrupt.recv() => {}
        }
        cancel.cancel();
    });
}
