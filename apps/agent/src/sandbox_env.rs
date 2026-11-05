//! Environment a project snapshot hands to the commands a thread runs for it.
//!
//! Coding sessions and validation commands start with a cleared environment, so a
//! variable the snapshot image sets (`ENV CARGO_HOME=…`) never reaches them. A
//! snapshot recipe may instead write [`FILE`]: `KEY=VALUE` lines, `#` comments and
//! blank lines, values taken literally (no quotes, no expansion). The agent applies
//! these after clearing the environment and before its own fixed variables. Only an
//! allowlist of cache and toolchain locations is accepted (see
//! `system_sandbox_recipe::env::PATH_KEYS`); path values must be absolute. Every other
//! key is refused with a warning. A missing file changes nothing; an unreadable or
//! oversized file is ignored with a warning and never fails a session.
//!
//! Beneath the snapshot's entries sit [`DEFAULTS`]: where the thread image's own
//! toolchains keep caches and on-demand installs. A snapshot entry replaces the
//! default of the same key.
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

use system_sandbox_recipe::env as shared;

/// Written by a repository's `.system/sandbox.Dockerfile`; absent in older snapshots.
pub const FILE: &str = shared::FILE;
const MAX_BYTES: u64 = shared::MAX_BYTES;

/// Variables naming the sandbox's egress proxy and the CA its TLS inspection uses.
/// Commands that start with a cleared environment keep these from the agent's own,
/// or a registry or GitHub download fails certificate verification.
const EGRESS_TRUST: &[&str] = &[
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    // Node's own fetch (corepack, project code) uses the proxy only when this is set.
    "NODE_USE_ENV_PROXY",
];

/// The egress trust and proxy entries of `vars` (normally `std::env::vars()`), in
/// either case; everything else is dropped. Yarn 2+ reads its proxy only from
/// `YARN_HTTP(S)_PROXY`, so those repeat `HTTP(S)_PROXY`.
pub fn egress_trust(vars: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let kept: Vec<(String, String)> = vars
        .into_iter()
        .filter(|(key, _)| EGRESS_TRUST.contains(&key.to_ascii_uppercase().as_str()))
        .collect();
    let yarn: Vec<(String, String)> = ["HTTP_PROXY", "HTTPS_PROXY"]
        .iter()
        .filter_map(|proxy| {
            kept.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(proxy))
                .map(|(_, value)| (format!("YARN_{proxy}"), value.clone()))
        })
        .collect();
    kept.into_iter().chain(yarn).collect()
}

/// The thread image's toolchains are read-only (`/usr`), so their caches and
/// what a project pins (a `rust-toolchain.toml` channel, a `go.mod` toolchain, a
/// `.python-version`, a `packageManager`, a Node version from nvm) go to the thread's own disk, which is
/// writable and survives stop and start. The thread entry links the image's Rust
/// toolchain into `RUSTUP_HOME`.
pub const DEFAULTS: &[(&str, &str)] = &[
    ("CARGO_HOME", "/sandbox/.cargo"),
    ("RUSTUP_HOME", "/sandbox/.rustup"),
    ("GOPATH", "/sandbox/go"),
    ("GOMODCACHE", "/sandbox/go/pkg/mod"),
    ("GOCACHE", "/sandbox/.cache/go-build"),
    ("UV_CACHE_DIR", "/sandbox/.cache/uv"),
    ("UV_PYTHON_INSTALL_DIR", "/sandbox/.local/share/uv/python"),
    // The uv cache and a clone's .venv share the /sandbox volume, so packages are
    // stored once. uv's own default (clone, else copy) stores them twice there; a
    // hardlink that fails (another filesystem) falls back to a copy with a warning.
    ("UV_LINK_MODE", "hardlink"),
    ("npm_config_cache", "/sandbox/.npm"),
    ("COREPACK_HOME", "/sandbox/.corepack"),
    ("NVM_DIR", "/sandbox/.nvm"),
    ("BUN_INSTALL_CACHE_DIR", "/sandbox/.bun/install/cache"),
    (
        "AGENT_BROWSER_EXECUTABLE_PATH",
        "/usr/local/toolchains/chrome-headless-shell/chrome-headless-shell",
    ),
];

/// The snapshot's variables over [`DEFAULTS`], read once per process.
pub fn snapshot() -> &'static [(String, String)] {
    static VARS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    VARS.get_or_init(|| with_defaults(load(Path::new(FILE))))
}

/// [`DEFAULTS`] whose key `snapshot` does not set, then `snapshot`.
pub fn with_defaults(snapshot: Vec<(String, String)>) -> Vec<(String, String)> {
    let defaults: Vec<(String, String)> = DEFAULTS
        .iter()
        .filter(|(key, _)| !snapshot.iter().any(|(set, _)| set == key))
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    defaults.into_iter().chain(snapshot).collect()
}

/// Read and parse `path`; problems are logged and yield no variables.
pub fn load(path: &Path) -> Vec<(String, String)> {
    let mut bytes = Vec::new();
    let read =
        std::fs::File::open(path).and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes));
    match read {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            tracing::warn!(%error, file = %path.display(), "snapshot environment ignored: unreadable");
            Vec::new()
        }
        Ok(_) => match parse(&bytes) {
            Ok(vars) => vars,
            Err(reason) => {
                tracing::warn!(file = %path.display(), reason, "snapshot environment ignored");
                Vec::new()
            }
        },
    }
}

/// Valid entries in file order (a repeated key keeps its last value), parsed by
/// the same rules `system-agent recipe check` applies to a recipe. A whole-file
/// problem is an error; a bad line is skipped with a warning.
pub fn parse(bytes: &[u8]) -> Result<Vec<(String, String)>, &'static str> {
    let parsed = shared::parse(bytes)?;
    for skipped in &parsed.skipped {
        tracing::warn!(
            line = skipped.line,
            reason = skipped.reason,
            "snapshot environment entry skipped"
        );
    }
    Ok(parsed.vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Vec<(String, String)> {
        parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn applies_valid_entries_and_skips_refused_ones() {
        // The rules themselves are tested in system-sandbox-recipe.
        assert_eq!(
            keys("PATH=/evil\nGOMODCACHE=/sandbox/go\n"),
            [("GOMODCACHE".to_owned(), "/sandbox/go".to_owned())]
        );
        assert!(parse(&[0xff, b'A', b'=', b'1']).is_err());
    }

    #[test]
    fn egress_trust_keeps_only_proxy_and_ca_variables() {
        let pairs = |v: &[(&str, &str)]| {
            v.iter()
                .map(|(k, val)| (k.to_string(), val.to_string()))
                .collect::<Vec<_>>()
        };
        let kept = egress_trust(pairs(&[
            ("SSL_CERT_FILE", "/ca"),
            ("GIT_SSL_CAINFO", "/ca"),
            ("https_proxy", "http://p"),
            ("NODE_EXTRA_CA_CERTS", "/ca"),
            ("NODE_USE_ENV_PROXY", "1"),
            ("GITHUB_INSTALLATION_TOKEN", "secret"),
            ("ANTHROPIC_API_KEY", "secret"),
            ("HOME", "/x"),
            ("SSL_CERT_FILE_X", "/x"),
        ]));
        assert_eq!(
            kept,
            pairs(&[
                ("SSL_CERT_FILE", "/ca"),
                ("GIT_SSL_CAINFO", "/ca"),
                ("https_proxy", "http://p"),
                ("NODE_EXTRA_CA_CERTS", "/ca"),
                ("NODE_USE_ENV_PROXY", "1"),
                ("YARN_HTTPS_PROXY", "http://p"),
            ])
        );
        // A snapshot can never set any of them itself.
        for key in EGRESS_TRUST {
            assert!(keys(&format!("{key}=/evil")).is_empty(), "{key}");
        }
    }

    #[test]
    fn snapshot_entries_replace_defaults_of_the_same_key() {
        let vars = with_defaults(keys("CARGO_HOME=/usr/local/cargo\n"));
        let get = |key: &str| {
            vars.iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(get("CARGO_HOME"), ["/usr/local/cargo"]);
        assert_eq!(get("RUSTUP_HOME"), ["/sandbox/.rustup"]);
        assert_eq!(vars.len(), DEFAULTS.len());
    }

    #[test]
    fn missing_unreadable_or_oversized_files_yield_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(&dir.path().join("absent")).is_empty());
        assert!(load(dir.path()).is_empty(), "a directory is unreadable");
        let file = dir.path().join("sandbox.env");
        std::fs::write(&file, "CARGO_HOME=/sandbox/.cargo\n").unwrap();
        assert_eq!(
            load(&file),
            [("CARGO_HOME".into(), "/sandbox/.cargo".into())]
        );
        std::fs::write(&file, vec![b'#'; MAX_BYTES as usize + 1]).unwrap();
        assert!(load(&file).is_empty());
    }
}
