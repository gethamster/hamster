//! `cargo dev github-app`: create the installation's GitHub App from a manifest.
//!
//! GitHub's manifest flow needs one click on github.com. A loopback listener
//! serves the form that posts the manifest and receives GitHub's one-time code,
//! which is converted into the App's credentials. The private key and client
//! secret are written as 0600 files outside the checkout. For the local stack
//! the settings are added to `.env`; for another origin they are written next to
//! the key. A key-mode Studio (a local stack or a Standalone installation that
//! owns its App) takes all of them. A platform App shared by hosted Studios is
//! created with the shared domain's origin, and its key and client secret go
//! only to sandbox access (`distribution/cloud/README.md`).
use super::layout::{Layout, ports};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::Command,
};

pub struct Options {
    /// Origins whose `/api/v1/github/callback` the App registers; the first is
    /// its homepage. For a shared platform App this is the one shared domain.
    pub origins: Vec<String>,
    /// Create the App under this GitHub organization instead of the signed-in user.
    pub organization: Option<String>,
    /// Let any GitHub account install the App, as Studios hosted for other
    /// accounts need; otherwise only its owner can.
    pub public: bool,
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
        let mut origins: Vec<String> = args
            .windows(2)
            .filter(|pair| pair[0] == "--origin")
            .map(|pair| pair[1].trim_end_matches('/').to_owned())
            .collect();
        if origins.is_empty() || args.contains(&"--local") {
            origins.push(local_origin.trim_end_matches('/').to_owned());
        }
        origins.dedup();
        for origin in &origins {
            let parsed = url::Url::parse(origin).context("--origin must be a URL")?;
            ensure!(
                parsed.scheme() == "https"
                    || matches!(parsed.host_str(), Some("localhost" | "127.0.0.1")),
                "--origin must use https outside loopback"
            );
        }
        let host = url::Url::parse(&origins[0])?
            .host_str()
            .unwrap_or("local")
            .split('.')
            .next()
            .unwrap_or("local")
            .to_owned();
        let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
        Ok(Self {
            name: value("--name").unwrap_or_else(|| format!("System {host} {suffix}")),
            origins,
            organization: value("--org"),
            public: args.contains(&"--public"),
        })
    }

    fn includes(&self, local_origin: &str) -> bool {
        self.origins
            .iter()
            .any(|origin| origin == local_origin.trim_end_matches('/'))
    }

    fn hosted(&self, local_origin: &str) -> Vec<&str> {
        let local = local_origin.trim_end_matches('/');
        self.origins
            .iter()
            .map(String::as_str)
            .filter(|origin| *origin != local)
            .collect()
    }
}

fn public_webhook_url(origins: &[String]) -> Option<String> {
    origins.iter().find_map(|origin| {
        let parsed = url::Url::parse(origin).ok()?;
        if parsed.scheme() != "https" {
            return None;
        }
        let host = parsed.host_str()?;
        if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
            return None;
        }
        Some(format!(
            "{}/api/v1/github/webhook",
            origin.trim_end_matches('/')
        ))
    })
}

/// The App System needs ([`system_github_authority::manifest`]), returning its
/// code to this command's loopback listener. When a public HTTPS origin is
/// present, enables the `pull_request` webhook so adopted external PRs stay in
/// sync in real time; local-only Apps omit `hook_attributes` because GitHub
/// rejects non-public hook URLs.
pub fn manifest(options: &Options) -> Value {
    let mut manifest = system_github_authority::manifest(
        &options.name,
        &options.origins,
        &format!("http://127.0.0.1:{}/created", ports().github_callback),
        options.public,
    );
    if let Some(webhook_url) = public_webhook_url(&options.origins) {
        manifest["hook_attributes"] = serde_json::json!({
            "url": webhook_url,
            "active": true,
        });
        manifest["default_events"] = serde_json::json!(["pull_request"]);
    }
    manifest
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
    let port = ports().github_callback;
    let listener =
        TcpListener::bind(("127.0.0.1", port)).with_context(|| format!("port {port} is busy"))?;
    let target = system_github_authority::new_app_url(
        system_github_authority::DEFAULT_WEB,
        options.organization.as_deref(),
        state,
    );
    let start = format!("http://127.0.0.1:{port}/");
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
    let mut settings = format!(
        "STUDIO_GITHUB_APP_ID={}\nSTUDIO_GITHUB_APP_SLUG={slug}\nSTUDIO_GITHUB_CLIENT_ID={}\nSTUDIO_GITHUB_CLIENT_SECRET_FILE={}\nSTUDIO_GITHUB_PRIVATE_KEY_FILE={}\n",
        field("id")?,
        field("client_id")?,
        secret.display(),
        key.display()
    );
    if let Some(webhook_secret) = app["webhook_secret"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let webhook_file = dir.join("webhook-secret");
        write_private(&webhook_file, webhook_secret)?;
        settings.push_str(&format!(
            "STUDIO_GITHUB_WEBHOOK_SECRET_FILE={}\n",
            webhook_file.display()
        ));
    }
    write_private(&dir.join("studio.env"), &settings)?;
    let install = format!("https://github.com/apps/{slug}/installations/new");
    if options.includes(&local_origin) {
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
            "Created GitHub App {slug}; the local stack's settings are in {}. Restart `cargo dev`, then in Studio open Settings → GitHub to install it.",
            dotenv.display()
        );
    }
    let hosted = options.hosted(&local_origin);
    if !hosted.is_empty() {
        println!(
            "GitHub App {slug} also serves {}.\nFor a key-mode Studio that owns this App (Standalone), put these settings in its private configuration:\n  {}\nFor a platform App shared by hosted Studios, sandbox access's `github_app` setting holds the private key and client secret with the App's ID, client ID, slug and shared callback, and each Studio gets no GitHub setting: it learns the App from sandbox access (distribution/cloud/README.md).\nShare the App with other developers through your secret store, never the repository.",
            hosted.join(", "),
            dir.join("studio.env").display()
        );
    }
    println!("Install it from Studio Settings → GitHub, or at {install}.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn manifest_requests_least_privilege_and_user_authorization() {
        let local = "http://localhost:28765".to_owned();
        let options = Options::parse(
            &["--origin", "https://studio.example.test/", "--local"],
            local.clone(),
        )
        .unwrap();
        assert_eq!(
            options.origins,
            ["https://studio.example.test", "http://localhost:28765"]
        );
        assert_eq!(options.hosted(&local), ["https://studio.example.test"]);
        let manifest = manifest(&options);
        assert_eq!(
            manifest["callback_urls"],
            json!([
                "https://studio.example.test/api/v1/github/callback",
                "http://localhost:28765/api/v1/github/callback"
            ])
        );
        assert_eq!(manifest["request_oauth_on_install"], false);
        assert!(manifest.get("setup_url").is_none());
        // Hosted public HTTPS origin registers the pull_request webhook;
        // local-only Apps omit hook_attributes because GitHub refuses localhost URLs.
        assert_eq!(
            manifest["hook_attributes"],
            json!({
                "url": "https://studio.example.test/api/v1/github/webhook",
                "active": true
            })
        );
        assert_eq!(manifest["default_events"], json!(["pull_request"]));
        let local_only = super::manifest(&Options::parse(&["--local"], local.clone()).unwrap());
        assert!(local_only.get("hook_attributes").is_none());
        assert_eq!(local_only["default_events"], json!([]));
        assert_eq!(local_only["request_oauth_on_install"], true);
        assert!(!local_only.to_string().contains("/webhook"));
        assert_eq!(
            manifest["default_permissions"],
            json!({"contents": "write", "pull_requests": "write", "metadata": "read", "checks": "read", "statuses": "read"})
        );
        assert!(Options::parse(&[], local.clone()).unwrap().includes(&local));
        assert_eq!(manifest["public"], false);
        let public = Options::parse(
            &["--origin", "https://studio.example.test", "--public"],
            local.clone(),
        )
        .unwrap();
        assert_eq!(super::manifest(&public)["public"], true);
        assert!(Options::parse(&["--origin", "http://studio.example.test"], local).is_err());
    }
}
