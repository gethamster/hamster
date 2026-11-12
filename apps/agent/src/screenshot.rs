//! The thread's walkthrough: a Delivery agent sends images of the app in this sandbox, each
//! with a caption that says what it shows, and the thread shows them in order.
//!
//! `thread_screenshot` owns each capture from start to stop. It refuses a port something
//! already listens on, because an orphaned server would be photographed instead. It starts
//! the app from its start command in a process group of its own, as a preview restore does
//! ([`crate::preview_runtime::launch`]), and waits until the page or `/` answers. It opens
//! the page in the sandbox's browser, waits for the load and for the page to settle, refuses
//! the image when the app redirected away from the page, runs the agent's steps, and refuses
//! the image when the page, its own stylesheets or the fonts and images they request, or its
//! images failed to load. After the capture, refused or not, it closes the browser and stops
//! the app's whole process group. Only then does it send the PNG once, base64, like a code
//! checkpoint part. A cancelled capture still kills the app's group, but its browser session
//! (the agent-browser daemon and Chrome) stays until the next capture on the same port closes
//! it.
//!
//! Wire contract (capability `team.screenshot`):
//! ```json
//! {"operationId":"…","index":0,"kind":"image","caption":"…","side":"before","data":"<base64 PNG>"}
//! → {"screenshot":{"id":"…","index":0,"caption":"…","path":"/api/v1/threads/<id>/screenshots/<id>", …}}
//! ```
use crate::client::StudioClient;
use anyhow::{Context, bail, ensure};
use base64::Engine;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::io::AsyncReadExt;

pub const CAPABILITY: &str = "team.screenshot";
/// Studio's limit; the base64 request stays inside the 2 MiB body and relay limits.
pub const MAX_BYTES: u64 = 1024 * 1024;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// The directory start commands run from, as for a preview restore.
const SANDBOX: &str = "/sandbox";
/// Each capture's app log (`<port>.log`) and PNG.
const SHOTS: &str = "/sandbox/.system-minion/shots";
const MAX_STEPS: usize = 16;
/// Where `walkthrough_base` checks out the base of a Before / After pair.
const BASE: &str = "/tmp/base";
/// The default branch of a repository with no remote: /sandbox/app, which the thread entry
/// creates with `--initial-branch=main`.
const LOCAL_DEFAULT_BRANCH: &str = "main";
/// The browser's own limit for one action, so a wait that never matches fails rather than
/// holding the session.
const BROWSER_ACTION_MS: &str = "60000";
const BROWSER_COMMAND: Duration = Duration::from_secs(90);
/// How long the app's process group gets to exit after SIGTERM, and after SIGKILL.
const STOP_WITHIN: Duration = Duration::from_secs(5);
const KILL_WITHIN: Duration = Duration::from_secs(3);
/// How long one capture may take once the app answers: the page, the steps, the checks and
/// the image together. Each browser command has its own limit, but a page with 16 steps
/// could otherwise hold the turn for half an hour.
const SHOOT_WITHIN: Duration = Duration::from_secs(240);
/// How long sending the image to Studio may take.
const SEND_WITHIN: Duration = Duration::from_secs(120);
/// Captures refused in a row before the tool stops taking them, and how long that lasts.
/// The limit is the tool's, so it holds whatever the agent was told and whichever model
/// runs it.
///
/// Foundry, 12 November 2026: a thread whose page needed a signed-in backend spent 150 model
/// calls in three runs on making a capture work, after its change was committed, pushed and
/// validated. It never completed, and its model budget ran out.
const REFUSALS: u32 = 3;
const REFUSALS_FORGOTTEN: Duration = Duration::from_secs(15 * 60);
/// The app's own files that failed to load, as a JSON array of URLs: the page itself when it
/// answered with an error status, a stylesheet that answered with an error status or did not
/// load (Chrome still gives a 404 stylesheet a `sheet`), a font or image a stylesheet
/// requested that answered with an error status, and a broken image on the page. A script or
/// an image the page requests itself and handles is left alone (an analytics script only its
/// host serves, an avatar with a fallback). Other origins are skipped: the sandbox may block
/// their hosts.
const FAILED_ASSETS: &str = "(()=>{const own=u=>typeof u==='string'&&u.startsWith(location.origin+'/'),failed=new Set();\
const sheets=[...document.querySelectorAll('link[rel~=stylesheet]')].filter(l=>!l.disabled&&own(l.href));\
const page=performance.getEntriesByType('navigation')[0];\
if(page&&page.responseStatus>=400)failed.add(location.href);\
for(const e of performance.getEntriesByType('resource'))if(own(e.name)&&(e.initiatorType==='css'||sheets.some(l=>l.href===e.name))&&e.responseStatus>=400)failed.add(e.name);\
for(const l of sheets)if(!l.sheet)failed.add(l.href);\
for(const i of document.images)if(own(i.currentSrc)&&i.complete&&!i.naturalWidth)failed.add(i.currentSrc);\
return JSON.stringify([...failed])})()";

/// What the item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Image,
}

/// Which side of a Before / After pair the item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// The base commit (merge-base with the branch the thread cloned).
    Before,
    /// The final commit, after validation passes.
    After,
}

/// Capture one page of the app and add it to the thread's walkthrough.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Take {
    /// Stable ID; a retry with the same ID returns the same item.
    pub operation_id: String,
    /// The item's place in the walkthrough, 0 to 7. Sending an index again replaces its item.
    #[schemars(range(max = 7))]
    pub index: u8,
    pub kind: Kind,
    /// What the image shows, in plain text on one line.
    #[schemars(length(min = 1, max = 200))]
    pub caption: String,
    /// Set on both images of a Before / After pair, before at the lower index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// One line for POSIX `sh` that changes into the app's code and serves the already built
    /// app in the foreground on `port`, such as
    /// `cd /tmp/base && npm run start -- --hostname 127.0.0.1 --port 4100`. The tool runs it
    /// in a process group of its own and stops that whole group after the capture.
    pub start: String,
    /// The loopback port `start` serves on (1024-65535). Nothing may listen on it yet.
    pub port: u16,
    /// The page to open, a path such as `/settings`.
    #[serde(default = "root_page")]
    pub page: String,
    /// agent-browser commands run in order on the loaded page before the capture, each as
    /// its arguments without the program or session, such as `["set","viewport","390","844"]`,
    /// `["click","#save"]` or `["wait","--text","Saved"]`. At most 16.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Vec<String>>,
    /// CSS selector of the element or region to capture; the viewport when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
}

fn root_page() -> String {
    "/".into()
}

impl Take {
    /// Argument checks that need no sandbox.
    pub fn validate(&self) -> anyhow::Result<()> {
        crate::preview::validate_port(self.port)?;
        crate::preview::validate_start(&self.start)?;
        ensure!(
            self.page.starts_with('/')
                && self.page.len() <= 512
                && !self
                    .page
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control()),
            "page must be a path from 1 to 512 bytes that starts with / and has no spaces"
        );
        ensure!(
            self.steps.len() <= MAX_STEPS
                && self.steps.iter().all(|step| {
                    !step.is_empty()
                        && step
                            .iter()
                            .all(|arg| !arg.is_empty() && !arg.contains('\0'))
                }),
            "steps must be at most {MAX_STEPS} agent-browser commands, each a non-empty list of \
             non-empty arguments"
        );
        ensure!(
            self.selector
                .as_deref()
                .is_none_or(|s| !s.trim().is_empty() && s.len() <= 256 && !s.contains('\0')),
            "selector must be a CSS selector of 1-256 bytes"
        );
        Ok(())
    }
}

/// The PNG at `path`, refused unless it is one of at most [`MAX_BYTES`].
async fn png(path: &Path) -> anyhow::Result<Vec<u8>> {
    let shown = path.display();
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .with_context(|| format!("read {shown}"))?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .with_context(|| format!("read {shown}"))?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "The image is larger than 1 MiB. Capture only the element or region that changed \
         (selector, or a narrower viewport step) and call thread_screenshot again."
    );
    ensure!(bytes.starts_with(PNG), "{shown} is not a PNG image");
    Ok(bytes)
}

/// How many captures in a row were refused, and when the last one was.
#[derive(Debug, Default, Clone, Copy)]
struct Streak {
    refused: u32,
    last: Option<std::time::Instant>,
}

impl Streak {
    /// The streak at `now`: one whose last refusal is older than [`REFUSALS_FORGOTTEN`] is over.
    fn at(self, now: std::time::Instant) -> Self {
        match self.last {
            Some(last) if now.duration_since(last) < REFUSALS_FORGOTTEN => self,
            _ => Self::default(),
        }
    }

    /// The streak after a capture at `now` that was taken or refused.
    fn after(self, taken: bool, now: std::time::Instant) -> Self {
        if taken {
            return Self::default();
        }
        Self {
            refused: self.at(now).refused + 1,
            last: Some(now),
        }
    }

    /// Refuses another capture while [`REFUSALS`] in a row were refused.
    fn admit(self, now: std::time::Instant) -> anyhow::Result<()> {
        ensure!(
            self.at(now).refused < REFUSALS,
            "thread_screenshot refused {REFUSALS} captures in a row, so the walkthrough stops \
             here and nothing was started. Send no more images and do not repair the capture. \
             Say in progress that the walkthrough could not be taken and why, then continue: a \
             missing walkthrough does not hold up team_complete."
        );
        Ok(())
    }
}

static STREAK: std::sync::Mutex<Streak> = std::sync::Mutex::new(Streak {
    refused: 0,
    last: None,
});

fn streak() -> std::sync::MutexGuard<'static, Streak> {
    STREAK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `thread_screenshot`: captures one page of the app and sends it to Studio for the thread.
pub async fn take(client: StudioClient, input: Take) -> anyhow::Result<Value> {
    input.validate()?;
    let admitted = *streak();
    admitted.admit(std::time::Instant::now())?;
    let browser = Browser(Box::new(|| crate::sandbox_env::command("agent-browser")));
    let captured = capture(
        &browser,
        Path::new(SANDBOX),
        Path::new(SHOTS),
        &input,
        SHOOT_WITHIN,
    )
    .await;
    {
        let mut streak = streak();
        *streak = streak.after(captured.is_ok(), std::time::Instant::now());
    }
    let bytes = captured?;
    let mut args = json!({"operationId":input.operation_id,"index":input.index,"kind":input.kind,
        "caption":input.caption,"data":base64::engine::general_purpose::STANDARD.encode(bytes)});
    if let Some(side) = input.side {
        args["side"] = json!(side);
    }
    let result = tokio::time::timeout(SEND_WITHIN, client.execute(CAPABILITY, args))
        .await
        .with_context(|| {
            format!(
                "Studio did not take the image within {}s. It was captured; call \
                 thread_screenshot again with the same operationId to send it.",
                SEND_WITHIN.as_secs()
            )
        })??;
    Ok(json!({"screenshot": result.get("screenshot").cloned().unwrap_or(Value::Null)}))
}

/// Check out the commit this thread's work started from, for the Before image of a pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Base {
    /// Absolute path of the repository at the final commit: /sandbox/app, or
    /// /sandbox/repos/<repository>.
    pub repository: String,
}

/// `walkthrough_base`: checks out the base at [`BASE`] and says which commit it is.
pub async fn base(input: Base) -> anyhow::Result<Value> {
    let repository = std::path::PathBuf::from(input.repository);
    ensure!(
        repository.is_absolute(),
        "repository must be the absolute path of a repository in this sandbox"
    );
    tokio::task::spawn_blocking(move || check_out_base(&repository, Path::new(BASE))).await?
}

/// Adds a detached worktree at `path` on the fork point of `repository`'s work.
fn check_out_base(repository: &Path, path: &Path) -> anyhow::Result<Value> {
    let shown = path.display();
    ensure!(
        !path.exists(),
        "{shown} already exists. Remove the earlier base with `git -C <its repository> \
         worktree remove {shown}`, then call walkthrough_base again."
    );
    let (from, commit) = fork_point(repository)?;
    let target = path.to_str().context("The base path is not UTF-8")?;
    // A base whose directory went away (a cleared /tmp) is still registered until pruned.
    crate::code_checkpoint::git(repository, &["worktree", "prune"])?;
    crate::code_checkpoint::git(
        repository,
        &["worktree", "add", "--detach", target, &commit],
    )?;
    Ok(json!({"path": path, "commit": commit, "from": from}))
}

/// The commit the work branched from, and the branch it branched from: the merge base of
/// HEAD with the branch the thread cloned (origin/HEAD, the project's base branch), or with
/// [`LOCAL_DEFAULT_BRANCH`] when the repository has no remote.
fn fork_point(repository: &Path) -> anyhow::Result<(String, String)> {
    use crate::code_checkpoint::{git, git_ok};
    let remote = git_ok(repository, &["remote"])
        .is_some_and(|names| names.lines().any(|name| name == "origin"));
    let from = if remote {
        git(
            repository,
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        )
        .context(
            "origin names no base branch (refs/remotes/origin/HEAD), which the thread entry \
             sets to the branch it cloned. Do not set it yourself: `git remote set-head` can \
             point it at another branch and move the Before. Send the image without a side, \
             and report that walkthrough_base found no base branch in this repository.",
        )?
    } else {
        LOCAL_DEFAULT_BRANCH.to_owned()
    };
    let commit = git(repository, &["merge-base", "HEAD", &from])?;
    ensure!(
        commit != git(repository, &["rev-parse", "HEAD"])?,
        "HEAD has no commits beyond {from}, so there is no Before to show. Send the image \
         without a side."
    );
    Ok((from, commit))
}

/// Starts the app from `cwd`, captures its page into `shots` within `within` of the app
/// answering, then closes the browser and stops the app's process group whether or not the
/// capture succeeded.
async fn capture(
    browser: &Browser,
    cwd: &Path,
    shots: &Path,
    input: &Take,
    within: Duration,
) -> anyhow::Result<Vec<u8>> {
    let port = input.port;
    ensure!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "Something already listens on 127.0.0.1:{port}, so the image could show another app. \
         Nothing was started or sent. Stop that process (an app you started yourself, or a \
         preview of this checkout) or choose another free port, then call thread_screenshot \
         again."
    );
    // Closing a session left by an interrupted capture (its page and errors) also finds a
    // missing browser before the app is started.
    let session = format!("thread-shot-{port}");
    browser.run(&session, &["close"]).await?;
    std::fs::create_dir_all(shots).with_context(|| format!("create {}", shots.display()))?;
    let log = shots.join(format!("{port}.log"));
    let output =
        std::fs::File::create(&log).with_context(|| format!("create {}", log.display()))?;
    let mut app = App::new(
        crate::preview_runtime::launch(&input.start, cwd, output)
            .with_context(|| format!("Starting the app for port {port}"))?,
    )?;
    let dir = tempfile::tempdir_in(shots)?;
    let image = dir.path().join("shot.png");
    // Either answer means the app is up: an app may fail `/` and serve its pages, and a page
    // that answers an error is refused by the load check, not waited on.
    let probed = [input.page.as_str(), "/"];
    let shot = async {
        tokio::select! {
            up = crate::preview_runtime::ready(port, &probed) => ensure!(
                up,
                "Nothing answered GET http://127.0.0.1:{port}{} or / with a 2xx or 3xx status \
                 within {}s. No image was sent and the app was stopped; its output is in {}.",
                input.page,
                crate::preview_runtime::READY_WITHIN.as_secs(),
                log.display()
            ),
            exited = app.child.wait() => bail!(
                "The start command ended ({}) before the app answered on port {port}. If it \
                 started the server in the background, serve in the foreground instead. No \
                 image was sent; its output is in {}.",
                exited.map_or_else(|error| error.to_string(), |status| status.to_string()),
                log.display()
            ),
        }
        match tokio::time::timeout(within, browser.shoot(&session, input, &image, &log)).await {
            Ok(shot) => shot,
            Err(_) => bail!(
                "The page and its steps did not finish within {}s. No image was sent and the \
                 app was stopped; its output is in {}.",
                within.as_secs(),
                log.display()
            ),
        }
    }
    .await;
    if let Err(error) = browser.run(&session, &["close"]).await {
        tracing::warn!(failure = %format!("{error:#}"), "The capture browser did not close");
    }
    app.stop().await;
    shot?;
    png(&image).await
}

/// The app a capture started, in a process group of its own. Dropping it kills the group,
/// so a capture that is cancelled leaves nothing running either.
struct App {
    child: tokio::process::Child,
    group: Option<libc::pid_t>,
}

impl App {
    fn new(child: tokio::process::Child) -> anyhow::Result<Self> {
        let pid = child.id().context("The start command exited at once")?;
        Ok(Self {
            child,
            group: Some(libc::pid_t::try_from(pid)?),
        })
    }

    /// Asks the whole group to stop, kills what is left after [`STOP_WITHIN`], and reaps the
    /// shell that ran the start command. It always returns: a shell that cannot be reaped
    /// within [`KILL_WITHIN`] is killed by its own pid and left to the system.
    async fn stop(mut self) {
        let Some(group) = self.group.take() else {
            return;
        };
        signal(group, libc::SIGTERM);
        if !self.gone(group, STOP_WITHIN).await {
            signal(group, libc::SIGKILL);
            if !self.gone(group, KILL_WITHIN).await {
                tracing::warn!(group, "The capture's app group outlived SIGKILL");
            }
        }
        if tokio::time::timeout(KILL_WITHIN, self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.start_kill();
            tracing::warn!(group, "The capture's start command was not reaped");
        }
    }

    /// Whether no process of `group` remains within `within`.
    async fn gone(&mut self, group: libc::pid_t, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            // Reap the shell, or its zombie would keep the group alive.
            let _ = self.child.try_wait();
            // SAFETY: signal 0 only checks that the group exists; nothing is delivered.
            // Only "no such process" means the group is gone: a group this process may not
            // signal still exists.
            if unsafe { libc::kill(-group, 0) } != 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(group) = self.group.take() {
            signal(group, libc::SIGKILL);
        }
    }
}

fn signal(group: libc::pid_t, signal: libc::c_int) {
    // SAFETY: a negative pid addresses only the process group this capture created.
    unsafe {
        libc::kill(-group, signal);
    }
}

/// The sandbox's browser CLI, `agent-browser`; tests run another program.
struct Browser(Box<dyn Fn() -> tokio::process::Command + Send + Sync>);

impl Browser {
    /// Runs one command in `session` and returns its JSON `data`.
    async fn run(&self, session: &str, args: &[&str]) -> anyhow::Result<Value> {
        let shown = args.join(" ");
        let mut command = (self.0)();
        command
            .args(["--session", session, "--json"])
            .args(args)
            .env("AGENT_BROWSER_DEFAULT_TIMEOUT", BROWSER_ACTION_MS)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = match tokio::time::timeout(BROWSER_COMMAND, command.output()).await {
            Err(_) => bail!(
                "agent-browser {shown} did not answer within {}s",
                BROWSER_COMMAND.as_secs()
            ),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => bail!(
                "This sandbox has no agent-browser, so no image can be taken. Take no \
                 screenshots and say in progress that the browser is missing."
            ),
            Ok(output) => output.context("Running agent-browser")?,
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let reply: Value = stdout
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .and_then(|line| serde_json::from_str(line).ok())
            .with_context(|| {
                format!(
                    "agent-browser {shown} printed no JSON reply: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )
            })?;
        ensure!(
            reply["success"] == true,
            "agent-browser {shown}: {}",
            reply["error"].as_str().unwrap_or("failed")
        );
        Ok(reply["data"].clone())
    }

    /// Opens the page, waits for it, refuses a redirect away from it, runs the steps, refuses
    /// a page that did not load, and writes the PNG to `image`. `log` is the app's output.
    async fn shoot(
        &self,
        session: &str,
        input: &Take,
        image: &Path,
        log: &Path,
    ) -> anyhow::Result<()> {
        let opened = format!("http://127.0.0.1:{}{}", input.port, input.page);
        let image = image.to_str().context("The capture path is not UTF-8")?;
        self.run(session, &["open", &opened]).await?;
        self.run(session, &["set", "viewport", "1280", "800"])
            .await?;
        self.run(session, &["set", "media", "light", "reduced-motion"])
            .await?;
        self.run(session, &["wait", "--load", "load"]).await?;
        // A page's script may still redirect after the load (a session check sending a
        // signed-out visitor to sign in), and steps could move on from that page, so the page
        // is judged once it settled, before the steps.
        self.settle(session).await?;
        self.reached(session, &opened, true).await?;
        if !input.steps.is_empty() {
            for step in &input.steps {
                let step: Vec<&str> = step.iter().map(String::as_str).collect();
                self.run(session, &step).await?;
            }
            self.settle(session).await?;
            self.reached(session, &opened, false).await?;
        }
        let errors = self.run(session, &["errors"]).await?;
        let errors = errors["errors"].as_array().cloned().unwrap_or_default();
        ensure!(
            errors.is_empty(),
            "The page reported errors: {}. No image was sent and the app was stopped.",
            errors
                .iter()
                .take(3)
                .map(|error| error["text"]
                    .as_str()
                    .map_or_else(|| error.to_string(), str::to_owned))
                .collect::<Vec<_>>()
                .join("; ")
        );
        let failed = self.run(session, &["eval", FAILED_ASSETS]).await?;
        let failed: Vec<String> = serde_json::from_str(
            failed["result"]
                .as_str()
                .context("The load check returned no result")?,
        )?;
        ensure!(
            failed.is_empty(),
            "The app's own files did not load: {}. A page without its styles or images is not a \
             walkthrough image. No image was sent and the app was stopped; serve the built app \
             with its assets (see the log in {}) and call thread_screenshot again.",
            failed.join(", "),
            log.display()
        );
        match input.selector.as_deref() {
            Some(selector) => {
                self.run(session, &["scrollintoview", selector]).await?;
                self.run(session, &["screenshot", selector, image]).await?;
            }
            None => {
                self.run(session, &["screenshot", image]).await?;
            }
        }
        Ok(())
    }

    /// Waits for the page's fonts, then half a second for what its scripts do after that.
    async fn settle(&self, session: &str) -> anyhow::Result<()> {
        self.run(
            session,
            &["wait", "--fn", "document.fonts.status==='loaded'"],
        )
        .await?;
        self.run(session, &["wait", "500"]).await?;
        Ok(())
    }

    /// Refuses the capture unless the browser is on `opened`: see [`on_page`].
    async fn reached(&self, session: &str, opened: &str, exact: bool) -> anyhow::Result<()> {
        let current = self.run(session, &["get", "url"]).await?;
        on_page(opened, current["url"].as_str().unwrap_or_default(), exact)
    }
}

/// Refuses a capture the app redirected elsewhere, such as to a sign-in page. Unless `exact`
/// (after steps, which may navigate), any page of the app is accepted.
fn on_page(opened: &str, current: &str, exact: bool) -> anyhow::Result<()> {
    let expected = reqwest::Url::parse(opened)?;
    let reached = reqwest::Url::parse(current)
        .with_context(|| format!("The browser reported no page URL ({current:?})"))?;
    ensure!(
        reached.origin() == expected.origin()
            && (!exact
                || reached.path().trim_end_matches('/') == expected.path().trim_end_matches('/')),
        "The browser ended on {reached}, not {expected}: the app redirected. No image was sent \
         and the app was stopped."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn take(port: u16, start: &str, page: &str) -> Take {
        Take {
            operation_id: "shot-1".into(),
            index: 0,
            kind: Kind::Image,
            caption: "The page".into(),
            side: None,
            start: start.into(),
            port,
            page: page.into(),
            steps: Vec::new(),
            selector: None,
        }
    }

    #[test]
    fn tool_contract_names_the_app_to_start_and_the_page_to_capture() {
        let input: Take = serde_json::from_value(json!({"operationId":"shot-1","index":1,
            "kind":"image","caption":"After: the green button","side":"after",
            "start":"cd /sandbox/app && npm start -- --port 4100","port":4100,"page":"/settings",
            "steps":[["set","viewport","390","844"]],"selector":"#save"}))
        .unwrap();
        assert_eq!(
            (input.index, input.side, input.caption.as_str()),
            (1, Some(Side::After), "After: the green button")
        );
        assert!(input.validate().is_ok());
        let single: Take = serde_json::from_value(json!({"operationId":"s","index":0,
            "kind":"image","caption":"The settings page","start":"npm start","port":4100}))
        .unwrap();
        assert_eq!(
            (single.side, single.page.as_str(), single.steps.len()),
            (None, "/", 0)
        );
        let app = |extra: Value| {
            let mut input = json!({"operationId":"s","index":0,"kind":"image","caption":"c",
                "start":"npm start","port":4100});
            input
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            input
        };
        for bad in [
            json!({"operationId":"s","label":"before","path":"/tmp/a.png"}),
            // The agent no longer takes the PNG itself.
            app(json!({"path":"/tmp/a.png"})),
            app(json!({"kind":"video"})),
            app(json!({"side":"during"})),
            app(json!({"index":-1})),
            json!({"operationId":"s","index":0,"kind":"image","start":"npm start","port":4100}),
            json!({"operationId":"s","index":0,"kind":"image","caption":"c","port":4100}),
            json!({"operationId":"s","index":0,"kind":"image","caption":"c","start":"npm start"}),
            json!({"index":0,"kind":"image","caption":"c","start":"npm start","port":4100}),
        ] {
            assert!(
                serde_json::from_value::<Take>(bad.clone()).is_err(),
                "{bad}"
            );
        }
        for bad in [
            app(json!({"port":80})),
            app(json!({"start":"npm start\nrm -rf /"})),
            app(json!({"page":"settings"})),
            app(json!({"page":"/a b"})),
            app(json!({"steps":[[]]})),
            app(json!({"steps":vec![vec!["wait","1"]; MAX_STEPS + 1]})),
            app(json!({"selector":" "})),
        ] {
            let input: Take = serde_json::from_value(bad.clone()).unwrap();
            assert!(input.validate().is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn only_a_png_of_at_most_one_mebibyte_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let mut largest = PNG.to_vec();
        largest.resize(MAX_BYTES as usize, 7);
        assert_eq!(png(&file("ok.png", &largest)).await.unwrap(), largest);
        largest.push(7);
        assert!(png(&file("big.png", &largest)).await.is_err());
        assert!(png(&file("a.gif", b"GIF89a")).await.is_err());
        assert!(png(&dir.path().join("missing.png")).await.is_err());
    }

    /// Runs git in `dir` with a fixed identity, panicking on failure.
    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A commit of `file` in `dir`; returns its id.
    fn commit(dir: &Path, file: &str) -> String {
        std::fs::write(dir.join(file), file).unwrap();
        run_git(dir, &["add", "-A"]);
        run_git(dir, &["commit", "-qm", file]);
        run_git(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn the_base_of_an_app_without_a_remote_is_where_the_work_left_main() {
        // /sandbox/app has no remote, so `origin/<default branch>` never resolved there and
        // those projects got no Before image.
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir(&app).unwrap();
        run_git(&app, &["init", "-q", "-b", "main"]);
        let base = commit(&app, "a");
        run_git(&app, &["switch", "-qc", "system/abcd1234-change"]);
        commit(&app, "b");
        let checkout = dir.path().join("base");
        let found = check_out_base(&app, &checkout).unwrap();
        assert_eq!(
            (found["commit"].as_str(), found["from"].as_str()),
            (Some(base.as_str()), Some("main"))
        );
        assert_eq!(run_git(&checkout, &["rev-parse", "HEAD"]), base);
        // A second base over the first is refused rather than mixed into it.
        assert!(check_out_base(&app, &checkout).is_err());
        // A base whose directory was cleared without `worktree remove` is checked out again.
        std::fs::remove_dir_all(&checkout).unwrap();
        assert!(check_out_base(&app, &checkout).is_ok());
        // Work committed straight on main has no Before.
        run_git(&app, &["switch", "-q", "main"]);
        commit(&app, "c");
        let error = fork_point(&app).unwrap_err().to_string();
        assert!(error.contains("no commits beyond main"), "{error}");
    }

    #[test]
    fn the_base_of_a_clone_is_its_merge_base_with_the_remote_default_branch() {
        let dir = tempfile::tempdir().unwrap();
        let (seed, remote, clone) = (
            dir.path().join("seed"),
            dir.path().join("remote.git"),
            dir.path().join("clone"),
        );
        std::fs::create_dir(&seed).unwrap();
        run_git(&seed, &["init", "-q", "-b", "trunk"]);
        let base = commit(&seed, "a");
        run_git(
            dir.path(),
            &[
                "clone",
                "-q",
                "--bare",
                seed.to_str().unwrap(),
                remote.to_str().unwrap(),
            ],
        );
        run_git(
            dir.path(),
            &[
                "clone",
                "-q",
                remote.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        run_git(&clone, &["switch", "-qc", "system/abcd1234-change"]);
        commit(&clone, "b");
        // The default branch moves on after the work branched; the base stays put.
        run_git(
            &seed,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        commit(&seed, "c");
        run_git(&seed, &["push", "-q", "origin", "trunk"]);
        run_git(&clone, &["fetch", "-q"]);
        // A local branch named like the app's default is not the base of a clone.
        run_git(&clone, &["branch", "main", "HEAD"]);
        assert_eq!(
            fork_point(&clone).unwrap(),
            ("origin/trunk".to_owned(), base)
        );
    }

    #[test]
    fn a_clone_without_origin_head_is_reported_not_reset_to_the_remote_default() {
        // `git remote set-head origin --auto` points origin/HEAD at the remote's default
        // branch, undoing the base branch the thread entry set and moving the Before off it.
        let dir = tempfile::tempdir().unwrap();
        let (seed, clone) = (dir.path().join("seed"), dir.path().join("clone"));
        std::fs::create_dir(&seed).unwrap();
        run_git(&seed, &["init", "-q", "-b", "main"]);
        commit(&seed, "a");
        run_git(
            dir.path(),
            &[
                "clone",
                "-q",
                seed.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        run_git(&clone, &["remote", "set-head", "origin", "--delete"]);
        commit(&clone, "b");
        let error = format!("{:#}", fork_point(&clone).unwrap_err());
        assert!(!error.contains("--auto"), "{error}");
        assert!(error.contains("report"), "{error}");
    }

    #[test]
    fn a_redirect_away_from_the_page_is_refused() {
        let page = "http://127.0.0.1:4100/settings";
        assert!(on_page(page, page, true).is_ok());
        assert!(on_page(page, "http://127.0.0.1:4100/settings?tab=a", true).is_ok());
        assert!(on_page(page, "http://127.0.0.1:4100/login", true).is_err());
        assert!(on_page(page, "http://127.0.0.1:4100/login", false).is_ok());
        // A static server's trailing-slash redirect stays on the page.
        assert!(on_page(page, "http://127.0.0.1:4100/settings/", true).is_ok());
        assert!(on_page(page, "http://127.0.0.1:4200/settings", false).is_err());
        assert!(on_page(page, "", true).is_err());
    }

    /// A free loopback port.
    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    /// A start command that serves `site` on `port` only after `delay`, and first leaves
    /// `sleep 300` running in the background with its pid in `site/background.pid`, the
    /// way an npm wrapper leaves its server. The server is the fixture's [`APP`].
    fn serve(site: &Path, port: u16, delay: &str) -> String {
        format!(
            "cd {} && touch started && (sleep 300 & echo $! > background.pid) && sleep {delay} \
             && exec python3 app.py {port}",
            site.display()
        )
    }

    /// Serves the fixture's files, redirects `/settings` to `/login` the way an app sends a
    /// signed-out visitor to sign in, and answers `/` with 404 while a `no-root` file exists.
    const APP: &str = r#"import http.server, os, sys
class App(http.server.SimpleHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/' and os.path.exists('no-root'):
            self.send_error(404)
        elif self.path == '/settings':
            self.send_response(302)
            self.send_header('Location', '/login')
            self.end_headers()
        else:
            super().do_GET()
http.server.ThreadingHTTPServer(('127.0.0.1', int(sys.argv[1])), App).serve_forever()
"#;

    /// A stand-in for agent-browser that records its commands in `calls`. `open` follows
    /// redirects like a browser and fails unless the page it ends on answers, `wait` takes
    /// 30 s while a `slow` file exists, `wait 500`
    /// moves to the URL in a `later` file when there is one (a redirect the page's script
    /// makes after the load), `eval` returns the JSON in `assets`, and `screenshot` writes a
    /// PNG signature to its last argument.
    fn fake_browser(dir: &Path, failed_assets: &[String]) -> Browser {
        let script = dir.join("agent-browser");
        std::fs::write(
            &script,
            r#"#!/bin/sh
dir=$(dirname "$0")
shift 3
echo "$*" >> "$dir/calls"
case "$1" in
  open)
    if url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$2"); then echo "$url" > "$dir/url"; echo '{"success":true,"data":{}}'
    else echo '{"success":false,"data":null,"error":"net::ERR_CONNECTION_REFUSED"}'; exit 1; fi;;
  get) printf '{"success":true,"data":{"url":"%s"}}\n' "$(cat "$dir/url")";;
  errors) echo '{"success":true,"data":{"errors":[]}}';;
  eval) printf '{"success":true,"data":{"result":%s}}\n' "$(cat "$dir/assets")";;
  wait) if [ -f "$dir/slow" ]; then sleep 30; fi; if [ "$2" = 500 ] && [ -f "$dir/later" ]; then cp "$dir/later" "$dir/url"; fi; echo '{"success":true,"data":{}}';;
  screenshot) for out; do :; done; printf '\211PNG\r\n\032\n' > "$out"; echo '{"success":true,"data":{}}';;
  *) echo '{"success":true,"data":{}}';;
esac
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let assets = serde_json::to_string(&serde_json::to_string(failed_assets).unwrap()).unwrap();
        std::fs::write(dir.join("assets"), assets).unwrap();
        Browser(Box::new(move || tokio::process::Command::new(&script)))
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Whether nothing accepts connections on `port` and the start command's background
    /// process has exited, waiting up to 5 s for the system to reap it.
    async fn nothing_left(port: u16, site: &Path) -> bool {
        let background: libc::pid_t = std::fs::read_to_string(site.join("background.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..50 {
            // SAFETY: signal 0 only checks that the process exists.
            let alive = unsafe { libc::kill(background, 0) } == 0;
            let listening = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok();
            if !alive && !listening {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        site: PathBuf,
        shots: PathBuf,
        browser_dir: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let (site, shots, browser_dir) = (
            dir.path().join("site"),
            dir.path().join("shots"),
            dir.path().join("browser"),
        );
        for path in [&site, &browser_dir] {
            std::fs::create_dir(path).unwrap();
        }
        std::fs::write(site.join("index.html"), "<h1>Settings</h1>").unwrap();
        std::fs::write(site.join("login"), "<h1>Sign in</h1>").unwrap();
        std::fs::write(site.join("app.py"), APP).unwrap();
        Fixture {
            _dir: dir,
            site,
            shots,
            browser_dir,
        }
    }

    #[tokio::test]
    async fn capture_waits_for_the_app_and_stops_its_whole_process_group() {
        let fixture = fixture();
        let port = free_port();
        let browser = fake_browser(&fixture.browser_dir, &[]);
        let input = take(port, &serve(&fixture.site, port, "1"), "/index.html");
        let image = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &input,
            SHOOT_WITHIN,
        )
        .await
        .unwrap();
        assert!(image.starts_with(PNG));
        let calls = calls(&fixture.browser_dir);
        let position = |command: &str| {
            calls
                .iter()
                .position(|call| call.starts_with(command))
                .unwrap_or_else(|| panic!("{command} in {calls:?}"))
        };
        // The fake's `open` fails on a page that does not answer yet, so the capture opened
        // only after the app came up; the shot comes after the load wait and the load check.
        assert!(position("open") < position("wait --load load"));
        assert!(position("wait --load load") < position("eval"));
        assert!(position("eval") < position("screenshot"));
        assert_eq!(calls.last().map(String::as_str), Some("close"));
        assert!(
            nothing_left(port, &fixture.site).await,
            "the server and the process it left in the background are gone"
        );
    }

    #[tokio::test]
    async fn a_page_that_does_not_finish_is_refused_at_the_limit_and_the_app_still_stops() {
        // Each browser command has 90 s, so a page with many slow steps could hold the turn
        // for half an hour; the capture as a whole has one limit.
        let fixture = fixture();
        let port = free_port();
        let browser = fake_browser(&fixture.browser_dir, &[]);
        std::fs::write(fixture.browser_dir.join("slow"), "").unwrap();
        let input = take(port, &serve(&fixture.site, port, "0"), "/index.html");
        let started = std::time::Instant::now();
        let error = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &input,
            Duration::from_secs(1),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("did not finish within 1s"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(20), "{error}");
        std::fs::remove_file(fixture.browser_dir.join("slow")).unwrap();
        assert!(nothing_left(port, &fixture.site).await);
    }

    #[test]
    fn three_refused_captures_in_a_row_stop_the_walkthrough_until_one_is_taken_or_time_passes() {
        let start = std::time::Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let two = Streak::default().after(false, at(0)).after(false, at(60));
        two.admit(at(61)).unwrap();
        // A capture that was taken ends the streak.
        two.after(true, at(90))
            .after(false, at(100))
            .admit(at(101))
            .unwrap();
        let three = two.after(false, at(120));
        let refusal = three.admit(at(121)).unwrap_err().to_string();
        assert!(refusal.contains("3 captures in a row"), "{refusal}");
        assert!(
            refusal.contains("does not hold up team_complete"),
            "{refusal}"
        );
        // A later request for a walkthrough is not refused for an old streak.
        let later = 120 + REFUSALS_FORGOTTEN.as_secs();
        three.admit(at(later)).unwrap();
        assert_eq!(three.after(false, at(later)).refused, 1);
    }

    #[tokio::test]
    async fn a_page_whose_own_assets_failed_is_refused_and_the_app_still_stops() {
        let fixture = fixture();
        let port = free_port();
        let missing = format!("http://127.0.0.1:{port}/app.css");
        let browser = fake_browser(&fixture.browser_dir, std::slice::from_ref(&missing));
        let input = take(port, &serve(&fixture.site, port, "0"), "/");
        let error = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &input,
            SHOOT_WITHIN,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(&missing) && error.contains("No image was sent"),
            "{error}"
        );
        assert!(
            !calls(&fixture.browser_dir)
                .iter()
                .any(|call| call.starts_with("screenshot")),
            "no shot of a page without its assets"
        );
        assert!(nothing_left(port, &fixture.site).await);
    }

    #[tokio::test]
    async fn a_port_something_already_listens_on_is_refused_before_anything_starts() {
        // An orphaned server from an earlier capture held the port, and the After image
        // showed it instead of the new app.
        let fixture = fixture();
        let orphan = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = orphan.local_addr().unwrap().port();
        let browser = fake_browser(&fixture.browser_dir, &[]);
        let input = take(port, &serve(&fixture.site, port, "0"), "/");
        let error = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &input,
            SHOOT_WITHIN,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("already listens"), "{error}");
        assert!(!fixture.site.join("started").exists());
        assert!(calls(&fixture.browser_dir).is_empty());
    }

    #[tokio::test]
    async fn a_start_command_that_ends_before_the_app_answers_is_refused_at_once() {
        let fixture = fixture();
        let port = free_port();
        let browser = fake_browser(&fixture.browser_dir, &[]);
        let input = take(port, "echo backgrounded; exit 3", "/");
        let started = std::time::Instant::now();
        let error = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &input,
            SHOOT_WITHIN,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("serve in the foreground instead"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let log = std::fs::read_to_string(fixture.shots.join(format!("{port}.log"))).unwrap();
        assert_eq!(log, "backgrounded\n");
    }

    #[tokio::test]
    async fn a_redirect_to_sign_in_is_refused_even_when_steps_follow() {
        // The exact-page check ran only without steps, and captures almost always send
        // steps, so a signed-out app's sign-in page became the Before or After image.
        let fixture = fixture();
        let port = free_port();
        let browser = fake_browser(&fixture.browser_dir, &[]);
        let mut input = take(port, &serve(&fixture.site, port, "0"), "/settings");
        input.steps = vec![vec![
            "set".into(),
            "viewport".into(),
            "390".into(),
            "844".into(),
        ]];
        let error = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &input,
            SHOOT_WITHIN,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("/login") && error.contains("redirected"),
            "{error}"
        );
        let calls = calls(&fixture.browser_dir);
        assert!(
            !calls
                .iter()
                .any(|call| call.starts_with("set viewport 390") || call.starts_with("screenshot")),
            "refused before the steps ran: {calls:?}"
        );
        assert!(nothing_left(port, &fixture.site).await);
    }

    #[tokio::test]
    async fn a_redirect_the_page_makes_after_the_load_is_refused_before_the_steps() {
        // A session check in the page's script (`router.push('/login')`) redirects after
        // `load`, so the pre-step check passed and the steps ran on the sign-in page.
        let fixture = fixture();
        let port = free_port();
        let browser = fake_browser(&fixture.browser_dir, &[]);
        std::fs::write(
            fixture.browser_dir.join("later"),
            format!("http://127.0.0.1:{port}/login"),
        )
        .unwrap();
        let mut input = take(port, &serve(&fixture.site, port, "0"), "/index.html");
        input.steps = vec![vec![
            "set".into(),
            "viewport".into(),
            "390".into(),
            "844".into(),
        ]];
        let error = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &input,
            SHOOT_WITHIN,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("/login") && error.contains("redirected"),
            "{error}"
        );
        let calls = calls(&fixture.browser_dir);
        assert!(
            !calls
                .iter()
                .any(|call| call.starts_with("set viewport 390") || call.starts_with("screenshot")),
            "refused before the steps ran: {calls:?}"
        );
        assert!(nothing_left(port, &fixture.site).await);
    }

    #[tokio::test]
    async fn an_app_whose_root_fails_is_ready_once_the_captured_page_answers() {
        // Readiness probed `/`, so an app that answers only its own pages was waited on for
        // the whole readiness limit and then refused.
        let fixture = fixture();
        std::fs::write(fixture.site.join("no-root"), "").unwrap();
        let port = free_port();
        let browser = fake_browser(&fixture.browser_dir, &[]);
        let input = take(port, &serve(&fixture.site, port, "0"), "/index.html");
        let image = tokio::time::timeout(
            Duration::from_secs(30),
            capture(
                &browser,
                &fixture.site,
                &fixture.shots,
                &input,
                SHOOT_WITHIN,
            ),
        )
        .await
        .expect("readiness takes the captured page's answer, not only /")
        .unwrap();
        assert!(image.starts_with(PNG));
        assert!(nothing_left(port, &fixture.site).await);
    }

    #[tokio::test]
    async fn a_page_that_answers_an_error_is_refused_without_the_readiness_wait() {
        // The app is up; the page itself fails. That is the load check's refusal to make,
        // not a start that never answered.
        let fixture = fixture();
        let port = free_port();
        let browser = fake_browser(&fixture.browser_dir, &[]);
        let input = take(port, &serve(&fixture.site, port, "0"), "/missing.html");
        let error = tokio::time::timeout(
            Duration::from_secs(30),
            capture(
                &browser,
                &fixture.site,
                &fixture.shots,
                &input,
                SHOOT_WITHIN,
            ),
        )
        .await
        .expect("an app whose / answers is ready")
        .unwrap_err()
        .to_string();
        assert!(!error.contains("Nothing answered"), "{error}");
        assert!(
            calls(&fixture.browser_dir)
                .iter()
                .any(|call| call.starts_with("open")),
            "the browser opened the page"
        );
        assert!(nothing_left(port, &fixture.site).await);
    }

    #[tokio::test]
    async fn the_failed_assets_refusal_names_the_log_of_this_capture() {
        let fixture = fixture();
        let port = free_port();
        let missing = format!("http://127.0.0.1:{port}/app.css");
        let browser = fake_browser(&fixture.browser_dir, std::slice::from_ref(&missing));
        let input = take(port, &serve(&fixture.site, port, "0"), "/");
        let error = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &input,
            SHOOT_WITHIN,
        )
        .await
        .unwrap_err()
        .to_string();
        let log = fixture.shots.join(format!("{port}.log"));
        assert!(error.contains(&log.display().to_string()), "{error}");
        assert!(nothing_left(port, &fixture.site).await);
    }

    /// Drives the real agent-browser (on PATH) and Chrome: a missing same-origin stylesheet
    /// is refused, and the same page with its stylesheet is captured. Needs a browser, so run
    /// it explicitly: `cargo test --lib screenshot::tests::the_real_browser -- --ignored`.
    #[tokio::test]
    #[ignore = "needs agent-browser and Chrome"]
    async fn the_real_browser_refuses_a_page_whose_stylesheet_did_not_load() {
        let fixture = fixture();
        std::fs::write(
            fixture.site.join("broken.html"),
            r#"<link rel="stylesheet" href="/missing.css"><h1>Settings</h1>"#,
        )
        .unwrap();
        std::fs::write(
            fixture.site.join("styled.html"),
            // A script only its host serves fails here; the page itself is whole.
            r#"<link rel="stylesheet" href="/app.css"><script src="/_vercel/insights/script.js"></script><h1>Settings</h1>"#,
        )
        .unwrap();
        std::fs::write(fixture.site.join("app.css"), "h1{color:green}").unwrap();
        let browser = Browser(Box::new(|| tokio::process::Command::new("agent-browser")));
        let port = free_port();
        let error = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &take(port, &serve(&fixture.site, port, "0"), "/broken.html"),
            SHOOT_WITHIN,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("/missing.css"), "{error}");
        assert!(nothing_left(port, &fixture.site).await);
        let port = free_port();
        let mut styled = take(port, &serve(&fixture.site, port, "0"), "/styled.html");
        styled.selector = Some("h1".into());
        let image = capture(
            &browser,
            &fixture.site,
            &fixture.shots,
            &styled,
            SHOOT_WITHIN,
        )
        .await
        .unwrap();
        assert!(image.starts_with(PNG));
        assert!(nothing_left(port, &fixture.site).await);
    }
}
