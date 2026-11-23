//! Slots whose checkout is gone. Git has no hook for removing a worktree, so each
//! `cargo dev` start records which checkout owns its slot, and reclaims the other
//! slots whose recorded checkout no longer exists and whose stack is not running.
//! It also stops the containers of other slots that are idle: a stack that was killed
//! instead of stopped leaves its Postgres, RustFS and identity running.
use super::{
    layout::{self, Layout, Slot},
    stack,
};
use anyhow::{Context, Result};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

/// The file in a slot's state directory naming the checkout that last started it.
const CHECKOUT: &str = "checkout";
/// The file naming the process of the slot's latest `cargo dev` start.
const PID: &str = "pid";

/// Records this checkout and process as the owner of the current slot.
pub fn record(layout: &Layout) -> Result<()> {
    let path = layout.path(CHECKOUT);
    fs::write(&path, layout.system.to_string_lossy().as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    let path = layout.path(PID);
    fs::write(&path, std::process::id().to_string())
        .with_context(|| format!("writing {}", path.display()))
}

/// Whether the slot's latest `cargo dev` process is alive: it may still be building,
/// before its Studio or gateway listens. A reused PID only keeps a slot's containers up.
fn starting(state: &Path) -> bool {
    fs::read_to_string(state.join(PID))
        .ok()
        .and_then(|pid| pid.trim().parse::<libc::pid_t>().ok())
        // SAFETY: signal 0 only checks that the process exists.
        .is_some_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
}

/// Resets and removes every other slot whose checkout is gone. Never fails: a slot
/// that cannot be reclaimed is reported and left alone.
pub fn sweep(current: Slot) {
    // A custom state directory is not part of the slot layout below.
    if env::var_os("SUPABUILD_DEV_HOME").is_some() {
        return;
    }
    let home = match layout::home() {
        Ok(home) => home,
        Err(error) => {
            eprintln!("[dev] warning: not checking for abandoned slots: {error:#}");
            return;
        }
    };
    for orphan in find(&home, current, stack::running) {
        match reclaim(&orphan) {
            Ok(()) => eprintln!(
                "Removed slot {}: its checkout {} no longer exists.",
                orphan.slot.number(),
                orphan.checkout.display()
            ),
            Err(error) => eprintln!(
                "[dev] warning: could not remove slot {} (checkout {} no longer exists): {error:#}",
                orphan.slot.number(),
                orphan.checkout.display()
            ),
        }
    }
    // Also slots with no state left: a removed state directory can leave containers.
    for slot in Slot::all().filter(|slot| *slot != current) {
        let state = slot.default_state(&home);
        if !stack::running(slot) && !starting(&state) {
            stack::stop_containers(slot);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Orphan {
    slot: Slot,
    state: PathBuf,
    checkout: PathBuf,
}

/// Other slots with a recorded checkout that is certainly missing, and no running stack.
fn find(home: &Path, current: Slot, running: impl Fn(Slot) -> bool) -> Vec<Orphan> {
    Slot::all()
        .filter(|slot| *slot != current)
        .filter_map(|slot| {
            let state = slot.default_state(home);
            let recorded = fs::read_to_string(state.join(CHECKOUT)).ok()?;
            let checkout = PathBuf::from(recorded.trim());
            // Only an absolute path that is confirmed absent; any doubt keeps the slot.
            let gone = checkout.is_absolute() && matches!(checkout.try_exists(), Ok(false));
            gone.then_some(Orphan {
                slot,
                state,
                checkout,
            })
        })
        .filter(|orphan| !running(orphan.slot))
        .collect()
}

/// Resets the slot as `cargo dev reset --yes` would, then removes its whole state.
fn reclaim(orphan: &Orphan) -> Result<()> {
    stack::reset_slot(orphan.slot, &orphan.state)?;
    fs::remove_dir_all(&orphan.state)
        .with_context(|| format!("removing {}", orphan.state.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(n: &str) -> Slot {
        Slot::parse(Some(n)).unwrap()
    }

    fn state(home: &Path, n: &str, checkout: Option<&Path>) -> PathBuf {
        let state = slot(n).default_state(home);
        fs::create_dir_all(state.join("bin")).unwrap();
        if let Some(checkout) = checkout {
            fs::write(state.join(CHECKOUT), checkout.to_string_lossy().as_bytes()).unwrap();
        }
        state
    }

    #[test]
    fn only_idle_other_slots_with_a_missing_checkout_are_reclaimed() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let live = home.join("worktrees/live");
        fs::create_dir_all(&live).unwrap();
        let gone = home.join("worktrees/gone");

        state(home, "0", Some(&gone)); // the current slot
        let orphan = state(home, "1", Some(&gone));
        state(home, "2", Some(&live)); // checkout still exists
        state(home, "3", None); // no recorded owner
        state(home, "4", Some(&gone)); // running
        state(home, "5", Some(Path::new("relative/gone"))); // not an absolute path
        state(home, "6", Some(Path::new(""))); // empty record

        let found = find(home, slot("0"), |s| s == slot("4"));
        assert_eq!(
            found,
            [Orphan {
                slot: slot("1"),
                state: orphan,
                checkout: gone,
            }]
        );
    }

    #[test]
    fn the_recorded_path_may_end_with_a_newline() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let gone = home.join("gone");
        let state = state(home, "7", None);
        fs::write(state.join(CHECKOUT), format!("{}\n", gone.display())).unwrap();
        let found = find(home, slot("0"), |_| false);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].checkout, gone);
    }

    #[test]
    fn no_slots_means_nothing_to_reclaim() {
        let home = tempfile::tempdir().unwrap();
        assert!(find(home.path(), slot("2"), |_| false).is_empty());
    }
}
