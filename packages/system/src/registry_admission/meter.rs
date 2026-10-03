//! Descriptor-relative metering never follows registry symlinks.
use anyhow::{Result, anyhow, ensure};
use std::{
    ffi::{CStr, CString},
    fs::File,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd},
    path::{Component, Path},
};
struct Directory(*mut libc::DIR);
impl Drop for Directory {
    fn drop(&mut self) {
        unsafe {
            libc::closedir(self.0);
        }
    }
}
fn open_at(parent: i32, name: &CStr) -> Result<File> {
    let descriptor = unsafe {
        libc::openat(
            parent,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    ensure!(descriptor >= 0, "registry metering unavailable");
    Ok(unsafe { File::from_raw_fd(descriptor) })
}
fn root(path: &Path) -> Result<File> {
    ensure!(path.is_absolute(), "invalid registry storage");
    let mut directory = open_at(libc::AT_FDCWD, c"/")?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                use std::os::unix::ffi::OsStrExt;
                let name = CString::new(name.as_bytes())
                    .map_err(|_| anyhow!("invalid registry storage"))?;
                directory = open_at(directory.as_raw_fd(), &name)?;
            }
            _ => return Err(anyhow!("invalid registry storage")),
        }
    }
    Ok(directory)
}
#[cfg(target_os = "linux")]
fn errno() -> *mut i32 {
    unsafe { libc::__errno_location() }
}
#[cfg(target_os = "macos")]
fn errno() -> *mut i32 {
    unsafe { libc::__error() }
}
pub(super) fn measure(path: &Path) -> Result<(u64, u64)> {
    let file = root(path)?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    ensure!(
        unsafe { libc::fstatvfs(file.as_raw_fd(), stats.as_mut_ptr()) } == 0,
        "registry metering unavailable"
    );
    let stats = unsafe { stats.assume_init() };
    #[cfg(target_os = "macos")]
    let available = u64::from(stats.f_bavail);
    #[cfg(target_os = "linux")]
    let available = stats.f_bavail;
    let free = available
        .checked_mul(stats.f_frsize)
        .ok_or_else(|| anyhow!("registry metering overflow"))?;
    let mut stack = vec![(file, 0)];
    let mut bytes = 0u64;
    let mut count = 0;
    while let Some((file, depth)) = stack.pop() {
        ensure!(depth <= 64, "registry metering limit exceeded");
        let fd = file.into_raw_fd();
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            unsafe {
                libc::close(fd);
            }
            return Err(anyhow!("registry metering unavailable"));
        }
        let directory = Directory(stream);
        loop {
            unsafe {
                *errno() = 0;
            }
            let entry = unsafe { libc::readdir(directory.0) };
            if entry.is_null() {
                ensure!(unsafe { *errno() } == 0, "registry metering unavailable");
                break;
            }
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name == c"." || name == c".." {
                continue;
            }
            count += 1;
            ensure!(count <= 200000, "registry metering limit exceeded");
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            ensure!(
                unsafe {
                    libc::fstatat(
                        fd,
                        name.as_ptr(),
                        stat.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                } == 0,
                "registry metering unavailable"
            );
            let stat = unsafe { stat.assume_init() };
            match stat.st_mode & libc::S_IFMT {
                libc::S_IFDIR => stack.push((open_at(fd, name)?, depth + 1)),
                libc::S_IFREG => {
                    ensure!(stat.st_size >= 0, "invalid registry entry");
                    bytes = bytes
                        .checked_add(stat.st_size as u64)
                        .ok_or_else(|| anyhow!("registry metering overflow"))?;
                }
                _ => return Err(anyhow!("invalid registry entry")),
            }
        }
    }
    Ok((bytes, free))
}
