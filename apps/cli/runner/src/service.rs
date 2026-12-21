//! Per-login runner. The launch agent has the registration's origin and Keychain
//! lookup id only. Every new process gets a fresh short-lived session.
#[path = "job.rs"]
mod job;
use crate::key::MachineKey;
use anyhow::{Context, Result, ensure};
use reqwest::{StatusCode, Url, blocking::Client};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

pub(crate) fn https(origin: &str) -> Result<String> {
    let url = Url::parse(origin)?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "Use the HTTPS address of the instance."
    );
    Ok(url.origin().ascii_serialization())
}

fn agent_path(id: Uuid) -> Result<PathBuf> {
    let home = env::var_os("HOME").context("Sign in to the Mac to start the runner.")?;
    Ok(PathBuf::from(home).join(format!(
        "Library/LaunchAgents/com.tryhamster.build.{id}.plist"
    )))
}

fn agent(executable: &str, origin: &str, id: Uuid) -> String {
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>com.tryhamster.build.{id}</string>
<key>ProgramArguments</key><array>
<string>{}</string><string>build</string><string>run</string>
<string>--url</string><string>{}</string><string>--id</string><string>{id}</string>
</array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ThrottleInterval</key><integer>15</integer>
</dict></plist>"#,
        escape(executable),
        escape(origin)
    )
}

pub fn install(origin: &str, id: Uuid) -> Result<()> {
    use std::io::Write;
    let origin = https(origin)?;
    let path = agent_path(id)?;
    let exe = env::current_exe()?;
    let contents = agent(
        exe.to_str()
            .context("Install the runner in a folder with a UTF-8 name.")?,
        &origin,
        id,
    );
    fs::create_dir_all(
        path.parent()
            .context("The launch agent folder is missing.")?,
    )?;
    let tmp = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    if let Err(e) = file
        .write_all(contents.as_bytes())
        .and_then(|_| fs::rename(&tmp, &path))
    {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    let uid: u32 = output("/usr/bin/id", &["-u"])?.trim().parse()?;
    let domain = format!("gui/{uid}");
    let _ = Command::new("/bin/launchctl")
        .args(["bootout", &format!("{domain}/com.tryhamster.build.{id}")])
        .output();
    ensure!(
        Command::new("/bin/launchctl")
            .args(["bootstrap", &domain])
            .arg(path)
            .status()?
            .success(),
        "The Mac saved the runner. Sign in to the desktop to start it."
    );
    Ok(())
}

fn output(program: &str, args: &[&str]) -> Result<String> {
    let result = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .output()?;
    ensure!(
        result.status.success(),
        "The Mac could not report its resources."
    );
    Ok(String::from_utf8(result.stdout)?)
}

fn resources() -> Result<Value> {
    let cpu = output("/usr/bin/top", &["-l", "2", "-s", "1", "-n", "0"])?;
    let idle: f64 = cpu
        .lines()
        .rev()
        .find(|l| l.starts_with("CPU usage:"))
        .and_then(|l| l.split_whitespace().rev().nth(1))
        .and_then(|s| s.strip_suffix('%'))
        .context("CPU use is unavailable.")?
        .parse()?;
    let mem = output("/usr/bin/vm_stat", &[])?;
    let page: i64 = mem
        .split_whitespace()
        .find_map(|s| s.parse().ok())
        .context("Memory page size is unavailable.")?;
    let pages: i64 = mem
        .lines()
        .find_map(|l| l.strip_prefix("Pages free:"))
        .context("Free memory is unavailable.")?
        .trim()
        .trim_end_matches('.')
        .parse()?;
    let disk = output("/bin/df", &["-kP", &env::var("HOME")?])?;
    let blocks: i64 = disk
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(3))
        .context("Free disk space is unavailable.")?
        .parse()?;
    Ok(json!({"capabilities":["native"], "slots":1, "free_slots":1,
        "free_cpu": idle * thread::available_parallelism()?.get() as f64 / 100.,
        "free_memory_bytes": page * pages, "free_disk_bytes": blocks * 1024}))
}

#[derive(Deserialize)]
struct Challenge {
    nonce: String,
}
#[derive(Deserialize)]
struct Session {
    token: String,
}

fn connect(client: &Client, origin: &str, id: Uuid, key: &MachineKey) -> Result<Option<String>> {
    let base = format!("{origin}/api/v1/build-runners/{id}");
    let challenge = client.post(format!("{base}/challenge")).send()?;
    if challenge.status() == StatusCode::GONE {
        return Ok(None);
    }
    let Challenge { nonce } = challenge.error_for_status()?.json()?;
    let message = format!("hamster-runner-session-v1\n{id}\n{nonce}");
    let signature = key.sign(message.as_bytes())?;
    let response = client
        .post(format!("{base}/session"))
        .json(&json!({"nonce":nonce,"signature":hex::encode(signature)}))
        .send()?;
    if response.status() == StatusCode::GONE {
        return Ok(None);
    }
    Ok(Some(response.error_for_status()?.json::<Session>()?.token))
}

// Wall time includes sleep on macOS. A clock adjustment also forces reauthentication.
fn reconnect(token: &str, last: SystemTime, now: SystemTime) -> bool {
    token.is_empty()
        || !matches!(now.duration_since(last), Ok(age) if age < Duration::from_secs(60))
}

fn heartbeat_status(token: &mut String, status: Option<StatusCode>) -> bool {
    if status == Some(StatusCode::GONE) {
        return false;
    }
    if status != Some(StatusCode::NO_CONTENT) {
        token.clear();
    }
    true
}

pub fn run(origin: &str, id: Uuid) -> Result<()> {
    let origin = https(origin)?;
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    let key = MachineKey::load(id)?;
    let mut jobs = job::Worker::default();
    let mut token = String::new();
    let mut last = SystemTime::now();
    let mut retry = 1;
    loop {
        if reconnect(&token, last, SystemTime::now()) {
            match connect(&client, &origin, id, &key) {
                Ok(None) => break,
                Ok(Some(fresh)) => token = fresh,
                Err(_) => token.clear(),
            }
        }
        if !token.is_empty() {
            let mut health = resources()?;
            if jobs.busy() {
                health["free_slots"] = json!(0);
            }
            let response = client
                .post(format!("{origin}/api/v1/build-runners/heartbeat"))
                .bearer_auth(&token)
                .json(&health)
                .send();
            if !heartbeat_status(&mut token, response.ok().map(|r| r.status())) {
                break;
            }
            if !token.is_empty() {
                jobs.heartbeat(&origin, id, &client, &token);
                last = SystemTime::now();
                retry = 1;
                thread::sleep(Duration::from_secs(30));
                continue;
            }
        }
        thread::sleep(Duration::from_secs(retry));
        retry = (retry * 2).min(30);
    }
    // Only an explicit revocation exits successfully. launchd restarts failures.
    let _ = fs::remove_file(agent_path(id)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_agent_uses_the_same_registration_after_restart() {
        let id = Uuid::new_v4();
        let plist = agent("/Applications/A&B/hamster", "https://example.org", id);
        assert!(plist.contains("A&amp;B"));
        assert!(plist.contains(&format!("<string>--id</string><string>{id}</string>")));
        assert!(plist.contains("<key>SuccessfulExit</key><false/>"));
        assert!(https("http://example.org").is_err());
        assert!(https("https://user@example.org").is_err());
        assert!(https("https://example.org/other").is_err());
    }

    #[test]
    fn restart_loss_sleep_and_revocation() {
        let last = SystemTime::now();
        assert!(reconnect("", last, last));
        let mut token = String::from("session");
        assert!(heartbeat_status(&mut token, Some(StatusCode::NO_CONTENT)));
        assert!(!reconnect(&token, last, last + Duration::from_secs(30)));
        assert!(reconnect(&token, last, last + Duration::from_secs(900)));
        for failure in [
            None,
            Some(StatusCode::UNAUTHORIZED),
            Some(StatusCode::BAD_GATEWAY),
        ] {
            token = String::from("session");
            assert!(heartbeat_status(&mut token, failure));
            assert!(reconnect(&token, last, last));
        }
        assert!(!heartbeat_status(&mut token, Some(StatusCode::GONE)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn idle_mac_reports_resources() {
        let health = resources().unwrap();
        assert_eq!(health["free_slots"], 1);
        for field in ["free_cpu", "free_memory_bytes", "free_disk_bytes"] {
            assert!(health[field].as_f64().unwrap() >= 0.);
        }
    }
}
