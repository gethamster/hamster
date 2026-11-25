//! Each Chief conversation's commands stay in that conversation's own directory.
//!
//! The team workspace runs every Chief conversation in one sandbox with Adam's process
//! backend. Each conversation (Adam session) gets `.adam/sandbox/sessions/<key>` as its
//! `/workspace`, and Adam's file tools are jailed there. Commands (`bash` and internal
//! `run`) only started in that directory, so a conversation could read the directories of
//! other conversations, `/tmp` and the agent's own state. A conversation with a narrower
//! audience could then read what a wider one wrote.
//!
//! Here every command first runs this binary as [`COMMAND`]: it applies Landlock to the
//! conversation's directory plus the read-only system paths, then executes the command. If
//! Landlock cannot be applied, the command does not run. Directories of conversations that
//! have been idle longer than [`IDLE_LIMIT`] are removed when a conversation opens.
use adam::{
    BoxError, BoxFuture, BoxStream, InternalSandboxSession, SandboxBackend,
    SandboxBackendCreateInput, SandboxBackendHandle, SandboxBackendPrewarmInput,
    SandboxBackendPrewarmResult, SandboxBackendSessionState, SandboxDeleteOptions,
    SandboxNetworkPolicy, SandboxProcess, SandboxRemovePathOptions, SandboxSession,
    SandboxSpawnOptions,
};
use bytes::Bytes;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

/// The first argument that makes this binary confine and run one conversation command.
pub const COMMAND: &str = "conversation-command";
/// A conversation directory unused this long is removed. ponytail: an idle-time sweep, not
/// a conversation-ended hook; a conversation resumed after this loses its scratch files
/// (knowledge drafts survive through the durable save in Studio).
pub const IDLE_LIMIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Adam's process backend, with every command confined to its conversation's directory.
pub struct ConfinedProcessBackend {
    inner: Arc<dyn SandboxBackend>,
    helper: PathBuf,
}

impl ConfinedProcessBackend {
    pub fn new() -> Result<Self, BoxError> {
        Self::with_helper(std::env::current_exe()?)
    }

    /// `helper` is the binary that serves [`COMMAND`] (this one, outside tests).
    pub fn with_helper(helper: PathBuf) -> Result<Self, BoxError> {
        let inner = adam_sandbox::find_backend(adam_sandbox::PROCESS_BACKEND_NAME)
            .ok_or("The process sandbox backend is not linked")?;
        Ok(Self { inner, helper })
    }
}

impl SandboxBackend for ConfinedProcessBackend {
    // The same name keeps existing conversations' session keys and reconnect state.
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn create(
        &self,
        input: SandboxBackendCreateInput,
    ) -> BoxFuture<'_, Result<Box<dyn SandboxBackendHandle>, BoxError>> {
        Box::pin(async move {
            let handle = self.inner.create(input).await?;
            let state = handle.capture_state().await?;
            let dir = state
                .metadata
                .get("sessionDir")
                .and_then(|value| value.as_str())
                .map(PathBuf::from)
                .ok_or("The process sandbox did not report its conversation directory")?;
            touch(&dir);
            if let Some(sessions) = dir.parent() {
                sweep(sessions, &dir, IDLE_LIMIT);
            }
            let session = adam_sandbox::build_sandbox_session(Arc::new(Session {
                inner: handle.session(),
                dir,
                helper: self.helper.clone(),
            }));
            Ok(Box::new(Handle {
                inner: handle,
                session,
            }) as Box<dyn SandboxBackendHandle>)
        })
    }

    fn prewarm(
        &self,
        input: SandboxBackendPrewarmInput,
    ) -> BoxFuture<'_, Result<SandboxBackendPrewarmResult, BoxError>> {
        self.inner.prewarm(input)
    }
}

/// Marks a conversation directory as used now, for [`sweep`].
fn touch(dir: &Path) {
    if let Err(error) = std::fs::File::open(dir).and_then(|f| f.set_modified(SystemTime::now())) {
        tracing::warn!(dir = %dir.display(), %error, "could not mark the conversation directory as used");
    }
}

/// Removes conversation directories under `sessions` unused for longer than `limit`,
/// except `keep`.
pub fn sweep(sessions: &Path, keep: &Path, limit: Duration) {
    let Ok(entries) = std::fs::read_dir(sessions) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let idle = entry
            .metadata()
            .ok()
            .filter(|m| m.is_dir())
            .and_then(|m| m.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|idle| idle > limit);
        if idle
            && path != keep
            && let Err(error) = std::fs::remove_dir_all(&path)
        {
            tracing::warn!(dir = %path.display(), %error, "could not remove an idle conversation directory");
        }
    }
}

struct Handle {
    inner: Box<dyn SandboxBackendHandle>,
    session: Arc<dyn SandboxSession>,
}

impl SandboxBackendHandle for Handle {
    fn session(&self) -> Arc<dyn SandboxSession> {
        self.session.clone()
    }
    fn use_session(
        &self,
        options: Option<serde_json::Value>,
    ) -> BoxFuture<'_, Result<Arc<dyn SandboxSession>, BoxError>> {
        Box::pin(async move {
            self.inner.use_session(options).await?;
            Ok(self.session.clone())
        })
    }
    fn capture_state(&self) -> BoxFuture<'_, Result<SandboxBackendSessionState, BoxError>> {
        self.inner.capture_state()
    }
    fn delete(&self, options: SandboxDeleteOptions) -> BoxFuture<'_, Result<(), BoxError>> {
        self.inner.delete(options)
    }
    fn stop(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        self.inner.stop()
    }
    fn shutdown(&self) -> BoxFuture<'_, Result<(), BoxError>> {
        self.inner.shutdown()
    }
}

/// The process session with every command started through [`COMMAND`]. It offers no
/// credential command session, so no command path skips the confinement.
struct Session {
    inner: Arc<dyn SandboxSession>,
    dir: PathBuf,
    helper: PathBuf,
}

/// `options` rewritten to run through the confining helper.
pub fn confined(helper: &Path, dir: &Path, options: SandboxSpawnOptions) -> SandboxSpawnOptions {
    let mut args = vec![
        COMMAND.to_owned(),
        dir.to_string_lossy().into_owned(),
        "--".to_owned(),
        options.cmd.clone(),
    ];
    args.extend(options.args.iter().cloned());
    SandboxSpawnOptions {
        cmd: helper.to_string_lossy().into_owned(),
        args,
        ..options
    }
}

impl InternalSandboxSession for Session {
    fn current_base_network_policy(
        &self,
    ) -> BoxFuture<'_, Result<Option<SandboxNetworkPolicy>, BoxError>> {
        self.inner.current_base_network_policy()
    }
    fn command_uid(&self) -> BoxFuture<'_, Result<Option<u32>, BoxError>> {
        self.inner.command_uid()
    }
    fn acquire_operation_lease(
        &self,
    ) -> BoxFuture<'_, Result<Option<Box<dyn adam::sandbox::SandboxOperationLease>>, BoxError>>
    {
        self.inner.acquire_operation_lease()
    }
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn resolve_path(&self, path: &str) -> String {
        self.inner.resolve_path(path)
    }
    fn spawn(
        &self,
        options: SandboxSpawnOptions,
    ) -> BoxFuture<'_, Result<Box<dyn SandboxProcess>, BoxError>> {
        touch(&self.dir);
        self.inner.spawn(confined(&self.helper, &self.dir, options))
    }
    fn read_file(
        &self,
        path: &str,
    ) -> BoxFuture<'_, Result<Option<BoxStream<'static, Result<Bytes, BoxError>>>, BoxError>> {
        self.inner.read_file(path)
    }
    fn write_file(
        &self,
        path: &str,
        data: BoxStream<'static, Result<Bytes, BoxError>>,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        self.inner.write_file(path, data)
    }
    fn remove_path(
        &self,
        options: SandboxRemovePathOptions,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        self.inner.remove_path(options)
    }
    fn set_network_policy(
        &self,
        policy: SandboxNetworkPolicy,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        self.inner.set_network_policy(policy)
    }
}

/// [`COMMAND`]: `<conversation dir> -- <program> [args...]`. Returns only on failure.
pub fn main(arguments: &[String]) -> i32 {
    let (dir, program, args) = match arguments {
        [dir, separator, program, args @ ..] if separator == "--" => (dir, program, args),
        _ => {
            eprintln!("usage: {COMMAND} <conversation dir> -- <program> [args...]");
            return 2;
        }
    };
    let error = run(Path::new(dir), program, args);
    eprintln!(
        "This command did not run: it could not be kept in this conversation's directory ({error})."
    );
    126
}

fn run(dir: &Path, program: &str, args: &[String]) -> std::io::Error {
    use std::os::unix::{fs::DirBuilderExt, process::CommandExt};
    if !dir.is_absolute() {
        return std::io::Error::other("the conversation directory is not absolute");
    }
    // A private temporary directory: /tmp is shared by every conversation.
    let tmp = dir.join(".tmp");
    if let Err(error) = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&tmp)
    {
        return error;
    }
    if let Err(error) = restrict(dir) {
        return error;
    }
    std::process::Command::new(program)
        .args(args)
        .env("HOME", dir)
        .env("TMPDIR", &tmp)
        .exec()
}

/// Confines this process and its future children to `dir` (read-write) and the read-only
/// system paths. Fails when the kernel cannot enforce it.
#[cfg(target_os = "linux")]
pub fn restrict(dir: &Path) -> std::io::Result<()> {
    landlock::restrict(dir)
}

#[cfg(not(target_os = "linux"))]
pub fn restrict(_dir: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("Landlock needs Linux"))
}

#[cfg(target_os = "linux")]
mod landlock {
    //! The three Landlock system calls (`linux/landlock.h`); libc has no bindings for the
    //! structures.
    use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path};

    const EXECUTE: u64 = 1 << 0;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    /// Every right of ABI 1 (bits 0 to 12).
    const ABI_1: u64 = (1 << 13) - 1;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;
    const IOCTL_DEV: u64 = 1 << 15;
    const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
    const SCOPE_SIGNAL: u64 = 1 << 1;
    const CREATE_RULESET_VERSION: libc::c_uint = 1;
    const RULE_PATH_BENEATH: libc::c_int = 1;
    /// Read-only (and executable) system paths; /bin, /lib and /sbin link into /usr.
    /// Not /proc: it shows other conversations' commands. Not /tmp or /sandbox.
    const READ_ONLY: &[&str] = &["/usr", "/etc", "/opt", "/lib64"];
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

    pub fn restrict(dir: &std::path::Path) -> std::io::Result<()> {
        // SAFETY: a version query passes no attribute structure.
        let abi = check(unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                CREATE_RULESET_VERSION,
            )
        })?;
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
            // Another conversation's processes cannot be signalled or reached by abstract
            // socket. Older kernels without scopes still confine the files.
            scoped: if abi >= 6 {
                SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL
            } else {
                0
            },
        };
        // SAFETY: `attr` is a valid ruleset attribute of the given size.
        let ruleset = check(unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const RulesetAttr,
                std::mem::size_of::<RulesetAttr>(),
                0u32,
            )
        })? as libc::c_int;
        let ruleset = Fd(ruleset);
        allow(&ruleset, dir, handled, true)?;
        for path in READ_ONLY {
            allow(
                &ruleset,
                Path::new(path),
                handled & (EXECUTE | READ_FILE | READ_DIR),
                false,
            )?;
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
        // SAFETY: plain prctl and Landlock calls on an owned ruleset descriptor.
        check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } as libc::c_long)?;
        check(unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.0, 0u32) })?;
        Ok(())
    }

    /// Adds `rights` beneath `path`. A missing optional path is skipped; the conversation
    /// directory is required.
    fn allow(ruleset: &Fd, path: &Path, rights: u64, required: bool) -> std::io::Result<()> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: `name` is a valid C string; O_PATH opens without reading.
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
        // A file accepts only file rights.
        let is_dir = std::fs::metadata(path)?.is_dir();
        let rights = if is_dir {
            rights
        } else {
            rights & (EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV)
        };
        let rule = PathBeneath {
            allowed_access: rights,
            parent_fd: fd.0,
        };
        // SAFETY: `rule` is a valid path-beneath rule for an open descriptor.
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
            // SAFETY: the descriptor is owned here.
            unsafe { libc::close(self.0) };
        }
    }
}
