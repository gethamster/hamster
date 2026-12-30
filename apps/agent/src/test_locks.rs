//! Lock files that a test takes again right after they were released.
use std::{fs::File, path::Path};

/// Waits until the lock at `path` is free, for a test that takes it again at once through
/// code that does not wait. A program another test starts at that moment holds a copy of the
/// closed file, and the lock with it, until it runs.
pub(crate) fn wait_until_free(path: &Path) {
    let lock = File::open(path).unwrap();
    lock.lock().unwrap();
    // A program may hold a copy of this file too: unlocking frees it for every copy.
    lock.unlock().unwrap();
}
