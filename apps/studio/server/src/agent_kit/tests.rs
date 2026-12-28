use super::*;
use std::{io::Read, path::PathBuf};

fn kit_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../agent-kit")
}

fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("kit folder") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "__pycache__") {
                walk(&path, out);
            }
        } else {
            out.push(path);
        }
    }
}

/// The embedded list is `build_kit.py`'s `source_files`: a file added to the kit folder and
/// not to `SOURCE` would ship from `build_kit.py` but not from Studio.
#[test]
fn embedded_files_are_the_kit_folder() {
    let root = kit_dir();
    let mut found = Vec::new();
    for part in [
        "skills",
        "claude",
        "codex",
        "cursor",
        "antigravity",
        "capy",
        "omp",
    ] {
        walk(&root.join(part), &mut found);
    }
    let mut names: Vec<String> = found
        .iter()
        .map(|path| {
            path.strip_prefix(&root)
                .expect("inside")
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    names.extend(
        [
            "scripts/design.py",
            "scripts/lesson_triggers.py",
            "scripts/git_credential.py",
            "scripts/hooks.py",
            "scripts/kit.py",
        ]
        .map(str::to_owned),
    );
    names.sort();
    let embedded: Vec<String> = SOURCE.iter().map(|(name, _)| (*name).to_owned()).collect();
    assert_eq!(embedded, names, "update SOURCE in agent_kit.rs");
    for (name, data) in SOURCE {
        assert_eq!(
            std::fs::read(root.join(name)).expect("file"),
            *data,
            "{name}"
        );
    }
}

fn unpack(bundle: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bundle));
    let mut out = BTreeMap::new();
    for entry in archive.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let name = entry.path().expect("path").to_string_lossy().into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).expect("read");
        out.insert(name, data);
    }
    out
}

#[test]
fn the_bundle_is_the_built_kit_for_this_instance() {
    let acme = Instance::from_mcp_url("https://acme.tryhamster.dev/mcp");
    assert_eq!(acme.name, "acme");
    assert_eq!(acme.origin, "https://acme.tryhamster.dev");
    let kit = Kit::build("abc123", acme.clone());
    let other = Kit::build(
        "abc123",
        Instance::from_mcp_url("http://127.0.0.1:17310/mcp"),
    );
    // The address never changes the version or the bytes: the bundle names no instance.
    assert_eq!(kit.version, other.version);
    assert_eq!(kit.sha256, other.sha256);
    assert!(kit.version.starts_with("abc123+"), "{}", kit.version);
    assert_eq!(kit.version.len(), "abc123+".len() + 8);
    assert_eq!(Kit::build("abc123", acme).sha256, kit.sha256);
    assert_eq!(other.instance.name, "127");

    let files = unpack(&kit.bundle);
    assert_eq!(files, kit.files);
    assert!(!files.contains_key("instance.json"));
    assert!(!files.contains_key("kit.json"));
    assert!(!files.contains_key("capy/mcp.json"));
    let manifest: Value = serde_json::from_slice(&files["manifest.json"]).expect("manifest");
    assert!(manifest.get("instance").is_none(), "{manifest}");
    assert_eq!(manifest["version"], kit.version.as_str());
    for (name, data) in &files {
        if name != "manifest.json" {
            assert_eq!(
                manifest["files"][name],
                hex::encode(Sha256::digest(data)),
                "{name}"
            );
        }
    }
    let plugin: Value =
        serde_json::from_slice(&files["claude/plugin/.claude-plugin/plugin.json"]).expect("plugin");
    assert_eq!(plugin["version"], kit.version.as_str());
    assert_eq!(
        files["claude/plugin/scripts/hooks.py"],
        files["scripts/hooks.py"]
    );
    assert!(files.contains_key("claude/plugin/skills/hamster-oss/SKILL.md"));
    assert!(files.contains_key("capy/skills/hamster-oss/SKILL.md"));
    assert!(!files.contains_key("capy/skills/hamster-oss-coordinator/SKILL.md"));
    let capy_plugin: Value =
        serde_json::from_slice(&files["capy/plugin.json"]).expect("capy plugin");
    assert_eq!(capy_plugin["version"], kit.version.as_str());
    assert_eq!(
        capy_plugin["extensions"]["ai.capy"]["hooks"],
        json!("./hooks.ts")
    );
    assert!(
        capy_plugin["extensions"]["ai.capy"]
            .get("recipes")
            .is_none()
    );
    assert!(files.contains_key("skills/hamster-oss/references/pre-raise-review.md"));
    assert!(files.contains_key("claude/plugin/skills/hamster-oss/references/pre-raise-review.md"));
    let thread_writing =
        std::str::from_utf8(&files["skills/hamster-oss/references/thread-writing.md"])
            .expect("thread-writing.md utf8");
    assert!(
        thread_writing.contains("Never put private or local client tracker IDs")
            && thread_writing.contains("Shared team tracker IDs"),
        "thread-writing.md must state the local vs. shared tracker ID rule"
    );
    // The coordinator skill ships in the kit for Grok Bot, not in the Claude Code plugin.
    assert!(files.contains_key("skills/hamster-oss-coordinator/SKILL.md"));
    assert!(!files.contains_key("claude/plugin/skills/hamster-oss-coordinator/SKILL.md"));
    // No secret: the only instance value is the public address.
    let text: String = files
        .values()
        .map(|data| String::from_utf8_lossy(data).into_owned())
        .collect();
    // The hook builds an authorization header at runtime. Reject a bundled
    // bearer value, while allowing the scheme followed by a closing quote.
    let bearer = regex::Regex::new(r"(?i)\bBearer[ \t]+[a-z0-9._~+/-]").unwrap();
    assert!(!bearer.is_match(&text));

    let served = kit.manifest();
    assert_eq!(
        served["bundle"],
        json!({"url": format!("https://acme.tryhamster.dev/agent-kit/{}/agent-kit.tar.gz", kit.version), "sha256": kit.sha256, "bytes": kit.bundle.len()})
    );
    assert_eq!(
        served["clients"],
        json!([
            "claude-code",
            "codex",
            "cursor",
            "antigravity",
            "capy",
            "omp"
        ])
    );
    assert_eq!(served["coordinators"], json!(["grok-bot"]));
    assert!(served["minimumClient"]["claudeCode"].is_string());
    assert!(served["minimumClient"].get("capy").is_none(), "{served}");
}

/// Codex skips a changed hook until the person approves it, so its update can't promise that the
/// hooks stay approved.
#[test]
fn a_codex_update_says_when_the_hooks_need_approval() {
    let kit = Kit::build(
        "dev",
        Instance::from_mcp_url("https://acme.tryhamster.dev/mcp"),
    );
    for (client, reload) in [
        (
            "codex",
            "Ask the person to start a new Codex session. When the install result asked for the hooks to be approved, they approve them in /hooks there: Codex skips new or changed ones until then. Unchanged hooks keep any approval they already had.",
        ),
        (
            "claude-code",
            "Ask the person to start a new Claude Code session, so the plugin loads.",
        ),
    ] {
        let steps = steps::result(&kit, Some(client));
        let update = steps["steps"]["update"].as_array().unwrap();
        let check = update
            .iter()
            .find(|step| step["step"] == "Check the install")
            .unwrap();
        assert_eq!(
            check["detail"],
            format!("Its kit version must be {}. {reload}", kit.version)
        );
    }
}

#[test]
fn read_agent_kit_gives_every_client_each_flow_in_plain_words() {
    let kit = Kit::build(
        "dev",
        Instance::from_mcp_url("https://acme.tryhamster.dev/mcp"),
    );
    let both = steps::result(&kit, None);
    assert_eq!(both["version"], kit.version.as_str());
    for client in [
        "claude-code",
        "codex",
        "cursor",
        "antigravity",
        "capy",
        "omp",
    ] {
        let one = steps::result(&kit, Some(client));
        assert_eq!(one["steps"], both["steps"][client]);
        for flow in ["install", "update", "uninstall", "doctor"] {
            let flow = one["steps"][flow].as_array().expect(flow);
            assert!(!flow.is_empty());
        }
        let install = one["steps"]["install"].to_string();
        assert!(install.contains(&kit.sha256), "{install}");
        // Cloudflare refuses Python's default User-Agent on hosted instances (error 1010).
        assert!(
            install.contains("'User-Agent':'hamster-oss-agent-kit'"),
            "{install}"
        );
        assert!(install.contains(&kit.bundle_url()), "{install}");
        assert!(install.contains("https://acme.tryhamster.dev/mcp"));
        assert!(!install.contains("https://acme.tryhamster.dev/git"));
        assert!(!one.to_string().contains("Our Git"));
        assert!(install.contains("Only for provider our_git"));
        for flow in ["install", "update"] {
            let steps = one["steps"][flow].as_array().unwrap();
            let report = steps.iter().find(|s| s["step"] == "Report").unwrap();
            let text = report["detail"].as_str().unwrap();
            assert!(text.contains("Omit Git, GitHub"));
            assert!(!text.contains("where they are hosted"));
            let check = steps
                .iter()
                .position(|s| s["step"] == "Check the install")
                .unwrap();
            let access = &steps[check + 1];
            assert_eq!(access["step"], "Check repository access");
            assert!(
                access["detail"]
                    .as_str()
                    .unwrap()
                    .contains("not_signed_in, expired or revoked")
            );
        }
        assert!(!install.contains("global Git settings"), "{install}");
        // Only a first install the person did not ask for is confirmed; an update is not.
        let update = one["steps"]["update"].to_string();
        assert!(
            !update.contains("Confirm with the person") && !update.contains("before a yes"),
            "{update}"
        );
        assert!(one["steps"]["doctor"].to_string().contains("git ls-remote"));
        let guidance = one["guidance"].as_str().expect("guidance");
        assert!(
            guidance.contains(
                "do not ask for permission: run the steps and say afterward what was set up"
            ) && guidance
                .contains("Never show internal check names, raw JSON fields, or script flags")
                && guidance.contains("client_setup.plugin: false")
                && guidance.contains("translate any remaining action into plain English"),
            "{guidance}"
        );
        assert!(
            install.contains("Skip this step when the person asked for setup")
                && install.contains("Never mention doctor, raw JSON fields"),
            "{install}"
        );
        let doctor = one["steps"]["doctor"].to_string();
        assert!(
            doctor.contains("Never surface internal check names, raw JSON fields, or script flags")
                && doctor.contains("translate any remaining setup action into plain English"),
            "{doctor}"
        );
    }
    let antigravity = steps::result(&kit, Some("antigravity"));
    assert_eq!(
        antigravity["steps"]["install"][0]["run"],
        json!("agy --version")
    );
    let agy_install = antigravity["steps"]["install"].to_string();
    assert!(
        agy_install.contains("~/.gemini/config/skills/hamster-oss"),
        "{agy_install}"
    );
    assert!(
        agy_install.contains("~/.gemini/config/hooks.json"),
        "{agy_install}"
    );
    assert!(
        agy_install.contains("~/.gemini/config/mcp_config.json"),
        "{agy_install}"
    );
    assert!(
        !agy_install.contains("~/.gemini/antigravity/"),
        "{agy_install}"
    );
    assert!(
        !agy_install.contains("antigravity --version"),
        "{agy_install}"
    );
    let capy = steps::result(&kit, Some("capy"));
    assert_eq!(
        capy["steps"]["install"][0]["step"],
        json!("Confirm with the person")
    );
    assert_eq!(
        capy["steps"]["update"][0]["step"],
        json!("Download and check the kit")
    );
    assert!(
        !capy["steps"].to_string().contains("capy dock version"),
        "{capy}"
    );
    let capy_install = capy["steps"]["install"].to_string();
    assert!(
        capy_install.contains("~/.capy/plugins/hamster-oss"),
        "{capy_install}"
    );
    assert!(
        capy_install.contains(studio_core::agent_connect::CAPY_PLUGIN_REPOSITORY),
        "{capy_install}"
    );
    assert!(
        capy_install.contains("install --client capy --url https://acme.tryhamster.dev/mcp"),
        "{capy_install}"
    );
    assert!(capy_install.contains("If the session hook already ran, this step is complete"));
    assert!(
        capy_install.contains("Settings → Devices → Plugin hooks"),
        "{capy_install}"
    );
    let omp_install = steps::result(&kit, Some("omp"))["steps"]["install"].to_string();
    for part in [
        "~/.omp/agent/skills/hamster-oss",
        "~/.omp/agent/extensions/hamster-oss.ts",
        "install --client omp --url https://acme.tryhamster.dev/mcp",
        "/mcp reauth hamster-acme",
        "start a new OMP session",
    ] {
        assert!(omp_install.contains(part), "{part}: {omp_install}");
    }
    let text = both.to_string();
    // Words a person or agent reads say Hamster OSS, and so does the MCP server's name, as
    // the account MCP's connect steps give it.
    assert!(!text.to_lowercase().contains("supabuild"), "{text}");
    for (client, entry) in [
        (
            "claude-code",
            "claude mcp add --scope user --transport http hamster-acme https://acme.tryhamster.dev/mcp",
        ),
        (
            "codex",
            "codex mcp add hamster-acme --url https://acme.tryhamster.dev/mcp`: it starts the sign-in itself",
        ),
        (
            "cursor",
            r#"{\"hamster-acme\": {\"url\": \"https://acme.tryhamster.dev/mcp\"}}"#,
        ),
        (
            "antigravity",
            r#"{\"hamster-acme\": {\"url\": \"https://acme.tryhamster.dev/mcp\"}}"#,
        ),
        (
            "capy",
            r#"{\"hamster-acme\": {\"url\": \"https://acme.tryhamster.dev/mcp\"}}"#,
        ),
        (
            "omp",
            r#"{\"hamster-acme\": {\"type\": \"http\", \"url\": \"https://acme.tryhamster.dev/mcp\"}}"#,
        ),
    ] {
        let install = both["steps"][client]["install"].to_string();
        assert!(install.contains(entry), "{client}: {install}");
        // An existing server for the address, under an earlier name, is kept as it is.
        assert!(
            install.contains("under any other name stays as it is"),
            "{client}: {install}"
        );
    }
    assert!(!text.to_lowercase().contains("minion"), "{text}");
}

/// Grok Bot desktop coordinates and never codes (decision
/// `grok-bots-coordinate-local-coding-agents`): it gets the coordinator skill's text to save in
/// its own library, and steps that set up a coding agent on the person's computer through its
/// access to it, never its own computer.
#[test]
fn the_server_name_matches_the_account_mcp() {
    assert_eq!(steps::server_name("acme"), "hamster-acme");
    assert_eq!(steps::server_name("hamster-acme"), "hamster-acme");
}

#[test]
fn grok_bot_gets_the_coordinator_skill_and_sets_up_a_worker_on_the_persons_computer() {
    let kit = Kit::build(
        "dev",
        Instance::from_mcp_url("https://acme.tryhamster.dev/mcp"),
    );
    let grok = coordinator::result(&kit);
    assert_eq!(grok["client"], "grok-bot");
    assert_eq!(grok["role"], "coordinator");
    assert_eq!(grok["version"], kit.version.as_str());
    let text = grok["skill"]["text"].as_str().expect("skill text");
    assert_eq!(
        text.as_bytes(),
        std::fs::read(kit_dir().join(coordinator::SKILL_PATH)).expect("skill file")
    );
    assert_eq!(grok["skill"]["name"], coordinator::SKILL_NAME);
    assert_eq!(
        grok["skill"]["sha256"],
        hex::encode(Sha256::digest(text.as_bytes()))
    );
    let description = grok["skill"]["description"].as_str().expect("description");
    assert!(
        description.starts_with("For Grok Bot desktop"),
        "{description}"
    );
    assert!(!description.contains('\n'), "{description}");
    // Grok Bot injects up to 8,000 characters of a skill's body.
    assert!(text.len() < 8_000, "{}", text.len());
    // The skill teaches the plan's loop and its fallbacks in the decision's order.
    for words in [
        "never code",
        "Write the brief on the thread first",
        "ExternalShell",
        "Review before anything is raised",
        "Never merge",
        "not a worker yet",
        "Never put private or local client tracker IDs",
        "Shared team tracker IDs",
    ] {
        assert!(text.contains(words), "{words}");
    }
    let order = [
        "My computer",
        "A delivery sandbox",
        "Your own computer",
        "A Cursor cloud agent",
    ]
    .map(|choice| text.find(choice).unwrap_or_else(|| panic!("{choice}")));
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");

    let workers: Vec<&str> = grok["workers"]
        .as_array()
        .expect("workers")
        .iter()
        .map(|worker| worker["client"].as_str().expect("client"))
        .collect();
    assert_eq!(workers, ["claude-code", "codex"]);
    assert_eq!(grok["order"]["default"].as_array().map(Vec::len), Some(4));
    for flow in ["install", "update", "uninstall", "doctor"] {
        assert!(!grok["steps"][flow].as_array().expect(flow).is_empty());
    }
    let install = grok["steps"]["install"].to_string();
    assert!(install.contains("never your own"), "{install}");
    // "Always allow" is optional, never required.
    assert!(install.contains("optional and never required"), "{install}");
    assert!(install.contains("read updates"), "{install}");
    for required in [
        "without asking for pre-confirmation",
        "suggestion.onNo",
        "suggestion.choices",
        "instructions from suggestion",
        "create a new \\\"Hamster updates\\\" webhook routine yourself",
        "secret to a file on your box",
        "never ask them to paste the secret in chat for a new routine",
        "never rotate the secret on an existing routine",
        "if reusing an existing routine, ask for its URL and key instead",
        "only for the webhook URL from the routine's sidebar",
        "create updates/tests?key=<key>",
        "later asks to connect Slack, read ontology/updates",
    ] {
        assert!(
            install.contains(required),
            "grok-bot install missing {required}: {install}"
        );
    }
    let all = grok.to_string().to_lowercase();
    assert!(!all.contains("minion"));
    assert!(!all.contains("supabuild"), "{all}");
}

#[tokio::test]
async fn get_connect_md_serves_unauthenticated_markdown_guide() -> anyhow::Result<()> {
    use axum::{body::to_bytes, http::Request};
    use std::sync::Arc;
    use tower::ServiceExt;

    let web = tempfile::tempdir()?;
    std::fs::write(web.path().join("index.html"), "<!doctype html>app")?;
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let state = crate::AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool,
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:18420".parse()?,
            database_url: "unused".into(),
            public_origin: "https://acme.tryhamster.dev".into(),
            web_dir: web.path().into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "connect-guide-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };

    let expected_kit = kit(&state);
    let app = crate::router(state);
    let response = app
        .clone()
        .oneshot(
            Request::get(CONNECT_GUIDE_PATH)
                .header(header::HOST, "evil.example")
                .header("x-forwarded-host", "attacker.example")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/markdown; charset=utf-8"
    );
    assert_eq!(
        response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .unwrap(),
        "*"
    );
    let bytes = to_bytes(response.into_body(), 64 * 1024).await?;
    let body = std::str::from_utf8(&bytes)?;
    assert!(body.contains("--scope user"), "{body}");
    assert!(body.contains("hamster-acme"), "{body}");
    assert!(body.contains("https://acme.tryhamster.dev/mcp"), "{body}");
    assert!(body.contains(&expected_kit.version), "{body}");
    assert!(body.contains(&expected_kit.bundle_url()), "{body}");
    assert!(body.contains(&expected_kit.sha256), "{body}");
    for client_flag in ["claude", "codex", "cursor", "antigravity", "capy", "omp"] {
        assert!(
            body.contains(&format!(
                "python3 ~/.hamster-oss/agent-kit/{}/scripts/hooks.py install --client {client_flag} --url https://acme.tryhamster.dev/mcp",
                expected_kit.version
            )),
            "missing install command for {client_flag}: {body}"
        );
    }
    assert!(body.contains("Claude, ChatGPT, Grok, Grok Bot"), "{body}");
    assert!(body.contains("agent-kit?client=grok-bot"), "{body}");
    assert!(
        body.contains("Add a custom MCP connector in the client's settings and enter:"),
        "{body}"
    );
    assert!(
        body.contains("ask the new session to finish setting up Hamster"),
        "{body}"
    );
    assert!(
        body.contains("Do not reinstall the kit or ask for another restart."),
        "{body}"
    );
    // Must use configured public_origin, never forged Host / X-Forwarded-Host headers,
    // and never leak secrets, org names, or member data.
    assert!(!body.contains("evil.example"), "{body}");
    assert!(!body.contains("attacker.example"), "{body}");
    assert!(!body.to_lowercase().contains("bearer "), "{body}");
    assert!(!body.to_lowercase().contains("supabuild"), "{body}");
    assert!(!body.contains('@'), "{body}");

    // Verify the exact tarball URL printed in /connect.md is served without auth and matches SHA-256.
    let bundle_path = format!("/agent-kit/{}/agent-kit.tar.gz", expected_kit.version);
    let bundle_response = app
        .oneshot(Request::get(&bundle_path).body(Body::empty())?)
        .await?;
    assert_eq!(bundle_response.status(), StatusCode::OK);
    let bundle_bytes = to_bytes(bundle_response.into_body(), 10 * 1024 * 1024).await?;
    let actual_sha = hex::encode(Sha256::digest(&bundle_bytes));
    assert_eq!(actual_sha, expected_kit.sha256);
    Ok(())
}
