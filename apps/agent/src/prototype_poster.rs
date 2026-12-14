//! Deterministic headless-browser poster capture for Chief interactive HTML prototypes.
//!
//! Renders a self-contained HTML prototype offline with `chrome-headless-shell` into a
//! bounded PNG/JPEG snapshot (at most [`CHIEF_POSTER_MAX_BYTES`]) and returns it as
//! standard base64 so Studio can store it as the prototype's visual poster. Any failure
//! (missing binary, timeout, oversize image, invalid image bytes) logs a warning and
//! returns `None` so Studio falls back cleanly to its server-side text preview.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// Maximum encoded raw image size accepted for a Chief prototype poster (512 KiB).
pub(crate) const CHIEF_POSTER_MAX_BYTES: usize = 512 << 10;

/// Default location of `chrome-headless-shell` inside `team-workspace-base`.
const DEFAULT_CHROME_PATH: &str =
    "/usr/local/toolchains/chrome-headless-shell/chrome-headless-shell";

/// Hard wall-clock timeout for a single poster capture.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// Viewport dimensions for the prototype poster snapshot.
const WINDOW_SIZE: &str = "1000,700";

/// Serialize browser launches within this process so concurrent calls never spike RAM.
static CAPTURE_SEMAPHORE: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(1));

/// PNG file signature (`\x89PNG\r\n\x1a\n`).
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
/// JPEG SOI + marker prefix (`\xff\xd8\xff`).
const JPEG_MAGIC: &[u8] = &[0xFF, 0xD8, 0xFF];

/// Ephemeral `0o700` working directory cleaned up automatically when dropped.
struct TempCaptureDir {
    path: PathBuf,
}

impl TempCaptureDir {
    fn create() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("proto-{}", Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempCaptureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Locates `chrome-headless-shell` from `CHROME_HEADLESS_SHELL` (if set) or the default
/// toolchain path. Returns `None` immediately when no executable is present.
fn locate_binary() -> Option<PathBuf> {
    if let Some(override_val) = std::env::var_os("CHROME_HEADLESS_SHELL")
        && !override_val.is_empty()
    {
        return resolve_override(&override_val);
    }
    let default = PathBuf::from(DEFAULT_CHROME_PATH);
    default.is_file().then_some(default)
}

fn resolve_override(value: &OsStr) -> Option<PathBuf> {
    let candidate = PathBuf::from(value);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return candidate.is_file().then_some(candidate);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(&candidate);
        if full.is_file() {
            return Some(full);
        }
    }
    None
}

/// Validates that `bytes` is a non-empty PNG or JPEG within [`CHIEF_POSTER_MAX_BYTES`]
/// and encodes it as standard base64.
pub(crate) fn encode_poster_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > CHIEF_POSTER_MAX_BYTES {
        return None;
    }
    if !(bytes.starts_with(PNG_MAGIC) || bytes.starts_with(JPEG_MAGIC)) {
        return None;
    }
    Some(STANDARD.encode(bytes))
}

/// Renders `html` offline with headless Chromium and returns a base64-encoded PNG/JPEG
/// poster snapshot, or `None` on any unavailability, timeout, or size/format error.
pub async fn capture_base64(html: &str) -> Option<String> {
    let Some(binary) = locate_binary() else {
        tracing::warn!(
            default_path = DEFAULT_CHROME_PATH,
            "chrome-headless-shell not found; falling back to Studio text preview"
        );
        return None;
    };
    capture_with_binary(&binary, html).await
}

async fn capture_with_binary(binary: &Path, html: &str) -> Option<String> {
    let _permit = match CAPTURE_SEMAPHORE.acquire().await {
        Ok(permit) => permit,
        Err(_) => return None,
    };

    let temp_dir = match TempCaptureDir::create() {
        Ok(dir) => dir,
        Err(error) => {
            tracing::warn!(%error, "prototype poster: failed to create temp capture directory");
            return None;
        }
    };

    let page_path = temp_dir.path().join("page.html");
    let profile_dir = temp_dir.path().join("profile");
    let poster_path = temp_dir.path().join("poster.png");

    if let Err(error) = tokio::fs::write(&page_path, html.as_bytes()).await {
        tracing::warn!(%error, "prototype poster: failed to write page.html");
        return None;
    }
    if let Err(error) = tokio::fs::create_dir(&profile_dir).await {
        tracing::warn!(%error, "prototype poster: failed to create profile dir");
        return None;
    }

    let page_url = match url::Url::from_file_path(&page_path) {
        Ok(url) => url.to_string(),
        Err(()) => {
            tracing::warn!("prototype poster: failed to construct file:// URL for page.html");
            return None;
        }
    };

    let mut cmd = Command::new(binary);
    cmd.kill_on_drop(true)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", temp_dir.path())
        .env("TMPDIR", temp_dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .arg("--headless")
        .arg("--no-sandbox")
        .arg("--no-zygote")
        .arg("--disable-dev-shm-usage")
        .arg("--disable-gpu")
        .arg("--hide-scrollbars")
        .arg("--force-device-scale-factor=1")
        .arg(format!("--window-size={WINDOW_SIZE}"))
        .arg("--virtual-time-budget=3000")
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg(format!("--screenshot={}", poster_path.display()))
        .arg("--host-resolver-rules=MAP * ~NOTFOUND")
        .arg("--proxy-server=http://127.0.0.1:1")
        .arg("--disable-background-networking")
        .arg("--disable-extensions")
        .arg("--disable-sync")
        .arg(&page_url);

    #[cfg(target_os = "linux")]
    {
        let rw_dir = temp_dir.path().to_path_buf();
        let bin_dir = binary.parent().map(Path::to_path_buf);
        // SAFETY: `restrict` runs only async-signal-safe syscalls after fork and before exec.
        unsafe {
            cmd.pre_exec(move || landlock::restrict(&rw_dir, bin_dir.as_deref()));
        }
    }

    let output = match tokio::time::timeout(CAPTURE_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            tracing::warn!(%error, binary = %binary.display(), "prototype poster: failed to run headless browser");
            return None;
        }
        Err(_) => {
            tracing::warn!(
                timeout_secs = CAPTURE_TIMEOUT.as_secs(),
                "prototype poster: capture timed out"
            );
            return None;
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let snippet: String = stderr.trim().chars().take(400).collect();
        tracing::warn!(
            status = %output.status,
            stderr = %snippet,
            "prototype poster: headless browser exited non-zero"
        );
        return None;
    }

    let bytes = match tokio::fs::read(&poster_path).await {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(%error, "prototype poster: screenshot file missing after capture");
            return None;
        }
    };

    if bytes.len() > CHIEF_POSTER_MAX_BYTES {
        tracing::warn!(
            bytes = bytes.len(),
            max_bytes = CHIEF_POSTER_MAX_BYTES,
            "prototype poster: screenshot exceeded maximum byte cap; falling back"
        );
        return None;
    }

    let Some(encoded) = encode_poster_bytes(&bytes) else {
        tracing::warn!(
            bytes = bytes.len(),
            "prototype poster: captured file is not a valid PNG or JPEG; falling back"
        );
        return None;
    };

    Some(encoded)
}

mod landlock {
    //! Minimal Landlock confinement for the headless poster child process on Linux:
    //! allows read/write only inside the ephemeral capture directory and read-only access
    //! to system libraries, fonts, `/proc`, and standard null/random devices.

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) const READ_ONLY: &[&str] = &[
        "/usr",
        "/etc",
        "/lib",
        "/lib64",
        "/bin",
        "/sbin",
        "/proc",
        "/sys/devices/system/cpu",
    ];

    #[cfg(target_os = "linux")]
    pub(super) use linux::restrict;

    #[cfg(target_os = "linux")]
    mod linux {
        use super::READ_ONLY;
        use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path};

        const EXECUTE: u64 = 1 << 0;
        const WRITE_FILE: u64 = 1 << 1;
        const READ_FILE: u64 = 1 << 2;
        const READ_DIR: u64 = 1 << 3;
        const ABI_1: u64 = (1 << 13) - 1;
        const REFER: u64 = 1 << 13;
        const TRUNCATE: u64 = 1 << 14;
        const IOCTL_DEV: u64 = 1 << 15;
        const CREATE_RULESET_VERSION: libc::c_uint = 1;
        const RULE_PATH_BENEATH: libc::c_int = 1;

        const DEVICES: &[&str] = &[
            "/dev/null",
            "/dev/zero",
            "/dev/full",
            "/dev/random",
            "/dev/urandom",
        ];

        #[repr(C)]
        struct RulesetAttr {
            handled_access_fs: u64,
            handled_access_net: u64,
            scoped: u64,
        }

        #[repr(C, packed)]
        struct PathBeneath {
            allowed_access: u64,
            parent_fd: i32,
        }

        fn check(result: libc::c_long) -> std::io::Result<libc::c_long> {
            if result < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(result)
            }
        }

        pub fn restrict(rw_dir: &Path, bin_dir: Option<&Path>) -> std::io::Result<()> {
            // SAFETY: version query passes a null attr pointer.
            let abi = match check(unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    std::ptr::null::<RulesetAttr>(),
                    0usize,
                    CREATE_RULESET_VERSION,
                )
            }) {
                Ok(abi) => abi,
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(libc::ENOSYS | libc::EOPNOTSUPP)
                    ) =>
                {
                    return Ok(());
                }
                Err(err) => return Err(err),
            };

            let mut handled = ABI_1;
            if abi >= 2 {
                handled |= REFER;
            }
            if abi >= 3 {
                handled |= TRUNCATE;
            }
            if abi >= 5 {
                handled |= IOCTL_DEV;
            }

            let attr = RulesetAttr {
                handled_access_fs: handled,
                handled_access_net: 0,
                scoped: 0,
            };
            // SAFETY: `attr` is a valid RulesetAttr with matching size.
            let ruleset = check(unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    &attr as *const RulesetAttr,
                    std::mem::size_of::<RulesetAttr>(),
                    0u32,
                )
            })? as libc::c_int;
            let ruleset = Fd(ruleset);

            allow(&ruleset, rw_dir, handled, true)?;
            let ro_rights = handled & (EXECUTE | READ_FILE | READ_DIR);
            for path in READ_ONLY {
                allow(&ruleset, Path::new(path), ro_rights, false)?;
            }
            if let Some(dir) = bin_dir {
                allow(&ruleset, dir, ro_rights, false)?;
            }
            allow(
                &ruleset,
                Path::new("/dev"),
                handled & (READ_FILE | READ_DIR),
                false,
            )?;
            for path in DEVICES {
                let rights = READ_FILE | WRITE_FILE | TRUNCATE | IOCTL_DEV;
                allow(&ruleset, Path::new(path), handled & rights, false)?;
            }

            // SAFETY: standard prctl + landlock_restrict_self on an owned ruleset fd.
            check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } as libc::c_long)?;
            check(unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.0, 0u32) })?;
            Ok(())
        }

        fn allow(ruleset: &Fd, path: &Path, rights: u64, required: bool) -> std::io::Result<()> {
            let name = CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: valid NUL-terminated path, O_PATH opens without reading.
            let fd = unsafe { libc::open(name.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            if fd < 0 {
                let error = std::io::Error::last_os_error();
                return if required || error.kind() != std::io::ErrorKind::NotFound {
                    Err(error)
                } else {
                    Ok(())
                };
            }
            let fd = Fd(fd);
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: fstat on valid owned O_PATH descriptor.
            check(unsafe { libc::fstat(fd.0, &mut st) } as libc::c_long)?;
            let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
            let rights = if is_dir {
                rights
            } else {
                rights & (EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV)
            };
            let rule = PathBeneath {
                allowed_access: rights,
                parent_fd: fd.0,
            };
            // SAFETY: `rule` points to a valid PathBeneath for an open fd.
            check(unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    ruleset.0,
                    RULE_PATH_BENEATH,
                    &rule as *const PathBeneath,
                    0u32,
                )
            })?;
            Ok(())
        }

        struct Fd(libc::c_int);
        impl Drop for Fd {
            fn drop(&mut self) {
                // SAFETY: owned fd.
                unsafe { libc::close(self.0) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_poster_bytes_enforces_magic_and_size_cap() {
        assert!(encode_poster_bytes(&[]).is_none());
        assert!(encode_poster_bytes(b"not an image").is_none());

        let mut png = PNG_MAGIC.to_vec();
        png.extend_from_slice(&[0u8; 32]);
        let encoded = encode_poster_bytes(&png).expect("valid small PNG encodes");
        assert_eq!(STANDARD.decode(encoded).unwrap(), png);

        let mut jpeg = JPEG_MAGIC.to_vec();
        jpeg.extend_from_slice(&[0xE0, 0x00, 0x10]);
        assert!(encode_poster_bytes(&jpeg).is_some());

        let mut exact_cap = PNG_MAGIC.to_vec();
        exact_cap.resize(CHIEF_POSTER_MAX_BYTES, 0);
        assert!(encode_poster_bytes(&exact_cap).is_some());

        let mut over_cap = PNG_MAGIC.to_vec();
        over_cap.resize(CHIEF_POSTER_MAX_BYTES + 1, 0);
        assert!(encode_poster_bytes(&over_cap).is_none());
    }

    #[test]
    fn landlock_read_only_allows_proc_tree_not_proc_self_symlink() {
        assert!(landlock::READ_ONLY.contains(&"/proc"));
        assert!(!landlock::READ_ONLY.contains(&"/proc/self"));
    }

    #[tokio::test]
    async fn missing_binary_returns_none_gracefully() {
        let missing = Path::new("/nonexistent/chrome-headless-shell-for-test");
        let out = capture_with_binary(missing, "<!doctype html><html><body>Hi</body></html>").await;
        assert!(out.is_none());
    }

    #[tokio::test]
    async fn live_capture_produces_valid_png_when_browser_available() {
        let Some(binary) = locate_binary() else {
            return;
        };
        let html = "<!doctype html><html><body style='background:#0f172a;color:#f8fafc;font-family:sans-serif;padding:40px'><h1>Poster Test</h1><p>Visual snapshot verification</p></body></html>";
        let b64 = capture_with_binary(&binary, html)
            .await
            .expect("live headless capture should produce a PNG poster");
        let bytes = STANDARD.decode(&b64).expect("valid base64");
        assert!(bytes.starts_with(PNG_MAGIC));
        assert!(bytes.len() <= CHIEF_POSTER_MAX_BYTES);
    }
}
