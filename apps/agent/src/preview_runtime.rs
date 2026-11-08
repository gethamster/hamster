//! A thread generation that boots after one with previews. The owner places
//! `previews.json` (the previous generation's previews, each with its start command); the
//! runtime starts each app again, declares it for this generation without a model turn,
//! and then suspends the thread once it is idle. Studio holds that suspension while a
//! member is using a preview, so the runtime asks again until it is accepted.
use crate::{
    client::StudioClient,
    knowledge_files::{request_suspension, saved_checkpoint},
    minion::Binding,
    preview::{Open, Restorable, answers, declare},
};
use anyhow::{Context, ensure};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// The boot file naming the previews to restore.
pub const PREVIEWS: &str = "previews.json";
const LOGS: &str = "/sandbox/.system-minion/previews";
pub(crate) const READY_WITHIN: Duration = Duration::from_secs(150);
const READY_PAUSE: Duration = Duration::from_secs(2);
const GRACE: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_secs(60);

/// Whether this process already runs the idle suspension loop. Claimed only where the
/// loop begins, so a boot whose restore could not reach Studio leaves it to [`arm`].
static ARMED: AtomicBool = AtomicBool::new(false);

/// Called by `serve` before the runtime starts. On a boot that carries `previews.json`,
/// restores the previews and then runs the idle suspension loop on a thread of its own.
pub fn start() {
    let path = match crate::minion::boot_file(PREVIEWS) {
        Ok(Some(path)) if crate::minion::thread_minion() => path,
        Ok(_) => return,
        Err(error) => {
            eprintln!("Preview restore is unavailable: {error:#}");
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("previews".into())
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(run(path, studio())),
                Err(error) => eprintln!("Preview restore is unavailable: {error}"),
            }
        });
    if let Err(error) = spawned {
        eprintln!("Preview restore is unavailable: {error}");
    }
}

/// Starts the idle suspension loop after the model's own suspension was held, unless
/// this process already runs it. The loop calls Studio with the client of that held
/// call, limited to the runtime's capabilities: a boot that restored no previews never
/// read its boot scope.
pub fn arm(client: StudioClient, binding: &'static Binding) -> Option<tokio::task::JoinHandle<()>> {
    if ARMED.swap(true, Ordering::SeqCst) {
        return None;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        ARMED.store(false, Ordering::SeqCst);
        return None;
    };
    Some(runtime.spawn(suspend_when_idle(client.runtime_only(), binding)))
}

async fn run(path: PathBuf, studio: Option<(StudioClient, &'static Binding)>) {
    // Restore nothing rather than skip the loop: nothing else suspends a woken thread.
    let previews = read(&path).unwrap_or_else(|error| {
        tracing::warn!(failure = %format!("{error:#}"), "Previews were not restored");
        Vec::new()
    });
    let restores = previews.iter().map(|preview| async {
        if let Err(error) = restore(preview, studio.as_ref()).await {
            tracing::warn!(port = preview.port, failure = %format!("{error:#}"),
                "Preview was not restored");
        }
    });
    futures::future::join_all(restores).await;
    if let Some((client, binding)) = studio
        && !ARMED.swap(true, Ordering::SeqCst)
    {
        suspend_when_idle(client, binding).await;
    }
}

/// The thread conversation's client, or `None` (logged) when the owner placed no scope.
fn studio() -> Option<(StudioClient, &'static Binding)> {
    let scoped = || -> anyhow::Result<Option<(StudioClient, &'static Binding)>> {
        let Some(session) = crate::minion::session()? else {
            return Ok(None);
        };
        let binding = crate::minion::binding()?.context("Thread minion binding unavailable")?;
        Ok(Some((
            StudioClient::from_minion_session(&session)?,
            binding,
        )))
    };
    match scoped() {
        Ok(Some(found)) => Some(found),
        Ok(None) => {
            tracing::warn!(
                "No conversation session in this boot; previews are not declared and the thread is not suspended when idle"
            );
            None
        }
        Err(error) => {
            tracing::warn!(failure = %format!("{error:#}"),
                "Conversation session unavailable; previews are not declared and the thread is not suspended when idle");
            None
        }
    }
}

fn read(path: &Path) -> anyhow::Result<Vec<Restorable>> {
    let previews: Vec<Restorable> = serde_json::from_slice(&std::fs::read(path)?)?;
    for preview in &previews {
        preview.validate()?;
    }
    Ok(previews)
}

/// Starts the app, waits until it answers, then declares it for this generation.
async fn restore(
    preview: &Restorable,
    studio: Option<&(StudioClient, &'static Binding)>,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(LOGS)?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{LOGS}/{}.log", preview.port))?;
    let mut app = launch(&preview.start, Path::new("/sandbox"), log)
        .with_context(|| format!("Starting the app for port {}", preview.port))?;
    tokio::spawn(async move {
        let _ = app.wait().await;
    });
    ensure!(
        ready(preview.port, &["/"]).await,
        "Nothing answered on port {} within {}s; see {LOGS}/{}.log",
        preview.port,
        READY_WITHIN.as_secs(),
        preview.port
    );
    if let Some((client, binding)) = studio {
        declare(
            client,
            &Open {
                operation_id: format!("preview-restore:{}:{}", binding.binding_id, preview.port),
                port: preview.port,
                name: preview.name.clone(),
                start: preview.start.clone(),
            },
        )
        .await?;
    }
    Ok(())
}

/// Runs the start command in its own process group from `cwd`, with its output in `log`.
/// The group's id is the child's pid; the caller reaps the child and owns stopping the group.
pub(crate) fn launch(
    start: &str,
    cwd: &Path,
    log: std::fs::File,
) -> anyhow::Result<tokio::process::Child> {
    Ok(sandbox_command("sh")
        .arg("-c")
        .arg(start)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()?)
}

/// `program` with the environment validation commands get.
pub(crate) fn sandbox_command(program: &str) -> tokio::process::Command {
    let (root, _) = crate::coding::sandbox_dirs();
    let mut command = tokio::process::Command::new(program);
    command
        .env_clear()
        .envs(
            crate::sandbox_env::environment()
                .iter()
                .map(|(k, v)| (k, v)),
        )
        .env("PATH", crate::validation::SANDBOX_PATH)
        .env("HOME", root.join("home"))
        .envs(crate::sandbox_env::egress_trust(std::env::vars()));
    command
}

/// Whether one of `paths` of the app on `port` answers within [`READY_WITHIN`], probed every
/// [`READY_PAUSE`].
pub(crate) async fn ready(port: u16, paths: &[&str]) -> bool {
    let deadline = tokio::time::Instant::now() + READY_WITHIN;
    loop {
        for path in paths {
            if answers(port, path).await {
                return true;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(READY_PAUSE).await;
    }
}

async fn suspend_when_idle(client: StudioClient, binding: &'static Binding) {
    let idle = || {
        !turn_in_progress()
            && crate::coding::Supervisor::in_sandbox()
                .and_then(|supervisor| supervisor.any_running())
                .is_ok_and(|running| !running)
    };
    // Studio answers `held` before recording anything, so each ask names the knowledge
    // copy this process last saved: the held suspension's, or a later turn's edit. A
    // woken generation that saved none names none, and Studio records the draft its
    // thread holds.
    let suspend = || {
        let draft = saved_checkpoint();
        let client = &client;
        async move { request_suspension(client, binding, draft.as_deref()).await }
    };
    retry_suspension(idle, suspend, tokio::time::sleep).await;
}

/// After the idle grace, asks for suspension whenever no turn or coding session runs,
/// again after a held answer or an error, until a suspension is accepted.
async fn retry_suspension<I, S, F, Z, ZF>(idle: I, mut suspend: S, sleep: Z)
where
    I: Fn() -> bool,
    S: FnMut() -> F,
    F: Future<Output = anyhow::Result<Value>>,
    Z: Fn(Duration) -> ZF,
    ZF: Future<Output = ()>,
{
    sleep(GRACE).await;
    loop {
        if !idle() {
            sleep(POLL).await;
            continue;
        }
        match suspend().await {
            Ok(requested) if requested["held"] == true => {
                tracing::info!("Idle suspension held while a preview is in use");
                sleep(POLL).await;
            }
            Ok(_) => {
                tracing::info!("Idle suspension requested");
                return;
            }
            Err(error) => {
                tracing::warn!(failure = %format!("{error:#}"), "Idle suspension failed; retrying");
                sleep(RETRY).await;
            }
        }
    }
}

/// Turns by `session/turn`; `true` once the turn ended. A turn whose end is observed
/// before its start stays ended.
static TURNS: Mutex<BTreeMap<String, bool>> = Mutex::new(BTreeMap::new());

fn turn_key(session: &adam::SessionInfo) -> String {
    format!("{}/{}", session.id, session.turn.id)
}

/// Delivery's `turn.started` hook.
pub fn turn_started(session: &adam::SessionInfo) {
    if let Ok(mut turns) = TURNS.lock() {
        turns.entry(turn_key(session)).or_insert(false);
    }
}

/// Delivery's `turn.completed`, `turn.failed` and `turn.cancelled` hook.
pub fn turn_ended(session: &adam::SessionInfo) {
    if let Ok(mut turns) = TURNS.lock() {
        turns.insert(turn_key(session), true);
        if turns.len() > 1024 {
            turns.retain(|_, ended| !*ended);
        }
    }
}

fn turn_in_progress() -> bool {
    TURNS
        .lock()
        .map_or(true, |turns| turns.values().any(|ended| !ended))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{cell::RefCell, collections::VecDeque};

    #[tokio::test]
    async fn a_held_suspension_runs_the_idle_loop_without_a_boot_session() {
        // A boot without `session.json`: the loop runs with the client of the call
        // whose suspension was held.
        assert!(crate::minion::session().unwrap().is_none());
        static BINDING: std::sync::LazyLock<Binding> = std::sync::LazyLock::new(|| {
            serde_json::from_value(json!({"bindingId":uuid::Uuid::new_v4(),"kind":"thread",
                "threadId":uuid::Uuid::new_v4(),"workspaceId":uuid::Uuid::new_v4(),
                "provider":"openshell","sandboxId":"tm-test","sandboxName":"tm-test","generation":1}))
            .unwrap()
        });
        let binding = &*BINDING;
        // A boot whose previews cannot be read still runs the loop: nothing else
        // suspends a woken thread.
        let unreadable = tokio::spawn(run(
            PathBuf::from("/nonexistent/previews.json"),
            Some((StudioClient::for_tests(), binding)),
        ));
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(
            !unreadable.is_finished(),
            "an unreadable previews.json still runs the idle loop"
        );
        unreadable.abort();
        ARMED.store(false, Ordering::SeqCst);
        let running = arm(StudioClient::for_tests(), binding).expect("the loop starts");
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(
            !running.is_finished(),
            "the loop waits out its grace instead of giving up"
        );
        running.abort();
        assert!(
            arm(StudioClient::for_tests(), binding).is_none(),
            "one loop per process"
        );
    }

    #[tokio::test]
    async fn suspension_waits_for_idle_and_retries_until_accepted() {
        let slept = RefCell::new(Vec::new());
        let busy = RefCell::new(VecDeque::from([true, false, false, false, false]));
        let answers = RefCell::new(VecDeque::from([
            Err(anyhow::anyhow!("Studio unavailable")),
            Ok(json!({"held":true})),
            Ok(json!({"held":true})),
            Ok(json!({"held":false,"receipt":{"status":"suspend_requested"}})),
        ]));
        let calls = RefCell::new(0);
        retry_suspension(
            || !busy.borrow_mut().pop_front().unwrap_or(false),
            || {
                *calls.borrow_mut() += 1;
                let answer = answers.borrow_mut().pop_front().unwrap();
                async move { answer }
            },
            |pause| {
                slept.borrow_mut().push(pause);
                async {}
            },
        )
        .await;
        assert_eq!(*calls.borrow(), 4);
        assert_eq!(*slept.borrow(), [GRACE, POLL, RETRY, POLL, POLL]);
    }

    #[test]
    fn a_turn_is_in_progress_from_its_start_to_its_end_in_either_order() {
        let session = |turn: &str| adam::SessionInfo {
            id: "preview-test-session".into(),
            auth: Default::default(),
            turn: adam_protocol::SessionTurn {
                id: turn.into(),
                sequence: 1,
            },
            parent: None,
        };
        turn_started(&session("one"));
        assert!(turn_in_progress());
        turn_ended(&session("one"));
        assert!(!turn_in_progress());
        turn_ended(&session("two"));
        turn_started(&session("two"));
        assert!(!turn_in_progress());
    }

    #[test]
    fn only_valid_previews_are_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PREVIEWS);
        std::fs::write(
            &path,
            json!([{"port":3000,"name":"web","start":"cd /sandbox/app && npm run dev"}])
                .to_string(),
        )
        .unwrap();
        assert_eq!(read(&path).unwrap()[0].port, 3000);
        for bad in [
            json!([{"port":3000,"name":"web","start":""}]),
            json!([{"port":18785,"name":"web","start":"x"}]),
            json!([{"port":3000,"name":"web"}]),
        ] {
            std::fs::write(&path, bad.to_string()).unwrap();
            assert!(read(&path).is_err(), "{bad}");
        }
    }
}
