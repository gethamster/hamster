//! `cargo dev github-app`: create the installation's GitHub App from a manifest.
//!
//! GitHub's manifest flow needs one click on github.com. A loopback listener
//! serves the form that posts the manifest and receives GitHub's one-time code,
//! which is converted into the App's credentials. The private key and client
//! secret are written as 0600 files outside the checkout. For the local stack
//! the settings are added to `.env`; for another Studio origin (a hosted
//! installation) they are written next to the key for the operator to install.
use super::layout::Layout;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::Command,
};

const CALLBACK_PORT: u16 = 28797;

pub struct Options {
    /// Studio's public origin; the App's callback lives under it.
    pub origin: String,
    /// Create the App under this GitHub organization instead of the signed-in user.
    pub organization: Option<String>,
    pub name: String,
}

impl Options {
    pub fn parse(args: &[&str], local_origin: String) -> Result<Self> {
        let value = |flag: &str| {
            args.iter()
                .position(|arg| *arg == flag)
                .and_then(|i| args.get(i + 1))
                .map(|value| value.to_string())
        };
        let origin = value("--origin")
            .unwrap_or(local_origin)
            .trim_end_matches('/')
            .to_owned();
        let parsed = url::Url::parse(&origin).context("--origin must be a URL")?;
        ensure!(
            parsed.scheme() == "https"
                || matches!(parsed.host_str(), Some("localhost" | "127.0.0.1")),
            "--origin must use https outside loopback"
        );
        let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
        let name = value("--name").unwrap_or_else(|| {
            format!(
                "System {} {suffix}",
                parsed
                    .host_str()
                    .unwrap_or("local")
                    .split('.')
                    .next()
                    .unwrap_or("local")
            )
        });
        Ok(Self {
            origin,
            organization: value("--org"),
            name,
        })
    }

    fn local(&self, local_origin: &str) -> bool {
        self.origin == local_origin.trim_end_matches('/')
    }
}

/// The App System needs: read and write code and pull requests, no webhooks.
pub fn manifest(options: &Options) -> Value {
    let callback = format!("{}/api/v1/github/callback", options.origin);
    json!({
        "name": options.name,
        "url": options.origin,
        "redirect_url": format!("http://127.0.0.1:{CALLBACK_PORT}/created"),
        "callback_urls": [callback],
        "setup_url": callback,
        "setup_on_update": true,
        "request_oauth_on_install": true,
        "public": false,
        "hook_attributes": {"url": format!("{}/api/v1/github/webhook", options.origin), "active": false},
        "default_permissions": {"contents": "write", "pull_requests": "write", "metadata": "read"},
        "default_events": [],
    })
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn respond(stream: &mut impl Write, body: &str) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncache-control: no-store\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}

/// Serve the auto-submitting manifest form, then wait for GitHub's code.
fn receive_code(options: &Options, state: &str) -> Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", CALLBACK_PORT))
        .with_context(|| format!("port {CALLBACK_PORT} is busy"))?;
    let target = match &options.organization {
        Some(org) => {
            format!("https://github.com/organizations/{org}/settings/apps/new?state={state}")
        }
        None => format!("https://github.com/settings/apps/new?state={state}"),
    };
    let start = format!("http://127.0.0.1:{CALLBACK_PORT}/");
    println!("Opening GitHub to create the App. If no browser opens, visit {start}");
    let _ = Command::new("open").arg(&start).status();
    for stream in listener.incoming() {
        let mut stream = stream?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
        let url = url::Url::parse(&format!("http://127.0.0.1{path}"))?;
        if url.path() == "/created" {
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            if query.get("state").map(String::as_str) != Some(state) {
                respond(&mut stream, "State mismatch; run the command again.")?;
                bail!("GitHub returned an unexpected state");
            }
            let code = query
                .get("code")
                .cloned()
                .context("GitHub returned no code")?;
            respond(
                &mut stream,
                "<p>GitHub App created. You can close this tab and return to the terminal.</p>",
            )?;
            return Ok(code);
        }
        let form = format!(
            "<!doctype html><title>Create GitHub App</title><form id=f method=post action=\"{}\"><input type=hidden name=manifest value=\"{}\"><p>Creating the System GitHub App…</p><button>Continue to GitHub</button></form><script>document.getElementById('f').submit()</script>",
            html_escape(&target),
            html_escape(&manifest(options).to_string())
        );
        respond(&mut stream, &form)?;
    }
    bail!("the callback listener stopped")
}

fn write_private(path: &Path, value: &str) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(value.as_bytes())?;
    Ok(())
}

pub fn run(layout: &Layout, local_origin: String, args: &[&str]) -> Result<()> {
    let options = Options::parse(args, local_origin.clone())?;
    let state = uuid::Uuid::new_v4().simple().to_string();
    let code = receive_code(&options, &state)?;
    let app: Value = reqwest::blocking::Client::new()
        .post(format!(
            "https://api.github.com/app-manifests/{code}/conversions"
        ))
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "hamster-system-dev")
        .send()?
        .error_for_status()
        .context("GitHub did not convert the App manifest")?
        .json()?;
    let field = |name: &str| {
        app[name]
            .as_str()
            .map(str::to_owned)
            .or_else(|| app[name].as_u64().map(|n| n.to_string()))
            .with_context(|| format!("GitHub's App is missing {name}"))
    };
    let slug = field("slug")?;
    let dir = layout.path(&format!("github-apps/{slug}"));
    fs::create_dir_all(&dir)?;
    let key = dir.join("private-key.pem");
    let secret = dir.join("client-secret");
    write_private(&key, &field("pem")?)?;
    write_private(&secret, &field("client_secret")?)?;
    let settings = format!(
        "STUDIO_GITHUB_APP_ID={}\nSTUDIO_GITHUB_APP_SLUG={slug}\nSTUDIO_GITHUB_CLIENT_ID={}\nSTUDIO_GITHUB_CLIENT_SECRET_FILE={}\nSTUDIO_GITHUB_PRIVATE_KEY_FILE={}\n",
        field("id")?,
        field("client_id")?,
        secret.display(),
        key.display()
    );
    write_private(&dir.join("studio.env"), &settings)?;
    let install = format!("https://github.com/apps/{slug}/installations/new");
    if options.local(&local_origin) {
        let dotenv = layout.dotenv();
        let existing = fs::read_to_string(&dotenv).unwrap_or_default();
        let kept: String = existing
            .lines()
            .filter(|line| !line.starts_with("STUDIO_GITHUB_"))
            .map(|line| format!("{line}\n"))
            .collect();
        fs::write(
            &dotenv,
            format!("{kept}\n# GitHub App {slug} (cargo dev github-app)\n{settings}"),
        )?;
        println!(
            "Created GitHub App {slug}; its settings are in {}. Restart `cargo dev`, then in Studio open Settings → GitHub to install it on the repositories you want.",
            dotenv.display()
        );
    } else {
        println!(
            "Created GitHub App {slug} for {}.\nInstall these Studio settings in that installation's private configuration (for a hosted one, the studio-environment secret; put the two files' contents in the secret store and point the *_FILE settings at the mounted paths):\n  {}\nThen install the App from Studio Settings → GitHub, or at {install}.",
            options.origin,
            dir.join("studio.env").display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_requests_least_privilege_and_user_authorization() {
        let options = Options::parse(
            &["--origin", "https://studio.example.test/"],
            "http://localhost:28765".into(),
        )
        .unwrap();
        assert_eq!(options.origin, "https://studio.example.test");
        let manifest = manifest(&options);
        assert_eq!(
            manifest["callback_urls"][0],
            "https://studio.example.test/api/v1/github/callback"
        );
        assert_eq!(manifest["request_oauth_on_install"], true);
        assert_eq!(manifest["hook_attributes"]["active"], false);
        assert_eq!(
            manifest["default_permissions"],
            json!({"contents": "write", "pull_requests": "write", "metadata": "read"})
        );
        assert!(
            Options::parse(&["--origin", "http://studio.example.test"], String::new()).is_err()
        );
    }
}
