//! A branch tip that moves while a pass requests a repository's preparations.
//!
//! A pass reads the tip once and then asks Releases for each workspace, about every
//! two seconds. A merge meanwhile makes Releases refuse every later request: the
//! source is no longer the selected tip. That is expected, so the pass continues at
//! the new tip instead of recording failures that the next pass heals.
use crate::{error::AppResult, managed_releases::client::NotTaken};

/// How many tips one repository's pass follows before the next pass takes over.
const FOLLOWED_TIPS: usize = 3;

/// Whether Releases refused `error` because the branch moved on from `commit`.
/// A Releases that names no reason is checked by reading the tip again (`now`).
pub(super) async fn moved(
    error: &NotTaken,
    commit: &str,
    now: impl Future<Output = AppResult<Option<String>>>,
) -> bool {
    match error.tip_moved() {
        Some(moved) => moved,
        None => matches!(now.await, Ok(Some(now)) if now != commit),
    }
}

/// The tip one repository's pass works at.
#[derive(Debug)]
pub(super) struct Followed {
    commit: String,
    followed: usize,
}

impl Followed {
    pub(super) fn start(tip: Option<String>) -> Option<Self> {
        tip.map(|commit| Self {
            commit,
            followed: 0,
        })
    }

    pub(super) fn commit(&self) -> &str {
        &self.commit
    }

    /// The branch moved during the pass; `next` is the tip read again. Returns
    /// whether the pass continues at it, or leaves the rest to the next pass.
    pub(super) fn moved(&mut self, next: Option<String>) -> bool {
        let Some(next) = next else {
            return false;
        };
        if next == self.commit {
            // Releases already sees a tip that Studio does not see yet.
            tracing::info!(commit = %self.commit, "branch moved before Studio could read it; the next dependency preparation pass continues");
            return false;
        }
        self.followed += 1;
        if self.followed >= FOLLOWED_TIPS {
            tracing::info!(commit = %next, "branch kept moving during dependency preparation; the next pass continues");
            return false;
        }
        tracing::info!(from = %self.commit, to = %next, "branch moved during dependency preparation; continuing at the new tip");
        self.commit = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
        let captured = Captured::default();
        let writer = captured.clone();
        crate::logging::keep_log_lines_for_captures();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .finish();
        (captured, tracing::subscriber::set_default(subscriber))
    }

    fn refused(reason: Option<&str>) -> NotTaken {
        NotTaken {
            status: Some(502),
            reason: reason.map(str::to_owned),
        }
    }

    const MOVED: &str = "preparation source is no longer the selected branch tip";

    /// One repository's pass as `reconcile` runs it: each refusal is a moved tip, or a
    /// warning and a workspace left for later.
    async fn pass(
        tips: &Mutex<String>,
        refusal: impl Fn(&str) -> Option<NotTaken>,
        requested: &Mutex<Vec<String>>,
    ) -> AppResult<Option<String>> {
        let read = async || Ok(Some(tips.lock().unwrap().clone()));
        let Some(mut at) = Followed::start(read().await?) else {
            return Ok(None);
        };
        'tip: loop {
            let commit = at.commit().to_owned();
            for workspace in ["a", "b", "c"] {
                if let Some(error) = refusal(&commit) {
                    if moved(&error, &commit, read()).await {
                        if at.moved(read().await?) {
                            continue 'tip;
                        }
                        return Ok(None);
                    }
                    tracing::warn!(%error, "workspace dependency preparation could not be requested");
                    continue;
                }
                requested
                    .lock()
                    .unwrap()
                    .push(format!("{workspace}@{commit}"));
            }
            return Ok(Some(commit));
        }
    }

    #[tokio::test]
    async fn a_moved_tip_finishes_at_the_new_tip_without_warnings() {
        // An older Releases names no reason: the tip is read again.
        for reason in [Some(MOVED), None] {
            let (log, _guard) = capture();
            let tips = Mutex::new("old".to_owned());
            let requested = Mutex::new(Vec::new());
            // A merge lands after the pass read the tip and before its second request.
            let refusal = |commit: &str| {
                let moved = requested.lock().unwrap().len() == 1;
                if moved {
                    *tips.lock().unwrap() = "new".into();
                }
                (commit == "old" && moved).then(|| refused(reason))
            };
            let finished = pass(&tips, refusal, &requested).await.unwrap();
            assert_eq!(finished.as_deref(), Some("new"));
            assert_eq!(
                *requested.lock().unwrap(),
                ["a@old", "a@new", "b@new", "c@new"]
            );
            let log = log.text();
            assert!(!log.contains("WARN"), "{log}");
            assert!(log.contains("continuing at the new tip"), "{log}");
        }
    }

    #[tokio::test]
    async fn an_unreachable_source_still_warns() {
        // An older Releases names no reason, and the tip did not move.
        for reason in [
            Some("source credential broker denied this source (HTTP 404 from /scope)"),
            None,
        ] {
            let (log, _guard) = capture();
            let tips = Mutex::new("tip".to_owned());
            let requested = Mutex::new(Vec::new());
            let finished = pass(&tips, |_| Some(refused(reason)), &requested)
                .await
                .unwrap();
            assert_eq!(finished.as_deref(), Some("tip"));
            assert!(requested.lock().unwrap().is_empty());
            let log = log.text();
            assert_eq!(log.matches("WARN").count(), 3, "{log}");
        }
    }

    #[tokio::test]
    async fn a_branch_that_keeps_moving_is_left_to_the_next_pass() {
        let tips = Mutex::new("0".to_owned());
        let requested = Mutex::new(Vec::new());
        let refusal = |_: &str| {
            let mut tip = tips.lock().unwrap();
            *tip = (tip.parse::<u32>().unwrap() + 1).to_string();
            Some(refused(Some(MOVED)))
        };
        assert_eq!(pass(&tips, refusal, &requested).await.unwrap(), None);
        assert!(requested.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_tip_studio_cannot_see_yet_is_left_to_the_next_pass() {
        let tips = Mutex::new("old".to_owned());
        let requested = Mutex::new(Vec::new());
        let finished = pass(&tips, |_| Some(refused(Some(MOVED))), &requested)
            .await
            .unwrap();
        assert_eq!(finished, None);
    }
}
