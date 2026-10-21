//! An unrelated fork must not prolong an installation critical section after its owner exits.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd};

fn pipe() -> Result<(File, File)> {
    let mut descriptors = [0; 2];
    ensure!(
        unsafe { libc::pipe(descriptors.as_mut_ptr()) } == 0,
        "test pipe failed"
    );
    Ok(unsafe {
        (
            File::from_raw_fd(descriptors[0]),
            File::from_raw_fd(descriptors[1]),
        )
    })
}
struct Child {
    release: File,
    pid: libc::pid_t,
}
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.release.write_all(b"x");
        unsafe {
            libc::waitpid(self.pid, std::ptr::null_mut(), 0);
        }
    }
}

#[test]
fn inherited_descriptor_cannot_extend_a_finished_critical_section() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let state = directory.path().canonicalize()?;
    paths::private_directory(&state.join("config"))?;
    let lease = lock(&state, true)?.unwrap();
    assert!(
        lock(&state, true).is_err(),
        "a live owner still excludes another writer"
    );
    let (mut ready, ready_write) = pipe()?;
    let (release_read, release) = pipe()?;
    let pid = unsafe { libc::fork() };
    ensure!(pid >= 0, "test fork failed");
    if pid == 0 {
        // Only async-signal-safe syscalls after fork in this multithreaded test.
        // Hold inherited descriptors until the parent explicitly releases us.
        unsafe {
            libc::close(ready.as_raw_fd());
            libc::close(release.as_raw_fd());
            libc::write(ready_write.as_raw_fd(), b"x".as_ptr().cast(), 1);
            let mut byte = 0u8;
            libc::read(release_read.as_raw_fd(), (&mut byte as *mut u8).cast(), 1);
            libc::_exit(0);
        }
    }
    drop(ready_write);
    drop(release_read);
    let _child = Child { release, pid };
    let mut byte = [0];
    ready.read_exact(&mut byte)?;
    assert!(
        lock(&state, true).is_err(),
        "the live owner remains exclusive after fork"
    );
    drop(lease);
    let next = lock(&state, true);
    assert!(
        next.is_ok(),
        "the finished owner's inherited FD must not retain its lock"
    );
    assert!(
        lock(&state, true).is_err(),
        "the replacement owner still excludes another writer"
    );
    drop(next);
    Ok(())
}

#[test]
fn shared_readers_remain_independent_and_hold_writers_until_both_exit() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let state = directory.path().canonicalize()?;
    paths::private_directory(&state.join("config"))?;
    drop(lock(&state, true)?);
    let first = lock(&state, false)?;
    let second = lock(&state, false)?;
    assert!(lock(&state, true).is_err());
    drop(first);
    assert!(lock(&state, true).is_err());
    drop(second);
    assert!(lock(&state, true).is_ok());
    Ok(())
}
