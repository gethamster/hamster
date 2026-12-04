//! `system-agent coding-wind-down <generation>`: the lifecycle owner's ask that a thread
//! sandbox's agent turn end before a stop.
//!
//! When Studio asks a thread environment to stop, the owner runs this inside the sandbox
//! once. It ends every coding session of that generation still running, as a cancel does
//! (SIGTERM, then SIGKILL), so the delivery agent's turn, which waits on the session, sees it
//! end, saves the code and finishes. The owner runs it without the generation's binding, so
//! the generation comes from its argument. Studio cuts off a turn that still runs after the
//! stop's grace period (`team_work::stop_grace`), whatever this did.
use super::{Supervisor, sandbox_dirs};

impl Supervisor {
    /// The supervisor of generation `generation`'s sessions in this sandbox.
    fn of_generation(generation: u64) -> Self {
        let (root, app) = sandbox_dirs();
        Self {
            root,
            app,
            generation,
            scope: None,
            model: None,
        }
    }

    /// Ends every session of this generation still running; returns how many it asked to end.
    pub(crate) async fn wind_down(&self) -> anyhow::Result<usize> {
        let running = self.running_attempts()?;
        for attempt in &running {
            self.cancel(&format!("stop-wind-down.{attempt}"), attempt)
                .await?;
        }
        Ok(running.len())
    }
}

/// The command's entry: prints how many sessions it ended. Exit 2 for a bad argument, 1 when
/// a session could not be ended.
pub fn main(arguments: &[String]) -> i32 {
    let Some(generation) = arguments.first().and_then(|g| g.parse::<u64>().ok()) else {
        eprintln!("usage: system-agent coding-wind-down <generation>");
        return 2;
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("coding wind-down: {error}");
            return 1;
        }
    };
    match runtime.block_on(Supervisor::of_generation(generation).wind_down()) {
        Ok(ended) => {
            println!("{ended}");
            0
        }
        Err(error) => {
            eprintln!("coding wind-down: {error:#}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attempt, Harness, Supervisor, Turn};

    /// A coding process that never finishes on its own, detached so the system reaps it.
    fn never_finishing() -> u32 {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 600 >/dev/null 2>&1 & echo $!"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    #[tokio::test]
    async fn a_session_that_never_finishes_is_ended_and_an_earlier_generation_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let root = dir.path().join("coding");
        let s = Supervisor::at(&root, &app, 4);
        let pid = never_finishing();
        for (id, generation) in [("att-hung", 4), ("att-older", 3)] {
            s.write(
                &s.attempt_dir(id).join("attempt.json"),
                &Attempt {
                    attempt_id: id.into(),
                    harness: Harness::Claude,
                    native_session_id: None,
                    turns: 1,
                },
            )
            .unwrap();
            s.write(
                &s.turn_path(id, 1),
                &Turn {
                    pid: Some(pid),
                    generation,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        assert!(s.any_running().unwrap());

        assert_eq!(s.wind_down().await.unwrap(), 1, "only this generation's");
        assert!(!alive(pid), "the session's process is ended");
        assert!(!s.any_running().unwrap());
        let turn: Turn = s.read(&s.turn_path("att-hung", 1)).unwrap().unwrap();
        assert_eq!(turn.cancel_outcome.as_deref(), Some("terminated"));
        let older: Turn = s.read(&s.turn_path("att-older", 1)).unwrap().unwrap();
        assert!(older.cancel_outcome.is_none());

        assert_eq!(s.wind_down().await.unwrap(), 0, "asking again is harmless");
    }
}
