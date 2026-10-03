//! Real HTTP reservations against a disposable pinned admission service.
use super::{docker::Docker, *};
use reqwest::blocking::Client;
fn request(
    client: &Client,
    origin: &str,
    token: &str,
    method: &str,
    path: &str,
    payload: Option<&Value>,
) -> Result<Value> {
    let mut request = client
        .request(method.parse()?, format!("{origin}{path}"))
        .bearer_auth(token);
    if let Some(value) = payload {
        request = request.json(value);
    }
    let response = request
        .send()
        .map_err(|_| anyhow::anyhow!("fixture admission request failed"))?;
    ensure!(
        response.status().is_success(),
        "fixture admission request rejected"
    );
    response
        .json()
        .map_err(|_| anyhow::anyhow!("fixture admission response invalid"))
}
fn identity(owner: &str, key: &str) -> Value {
    json!({"schema_version":1,"idempotency_key":format!("{owner}-{key}"),"scope":"local","project_id":owner,"run_id":format!("{owner}-run"),"built_commit":"a".repeat(40),"recipe_hash":"b".repeat(64),"estimated_publish_bytes":60})
}
fn origin(docker: &Docker) -> Result<String> {
    let value = docker.inspect()?;
    let port = &value["NetworkSettings"]["Ports"]["8092/tcp"][0];
    ensure!(
        port["HostIp"] == "127.0.0.1",
        "fixture admission port is not loopback"
    );
    let number: u16 = port["HostPort"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("fixture admission port absent"))?
        .parse()?;
    Ok(format!("http://127.0.0.1:{number}"))
}
fn wait(client: &Client, origin: &str) -> Result<()> {
    let start = Instant::now();
    loop {
        if client
            .get(format!("{origin}/healthz"))
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        ensure!(
            start.elapsed() < Duration::from_secs(15),
            "fixture admission unavailable"
        );
        thread::sleep(Duration::from_millis(100));
    }
}
fn inner(directory: &Path, owner: &str, image: &str, docker: &Docker) -> Result<Value> {
    let path = directory.join("admission");
    fs::create_dir_all(path.join("registry"))?;
    let ledger = path.join("ledger");
    if ledger.exists() {
        ensure!(
            ledger.is_dir() && !fs::symlink_metadata(&ledger)?.file_type().is_symlink(),
            "admission fixture ledger unsafe"
        );
        fs::remove_dir_all(&ledger)?;
    }
    fs::create_dir_all(path.join("ledger"))?;
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    fs::write(path.join("token"), &token)?;
    fs::set_permissions(path.join("token"), fs::Permissions::from_mode(0o600))?;
    private_json(
        &path.join("config.json"),
        &json!({"schema_version":1,"listen":"0.0.0.0:8092","scope":"local","token_file":"/fixture/token","registry_root":"/registry","ledger_dir":"/ledger","max_registry_bytes":100,"min_free_bytes":0,"lease_seconds":60}),
    )?;
    let rootmount = format!(
        "type=bind,source={},target=/fixture,readonly",
        path.display()
    );
    let registrymount = format!(
        "type=bind,source={},target=/registry,readonly",
        path.join("registry").display()
    );
    let ledgermount = format!(
        "type=bind,source={},target=/ledger",
        path.join("ledger").display()
    );
    ensure!(
        !path.to_string_lossy().contains(','),
        "invalid fixture mount path"
    );
    Docker::command(&[
        "run",
        "-d",
        "--pull=never",
        "--name",
        &docker.name,
        "--label",
        &format!("{OWNER}={owner}"),
        "--user=0:0",
        "--memory=128m",
        "--cpus=0.5",
        "--pids-limit=64",
        "--publish",
        "127.0.0.1::8092",
        "--mount",
        &rootmount,
        "--mount",
        &registrymount,
        "--mount",
        &ledgermount,
        "--entrypoint",
        "/usr/local/bin/system-admission",
        image,
        "serve",
        "--config",
        "/fixture/config.json",
    ])?;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?;
    let base = origin(docker)?;
    wait(&client, &base)?;
    ensure!(
        client
            .post(format!("{base}/v1/reservations"))
            .json(&identity(owner, "unauth"))
            .send()?
            .status()
            .as_u16()
            == 401,
        "fixture admission authorization missing"
    );
    let values = thread::scope(|scope| {
        let jobs: Vec<_> = (0..4)
            .map(|i| {
                let client = &client;
                let base = &base;
                let token = &token;
                scope.spawn(move || {
                    request(
                        client,
                        base,
                        token,
                        "POST",
                        "/v1/reservations",
                        Some(&identity(owner, &format!("compete-{i}"))),
                    )
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| {
                job.join()
                    .map_err(|_| anyhow::anyhow!("fixture request thread failed"))?
            })
            .collect::<Result<Vec<_>>>()
    })?;
    let admitted: Vec<_> = values.iter().filter(|v| v["state"] == "admitted").collect();
    ensure!(
        admitted.len() == 1 && values.iter().filter(|v| v["state"] == "held").count() == 3,
        "concurrent reservations exceeded capacity"
    );
    let first = admitted[0];
    let id = first["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("reservation identity missing"))?;
    ensure!(
        request(
            &client,
            &base,
            &token,
            "POST",
            "/v1/reservations",
            Some(&first["identity"])
        )?["id"]
            == id,
        "reservation replay changed identity"
    );
    let mut changed = first["identity"].clone();
    changed["run_id"] = json!("changed");
    ensure!(
        client
            .post(format!("{base}/v1/reservations"))
            .bearer_auth(&token)
            .json(&changed)
            .send()?
            .status()
            .is_client_error(),
        "changed reservation identity accepted"
    );
    Docker::command(&["restart", "-t", "1", &docker.name])?;
    let base = origin(docker)?;
    wait(&client, &base)?;
    ensure!(
        request(
            &client,
            &base,
            &token,
            "GET",
            &format!("/v1/reservations/{id}"),
            None
        )?["id"]
            == id,
        "restart lost durable reservation"
    );
    let deadline = first["lease_expiry"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("reservation expiry absent"))?;
    let started = Instant::now();
    while chrono::Utc::now().timestamp() as u64 <= deadline {
        ensure!(
            started.elapsed() < Duration::from_secs(65),
            "reservation expiry exceeded bound"
        );
        thread::sleep(Duration::from_millis(200));
    }
    let expired = request(
        &client,
        &base,
        &token,
        "GET",
        &format!("/v1/reservations/{id}"),
        None,
    )?;
    ensure!(
        expired["state"] == "expired",
        "expired reservation still admitted"
    );
    let recovered = request(
        &client,
        &base,
        &token,
        "POST",
        "/v1/reservations",
        Some(&identity(owner, "after-expiry")),
    )?;
    ensure!(
        recovered["state"] == "admitted",
        "expired reservation failed to release capacity"
    );
    let recovered_id = recovered["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("reservation identity absent"))?;
    request(
        &client,
        &base,
        &token,
        "POST",
        &format!("/v1/reservations/{recovered_id}/release"),
        Some(&json!({})),
    )?;
    fs::write(path.join("registry/pressure"), vec![0u8; 101])?;
    let pressure = request(
        &client,
        &base,
        &token,
        "POST",
        "/v1/reservations",
        Some(&identity(owner, "pressure")),
    )?;
    ensure!(
        pressure["state"] == "held",
        "registry pressure allowed new publication"
    );
    fs::remove_file(path.join("registry/pressure"))?;
    Ok(
        json!({"verified":true,"concurrent_receipts":values,"expired_receipt":expired,"recovered_receipt":recovered,"pressure_receipt":pressure,"restart_preserved_identity":true,"registry_mount_read_only":true}),
    )
}
fn existing_reuse(
    state: &Path,
    directory: &Path,
    owner: &str,
    image: &str,
    images: &Value,
    foundations: &Value,
) -> Result<Value> {
    let source: Value =
        serde_json::from_slice(&fs::read(state.join("acceptance/local-first.json"))?)?;
    let fixture = super::releases::Fixture::new(directory, owner, &source["projects"]["hello"])?;
    let docker = Docker::new(&format!("{owner}-admission-reuse"), owner);
    docker.cleanup()?;
    let result = (|| -> Result<Value> {
        let provenance = fixture.topology(foundations, &state.join("repositories/hello"))?;
        fixture.repo(&state.join("repositories/hello"), "admission-reuse")?;
        let release = fixture.start(
            images["images"]["release"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Releases digest missing"))?,
            "admission-reuse",
            "/healthz",
        )?;
        let path = directory.join("admission-reuse");
        fs::create_dir_all(path.join("ledger"))?;
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        fs::write(path.join("token"), &token)?;
        fs::set_permissions(path.join("token"), fs::Permissions::from_mode(0o600))?;
        private_json(
            &path.join("config.json"),
            &json!({"schema_version":1,"listen":"0.0.0.0:8092","scope":"local","token_file":"/fixture/token","registry_root":"/registry","ledger_dir":"/ledger","max_registry_bytes":100,"min_free_bytes":0,"lease_seconds":60}),
        )?;
        let fixture_mount = format!(
            "type=bind,source={},target=/fixture,readonly",
            path.display()
        );
        let registry_mount = format!(
            "type=bind,source={},target=/registry,readonly",
            fixture.directory.join("registry-data").display()
        );
        let ledger_mount = format!(
            "type=bind,source={},target=/ledger",
            path.join("ledger").display()
        );
        ensure!(
            !path.to_string_lossy().contains(','),
            "invalid reuse fixture mount path"
        );
        Docker::command(&[
            "run",
            "-d",
            "--pull=never",
            "--name",
            &docker.name,
            "--label",
            &format!("{OWNER}={owner}"),
            "--user=0:0",
            "--memory=128m",
            "--pids-limit=64",
            "--publish",
            "127.0.0.1::8092",
            "--mount",
            &fixture_mount,
            "--mount",
            &registry_mount,
            "--mount",
            &ledger_mount,
            "--entrypoint",
            "/usr/local/bin/system-admission",
            image,
            "serve",
            "--config",
            "/fixture/config.json",
        ])?;
        let client = super::release_support::http()?;
        let base = origin(&docker)?;
        wait(&client, &base)?;
        let held = request(
            &client,
            &base,
            &token,
            "POST",
            "/v1/reservations",
            Some(&identity(owner, "published-pressure")),
        )?;
        ensure!(
            held["state"] == "held",
            "populated fixture registry permitted new publication under pressure"
        );
        let preview = super::release_support::post(
            &client,
            &release,
            &fixture.token,
            "/v1/previews",
            &fixture.preview_request("admission-reuse")?,
        )?;
        ensure!(
            preview["state"] == "ready" && preview["artifact_digest"] == fixture.artifact,
            "publication pressure blocked healthy existing-digest deployment"
        );
        let after = request(
            &client,
            &base,
            &token,
            "POST",
            "/v1/reservations",
            Some(&identity(owner, "published-pressure")),
        )?;
        ensure!(
            after["state"] == "held" && after["id"] == held["id"],
            "existing digest unexpectedly consumed or replaced publication reservation"
        );
        let evidence = json!({"verified":true,"provenance":provenance,"reservation_before":held,"reservation_after":after,"preview":preview,"existing_digest_reuse_verified":true});
        private_json(&path.join("result.json"), &evidence)?;
        Ok(evidence)
    })();
    docker.cleanup()?;
    fixture.cleanup()?;
    result
}
pub(super) fn exercise(
    state: &Path,
    directory: &Path,
    owner: &str,
    image: &str,
    images: &Value,
    foundations: &Value,
) -> Result<Value> {
    let docker = Docker::new(&format!("{owner}-admission"), owner);
    docker.cleanup()?;
    let result = inner(directory, owner, image, &docker);
    docker.cleanup()?;
    let mut result = result?;
    result["existing_digest_reuse"] =
        existing_reuse(state, directory, owner, image, images, foundations)?;
    result["existing_digest_reuse_verified"] = json!(true);
    Ok(result)
}
