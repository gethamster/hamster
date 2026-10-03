use super::{docker::Docker, *};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use reqwest::blocking::Client;
pub(super) fn git(path: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.current_dir(path).args(args);
    Ok(
        String::from_utf8(bounded(command, Duration::from_secs(20))?)?
            .trim()
            .to_owned(),
    )
}
pub(super) fn signed(value: &Value, key: &[u8], domain: &[u8]) -> Result<(String, String)> {
    let bytes = serde_json::to_vec(value)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key)?;
    mac.update(domain);
    mac.update(&bytes);
    Ok((
        STANDARD.encode(bytes),
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    ))
}
pub(super) fn secret() -> Vec<u8> {
    [
        uuid::Uuid::new_v4().as_bytes().as_slice(),
        uuid::Uuid::new_v4().as_bytes().as_slice(),
    ]
    .concat()
}
pub(super) fn port(docker: &Docker, container: u16) -> Result<String> {
    let value = docker.inspect()?;
    let p = &value["NetworkSettings"]["Ports"][format!("{container}/tcp")][0];
    ensure!(p["HostIp"] == "127.0.0.1", "fixture port not loopback");
    Ok(format!(
        "http://127.0.0.1:{}",
        p["HostPort"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("fixture port absent"))?
            .parse::<u16>()?
    ))
}
pub(super) fn http() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(45))
        .build()?)
}
pub(super) fn wait_ready(client: &Client, base: &str, path: &str) -> Result<()> {
    let started = Instant::now();
    loop {
        if client
            .get(format!("{base}{path}"))
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(30),
            "fixture HTTP service unavailable"
        );
        thread::sleep(Duration::from_millis(100));
    }
}
pub(super) fn post(
    client: &Client,
    base: &str,
    token: &str,
    path: &str,
    payload: &Value,
) -> Result<Value> {
    let response = client
        .post(format!("{base}{path}"))
        .bearer_auth(token)
        .json(payload)
        .send()?;
    ensure!(
        response.status().is_success(),
        "fixture Release request rejected"
    );
    let mut bytes = Vec::new();
    response.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "fixture Release response oversized"
    );
    Ok(serde_json::from_slice(&bytes)?)
}
pub(super) fn network_create(name: &str, owner: &str) -> Result<()> {
    if let Ok(bytes) = Docker::command(&["network", "inspect", name]) {
        let value: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            value[0]["Labels"][OWNER] == owner,
            "fixture network ownership mismatch"
        );
        Docker::command(&["network", "rm", name])?;
    }
    Docker::command(&[
        "network",
        "create",
        "--label",
        &format!("{OWNER}={owner}"),
        name,
    ])?;
    Ok(())
}
pub(super) fn network_remove(name: &str, owner: &str) -> Result<()> {
    let value: Value = serde_json::from_slice(&Docker::command(&["network", "inspect", name])?)?;
    ensure!(
        value[0]["Labels"][OWNER] == owner,
        "fixture network ownership mismatch"
    );
    ensure!(
        value[0]["Containers"]
            .as_object()
            .is_some_and(|c| c.is_empty()),
        "fixture network still contains resources"
    );
    Docker::command(&["network", "rm", name])?;
    Ok(())
}
