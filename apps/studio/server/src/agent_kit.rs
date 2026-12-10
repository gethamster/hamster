//! The agent kit this instance serves (decision `agent-kit-served-by-each-instance-v2`): the
//! generic hamster-oss skill, its session hooks and the Claude Code and Codex settings that load
//! them, embedded from `apps/studio/agent-kit` at build time and filled in with this instance's
//! public MCP address.
//!
//! - `GET /agent-kit/manifest.json` and `GET /agent-kit/<version>/agent-kit.tar.gz` serve it
//!   without sign-in. The bundle holds no secret: only the public MCP address.
//! - System MCP `read agent-kit` returns the same manifest with the steps each client runs
//!   (`steps.rs`), and the `agent-kit` MCP prompt runs them.
//!
//! The bundle is exactly what `agent-kit/scripts/build_kit.py` writes for the same address, and
//! the version is `<Studio release>+<first 8 hex of a hash over the kit's source files>`, so the
//! address does not change it.

mod coordinator;
mod steps;
#[cfg(test)]
mod tests;

use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Write, sync::OnceLock};

use crate::AppState;

pub use steps::{DECLINE, READ, decline, read};

pub const MANIFEST_PATH: &str = "/agent-kit/manifest.json";
pub const CONNECT_GUIDE_PATH: &str = "/connect.md";
const BUNDLE_NAME: &str = "agent-kit.tar.gz";

/// The kit's source files that ship, as `build_kit.py`'s `source_files` selects them: every file
/// under `skills/`, `claude/`, `codex/`, `cursor/`, `antigravity/` and `capy/`, plus the scripts. `tests.rs` fails when a file is
/// added to the folder and not here.
macro_rules! kit_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_bytes!(concat!("../../agent-kit/", $path)) as &[u8])),*]
    };
}

pub(crate) static SOURCE: &[(&str, &[u8])] = kit_files![
    "antigravity/hooks.json",
    "capy/hooks.ts",
    "capy/mcp.json",
    "capy/plugin.json",
    "claude/.claude-plugin/marketplace.json",
    "claude/plugin/.claude-plugin/plugin.json",
    "claude/plugin/hooks/hooks.json",
    "codex/hooks.json",
    "cursor/hooks.json",
    "scripts/design.py",
    "scripts/git_credential.py",
    "scripts/hooks.py",
    "scripts/kit.py",
    "skills/hamster-oss-coordinator/SKILL.md",
    "skills/hamster-oss/SKILL.md",
    "skills/hamster-oss/agents/openai.yaml",
    "skills/hamster-oss/references/claims.md",
    "skills/hamster-oss/references/media.md",
    "skills/hamster-oss/references/notes.md",
    "skills/hamster-oss/references/pre-raise-review.md",
    "skills/hamster-oss/references/setup.md",
    "skills/hamster-oss/references/thread-writing.md",
    "skills/hamster-oss/scripts/media.py",
    "skills/hamster-oss/templates/evidence.html",
];

/// Clients and their minimum versions, shared with `build_kit.py`.
const SETTINGS: &str = include_str!("../../agent-kit/kit.json");

/// The instance the kit is filled in with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    pub name: String,
    pub mcp_url: String,
    pub origin: String,
}

impl Instance {
    /// From Studio's public MCP address, `<origin>/mcp`. The name is the host's first label, as
    /// `build_kit.py` names it.
    pub fn from_mcp_url(mcp_url: &str) -> Self {
        let mcp_url = mcp_url.trim_end_matches('/').to_owned();
        let origin = mcp_url.strip_suffix("/mcp").unwrap_or(&mcp_url).to_owned();
        let host = origin.split("://").nth(1).unwrap_or(&origin);
        let name = host
            .split(['.', ':', '/'])
            .next()
            .filter(|label| !label.is_empty())
            .unwrap_or("hamster")
            .to_owned();
        Self {
            name,
            mcp_url,
            origin,
        }
    }

    fn json(&self) -> Value {
        json!({"name": self.name, "mcpUrl": self.mcp_url, "origin": self.origin})
    }
}

/// One built kit: its version, the bundle's bytes and the manifest the routes serve.
pub struct Kit {
    pub version: String,
    pub instance: Instance,
    pub bundle: Vec<u8>,
    pub sha256: String,
    /// Every file of the built kit, by path inside the bundle.
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Kit {
    pub fn build(release: &str, instance: Instance) -> Self {
        let version = version(release);
        let files = files(&version, &instance);
        // Writing into memory fails only for a name too long for a tarball, and the names are
        // the fixed list above (`tests.rs` builds it).
        let bundle = tarball(&files).unwrap_or_else(|error| {
            tracing::error!(%error, "Studio could not build the agent kit bundle");
            Vec::new()
        });
        let sha256 = hex::encode(Sha256::digest(&bundle));
        Self {
            version,
            instance,
            bundle,
            sha256,
            files,
        }
    }

    pub fn bundle_url(&self) -> String {
        format!(
            "{}/agent-kit/{}/{BUNDLE_NAME}",
            self.instance.origin, self.version
        )
    }

    /// The manifest `GET /agent-kit/manifest.json` serves and `read agent-kit` returns.
    pub fn manifest(&self) -> Value {
        let settings = settings();
        json!({
            "version": self.version,
            "instance": self.instance.json(),
            "bundle": {"url": self.bundle_url(), "sha256": self.sha256, "bytes": self.bundle.len()},
            "clients": settings["clients"],
            "coordinators": settings["coordinators"],
            "minimumClient": settings["minimumClient"],
        })
    }
}

fn settings() -> Value {
    serde_json::from_str(SETTINGS).unwrap_or_else(|_| json!({}))
}

/// `<release>+<first 8 hex of the sha256 over (name, NUL, sha256(file)) in name order>`.
pub fn version(release: &str) -> String {
    let mut sorted: Vec<_> = SOURCE.iter().collect();
    sorted.sort_by_key(|(name, _)| *name);
    let mut digest = Sha256::new();
    for (name, data) in sorted {
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update(Sha256::digest(data));
    }
    let hash = hex::encode(digest.finalize());
    format!("{release}+{}", &hash[..8])
}

/// The Studio release the version starts with: the first 12 characters of the source revision,
/// or `dev` for a build that names none.
pub fn release() -> String {
    crate::platform_telemetry::source_revision()
        .map(|revision| revision.chars().take(12).collect::<String>())
        .filter(|revision| {
            !revision.is_empty()
                && revision
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        })
        .unwrap_or_else(|| "dev".to_owned())
}

/// Every file of the built kit, as `build_kit.py`'s `bundle` writes it.
fn files(version: &str, instance: &Instance) -> BTreeMap<String, Vec<u8>> {
    let mut out: BTreeMap<String, Vec<u8>> = SOURCE
        .iter()
        .map(|(name, data)| ((*name).to_owned(), data.to_vec()))
        .collect();
    let plugin_path = "claude/plugin/.claude-plugin/plugin.json";
    if let Some(mut plugin) = parse(&out, plugin_path) {
        plugin["version"] = json!(version);
        out.insert(plugin_path.to_owned(), pretty(&plugin));
    }
    let market_path = "claude/.claude-plugin/marketplace.json";
    if let Some(mut market) = parse(&out, market_path) {
        if let Some(plugins) = market["plugins"].as_array_mut() {
            for plugin in plugins {
                plugin["version"] = json!(version);
            }
        }
        out.insert(market_path.to_owned(), pretty(&market));
    }
    // The Claude Code and Capy plugins carry the coder skill only; the coordinator skill is for Grok Bot.
    for (name, data) in SOURCE {
        if name.starts_with("skills/hamster-oss/") || name.starts_with("scripts/") {
            out.insert(format!("claude/plugin/{name}"), data.to_vec());
        }
        if name.starts_with("skills/hamster-oss/") {
            out.insert(format!("capy/{name}"), data.to_vec());
        }
    }
    let server = studio_core::agent_connect::server_name(&instance.name);
    let capy_plugin_path = "capy/plugin.json";
    if let Some(raw) = out.get(capy_plugin_path).cloned() {
        let rendered = String::from_utf8_lossy(&raw).replace("{{MCP_SERVER}}", &server);
        if let Ok(mut plugin) = serde_json::from_str::<Value>(&rendered) {
            plugin["version"] = json!(version);
            out.insert(capy_plugin_path.to_owned(), pretty(&plugin));
        }
    }
    let capy_mcp_path = "capy/mcp.json";
    if let Some(raw) = out.get(capy_mcp_path).cloned() {
        let rendered = String::from_utf8_lossy(&raw)
            .replace("{{MCP_SERVER}}", &server)
            .replace("{{MCP_URL}}", &instance.mcp_url);
        if let Ok(mcp) = serde_json::from_str::<Value>(&rendered) {
            out.insert(capy_mcp_path.to_owned(), pretty(&mcp));
        }
    }
    out.insert("instance.json".to_owned(), pretty(&instance.json()));
    let settings = settings();
    let hashes: BTreeMap<&String, String> = out
        .iter()
        .map(|(name, data)| (name, hex::encode(Sha256::digest(data))))
        .collect();
    let manifest = json!({
        "version": version,
        "instance": instance.json(),
        "clients": settings["clients"],
        "coordinators": settings["coordinators"],
        "minimumClient": settings["minimumClient"],
        "files": hashes,
    });
    out.insert("manifest.json".to_owned(), pretty(&manifest));
    out
}

fn parse(files: &BTreeMap<String, Vec<u8>>, name: &str) -> Option<Value> {
    serde_json::from_slice(files.get(name)?).ok()
}

fn pretty(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

/// A gzipped tarball with its members at the root, in name order, with fixed times and owners:
/// every replica on a release builds the same bytes, so the manifest's sha256 holds everywhere.
fn tarball(files: &BTreeMap<String, Vec<u8>>) -> std::io::Result<Vec<u8>> {
    let encoder = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    for (name, data) in files {
        let mut header = tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_mode(if name.ends_with(".py") { 0o755 } else { 0o644 });
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(tar::EntryType::Regular);
        archive.append_data(&mut header, name, data.as_slice())?;
    }
    let mut encoder = archive.into_inner()?;
    encoder.flush()?;
    encoder.finish()
}

/// The kit for this instance, built once per process: the address and release do not change
/// while Studio runs.
pub fn kit(state: &AppState) -> &'static Kit {
    static KIT: OnceLock<Kit> = OnceLock::new();
    KIT.get_or_init(|| {
        Kit::build(
            &release(),
            Instance::from_mcp_url(&state.config.agent_mcp_url()),
        )
    })
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(CONNECT_GUIDE_PATH, get(connect_guide))
        .route(MANIFEST_PATH, get(manifest))
        .route("/agent-kit/{version}/agent-kit.tar.gz", get(bundle))
}

fn connect_guide_response(kit: &Kit) -> Response {
    let settings = settings();
    let min = &settings["minimumClient"];
    let bundle_url = kit.bundle_url();
    let guide_kit = studio_core::agent_connect::AgentKitGuide {
        version: &kit.version,
        bundle_url: &bundle_url,
        sha256: &kit.sha256,
        min_claude_code: min["claudeCode"].as_str().unwrap_or("2.1.0"),
        min_codex: min["codex"].as_str().unwrap_or("0.163.0"),
        min_cursor: min["cursor"].as_str().unwrap_or("2.0.0"),
        min_antigravity: min["antigravity"].as_str().unwrap_or("1.0.0"),
        min_capy: min["capy"].as_str().unwrap_or("1.0.0"),
    };
    let body =
        studio_core::agent_connect::connect_guide_markdown(&kit.instance.mcp_url, &guide_kit);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        body,
    )
        .into_response()
}

async fn connect_guide(State(state): State<AppState>) -> Response {
    connect_guide_response(kit(&state))
}

fn sanitize_client(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        .take(64)
        .collect()
}

async fn manifest(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Response {
    let kit = kit(&state);
    let etag = format!("\"{}\"", kit.sha256);
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|tag| tag.trim() == etag));
    let status = if fresh {
        StatusCode::NOT_MODIFIED
    } else {
        StatusCode::OK
    };
    let client = sanitize_client(query.get("client").map(String::as_str));
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(160)
        .collect::<String>();
    tracing::info!(
        target: studio_core::onboarding::LOG_TARGET,
        event = "onboarding.agent_kit_fetched",
        channel = "agent",
        artifact = "manifest",
        version = %kit.version,
        client = %client,
        user_agent = %user_agent,
        status = status.as_u16(),
        outcome = "ok",
        "agent-kit manifest fetched"
    );
    let mut response = if fresh {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        axum::Json(kit.manifest()).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    response
}

async fn bundle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(version): Path<String>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Response {
    let kit = kit(&state);
    let client = sanitize_client(query.get("client").map(String::as_str));
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(160)
        .collect::<String>();
    if version != kit.version {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.agent_kit_fetched",
            channel = "agent",
            artifact = "bundle",
            version = %version,
            client = %client,
            user_agent = %user_agent,
            status = StatusCode::NOT_FOUND.as_u16(),
            outcome = "rejected",
            error_code = "version_mismatch",
            "agent-kit bundle version not found"
        );
        return (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store")],
            format!(
                "This instance serves agent kit {}, not {version}. Read {MANIFEST_PATH} for the current bundle.",
                kit.version
            ),
        )
            .into_response();
    }
    tracing::info!(
        target: studio_core::onboarding::LOG_TARGET,
        event = "onboarding.agent_kit_fetched",
        channel = "agent",
        artifact = "bundle",
        version = %kit.version,
        client = %client,
        user_agent = %user_agent,
        status = StatusCode::OK.as_u16(),
        outcome = "ok",
        "agent-kit bundle fetched"
    );
    (
        [
            (header::CONTENT_TYPE, "application/gzip"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        Body::from(kit.bundle.clone()),
    )
        .into_response()
}
