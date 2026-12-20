use crate::key::MachineKey;
use anyhow::{Context, Result, bail, ensure};
use reqwest::{blocking::Client, redirect::Policy};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha384};
use std::{
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Deserialize)]
struct Challenge {
    id: Uuid,
    challenge: String,
}
#[derive(Deserialize)]
struct Approval {
    code: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pending,
    Approved,
    Denied,
}
#[derive(Deserialize)]
struct Poll {
    status: Status,
}

fn name() -> String {
    let host = Command::new("/bin/hostname")
        .arg("-s")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default();
    let label: String = host
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._-".contains(*c))
        .take(100)
        .collect();
    if label.trim().is_empty() {
        "Mac".into()
    } else {
        label
    }
}

fn request(client: &Client, origin: &str, id: Uuid, key: &MachineKey) -> Result<()> {
    let label = name();
    let platform = match std::env::consts::ARCH {
        "aarch64" => "darwin/arm64",
        "x86_64" => "darwin/amd64",
        _ => bail!("This Mac processor is unsupported."),
    };
    let point = key.public_key()?;
    let base = format!("{origin}/api/v1/build-runners/register");
    let start: Challenge = client
        .post(&base)
        .json(&json!({
            "id":id, "platform":platform, "label":label, "publicKey":hex::encode(&point)
        }))
        .send()?
        .error_for_status()?
        .json()?;
    ensure!(
        start.id == id
            && start.challenge.len() == 96
            && start.challenge.bytes().all(|b| b.is_ascii_hexdigit()),
        "The instance sent an unexpected challenge. Check the instance address."
    );
    let message = format!(
        "hamster.build.register.v1\n{origin}\n{id}\n{}\n{platform}\n{label}",
        start.challenge
    );
    let signature = key.sign(message.as_bytes())?;
    let proof: Approval = client
        .post(format!("{base}/{id}"))
        .json(&json!({"signature":hex::encode(signature)}))
        .send()?
        .error_for_status()?
        .json()?;
    ensure!(
        proof.code.len() == 9
            && proof.code.as_bytes()[4] == b'-'
            && proof
                .code
                .replace('-', "")
                .bytes()
                .all(|b| b.is_ascii_hexdigit()),
        "The instance returned an unexpected code. Start registration again."
    );
    let link = format!("{origin}/build-runner?request={id}");
    println!(
        "Open {link} on any device.\nCompare this code and SHA-384 fingerprint before approving {label}.\n{}\n{}",
        proof.code,
        hex::encode(Sha384::digest(&point))
    );
    if std::env::var_os("SSH_CONNECTION").is_none() {
        let _ = Command::new("/usr/bin/open")
            .arg(link)
            .stderr(Stdio::null())
            .status();
    }
    Ok(())
}

pub fn run(origin: &str) -> Result<Uuid> {
    let id = Uuid::new_v4();
    let client = Client::builder()
        .redirect(Policy::none())
        .https_only(true)
        .timeout(Duration::from_secs(15))
        .build()?;
    let key = MachineKey::create(id)?;
    let start = Instant::now();
    if let Err(error) = request(&client, origin, id, &key) {
        key.remove()?;
        return Err(error)
            .context("Registration could not start. Check the instance address and try again.");
    }
    while start.elapsed() < Duration::from_secs(600) {
        thread::sleep(Duration::from_secs(3));
        let response = match client
            .get(format!("{origin}/api/v1/build-runners/register/{id}"))
            .send()
        {
            Ok(response) if !response.status().is_server_error() => response,
            _ => continue,
        };
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            continue;
        }
        if response.status() == reqwest::StatusCode::BAD_REQUEST {
            break;
        }
        match response.error_for_status()?.json::<Poll>()?.status {
            Status::Pending => continue,
            Status::Approved => return Ok(id),
            Status::Denied => {
                key.remove()?;
                bail!("Registration was denied. Ask the instance admin before trying again.");
            }
        }
    }
    // Approval can race a cut connection. Never discard a potentially active key.
    bail!("The approval window closed. Check the runner list before registering again.")
}
