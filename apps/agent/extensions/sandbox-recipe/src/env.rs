//! `/etc/system/sandbox.env`: the environment a project snapshot hands to the
//! commands a thread runs. `KEY=VALUE` lines, `#` comments and blank lines, values
//! taken literally (no quotes, no expansion). Keys the agent sets, and keys that
//! steer loading, proxies, trust or credentials, are refused.

/// Written by a repository's `.system/sandbox.Dockerfile`; absent in older snapshots.
pub const FILE: &str = "/etc/system/sandbox.env";
pub const MAX_BYTES: u64 = 64 * 1024;
pub const MAX_ENTRIES: usize = 128;
pub const MAX_VALUE: usize = 4096;

/// Keys the agent sets itself or that change how commands load, connect or
/// authenticate. Applies to the exact key and, for prefixes, any key it starts.
pub const RESERVED: &[&str] = &[
    "PATH",
    "HOME",
    "CI",
    "IS_SANDBOX",
    "DISABLE_AUTOUPDATER",
    "SHELL",
    "ENV",
    "BASH_ENV",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
];
pub const RESERVED_PREFIXES: &[&str] = &[
    "LD_",
    "DYLD_",
    "SSL_CERT_",
    "GIT_",
    "GITHUB_",
    "GH_",
    "CLAUDE_",
    "CODEX_",
    "CURSOR_",
    "ANTHROPIC_",
    "OPENAI_",
    "OPENSHELL_",
    "SYSTEM_",
];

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
                parsed.vars.push((key.to_owned(), value.to_owned()));
                if parsed.vars.len() > MAX_ENTRIES {
                    return Err("more than 128 entries");
                }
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
    let mut bytes = key.bytes();
    let valid = bytes
        .next()
        .is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if !valid {
        return Err("key must match [A-Z_][A-Z0-9_]*");
    }
    if RESERVED.contains(&key) || RESERVED_PREFIXES.iter().any(|p| key.starts_with(p)) {
        return Err("key is reserved for the agent");
    }
    if value.len() > MAX_VALUE || value.contains(['\0', '\r', '\n']) {
        return Err("value is too long or contains a control character");
    }
    Ok(())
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
             EMPTY=\nQUOTED=\"$HOME/x\"\nEQ=a=b\nCARGO_HOME=/other\n",
        );
        assert_eq!(
            vars,
            [
                ("RUSTUP_HOME", "/usr/local/rustup"),
                ("EMPTY", ""),
                ("QUOTED", "\"$HOME/x\""),
                ("EQ", "a=b"),
                ("CARGO_HOME", "/other"),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
        );
    }

    #[test]
    fn skips_invalid_and_reserved_keys() {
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
                reason: "key is reserved for the agent"
            }]
        );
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
}
