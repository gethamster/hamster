//! Removes credentials from a build log before it is stored.
//!
//! Covers OpenShell `openshell:resolve:` placeholders, GitHub tokens
//! (`ghp_`, `gho_`, `ghs_`, `ghu_`, `github_pat_`), `x-access-token:…@` URL
//! credentials, `Authorization` / `Bearer` values, `Cookie` headers, named
//! secret assignments (`password:`, `token=`, JSON fields), bare JWTs, AWS
//! access keys, Stripe live keys and Slack tokens.
use regex::Regex;
use std::sync::LazyLock;

const MASK: &str = "[redacted]";

static PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    [
        (r"openshell:resolve:\S+", MASK.to_owned()),
        (
            r"\b(?:ghp|gho|ghs|ghu)_[A-Za-z0-9]{20,}|\bgithub_pat_[A-Za-z0-9_]{20,}",
            MASK.to_owned(),
        ),
        (
            r"x-access-token:[^@\s]*@",
            format!("x-access-token:{MASK}@"),
        ),
        (
            r"(?i)(authorization\s*[:=]\s*(?:bearer\s+|basic\s+|token\s+)?)[^\s'\x22]+",
            format!("${{1}}{MASK}"),
        ),
        (
            r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{8,}",
            format!("${{1}}{MASK}"),
        ),
        (
            r"(?i)\b((?:set-)?cookie\s*[:=]\s*)[^\r\n]*",
            format!("${{1}}{MASK}"),
        ),
        (
            r#"(?i)(\b[a-z0-9_-]*(?:api[_-]?key|token|secret|passw(?:or)?d)["']?\s*[=:]\s*)(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^\s"'&,;})\]]+)"#,
            format!("${{1}}{MASK}"),
        ),
        (
            r"\beyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]*",
            MASK.to_owned(),
        ),
        (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", MASK.to_owned()),
        (r"\b[sr]k_(?:live|test)_[A-Za-z0-9]+", MASK.to_owned()),
        (r"\bxox[abeoprs]-[A-Za-z0-9-]+", MASK.to_owned()),
    ]
    .into_iter()
    .map(|(pattern, replacement)| (Regex::new(pattern).expect("redaction pattern"), replacement))
    .collect()
});

/// `log` with every credential replaced by `[redacted]`.
pub(crate) fn redact(log: &str) -> String {
    PATTERNS
        .iter()
        .fold(log.to_owned(), |text, (pattern, replacement)| {
            pattern
                .replace_all(&text, replacement.as_str())
                .into_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn credentials_are_removed_and_plain_text_is_kept() {
        let token = format!("ghp_{}", "a".repeat(36));
        let log = format!(
            "clone https://x-access-token:{token}@github.com/o/r\nAuthorization: Bearer abc.def-123\nENV openshell:resolve:env:KEY\nuse github_pat_{} ok\nbuild passed",
            "B".repeat(30)
        );
        let out = redact(&log);
        for secret in [&token, "abc.def-123", "openshell:resolve", "github_pat_"] {
            assert!(!out.contains(secret), "{secret} in {out}");
        }
        assert!(out.contains("build passed") && out.contains("github.com/o/r"));
    }
}
