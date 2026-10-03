//! Destructive only inside a private scratch directory: allocate cache, verify
//! admission holds, then prove cleanup resumes queued work. Never commits output.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
const GIB: u64 = 1024 * 1024 * 1024;
fn pressure_proof(allocated: u64, pressure: &Value, capacity: &Value) -> Result<()> {
    ensure!(
        allocated >= 30 * GIB,
        "cache allocation did not consume actual disk blocks"
    );
    ensure!(
        pressure["pressure"] == true
            && pressure["state"] == "cleanup_requested"
            && pressure["paused"] == false,
        "unexpected pressure state"
    );
    ensure!(
        capacity["runtimes"][0]["capacity"]["available"] == 0,
        "runtime still advertises capacity under pressure"
    );
    Ok(())
}
fn held_proof(held: &Value) -> Result<()> {
    ensure!(
        held["attempts"].as_array().is_some_and(Vec::is_empty),
        "work started under pressure"
    );
    ensure!(
        held["project_runtime"]["queue"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["reason"]
                .as_str()
                .is_some_and(|v| v.contains("disk space")))),
        "work was not queued for disk pressure"
    );
    Ok(())
}
fn recovery_proof(
    allocated: u64,
    task: &str,
    held: &Value,
    recovered: &Value,
    done: &Value,
) -> Result<Value> {
    ensure!(
        recovered["pressure"] == false && recovered["cleanup_hook"]["success"] == true,
        "cleanup did not recover storage"
    );
    ensure!(
        done["task"]["status"] == "succeeded",
        "queued task did not complete after recovery"
    );
    Ok(
        json!({"cache_bytes":allocated,"pressure_state":"cleanup_requested","held_task":task,"held_attempts":held["attempts"].as_array().map(Vec::len),"recovered_state":recovered["state"],"cleanup_hook":recovered["cleanup_hook"],"task_status":done["task"]["status"]}),
    )
}
use anyhow::{Context, anyhow};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::Write,
    os::unix::{fs::MetadataExt, process::CommandExt},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
fn filtered_env(source: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    source
        .filter(|(key, _)| {
            !key.to_string_lossy().starts_with("HORDE_")
                && !key.to_string_lossy().starts_with("CODEHORDE_")
                && !key.to_string_lossy().starts_with("GIT_")
        })
        .collect()
}
struct Sandbox {
    root: tempfile::TempDir,
    daemon: Option<Child>,
    environment: Vec<(OsString, OsString)>,
    horde_program: OsString,
}
fn terminate(child: &mut Child) {
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.root.path().join("cache.bin"));
        if let Some(child) = &mut self.daemon {
            terminate(child);
        }
    }
}
impl Sandbox {
    fn new(workspace: &Path) -> Result<Self> {
        let root = tempfile::Builder::new()
            .prefix("horde-storage-canary-")
            .tempdir_in(workspace)?;
        fs::create_dir_all(root.path().join("config/horde"))?;
        fs::create_dir(root.path().join("home"))?;
        fs::write(
            root.path().join("config/horde/config.toml"),
            "concurrency = 1\n",
        )?;
        Ok(Self {
            root,
            daemon: None,
            environment: filtered_env(std::env::vars_os()),
            horde_program: "horde".into(),
        })
    }
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .envs(self.environment.clone())
            .env("HOME", self.root.path().join("home"))
            .env("XDG_CONFIG_HOME", self.root.path().join("config"))
            .process_group(0)
            .stdin(Stdio::null());
        command
    }
    fn horde(&self) -> Command {
        let mut c = self.command(&self.horde_program);
        c.arg("--data-dir").arg(self.root.path().join("data"));
        c
    }
    fn start(&mut self) -> Result<()> {
        let log = File::create(self.root.path().join("daemon.log"))?;
        let mut command = self.horde();
        command.arg("daemon").stdout(log.try_clone()?).stderr(log);
        self.daemon = Some(
            command
                .spawn()
                .map_err(|_| anyhow!("cannot start isolated Horde daemon"))?,
        );
        wait(Duration::from_secs(30), || {
            Ok(self
                .root
                .path()
                .join("data/daemon.sock")
                .exists()
                .then_some(()))
        })
    }
    fn cli(&self, args: &[&str]) -> Result<Value> {
        let mut command = self.horde();
        command.args(args);
        let output = execute(&mut command)?;
        serde_json::from_slice(&output).map_err(|_| anyhow!("invalid canary CLI response"))
    }
    fn call(&self, name: &str, args: Value) -> Result<Value> {
        self.cli(&["call", name, &args.to_string()])
    }
    fn repo(&self) -> Result<std::path::PathBuf> {
        let repo = self.root.path().join("repo");
        fs::create_dir_all(repo.join(".horde/templates"))?;
        fs::write(
            repo.join(".horde/templates/cache-proof.toml"),
            "name = \"cache-proof\"\nversion = \"1.0.0\"\ninputs = [\"task\"]\n[[steps]]\nid = \"verify\"\nkind = \"command\"\ncommand = [\"sh\", \"-c\", \"printf recovered > receipt.txt\"]\n",
        )?;
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.name", "Canary"],
            vec!["config", "user.email", "canary@invalid"],
            vec!["add", "."],
            vec!["commit", "-m", "test: cache canary"],
        ] {
            let mut command = self.command("git");
            command.arg("-C").arg(&repo).args(args);
            execute(&mut command)?;
        }
        Ok(repo)
    }
}
fn execute(command: &mut Command) -> Result<Vec<u8>> {
    Ok(
        crate::bootstrap::runtime::run_command(command, Duration::from_secs(20), 1024 * 1024)?
            .into_bytes(),
    )
}
fn wait<T>(duration: Duration, mut poll: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let deadline = Instant::now() + duration;
    loop {
        if let Some(value) = poll()? {
            return Ok(value);
        }
        ensure!(Instant::now() < deadline, "canary condition timed out");
        thread::sleep(Duration::from_millis(250));
    }
}
fn allocate(path: &Path, bytes: u64) -> Result<u64> {
    let mut file = File::create(path)?;
    let block = vec![0u8; 16 * 1024 * 1024];
    let mut remaining = bytes;
    while remaining > 0 {
        let count = remaining.min(block.len() as u64) as usize;
        file.write_all(&block[..count])?;
        remaining -= count as u64;
    }
    file.sync_all()?;
    Ok(file.metadata()?.blocks() * 512)
}
/// Explicitly runs a 30 GiB scratch allocation. Never run during ordinary tests.
pub fn run(workspace: &Path, output: &Path) -> Result<Value> {
    ensure!(
        cfg!(target_os = "linux"),
        "storage canary requires a Linux sandbox"
    );
    let sandbox = Sandbox::new(workspace)?;
    let baseline = fs2::available_space(sandbox.root.path())?;
    run_sandbox(sandbox, output, baseline, |path| allocate(path, 30 * GIB))
}
fn run_sandbox(
    mut sandbox: Sandbox,
    output: &Path,
    baseline: u64,
    allocation: impl FnOnce(&Path) -> Result<u64>,
) -> Result<Value> {
    let root = sandbox.root.path().to_path_buf();
    ensure!(
        baseline > 64 * GIB,
        "need more than 64 GiB free for the bounded cache canary"
    );
    sandbox.start()?;
    sandbox.call("runtime_storage_configure",json!({"min_free_bytes":GIB,"warning_free_bytes":baseline-15*GIB,"resume_free_bytes":baseline-5*GIB,"automatic_cleanup":false,"watch_paths":[root]}))?;
    let cache = root.join("cache.bin");
    let allocated = allocation(&cache)?;
    let pressure = wait(Duration::from_secs(30), || {
        let value = sandbox.call("runtime_storage_status", json!({}))?;
        Ok((value["pressure"] == true).then_some(value))
    })?;
    pressure_proof(
        allocated,
        &pressure,
        &sandbox.call("runtime_capabilities", json!({}))?,
    )?;
    let repo = sandbox.repo()?;
    let project = sandbox.call(
        "project_create",
        json!({"slug":"cache-canary","concurrency":1}),
    )?["id"]
        .as_str()
        .context("project id missing")?
        .to_owned();
    sandbox.call(
        "project_runtime_grant",
        json!({"project":project,"runtime":"local"}),
    )?;
    sandbox.call("project_repo_add", json!({"project":project,"path":repo}))?;
    let task=sandbox.call("submit_task",json!({"project":project,"repo":repo,"objective":"Prove storage recovery admits queued work","template":"cache-proof"}))?["id"].as_str().context("task id missing")?.to_owned();
    thread::sleep(Duration::from_secs(2));
    let held = sandbox.cli(&["inspect", &task])?;
    held_proof(&held)?;
    sandbox.call(
        "runtime_storage_configure",
        json!({"cleanup_command":["/bin/rm","-f","--",cache]}),
    )?;
    let recovered = wait(Duration::from_secs(60), || {
        let value = sandbox.call("runtime_storage_status", json!({}))?;
        Ok((value["pressure"] == false && !cache.exists()).then_some(value))
    })?;
    let done = wait(Duration::from_secs(30), || {
        let value = sandbox.cli(&["inspect", &task])?;
        Ok((value["task"]["status"] == "succeeded").then_some(value))
    })?;
    let proof = recovery_proof(allocated, &task, &held, &recovered, &done)?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, &proof)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(output)
        .map_err(|_| anyhow!("cannot save storage proof"))?;
    Ok(proof)
}
#[cfg(test)]
#[path = "storage_canary_tests.rs"]
mod tests;
