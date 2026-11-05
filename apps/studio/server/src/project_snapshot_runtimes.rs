//! The sandbox runtimes the lifecycle owner builds snapshots for, as its last
//! claim reported them.
//!
//! The owner claims builds every few seconds, so this Studio process learns its
//! runtimes shortly after it starts and keeps the last report in memory. Until
//! the first report, the runtimes are unknown: members may request a build on
//! any runtime and the read API shows the records that exist.
use super::SnapshotRuntime;
use crate::error::{AppError, AppResult};
use std::sync::RwLock;

static REPORTED: RwLock<Option<Vec<SnapshotRuntime>>> = RwLock::new(None);

/// Keep the runtimes of an owner claim, in a stable order.
pub(crate) fn report(runtimes: &[SnapshotRuntime]) {
    let sorted: Vec<SnapshotRuntime> = [SnapshotRuntime::Standard, SnapshotRuntime::Docker]
        .into_iter()
        .filter(|runtime| runtimes.contains(runtime))
        .collect();
    let mut reported = REPORTED
        .write()
        .unwrap_or_else(|poison| poison.into_inner());
    *reported = Some(sorted);
}

/// The runtimes the owner last reported; `None` before its first claim.
pub(crate) fn reported() -> Option<Vec<SnapshotRuntime>> {
    REPORTED
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

/// The runtimes a new project's first build is requested on: every reported
/// runtime, or docker (which every installation has) before the first report.
pub(crate) fn for_new_records() -> Vec<&'static str> {
    reported()
        .filter(|runtimes| !runtimes.is_empty())
        .map(|runtimes| runtimes.iter().map(|runtime| runtime.as_str()).collect())
        .unwrap_or_else(|| vec![SnapshotRuntime::Docker.as_str()])
}

/// A member may request a build only on a runtime the owner reports, once its
/// runtimes are known; a request for another runtime would wait forever.
pub(crate) fn require_reported(runtime: SnapshotRuntime) -> AppResult<()> {
    match reported() {
        Some(runtimes) if !runtimes.contains(&runtime) => Err(AppError::Conflict(format!(
            "This installation has no {} runtime, so it cannot build a snapshot for it.",
            runtime.as_str()
        ))),
        _ => Ok(()),
    }
}
