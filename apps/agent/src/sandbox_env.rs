//! Writable toolchain and dependency cache locations for every thread, and the environment
//! the commands the agent runs in the sandbox start with.
use std::{path::Path, sync::OnceLock};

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
    // Cargo's built-in Git client reads no `url.<base>.insteadOf`, so a session could not
    // point a dependency pinned to a private repository at the project's own checkout.
    // The `git` command does, and it is the binary the thread policy admits to GitHub.
    ("CARGO_NET_GIT_FETCH_WITH_CLI", "true"),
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
    //
    // `--no-sandbox` alone is not enough in a thread sandbox: the zygote cannot fork
    // ("Zygote could not fork: process_type gpu-process"), and /dev/shm is under the
    // 64 MB Chrome wants. Foundry, 11 November 2026: `thread_screenshot` failed with
    // "CDP response channel closed" and a delivery turn spent 24 of its 74 steps finding
    // these flags by trial; with them the repository's own browser tests ran.
    ("AGENT_BROWSER_ARGS", CHROME_ARGS),
];

/// Flags headless Chrome needs to start in a thread sandbox, in the
/// comma-separated form `AGENT_BROWSER_ARGS` takes.
pub const CHROME_ARGS: &str = "--no-sandbox,--no-zygote,--disable-dev-shm-usage,--disable-gpu";

/// Shared defaults survive the cleared environment of the coding harness and of the
/// thread's own shell.
pub fn environment() -> &'static [(String, String)] {
    static VARS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    VARS.get_or_init(|| {
        DEFAULTS
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            // A sandbox with a CPU quota reports its host's CPUs: tell the tools the quota.
            .chain(crate::parallelism::tool_environment(
                crate::parallelism::limited(),
            ))
            .collect()
    })
}

/// The environment of a command started with a cleared one: the [`DEFAULTS`], `HOME` when
/// given, and the egress proxy and CA from `agent` (normally `std::env::vars()`). Callers add
/// what only they set, such as a pinned `PATH` or `CI=1`. The sandbox backend keeps only
/// PATH, LANG, LC_ALL, TERM and TMPDIR, and uid 10001 has no passwd entry, so without these
/// pnpm aborts with no home directory and no download gets past the proxy.
pub fn command_env(
    home: Option<&Path>,
    agent: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    environment()
        .iter()
        .cloned()
        .chain(home.map(|home| ("HOME".to_owned(), home.display().to_string())))
        .chain(egress_trust(agent))
        .collect()
}

/// `program` with the environment validation commands get: [`command_env`] with the coding
/// `HOME`, and `PATH` pinned to [`crate::validation::SANDBOX_PATH`].
pub(crate) fn command(program: &str) -> tokio::process::Command {
    let (root, _) = crate::coding::sandbox_dirs();
    let mut command = tokio::process::Command::new(program);
    command
        .env_clear()
        .envs(command_env(Some(&root.join("home")), std::env::vars()))
        .env("PATH", crate::validation::SANDBOX_PATH);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn a_sandbox_command_gets_the_defaults_its_home_and_only_the_egress_trust() {
        let pairs = |v: &[(&str, &str)]| {
            v.iter()
                .map(|(k, val)| (k.to_string(), val.to_string()))
                .collect::<Vec<_>>()
        };
        let agent = pairs(&[
            ("HOME", "/agent"),
            ("PATH", "/agent/bin"),
            ("HTTPS_PROXY", "http://egress:3128"),
            ("GITHUB_INSTALLATION_TOKEN", "secret"),
        ]);
        let expected = |home: &[(&str, &str)]| {
            let mut expected = environment().to_vec();
            expected.extend(pairs(home));
            expected.extend(pairs(&[
                ("HTTPS_PROXY", "http://egress:3128"),
                ("YARN_HTTPS_PROXY", "http://egress:3128"),
            ]));
            expected
        };
        assert_eq!(
            command_env(Some(Path::new("/sandbox/.coding/home")), agent.clone()),
            expected(&[("HOME", "/sandbox/.coding/home")])
        );
        assert_eq!(command_env(None, agent), expected(&[]));
    }
}
