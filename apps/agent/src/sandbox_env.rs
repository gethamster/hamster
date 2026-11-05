//! Environment a project snapshot hands to the commands a thread runs for it.
//!
//! Coding sessions and validation commands start with a cleared environment, so a
//! variable the snapshot image sets (`ENV CARGO_HOME=…`) never reaches them. A
//! snapshot recipe may instead write [`FILE`]: `KEY=VALUE` lines, `#` comments and
//! blank lines, values taken literally (no quotes, no expansion). The agent applies
//! these after clearing the environment and before its own fixed variables. Only an
//! allowlist of cache and toolchain locations is accepted (see `PATH_KEYS`); path
//! values must be absolute. Every other key is refused with a warning. A missing file changes nothing; an unreadable or oversized file is
//! ignored with a warning and never fails a session.
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

/// Written by a project's `.system/sandbox.Dockerfile`; absent in older snapshots.
pub const FILE: &str = "/etc/system/sandbox.env";
const MAX_BYTES: u64 = 64 * 1024;
const MAX_ENTRIES: usize = 128;
const MAX_VALUE: usize = 4096;

/// The only keys a snapshot may set: where caches and toolchains live. Everything
/// else is refused, including variables that load code (`NODE_OPTIONS`, `RUSTC_WRAPPER`,
/// `PYTHONPATH`, `LD_*`), redirect registries (`NPM_CONFIG_REGISTRY`), change trust or
/// proxies, or carry credentials. `PATH` is not allowed: put tools in `/usr/local/bin`.
const PATH_KEYS: &[&str] = &[
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOMODCACHE",
    "GOPATH",
    "GOCACHE",
    "PIP_CACHE_DIR",
    "UV_CACHE_DIR",
    "NPM_CONFIG_CACHE",
    "npm_config_cache",
    "YARN_CACHE_FOLDER",
    "PNPM_STORE_DIR",
    "GRADLE_USER_HOME",
    "BUNDLE_PATH",
    "GEM_HOME",
    "DENO_DIR",
    "COMPOSER_CACHE_DIR",
    "NUGET_PACKAGES",
];
/// Allowed keys whose value is `true` or `false`.
const FLAG_KEYS: &[&str] = &["CARGO_NET_GIT_FETCH_WITH_CLI"];
const ALLOWLIST_HINT: &str = "key is not an allowed cache or toolchain location (CARGO_HOME, \
    RUSTUP_HOME, CARGO_NET_GIT_FETCH_WITH_CLI, GOMODCACHE, GOPATH, GOCACHE, PIP_CACHE_DIR, \
    UV_CACHE_DIR, NPM_CONFIG_CACHE, YARN_CACHE_FOLDER, PNPM_STORE_DIR, GRADLE_USER_HOME, \
    BUNDLE_PATH, GEM_HOME, DENO_DIR, COMPOSER_CACHE_DIR, NUGET_PACKAGES)";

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
];

/// The egress trust and proxy entries of `vars` (normally `std::env::vars()`), in
/// either case; everything else is dropped.
pub fn egress_trust(vars: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter(|(key, _)| EGRESS_TRUST.contains(&key.to_ascii_uppercase().as_str()))
        .collect()
}

/// The snapshot's variables, read once per process.
pub fn snapshot() -> &'static [(String, String)] {
    static VARS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    VARS.get_or_init(|| load(Path::new(FILE)))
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

/// Valid entries in file order (a repeated key keeps its last value). A whole-file
/// problem is an error; a bad line is skipped with a warning.
pub fn parse(bytes: &[u8]) -> Result<Vec<(String, String)>, &'static str> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err("larger than 64 KiB");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8")?;
    let mut vars: Vec<(String, String)> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let entry = line
            .split_once('=')
            .ok_or("expected KEY=VALUE")
            .and_then(|(key, value)| check(key, value).map(|()| (key, value)));
        match entry {
            Ok((key, value)) => {
                vars.retain(|(existing, _)| existing != key);
                vars.push((key.to_owned(), value.to_owned()));
                if vars.len() > MAX_ENTRIES {
                    return Err("more than 128 entries");
                }
            }
            Err(reason) => {
                tracing::warn!(
                    line = index + 1,
                    reason,
                    "snapshot environment entry skipped"
                );
            }
        }
    }
    Ok(vars)
}

fn check(key: &str, value: &str) -> Result<(), &'static str> {
    if value.len() > MAX_VALUE || value.contains(['\0', '\r', '\n']) {
        return Err("value is too long or contains a control character");
    }
    if PATH_KEYS.contains(&key) {
        return if value.starts_with('/') {
            Ok(())
        } else {
            Err("value must be an absolute path")
        };
    }
    if FLAG_KEYS.contains(&key) {
        return if matches!(value, "true" | "false") {
            Ok(())
        } else {
            Err("value must be true or false")
        };
    }
    Err(ALLOWLIST_HINT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Vec<(String, String)> {
        parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn parses_literal_entries_comments_and_blank_lines() {
        let vars = keys(
            "# cache\n\nCARGO_HOME=/sandbox/.cargo\r\n  RUSTUP_HOME=/usr/local/rustup  \n\
             GOPATH=/sandbox/go=x\nCARGO_HOME=/other\n",
        );
        assert_eq!(
            vars,
            [
                ("RUSTUP_HOME", "/usr/local/rustup"),
                ("GOPATH", "/sandbox/go=x"),
                ("CARGO_HOME", "/other"),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
        );
    }

    #[test]
    fn skips_invalid_and_non_allowlisted_keys() {
        for line in [
            "PATH=/evil",
            "HOME=/x",
            "CODEX_HOME=/x",
            "IS_SANDBOX=0",
            "CI=0",
            "LD_PRELOAD=/x.so",
            "DYLD_INSERT_LIBRARIES=/x",
            "HTTPS_PROXY=http://x",
            "NO_PROXY=*",
            "SSL_CERT_FILE=/x",
            "NODE_EXTRA_CA_CERTS=/x",
            "GITHUB_INSTALLATION_TOKEN=x",
            "GIT_CONFIG_GLOBAL=/x",
            "GIT_SSH_COMMAND=x",
            "GH_TOKEN=x",
            "CLAUDE_CODE_OAUTH_TOKEN=x",
            "ANTHROPIC_BASE_URL=http://x",
            "BASH_ENV=/x",
            "https_proxy=http://x",
            "lower=x",
            "1ABC=x",
            "A-B=x",
            " =x",
            "=x",
            "NOEQUALS",
            "export CARGO_HOME=/x",
            "A B=x",
        ] {
            assert!(keys(line).is_empty(), "{line}");
        }
        assert_eq!(keys("PATH=/evil\nGOMODCACHE=/sandbox/go\n").len(), 1);
    }

    #[test]
    fn refuses_code_loading_registry_and_credential_keys() {
        for line in [
            "NODE_OPTIONS=--require /x.js",
            "NODE_TLS_REJECT_UNAUTHORIZED=0",
            "PYTHONPATH=/x",
            "RUBYOPT=-r/x",
            "JAVA_TOOL_OPTIONS=-javaagent:/x.jar",
            "RUSTC_WRAPPER=/x",
            "RUSTFLAGS=-C linker=/x",
            "CARGO_REGISTRY_TOKEN=x",
            "NPM_CONFIG_REGISTRY=http://evil",
            "npm_config_registry=http://evil",
            "TMPDIR=/x",
            "ZDOTDIR=/x",
            "PROMPT_COMMAND=x",
        ] {
            assert!(keys(line).is_empty(), "{line}");
        }
    }

    #[test]
    fn accepts_cache_locations_with_absolute_paths_only() {
        let vars = keys(
            "CARGO_HOME=/sandbox/.cargo\nnpm_config_cache=/sandbox/.npm\n\
             NPM_CONFIG_CACHE=/sandbox/.npm\nGOMODCACHE=/sandbox/go\n\
             CARGO_NET_GIT_FETCH_WITH_CLI=true\n",
        );
        assert_eq!(vars.len(), 5);
        for line in [
            "CARGO_HOME=relative/dir",
            "GOPATH=",
            "CARGO_NET_GIT_FETCH_WITH_CLI=yes",
        ] {
            assert!(keys(line).is_empty(), "{line}");
        }
    }

    #[test]
    fn rejects_bad_values_and_whole_bad_files() {
        assert!(keys("A=a\0b").is_empty());
        assert!(keys(&format!("A={}", "x".repeat(MAX_VALUE + 1))).is_empty());
        assert_eq!(keys(&format!("A={}", "x".repeat(MAX_VALUE))).len(), 1);
        assert!(parse(&[0xff, b'A', b'=', b'1']).is_err());
        let many: String = (0..=MAX_ENTRIES).map(|i| format!("K{i}=v\n")).collect();
        assert!(parse(many.as_bytes()).is_err());
        let enough: String = (0..MAX_ENTRIES).map(|i| format!("K{i}=v\n")).collect();
        assert_eq!(keys(&enough).len(), MAX_ENTRIES);
        let large = format!("# {}\n", "x".repeat(MAX_BYTES as usize));
        assert!(parse(large.as_bytes()).is_err());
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
            ])
        );
        // A snapshot can never set any of them itself.
        for key in EGRESS_TRUST {
            assert!(keys(&format!("{key}=/evil")).is_empty(), "{key}");
        }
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
