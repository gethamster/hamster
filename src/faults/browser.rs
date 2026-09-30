//! Browser authorization and lost-write evidence from private pinned services.
use super::{docker::Docker, release_support::*, *};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::blocking::{Client, Response};
const ORIGIN: &str = "http://local.localhost:17400";
struct BrowserFixture {
    dir: std::path::PathBuf,
    owner: String,
    network: String,
    daemon: Docker,
    bridge: Docker,
    sidecar: Docker,
    user: String,
    agent: String,
    bridge_token: String,
    release: super::releases::Fixture,
}
impl BrowserFixture {
    fn new(root: &Path, owner: &str, source: &Value) -> Result<Self> {
        let dir = root.join("browser");
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let name = |s: &str| format!("{owner}-{s}");
        Ok(Self {
            dir,
            owner: owner.into(),
            network: name("release-net"),
            daemon: Docker::new(&name("browser-horde"), owner),
            bridge: Docker::new(&name("browser-bridge"), owner),
            sidecar: Docker::new(&name("browser-runs"), owner),
            user: STANDARD.encode(secret()),
            agent: STANDARD.encode(secret()),
            bridge_token: STANDARD.encode(secret()),
            release: super::releases::Fixture::new(root, owner, source)?,
        })
    }
    fn cleanup(&self) -> Result<()> {
        self.sidecar.cleanup()?;
        self.bridge.cleanup()?;
        self.daemon.cleanup()?;
        self.release.cleanup()?;
        Ok(())
    }
    fn start(&self, state: &Path, images: &Value, foundations: &Value) -> Result<String> {
        self.cleanup()?;
        self.release
            .topology(foundations, &state.join("repositories/hello"))?;
        self.release
            .repo(&state.join("repositories/hello"), "browser-run")?;
        self.release.start(
            field(&images["images"], "release")?,
            "browser-run",
            "/healthz",
        )?;
        for path in ["data", "repo", "home"] {
            let path = self.dir.join(path);
            if path.exists() {
                ensure!(
                    path.is_dir() && !fs::symlink_metadata(&path)?.file_type().is_symlink(),
                    "browser fixture path unsafe"
                );
                fs::remove_dir_all(path)?;
            }
        }
        for path in [
            "data",
            "runs",
            "repo/.horde/templates",
            "config/horde",
            "home",
        ] {
            fs::create_dir_all(self.dir.join(path))?;
        }
        fs::write(
            self.dir.join("config/horde/config.toml"),
            "concurrency=1\nautonomy=true\ndefault_template=\"fault-browser\"\n[executors.worker]\nprovider=\"simulated\"\n[executors.reviewer]\nprovider=\"simulated\"\n[delivery]\nenabled=false\n",
        )?;
        fs::write(
            self.dir.join("repo/.horde/templates/fault-browser.toml"),
            "name=\"fault-browser\"\nversion=\"1\"\n[[steps]]\nid=\"implement\"\nkind=\"agent\"\nscope=[\".\"]\ninstructions=\"Exercise fixture-only lifecycle without model calls or source edits\"\n",
        )?;
        for suffix in ["runs.sqlite", "runs.sqlite-wal", "runs.sqlite-shm"] {
            let path = self.dir.join("runs").join(suffix);
            if path.exists() {
                ensure!(
                    !fs::symlink_metadata(&path)?.file_type().is_symlink(),
                    "fixture DB path unsafe"
                );
                fs::remove_file(path)?;
            }
        }
        let deliver = field(&images["images"], "deliver")?;
        let bridge = field(&images["images"], "deliver-bridge")?;
        let runs = field(&images["images"], "discover-runs")?;
        for image in [deliver, bridge, runs] {
            pinned_image(image)?;
        }
        let mount = format!("type=bind,source={},target=/fixture", self.dir.display());
        ensure!(
            !self.dir.to_string_lossy().contains(','),
            "invalid browser fixture path"
        );
        let label = format!("{OWNER}={}", self.owner);
        let git_mount = format!(
            "type=bind,source={},target=/git",
            self.release.directory.display()
        );
        let attest = format!(
            "HORDE_RUN_ATTESTATION_KEY={}",
            STANDARD.encode(&self.release.checkpoint_key)
        );
        let init = format!(
            "cd /fixture/repo; test -d .git || {{ git init -qb main; git config user.email fixture@localhost; git config user.name Fixture; git remote add origin /git/browser-run.git; }}; git fetch origin {}; git reset --hard {}; exec horde --data-dir /fixture/data daemon",
            self.release.commit, self.release.commit
        );
        Docker::command(&[
            "run",
            "-d",
            "--pull=never",
            "--name",
            &self.daemon.name,
            "--label",
            &label,
            "--network=none",
            "--user=0:0",
            "--memory=256m",
            "--pids-limit=128",
            "--mount",
            &mount,
            "--mount",
            &git_mount,
            "--env",
            &attest,
            "--env",
            "XDG_CONFIG_HOME=/fixture/config",
            "--env",
            "HOME=/fixture/home",
            "--entrypoint",
            "/bin/sh",
            deliver,
            "-c",
            &init,
        ])?;
        let started = Instant::now();
        while self.daemon.call("runtime_status", json!({})).is_err() {
            ensure!(
                started.elapsed() < Duration::from_secs(20),
                "browser fixture Horde unavailable"
            );
            thread::sleep(Duration::from_millis(100));
        }
        private_json(
            &self.dir.join("bridge.json"),
            &json!({"projects":[{"project_id":"default","token_sha256":format!("{:x}",Sha256::digest(self.bridge_token.as_bytes()))}]}),
        )?;
        Docker::command(&[
            "run",
            "-d",
            "--pull=never",
            "--name",
            &self.bridge.name,
            "--label",
            &label,
            "--network",
            &self.network,
            "--network-alias",
            "deliver-bridge",
            "--user=0:0",
            "--memory=128m",
            "--pids-limit=64",
            "--mount",
            &mount,
            "--env",
            "HORDE_BRIDGE_CONFIG=/fixture/bridge.json",
            "--env",
            "HORDE_BRIDGE_DATA_DIR=/fixture/data",
            "--env",
            "HORDE_BRIDGE_LISTEN=0.0.0.0:8090",
            bridge,
        ])?;
        let env = format!(
            "ADAM_LOCAL_MODE=loopback-compose\nADAM_LOCAL_SUBJECT=fixture-user\nADAM_LOCAL_TOKEN={}\nADAM_RUNS_AGENT_TOKEN={}\nADAM_RUNS_GRANTS_JSON={}\nADAM_RUNS_PROJECT_REPOSITORIES_JSON={}\nADAM_RUNS_DATABASE=/fixture/runs/runs.sqlite\nADAM_RUNS_ACCEPTANCE_HMAC_KEY={}\nADAM_BROWSER_PUBLIC_ORIGIN={ORIGIN}\nADAM_LOCAL_SESSION_TTL_SECONDS=30\nADAM_RUNS_BIND=0.0.0.0:8080\nADAM_RUNS_HORDE_BRIDGE_URL=http://deliver-bridge:8090\nADAM_RUNS_HORDE_PROJECT_TOKENS_JSON={}\nADAM_RUNS_RELEASES_API_URL=http://release:8082\nADAM_RUNS_RELEASES_API_TOKEN={}\n",
            self.user,
            self.agent,
            json!([{"subject":"fixture-user","tenant_id":"default","project_id":"default","roles":["operator","approver","release"]}]),
            json!([{"tenant_id":"default","project_id":"default","repo":"/fixture/repo"},{"tenant_id":"default","project_id":"foreign","repo":"/fixture/foreign"}]),
            STANDARD.encode(&self.release.acceptance_key),
            json!({"default":self.bridge_token}),
            self.release.token
        );
        fs::write(self.dir.join("sidecar.env"), env)?;
        fs::set_permissions(
            self.dir.join("sidecar.env"),
            fs::Permissions::from_mode(0o600),
        )?;
        Docker::command(&[
            "run",
            "-d",
            "--pull=never",
            "--name",
            &self.sidecar.name,
            "--label",
            &label,
            "--network",
            &self.network,
            "--user=0:0",
            "--memory=256m",
            "--pids-limit=128",
            "--publish",
            "127.0.0.1::8080",
            "--mount",
            &mount,
            "--env-file",
            self.dir.join("sidecar.env").to_str().unwrap(),
            runs,
        ])?;
        let base = port(&self.sidecar, 8080)?;
        wait_ready(&http()?, &base, "/healthz")?;
        Ok(base)
    }
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("browser fixture image absent"))
}
fn value(response: Response) -> Result<Value> {
    ensure!(
        response.status().is_success(),
        "browser fixture request rejected"
    );
    let mut bytes = Vec::new();
    response.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "browser fixture response oversized"
    );
    Ok(serde_json::from_slice(&bytes)?)
}
fn login(client: &Client, base: &str, f: &BrowserFixture) -> Result<(String, Value)> {
    let response = client
        .post(format!("{base}/internal/browser/login"))
        .bearer_auth(&f.agent)
        .json(&json!({"token":f.user,"origin":ORIGIN}))
        .send()?;
    ensure!(
        response.status().is_success(),
        "browser fixture login rejected"
    );
    let cookie = response
        .headers()
        .get("set-cookie")
        .ok_or_else(|| anyhow::anyhow!("browser fixture cookie absent"))?
        .to_str()?
        .split(';')
        .next()
        .unwrap_or("")
        .to_owned();
    Ok((cookie, value(response)?["csrf_token"].clone()))
}
fn delivery(
    client: &Client,
    base: &str,
    agent: &str,
    cookie: &str,
    op: &str,
    payload: &Value,
) -> Result<Response> {
    Ok(client
        .post(format!("{base}/internal/browser/delivery/{op}"))
        .bearer_auth(agent)
        .header("cookie", cookie)
        .json(payload)
        .send()?)
}
fn browser_request(method: &str, csrf: &Value, data: Value) -> Value {
    json!({"method":method,"origin":ORIGIN,"csrf_token":csrf,"session_id":"fixture-conversation","data":data})
}
fn operator_snapshot(client: &Client, base: &str, f: &BrowserFixture) -> Result<Value> {
    value(
        client
            .get(format!("{base}/adam/v1/conversations/fixture-conversation"))
            .bearer_auth(&f.user)
            .query(&[("tenant_id", "default"), ("project_id", "default")])
            .send()?,
    )
}
fn wait_operation(client: &Client, base: &str, f: &BrowserFixture, key: &str) -> Result<Value> {
    let started = Instant::now();
    loop {
        let snapshot = operator_snapshot(client, base, f)?;
        if let Some(operation) = snapshot["operations"].as_array().and_then(|items| {
            items
                .iter()
                .find(|v| v["idempotency_key"] == key || v["operation_key"] == key)
        }) && (operation["state"] == "succeeded" || operation["state"] == "unknown")
        {
            return Ok(operation.clone());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(30),
            "browser mutation did not produce a bounded durable result"
        );
        thread::sleep(Duration::from_millis(100));
    }
}
fn healthy_preview(client: &Client, base: &str, f: &BrowserFixture, run: &str) -> Result<Value> {
    let started = Instant::now();
    loop {
        let inspected = f.daemon.call("inspect", json!({"task":run}))?;
        if inspected["task"]["status"] == "succeeded"
            && inspected["workers"]
                .as_array()
                .is_some_and(|workers| workers.iter().any(|worker| worker["status"] == "idle"))
        {
            break;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(20),
            "fixture implementation worker unavailable"
        );
        thread::sleep(Duration::from_millis(100));
    }
    f.daemon.call("run_checkpoint", json!({"task":run,"expected_head":f.release.commit,"expected_main_head":f.release.main,"validation":["true"],"artifact_digest":f.release.artifact,"build_id":"existing-fixture-artifact","idempotency_key":"fixture-checkpoint"}))?;
    f.daemon.call(
        "run_publish",
        json!({"task":run,"expected_head":f.release.commit}),
    )?;
    let started = Instant::now();
    loop {
        let snapshot = operator_snapshot(client, base, f)?;
        if snapshot["run"]["preview"]["stale"] == false
            && snapshot["run"]["preview_error"].is_null()
            && snapshot["run"]["preview"]["artifact_digest"] == f.release.artifact
        {
            private_json(&f.dir.join("healthy-preview.json"), &snapshot)?;
            return Ok(snapshot);
        }
        ensure!(
            started.elapsed() < Duration::from_secs(50),
            "healthy browser fixture preview unavailable"
        );
        thread::sleep(Duration::from_millis(200));
    }
}
fn displayed_checkpoint(snapshot: &Value, key: &str) -> Value {
    let run = &snapshot["run"];
    json!({"idempotency_key":key,"commit_sha":run["commit_sha"],"validation_id":run["validation_id"],"preview_id":run["preview"]["preview_id"],"artifact_digest":run["preview"]["artifact_digest"]})
}
fn inner(f: &BrowserFixture, state: &Path, images: &Value, foundations: &Value) -> Result<Value> {
    let base = f.start(state, images, foundations)?;
    let client = http()?;
    let (cookie, csrf) = login(&client, &base, f)?;
    let selected = json!({"tenant_id":"default","project_id":"default"});
    let missing = delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "context",
        &browser_request("POST", &Value::Null, selected.clone()),
    )?
    .status()
    .as_u16();
    ensure!(missing == 403, "missing CSRF permitted browser mutation");
    let mut foreign = browser_request("POST", &csrf, selected.clone());
    foreign["origin"] = json!("https://foreign.example");
    let origin = delivery(&client, &base, &f.agent, &cookie, "context", &foreign)?
        .status()
        .as_u16();
    ensure!(origin == 403, "foreign origin permitted browser mutation");
    let context = value(delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "context",
        &browser_request("POST", &csrf, selected),
    )?)?;
    let projects = value(delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "projects",
        &browser_request("GET", &Value::Null, json!({})),
    )?)?;
    ensure!(
        projects["projects"]
            .as_array()
            .is_some_and(|p| p.len() == 1 && p[0]["project_id"] == "default"),
        "project selector exposed ungranted project"
    );
    let denied = delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "context",
        &browser_request(
            "POST",
            &csrf,
            json!({"tenant_id":"default","project_id":"foreign"}),
        ),
    )?
    .status()
    .as_u16();
    ensure!(denied == 403, "crossproject browser binding allowed");
    let restored = value(delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "snapshot",
        &browser_request("GET", &Value::Null, json!({})),
    )?)?;
    ensure!(
        context["association"] == restored["association"],
        "browser reload changed Thread/Brief association"
    );
    let submission = json!({"subject":"fixture-user","session_id":"fixture-conversation","tenant_id":"default","project_id":"default","objective":"bounded simulated fixture work","idempotency_key":format!("{}-browser-submit",f.owner)});
    let lost = super::lost_response::discard(
        &client,
        &base,
        &f.agent,
        "/internal/v1/conversation-submit",
        &submission,
    )?;
    let started = Instant::now();
    let submitted = loop {
        let response = value(
            client
                .post(format!("{base}/internal/v1/conversation-submit"))
                .bearer_auth(&f.agent)
                .json(&submission)
                .send()?,
        )?;
        if response["run"]["state"] == "submitted" {
            break response;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(20),
            "fixture browser submission unavailable"
        );
        thread::sleep(Duration::from_millis(100));
    };
    ensure!(
        lost["run"]["run_id"] == submitted["run"]["run_id"] || lost["run"]["run_id"].is_null(),
        "submission lost-response replay changed identity"
    );
    let mut changed_submission = submission.clone();
    changed_submission["objective"] = json!("changed fixture submission");
    ensure!(
        client
            .post(format!("{base}/internal/v1/conversation-submit"))
            .bearer_auth(&f.agent)
            .json(&changed_submission)
            .send()?
            .status()
            .as_u16()
            == 409,
        "changed submission replay accepted"
    );
    let snapshot = value(delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "snapshot",
        &browser_request("GET", &Value::Null, json!({})),
    )?)?;
    let run = field(&submitted["run"], "run_id")?;
    let tasks = f.daemon.call("list_tasks", json!({"project":"default"}))?;
    ensure!(
        tasks
            .as_array()
            .is_some_and(|tasks| tasks.len() == 1 && tasks[0]["id"] == run),
        "lost browser submission created more than one durable Run"
    );
    ensure!(
        snapshot["association"]["run_id"] == run,
        "reload did not retain submitted Run"
    );
    let ready = healthy_preview(&client, &base, f, run)?;
    let (cookie, csrf) = login(&client, &base, f)?;
    let mut stale = displayed_checkpoint(&ready, "fixture-stale-accept");
    stale["commit_sha"] = json!("0".repeat(40));
    value(delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "accept",
        &browser_request("POST", &csrf, stale),
    )?)?;
    let stale_result = wait_operation(&client, &base, f, "fixture-stale-accept")?;
    ensure!(
        stale_result["state"] == "unknown" && stale_result["result"]["status"] == 409,
        "stale browser acceptance was not held"
    );
    ensure!(
        operator_snapshot(&client, &base, f)?["acceptance"].is_null(),
        "stale browser control created acceptance"
    );
    let main = git(
        &f.release.directory.join("browser-run.git"),
        &["rev-parse", "refs/heads/main"],
    )?;
    let stale_promotion = json!({"idempotency_key":"fixture-stale-promotion","acceptance_idempotency_key":"fixture-stale-accept","expected_main_head":f.release.main});
    value(delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "promote",
        &browser_request("POST", &csrf, stale_promotion),
    )?)?;
    let held_promotion = wait_operation(&client, &base, f, "fixture-stale-promotion")?;
    ensure!(
        held_promotion["state"] == "unknown"
            && git(
                &f.release.directory.join("browser-run.git"),
                &["rev-parse", "refs/heads/main"]
            )? == main,
        "stale promotion moved protected main"
    );
    let mut feedback = displayed_checkpoint(&ready, "fixture-feedback-write");
    feedback["message"] = json!("bounded fixture feedback");
    let payload = browser_request("POST", &csrf, feedback.clone());
    let lost_feedback = super::lost_response::discard_with_cookie(
        &client,
        &base,
        &f.agent,
        "/internal/browser/delivery/feedback",
        &payload,
        Some(&cookie),
    )?;
    let uncertain_reload = value(delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "snapshot",
        &browser_request("GET", &Value::Null, json!({})),
    )?)?;
    ensure!(
        uncertain_reload["association"]["run_id"] == run
            && uncertain_reload["operations"]
                .as_array()
                .is_some_and(|ops| ops
                    .iter()
                    .any(|v| v["idempotency_key"] == "fixture-feedback-write"
                        || v["operation_key"] == "fixture-feedback-write")),
        "reload during uncertain write lost original durable operation"
    );
    let repeated = value(delivery(
        &client, &base, &f.agent, &cookie, "feedback", &payload,
    )?)?;
    let delivered = wait_operation(&client, &base, f, "fixture-feedback-write")?;
    let final_snapshot = operator_snapshot(&client, &base, f)?;
    ensure!(
        delivered["state"] == "succeeded"
            && final_snapshot["run"]["feedback"]
                .as_array()
                .is_some_and(|f| f
                    .iter()
                    .filter(|f| f["body"] == "bounded fixture feedback")
                    .count()
                    == 1),
        "lost feedback response duplicated effect"
    );
    let mut changed = feedback;
    changed["message"] = json!("changed content");
    ensure!(
        delivery(
            &client,
            &base,
            &f.agent,
            &cookie,
            "feedback",
            &browser_request("POST", &csrf, changed)
        )?
        .status()
        .as_u16()
            == 409,
        "changed feedback replay accepted"
    );
    let logout = client
        .post(format!("{base}/internal/browser/logout"))
        .bearer_auth(&f.agent)
        .header("cookie", &cookie)
        .json(&json!({"method":"POST","origin":ORIGIN,"csrf_token":csrf}))
        .send()?;
    ensure!(logout.status().is_success(), "fixture logout failed");
    let logged_out = delivery(
        &client,
        &base,
        &f.agent,
        &cookie,
        "snapshot",
        &browser_request("GET", &Value::Null, json!({})),
    )?
    .status()
    .as_u16();
    ensure!(logged_out == 401, "logged-out session still authorized");
    let (expiry_cookie, _) = login(&client, &base, f)?;
    let started = Instant::now();
    loop {
        let status = delivery(
            &client,
            &base,
            &f.agent,
            &expiry_cookie,
            "snapshot",
            &browser_request("GET", &Value::Null, json!({})),
        )?
        .status()
        .as_u16();
        if status == 401 {
            break;
        }
        ensure!(
            started.elapsed() < Duration::from_secs(35),
            "fixture session did not expire within configured TTL"
        );
        thread::sleep(Duration::from_millis(200));
    }
    let result = json!({"verified":true,"run_id":run,"association":snapshot["association"],"missing_csrf_status":missing,"foreign_origin_status":origin,"crossproject_status":denied,"logout_status":logged_out,"expiry_status":401,"lost_submission_reconciled":true,"lost_feedback_reconciled":true,"stale_controls_rejected":true,"uncertain_reload_reconciled":true,"stale_acceptance":stale_result,"stale_promotion":held_promotion,"lost_feedback_response":lost_feedback,"repeated_feedback_response":repeated,"feedback_receipt":delivered,"fixture_model_provider_used":false});
    private_json(&f.dir.join("result.json"), &result)?;
    Ok(result)
}
pub(super) fn exercise(
    state: &Path,
    root: &Path,
    owner: &str,
    images: &Value,
    foundations: &Value,
) -> Result<Value> {
    let receipt: Value =
        serde_json::from_slice(&fs::read(state.join("acceptance/local-first.json"))?)?;
    let fixture = BrowserFixture::new(root, owner, &receipt["projects"]["hello"])?;
    let result = inner(&fixture, state, images, foundations);
    fixture.cleanup()?;
    result
}
