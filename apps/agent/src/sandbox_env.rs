//! Writable toolchain and dependency cache locations for every thread.
use std::sync::OnceLock;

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
    ("XDG_CACHE_HOME", "/sandbox/.cache"),
    ("CARGO_HOME", "/sandbox/.cargo"),
    ("RUSTC_WRAPPER", "/usr/bin/sccache"),
    ("SCCACHE_DIR", "/sandbox/.cache/sccache"),
    ("SCCACHE_CACHE_SIZE", "1G"),
    ("SCCACHE_BASEDIRS", "/sandbox"),
    // Local compiler communication stays inside the writable filesystem policy.
    ("SCCACHE_SERVER_UDS", "/sandbox/.sccache.sock"),
    ("CARGO_INCREMENTAL", "0"),
    ("PIP_CACHE_DIR", "/sandbox/.cache/pip"),
    ("PIP_FIND_LINKS", "/sandbox/.cache/pip/wheels"),
    ("PNPM_STORE_DIR", "/sandbox/.pnpm-store"),
    ("npm_config_store_dir", "/sandbox/.pnpm-store"),
    ("YARN_GLOBAL_FOLDER", "/sandbox/.yarn/berry"),
    ("YARN_ENABLE_GLOBAL_CACHE", "true"),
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
    // The thread's seccomp profile denies the user namespaces Chrome's own sandbox
    // needs, and the thread shows none of the container markers agent-browser checks
    // before adding this itself, so Chrome would exit with "No usable sandbox!".
    ("AGENT_BROWSER_ARGS", "--no-sandbox"),
];

/// Shared defaults survive the cleared environment of the coding harness and of the
/// thread's own shell.
pub fn environment() -> &'static [(String, String)] {
    static VARS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    VARS.get_or_init(|| {
        DEFAULTS
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_launches_without_chromes_own_sandbox() {
        let vars = environment();
        for (key, value) in [
            ("AGENT_BROWSER_ARGS", "--no-sandbox"),
            (
                "AGENT_BROWSER_EXECUTABLE_PATH",
                "/usr/local/toolchains/chrome-headless-shell/chrome-headless-shell",
            ),
        ] {
            assert!(vars.contains(&(key.into(), value.into())), "{key}");
        }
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
    }
}
