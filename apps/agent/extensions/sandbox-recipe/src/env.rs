//! `/etc/system/sandbox.env`: the environment a project snapshot hands to the
//! commands a thread runs. `KEY=VALUE` lines, `#` comments and blank lines, values
//! taken literally (no quotes, no expansion). Only an allowlist of cache and
//! toolchain locations is accepted ([`PATH_KEYS`], absolute paths, and
//! [`FLAG_KEYS`], `true` or `false`); every other key is refused.

/// Written by a repository's `.system/sandbox.Containerfile`; absent in older snapshots.
pub const FILE: &str = "/etc/system/sandbox.env";
pub const MAX_BYTES: u64 = 64 * 1024;
pub const MAX_VALUE: usize = 4096;

/// The only keys a snapshot may set: where caches and toolchains live. Everything
/// else is refused, including variables that load code (`NODE_OPTIONS`, `RUSTC_WRAPPER`,
/// `PYTHONPATH`, `LD_*`), redirect registries (`NPM_CONFIG_REGISTRY`), change trust or
/// proxies, or carry credentials. `PATH` is not allowed: put tools in `/usr/local/bin`.
pub const PATH_KEYS: &[&str] = &[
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
pub const FLAG_KEYS: &[&str] = &["CARGO_NET_GIT_FETCH_WITH_CLI"];
const ALLOWLIST_HINT: &str = "key is not an allowed cache or toolchain location (CARGO_HOME, \
    RUSTUP_HOME, CARGO_NET_GIT_FETCH_WITH_CLI, GOMODCACHE, GOPATH, GOCACHE, PIP_CACHE_DIR, \
    UV_CACHE_DIR, NPM_CONFIG_CACHE, YARN_CACHE_FOLDER, PNPM_STORE_DIR, GRADLE_USER_HOME, \
    BUNDLE_PATH, GEM_HOME, DENO_DIR, COMPOSER_CACHE_DIR, NUGET_PACKAGES)";

/// A line that was not applied, with its 1-based number and the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub line: usize,
    pub reason: &'static str,
}

/// The applied entries in file order (a repeated key keeps its last value) and the
/// lines that were skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    pub vars: Vec<(String, String)>,
    pub skipped: Vec<Skipped>,
}

/// Parse a whole file. A whole-file problem is an error; a bad line is skipped.
pub fn parse(bytes: &[u8]) -> Result<Parsed, &'static str> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err("larger than 64 KiB");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8")?;
    let mut parsed = Parsed::default();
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
                parsed.vars.retain(|(existing, _)| existing != key);
                // No entry cap: the allowlist plus dedup bounds the list.
                parsed.vars.push((key.to_owned(), value.to_owned()));
            }
            Err(reason) => parsed.skipped.push(Skipped {
                line: index + 1,
                reason,
            }),
        }
    }
    Ok(parsed)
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
        parse(text.as_bytes()).unwrap().vars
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
            let parsed = parse(line.as_bytes()).unwrap();
            assert!(parsed.vars.is_empty(), "{line}");
            assert_eq!(parsed.skipped.len(), 1, "{line}");
        }
        let parsed = parse(b"PATH=/evil\nGOMODCACHE=/sandbox/go\n").unwrap();
        assert_eq!(parsed.vars.len(), 1);
        assert_eq!(
            parsed.skipped,
            [Skipped {
                line: 1,
                reason: ALLOWLIST_HINT
            }]
        );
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
        assert!(keys("CARGO_HOME=/a\0b").is_empty());
        let path = |n: usize| format!("CARGO_HOME=/{}", "x".repeat(n - 1));
        assert!(keys(&path(MAX_VALUE + 1)).is_empty());
        assert_eq!(keys(&path(MAX_VALUE)).len(), 1);
        assert!(parse(&[0xff, b'A', b'=', b'1']).is_err());
        let large = format!("# {}\n", "x".repeat(MAX_BYTES as usize));
        assert!(parse(large.as_bytes()).is_err());
    }
}
