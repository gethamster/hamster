use super::{docker::Docker, *};
const TEMPLATE: &str = r#"name="fault-worker"
version="1"
[[steps]]
id="edit"
kind="agent"
scope=["change.txt"]
instructions="Write the bounded fixture change"
"#;
const AGENT: &str =
    "#!/bin/sh\ncat >/dev/null\nprintf 'preserved edit\\n' > change.txt\nexec sleep 300\n";
fn wait(docker: &Docker, task: &str, predicate: impl Fn(&Value) -> bool) -> Result<Value> {
    let started = Instant::now();
    loop {
        let value = docker.call("inspect", json!({"task":task}))?;
        if predicate(&value) {
            return Ok(value);
        }
        ensure!(
            started.elapsed() < Duration::from_secs(30),
            "fixture worker stage exceeded bound"
        );
        thread::sleep(Duration::from_millis(100));
    }
}
fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("fixture response identity missing"))
}
fn initialize(directory: &Path) -> Result<()> {
    for name in ["repo", "data", "home"] {
        let path = directory.join(name);
        if path.exists() {
            ensure!(
                path.is_dir() && !fs::symlink_metadata(&path)?.file_type().is_symlink(),
                "worker fixture path unsafe"
            );
            fs::remove_dir_all(path)?;
        }
    }
    let repo = directory.join("repo");
    fs::create_dir_all(repo.join(".horde/templates"))?;
    fs::create_dir_all(directory.join("config/horde"))?;
    fs::write(repo.join(".horde/templates/fault-worker.toml"), TEMPLATE)?;
    fs::write(repo.join("base.txt"), "fixture base\n")?;
    fs::write(directory.join("agent"), AGENT)?;
    fs::set_permissions(directory.join("agent"), fs::Permissions::from_mode(0o755))?;
    fs::write(
        directory.join("config/horde/config.toml"),
        "concurrency=1\nautonomy=true\nallow_commands=true\nstep_budget_seconds=45\n[providers.codex]\nauth_mode=\"api\"\n[executors.worker]\nprovider=\"codex\"\nprogram=\"/fixture/agent\"\n[delivery]\nenabled=false\n",
    )?;
    Ok(())
}
fn start(directory: &Path, docker: &Docker, image: &str) -> Result<()> {
    initialize(directory)?;
    let mount = format!("type=bind,source={},target=/fixture", directory.display());
    ensure!(
        !mount.contains(',') || mount.matches(',').count() == 2,
        "invalid fixture mount path"
    );
    let label = format!("{OWNER}={}", docker.name);
    Docker::command(&[
        "run",
        "-d",
        "--pull=never",
        "--name",
        &docker.name,
        "--label",
        &label,
        "--network=none",
        "--user=0:0",
        "--cpus=1",
        "--memory=512m",
        "--pids-limit=128",
        "--mount",
        &mount,
        "--env",
        "XDG_CONFIG_HOME=/fixture/config",
        "--env",
        "HOME=/fixture/home",
        "--env",
        "HORDE_TRUSTED_LOCAL_RECOVERY=1",
        "--entrypoint",
        "/bin/sh",
        image,
        "-c",
        "mkdir -p /fixture/home; cd /fixture/repo; git init -q -b main; git config user.email fixture@localhost; git config user.name Fixture; git add .; git commit -qm initial; exec horde --data-dir /fixture/data daemon",
    ])?;
    let started = Instant::now();
    loop {
        if docker.call("runtime_status", json!({})).is_ok() {
            return Ok(());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(20),
            "fixture daemon unavailable"
        );
        thread::sleep(Duration::from_millis(100));
    }
}
fn exercise_inner(directory: &Path, owner: &str, image: &str, docker: &Docker) -> Result<Value> {
    start(directory, docker, image)?;
    let account = docker.call("account_create", json!({"name":"fault-account","provider":"codex","auth_mode":"api","base_url":"https://api.openai.com/v1","concurrency":1}))?;
    let account_id = text(&account, "id")?.to_owned();
    private_json(
        &directory.join("credential.json"),
        &json!({"kind":"api_key","secret":uuid::Uuid::new_v4().simple().to_string(),"expires_at":null,"metadata":{}}),
    )?;
    docker.call(
        "account_credential_set",
        json!({"account":account_id,"credential_file":"/fixture/credential.json"}),
    )?;
    let request = json!({"objective":"bounded fixture edit", "repo":"/fixture/repo", "template":"fault-worker", "request_id":format!("{owner}-submit"), "thread_id":format!("{owner}-thread"), "brief_id":format!("{owner}-brief")});
    let submitted = docker.call("submit_task", request.clone())?;
    let task = text(&submitted, "id")?.to_owned();
    ensure!(
        docker.call("submit_task", request.clone())?["id"] == task,
        "lost submission response duplicated Run"
    );
    let mut changed = request;
    changed["objective"] = json!("changed replay");
    ensure!(
        docker.call("submit_task", changed).is_err(),
        "changed idempotent submission accepted"
    );
    let active = wait(docker, &task, |v| {
        v["attempts"].as_array().is_some_and(|a| {
            a.iter()
                .any(|a| a["state"] == "running" && a["pid"].is_i64())
        })
    })?;
    let reserved = docker.call("account_inspect", json!({"account":account_id}))?;
    ensure!(
        reserved["active"] == 1,
        "fixture worker did not acquire account reservation"
    );
    private_json(&directory.join("account-before-fault.json"), &reserved)?;
    let attempt = active["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["state"] == "running" && a["pid"].is_i64())
        .unwrap();
    let pid = attempt["pid"].as_i64().unwrap();
    ensure!(pid > 1, "invalid fixture worker pid");
    let worker_id = text(attempt, "worker")?.to_owned();
    let worker = active["workers"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("worker evidence absent"))?
        .iter()
        .find(|w| w["id"] == worker_id)
        .ok_or_else(|| anyhow::anyhow!("worker identity absent"))?;
    let workspace = text(worker, "workspace")?.to_owned();
    ensure!(
        workspace.starts_with("/fixture/data/"),
        "worker escaped disposable fixture"
    );
    let started = Instant::now();
    while docker
        .exec(&["test", "-f", &format!("{workspace}/change.txt")])
        .is_err()
    {
        ensure!(
            started.elapsed() < Duration::from_secs(10),
            "fixture edit unavailable"
        );
        thread::sleep(Duration::from_millis(100));
    }
    private_json(&directory.join("worker-before-fault.json"), &active)?;
    docker.exec(&["kill", "-KILL", &pid.to_string()])?;
    let failed = wait(docker, &task, |v| {
        v["task"]["status"] == "failed" || v["task"]["status"] == "blocked"
    })?;
    ensure!(
        failed["attempts"]
            .as_array()
            .is_some_and(|a| a.iter().any(|a| a["state"] == "failed")),
        "worker failure lacks attempt evidence"
    );
    private_json(&directory.join("worker-after-fault.json"), &failed)?;
    docker.call("reconcile_worker", json!({"task":task,"worker":worker_id}))?;
    let worker_head =
        String::from_utf8(docker.exec(&["git", "-C", &workspace, "rev-parse", "HEAD"])?)?
            .trim()
            .to_owned();
    let summary = docker.call("summary", json!({"task":task}))?["run"].clone();
    let head = summary["head_sha"]
        .as_str()
        .or(summary["head_commit_sha"].as_str())
        .ok_or_else(|| anyhow::anyhow!("Run head absent"))?;
    let recovery = json!({"task":task,"step":"edit","expected_worker_head":worker_head,"expected_run_head":head,"validation":["test","-f","change.txt"],"idempotency_key":format!("{owner}-recover")});
    let recovered = docker.call("run_recover_step", recovery.clone())?;
    ensure!(
        docker.call("run_recover_step", recovery)? == recovered,
        "recovery replay changed identity"
    );
    let final_state = docker.call("inspect", json!({"task":task}))?;
    let released = docker.call("account_inspect", json!({"account":account_id}))?;
    ensure!(
        released["active"] == 0,
        "recovered fixture worker retained account reservation"
    );
    private_json(&directory.join("account-after-recovery.json"), &released)?;
    ensure!(
        final_state["task"]["id"] == task
            && final_state["attempts"]
                .as_array()
                .is_some_and(|a| a.len() == 1),
        "recovery replaced Run or attempt history"
    );
    private_json(&directory.join("worker-after-recovery.json"), &final_state)?;
    Ok(
        json!({"verified":true,"run_id":task,"worker_id":worker_id,"attempt_id":attempt["id"],"recovery":recovered,"submission_replay_verified":true,"account_reservations_released":true,"account_before":reserved,"account_after":released,"model_provider_used":false}),
    )
}
pub(super) fn exercise(directory: &Path, owner: &str, image: &str) -> Result<Value> {
    let docker = Docker::new(owner, owner);
    docker.cleanup()?;
    let result = exercise_inner(directory, owner, image, &docker);
    let cleanup = docker.cleanup();
    cleanup?;
    result
}
