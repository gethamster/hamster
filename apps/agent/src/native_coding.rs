//! The built-in coding session: a coding loop on the installation's hosted model, so a
//! delivery thread can change code when no member has a coding subscription connected.
//!
//! The coding supervisor (`coding::Harness::Native`) launches it as
//! `system-agent coding-exec native (--session-id|--resume) <id> --state <dir> [--scope <json>] -- <task>`,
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
mod hosted;
mod tools;
mod transcript;
mod turn;

#[cfg(test)]
mod tests;

use anyhow::{Context, bail, ensure};
use serde_json::Value;
use std::path::PathBuf;

pub(crate) use tools::{SESSION_ONLY, shell_environment};

/// The command line the supervisor gives a session's process.
#[derive(Debug, PartialEq)]
struct Arguments {
    session: String,
    resume: bool,
    state: PathBuf,
    scope: Option<Value>,
    prompt: String,
}

fn parse(args: &[String]) -> anyhow::Result<Arguments> {
    let mut session = None;
    let mut resume = false;
    let mut state = None;
    let mut scope = None;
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
        prompt,
    })
}

/// Makes this process's memory and `/proc/<pid>/environ` unreadable to other processes of
/// the same user, such as the repository code the session runs. A no-op off Linux.
fn harden() {
    #[cfg(target_os = "linux")]
    // SAFETY: PR_SET_DUMPABLE takes plain integer arguments and changes only this process.
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
            tracing::warn!(error = %std::io::Error::last_os_error(), "the coding session could not make itself non-dumpable");
        }
    }
}

/// `system-agent coding-exec native …`: runs one turn and returns the process's exit code.
pub fn main(args: &[String]) -> i32 {
    harden();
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
        let relay = hosted::Relay::from_environment(arguments.scope.as_ref())?;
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
                "The built-in coding session could not reach the hosted model in this thread. \
                 Connect a coding subscription in Studio Settings, or ask an organization admin \
                 to check the hosted model.",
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
