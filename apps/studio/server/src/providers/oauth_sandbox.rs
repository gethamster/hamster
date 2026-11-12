//! A short-lived OpenShell sandbox for one member's subscription sign-in.
//!
//! On a hosted installation Studio does not run the ~300 MB `claude` or the `codex`
//! client in its own small container. It places a `ps-<12 hex>` sandbox from the
//! operator-pinned `provider-sign-in` template (the thread image, which ships both
//! pinned clients), runs the client there over an interactive exec, and deletes the
//! sandbox on every exit. A row in `oauth_signin_sandboxes` exists from before the
//! sandbox is created until it is deleted, so a Studio that stops mid-sign-in, or a
//! delete that fails, is retried by [`run`]: sandbox access lists nothing for Studio.
use crate::error::{AppError, AppResult};
use crate::sandbox_access::{SandboxAccess, SignInCommand, SignInExec, SignInOutput, SignInPhase};
use futures::StreamExt;
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The sign-in window. Sandbox access caps an interactive exec at its opening
/// token's 300 seconds without renewal, so a sign-in in a sandbox ends before that.
pub(super) const LIFETIME: Duration = Duration::from_secs(270);
/// Create, readiness and the client's first screen.
pub(super) const START_TIMEOUT: Duration = Duration::from_secs(90);
/// How long sandbox access may run a sign-in sandbox for its attempt. Studio
/// authorizes new work in it only this long after its record was written.
pub(crate) const LIVE_SECONDS: i64 = 300;
/// A record older than this has outlived its attempt: its sandbox is deleted.
const ABANDONED_SECONDS: i64 = 330;
/// Readiness is polled after this long, doubling up to [`READY_POLL_MAX`]; every
/// poll is one sandbox access call.
const READY_POLL: Duration = Duration::from_secs(1);
const READY_POLL_MAX: Duration = Duration::from_secs(5);
/// The largest output a one-shot exec (a version or a saved sign-in) may print.
const MAX_CAPTURE: usize = 65_536;
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Where Studio reads the `provider-sign-in` template's policy: the same file sandbox
/// access pins in `studio_placements`. Unset, Studio signs in in process.
const POLICY_SETTING: &str = "STUDIO_PROVIDER_SIGNIN_POLICY_FILE";

/// The template's canonical policy, read once; `None` when sign-in sandboxes are off.
fn policy() -> Option<&'static [u8]> {
    static POLICY: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    POLICY
        .get_or_init(|| {
            let path = studio_core::env::var(POLICY_SETTING).ok()?;
            match system_sandbox_placement_policy::SandboxPolicy::load(std::path::Path::new(
                &path,
            )) {
                Ok(policy) => Some(policy.canonical()),
                Err(error) => {
                    tracing::error!(%error, setting = POLICY_SETTING, "The provider sign-in policy is unreadable; sign-in runs in Studio");
                    None
                }
            }
        })
        .as_deref()
}

/// Whether this installation runs sign-in clients in sandboxes.
pub(super) fn configured() -> bool {
    policy().is_some() && SandboxAccess::from_env().is_some()
}

/// `ps-` and the attempt's first 12 hex digits.
fn sandbox_name(attempt: Uuid) -> String {
    format!("ps-{}", &attempt.simple().to_string()[..12])
}

fn unavailable(message: &str) -> AppError {
    AppError::Unavailable(message.to_owned())
}

fn access() -> AppResult<SandboxAccess> {
    SandboxAccess::from_env()
        .ok_or_else(|| AppError::NotConfigured("Sandbox access is not configured.".into()))
}

/// The member a sign-in sandbox serves.
#[derive(Clone, Copy)]
pub(super) struct Member {
    pub actor: Uuid,
    pub organization: Uuid,
}

/// A ready sign-in sandbox. Dropping it deletes the sandbox in the background;
/// [`Placed::close`] deletes it and waits.
pub(super) struct Placed {
    pool: sqlx::PgPool,
    access: SandboxAccess,
    attempt: Uuid,
    name: String,
    id: String,
    member: Member,
    open: bool,
}

impl Placed {
    /// Records, creates and waits for the sandbox of `attempt`. On failure the
    /// sandbox is deleted again.
    pub(super) async fn open(
        pool: &sqlx::PgPool,
        attempt: Uuid,
        member: Member,
    ) -> AppResult<Self> {
        let policy = policy()
            .ok_or_else(|| AppError::NotConfigured("Provider sign-in is not configured.".into()))?
            .to_vec();
        let access = access()?;
        let name = sandbox_name(attempt);
        sqlx::query("INSERT INTO oauth_signin_sandboxes(attempt_id,name,org_id,actor_id) VALUES($1,$2,$3,$4)")
            .bind(attempt).bind(&name).bind(member.organization).bind(member.actor)
            .execute(pool).await?;
        let mut placed = Self {
            pool: pool.clone(),
            access,
            attempt,
            name,
            id: String::new(),
            member,
            open: true,
        };
        // The sandbox only waits for the exec; the main process ends with the window.
        let command = vec![
            "/bin/sleep".to_owned(),
            (LIFETIME + START_TIMEOUT).as_secs().to_string(),
        ];
        placed.id = placed
            .access
            .create_sign_in_sandbox(
                &placed.name,
                policy,
                command,
                attempt,
                member.actor,
                member.organization,
            )
            .await
            .map_err(|error| {
                tracing::warn!(%error, sandbox = %placed.name, "Could not create the provider sign-in sandbox");
                unavailable("The sign-in client did not start. Try again.")
            })?;
        sqlx::query("UPDATE oauth_signin_sandboxes SET sandbox_id=$2 WHERE attempt_id=$1")
            .bind(attempt)
            .bind(&placed.id)
            .execute(pool)
            .await?;
        placed.wait_ready().await?;
        Ok(placed)
    }

    async fn wait_ready(&self) -> AppResult<()> {
        let deadline = Instant::now() + START_TIMEOUT;
        let mut pause = READY_POLL;
        loop {
            let found = self
                .access
                .sign_in_sandbox(&self.name, self.member.actor, self.member.organization)
                .await;
            match found {
                Ok(Some(sandbox)) if sandbox.id == self.id => match sandbox.phase {
                    SignInPhase::Ready => return Ok(()),
                    SignInPhase::Failed => break,
                    SignInPhase::Other => {}
                },
                Ok(_) => break,
                Err(error) => {
                    tracing::warn!(%error, sandbox = %self.name, "Provider sign-in sandbox readiness check failed");
                }
            }
            if Instant::now() + pause > deadline {
                break;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(READY_POLL_MAX);
        }
        Err(unavailable("The sign-in client did not start. Try again."))
    }

    /// Opens `command` in the sandbox.
    pub(super) async fn exec(&self, command: SignInCommand) -> AppResult<SignInExec> {
        self.access
            .exec_sign_in(
                &self.name,
                &self.id,
                command,
                self.member.actor,
                self.member.organization,
            )
            .await
            .map_err(|error| {
                tracing::warn!(%error, sandbox = %self.name, "Could not run the provider sign-in client");
                unavailable("Could not start the subscription sign-in client.")
            })
    }

    /// Runs `command` to its end and returns its exit code and standard output.
    pub(super) async fn capture(&self, command: SignInCommand) -> AppResult<(i32, Vec<u8>)> {
        let SignInExec { input, mut output } = self.exec(command).await?;
        drop(input);
        let mut stdout = Vec::new();
        while let Some(event) = output.next().await {
            match event.map_err(|_| unavailable("The sign-in client stopped unexpectedly."))? {
                SignInOutput::Stdout(bytes) if stdout.len() + bytes.len() <= MAX_CAPTURE => {
                    stdout.extend_from_slice(&bytes);
                }
                SignInOutput::Stdout(_) => {
                    return Err(unavailable("The sign-in client returned too much output."));
                }
                SignInOutput::Stderr(_) => {}
                SignInOutput::Exit(code) => return Ok((code, stdout)),
            }
        }
        Err(unavailable("The sign-in client stopped unexpectedly."))
    }

    /// Deletes the sandbox and its record, once.
    pub(super) async fn close(&mut self) {
        if std::mem::take(&mut self.open) {
            remove(
                &self.pool,
                &self.access,
                self.attempt,
                &self.name,
                Some(&self.id),
                self.member,
            )
            .await;
        }
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        if !std::mem::take(&mut self.open) {
            return;
        }
        let (pool, access, attempt, name, id, member) = (
            self.pool.clone(),
            self.access.clone(),
            self.attempt,
            std::mem::take(&mut self.name),
            std::mem::take(&mut self.id),
            self.member,
        );
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let id = (!id.is_empty()).then_some(id);
                    remove(&pool, &access, attempt, &name, id.as_deref(), member).await;
                });
            }
            // The periodic sweep deletes it.
            Err(_) => {
                tracing::warn!(sandbox = %name, "Provider sign-in sandbox left for the sweep")
            }
        }
    }
}

/// Deletes one sign-in sandbox, then its record. A failure keeps the record for
/// the next sweep. `id` is looked up when the create's answer never came.
async fn remove(
    pool: &sqlx::PgPool,
    access: &SandboxAccess,
    attempt: Uuid,
    name: &str,
    id: Option<&str>,
    member: Member,
) {
    let id = match id {
        Some(id) if !id.is_empty() => Some(id.to_owned()),
        _ => match access
            .sign_in_sandbox(name, member.actor, member.organization)
            .await
        {
            Ok(found) => found.map(|sandbox| sandbox.id),
            Err(error) => {
                tracing::warn!(%error, sandbox = name, "Could not find the provider sign-in sandbox to delete");
                return;
            }
        },
    };
    // A create whose answer never came can still be placing the sandbox: "not found"
    // clears the record only once the attempt is long over, else the sweep looks again.
    let settled = id.is_some();
    if let Some(id) = id
        && let Err(error) = access
            .delete_sign_in_sandbox(name, &id, member.actor, member.organization)
            .await
    {
        tracing::warn!(%error, sandbox = name, "Could not delete the provider sign-in sandbox; the sweep retries");
        return;
    }
    if let Err(error) = sqlx::query(
        "DELETE FROM oauth_signin_sandboxes WHERE attempt_id=$1
         AND ($2 OR created_at < now() - make_interval(secs => $3))",
    )
    .bind(attempt)
    .bind(settled)
    .bind(ABANDONED_SECONDS as f64)
    .execute(pool)
    .await
    {
        tracing::warn!(%error, sandbox = name, "Could not clear the provider sign-in sandbox record");
    }
}

/// Deletes every sign-in sandbox whose attempt has ended.
async fn sweep(pool: &sqlx::PgPool, access: &SandboxAccess) -> AppResult<()> {
    let rows: Vec<(Uuid, String, Option<String>, Uuid, Uuid)> = sqlx::query_as(
        "SELECT attempt_id,name,sandbox_id,actor_id,org_id FROM oauth_signin_sandboxes
         WHERE created_at < now() - make_interval(secs => $1) ORDER BY created_at LIMIT 100",
    )
    .bind(ABANDONED_SECONDS as f64)
    .fetch_all(pool)
    .await?;
    for (attempt, name, id, actor, organization) in rows {
        let member = Member {
            actor,
            organization,
        };
        remove(pool, access, attempt, &name, id.as_deref(), member).await;
    }
    Ok(())
}

/// At start and then every minute, deletes sign-in sandboxes left by ended attempts.
pub(crate) async fn run(state: crate::AppState) {
    let Some(access) = SandboxAccess::from_env() else {
        return;
    };
    let mut interval = tokio::time::interval(SWEEP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if let Err(error) = sweep(&state.pool, &access).await {
            tracing::warn!(%error, "Provider sign-in sandbox sweep failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_names_are_the_attempts_compact_id() {
        let attempt = Uuid::parse_str("0123abcd-4567-89ef-0123-456789abcdef").expect("uuid");
        assert_eq!(sandbox_name(attempt), "ps-0123abcd4567");
    }
}
