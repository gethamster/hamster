//! Foreground supervision: labelled logs, one stop for everything.
//! Each child runs in its own process group so Ctrl-C reaches only `system dev`,
//! which then stops the children in reverse start order.
use anyhow::Result;
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

pub fn install_signal_handlers() {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
}

pub fn stopping() -> bool {
    STOP.load(Ordering::SeqCst)
}

const COLOURS: [&str; 6] = ["34", "32", "33", "35", "36", "31"];

pub struct Supervisor {
    children: Vec<(String, Child)>,
    logs: std::path::PathBuf,
}

impl Supervisor {
    pub fn new(logs: &Path) -> Result<Self> {
        fs::create_dir_all(logs)?;
        Ok(Self {
            children: Vec::new(),
            logs: logs.to_owned(),
        })
    }

    pub fn spawn(&mut self, name: &str, command: &mut Command) -> Result<()> {
        if let Some(state) = self.logs.parent() {
            crate::telemetry::apply(command, state, name)?;
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = command.spawn()?;
        let colour = COLOURS[self.children.len() % COLOURS.len()];
        let log = self.logs.join(format!("{name}.log"));
        pump(name, colour, &log, child.stdout.take());
        pump(name, colour, &log, child.stderr.take());
        self.children.push((name.to_owned(), child));
        if let Some(state) = self.logs.parent() {
            crate::telemetry::event(state, name, "service.started", true);
        }
        Ok(())
    }

    /// Returns the first child that exited, or None once a stop was requested.
    pub fn wait(&mut self) -> Result<Option<(String, std::process::ExitStatus)>> {
        loop {
            if stopping() {
                return Ok(None);
            }
            let mut optional_exit = None;
            for (index, (name, child)) in self.children.iter_mut().enumerate() {
                if let Some(status) = child.try_wait()? {
                    if let Some(state) = self.logs.parent() {
                        crate::telemetry::event(state, name, "service.exited", status.success());
                    }
                    if name.starts_with("preparation-") {
                        eprintln!(
                            "[dev] {name} exited ({status}); threads install normally. Restart cargo dev to retry."
                        );
                        optional_exit = Some(index);
                        break;
                    }
                    return Ok(Some((name.clone(), status)));
                }
            }
            if let Some(index) = optional_exit {
                self.children.remove(index);
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn alive(&mut self, name: &str) -> bool {
        self.children
            .iter_mut()
            .find(|(n, _)| n == name)
            .is_some_and(|(_, child)| matches!(child.try_wait(), Ok(None)))
    }

    pub fn shutdown(&mut self) {
        for (name, child) in self.children.iter_mut().rev() {
            if !matches!(child.try_wait(), Ok(None)) {
                continue;
            }
            let group = -(child.id() as i32);
            // SAFETY: signalling our own child's process group.
            unsafe { libc::kill(group, libc::SIGTERM) };
            let grace = if name.starts_with("preparation-") {
                20
            } else {
                10
            };
            let deadline = Instant::now() + Duration::from_secs(grace);
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(100));
            }
            if matches!(child.try_wait(), Ok(None)) {
                eprintln!("[dev] {name} did not stop; killing it");
                unsafe { libc::kill(group, libc::SIGKILL) };
                let _ = child.wait();
            }
        }
        self.children.clear();
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn pump(name: &str, colour: &str, log: &Path, stream: Option<impl Read + Send + 'static>) {
    let Some(stream) = stream else { return };
    let prefix = format!("\x1b[{colour}m{name:>9} |\x1b[0m");
    let file = OpenOptions::new().create(true).append(true).open(log);
    thread::spawn(move || {
        let mut file = file.ok();
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            eprintln!("{prefix} {line}");
            if let Some(file) = file.as_mut() {
                let _ = writeln!(file, "{line}");
            }
        }
    });
}
