//! Removes credentials from a build log before it is stored.
//!
//! Covers OpenShell `openshell:resolve:` placeholders, GitHub tokens
//! (`ghp_`, `gho_`, `ghs_`, `ghu_`, `github_pat_`), `x-access-token:…@` URL
//! credentials, `Authorization` / `Bearer` values, `Cookie` headers, named
//! secret assignments (`password:`, `token=`, JSON fields), bare JWTs, AWS
//! access keys, Stripe, Slack, GitLab, npm, Google and webhook-signing tokens,
//! and PEM private-key blocks.
use regex::Regex;
use std::sync::LazyLock;

const MASK: &str = "[redacted]";

static PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    [
        (
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
            MASK.to_owned(),
        ),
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
            r"(?i)\b((?:set-)?cookies?\s*[:=]\s*)[^\r\n]*",
            format!("${{1}}{MASK}"),
        ),
        (
            r#"(?i)(\b(?:[a-z0-9_-]*(?:[_-]key|api[_-]?key|token|secret|passw(?:or)?d|passphrase)|(?:[a-z0-9_-]*[_-])?(?:pwd|session(?:[_-]?id)?|sid|auth|credentials?|cookies?))(?:\\?["'])?\s*[=:]\s*)(?:(?:bearer|basic|token)\s+)?(?:\[redacted\]|\\"(?:[^"\\]|\\[^"])*\\"|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^\s"'&]+)"#,
            format!("${{1}}{MASK}"),
        ),
        (
            r"\beyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]*",
            MASK.to_owned(),
        ),
        (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", MASK.to_owned()),
        (r"\b[sr]k_(?:live|test)_[A-Za-z0-9]+", MASK.to_owned()),
        (r"\bxox[abeoprs]-[A-Za-z0-9-]+", MASK.to_owned()),
        (r"\bxapp-[A-Za-z0-9-]+", MASK.to_owned()),
        (r"\bpk_live_[A-Za-z0-9]+", MASK.to_owned()),
        (r"\bsk-[A-Za-z0-9_-]{8,}", MASK.to_owned()),
        (r"\bwhsec_[A-Za-z0-9]{8,}", MASK.to_owned()),
        (r"\bglpat-[A-Za-z0-9_-]{8,}", MASK.to_owned()),
        (r"\bnpm_[A-Za-z0-9]{8,}", MASK.to_owned()),
        (r"\bAIza[A-Za-z0-9_-]{8,}", MASK.to_owned()),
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

    #[test]
    fn masks_escaped_json_wider_keys_bare_tokens_and_whole_values() {
        for (log, secret) in [
            (r#"{\"password\":\"esc-fixture\",\"a\":1}"#, "esc-fixture"),
            ("secret_key=k-fixture-1;tail", "tail"),
            ("passphrase: pp-fixture", "pp-fixture"),
            ("sid=s-fixture", "s-fixture"),
            ("cookies: c-fixture", "c-fixture"),
            ("t sk-fixturefixture1 t", "sk-fixturefixture1"),
            ("t whsec_fixturefixture1 t", "whsec_fixturefixture1"),
            ("t glpat-fixturefixture1 t", "glpat-fixturefixture1"),
            ("t npm_fixturefixture1 t", "npm_fixturefixture1"),
            ("t AIzafixturefixture1 t", "AIzafixturefixture1"),
            ("t xapp-1-fixture t", "xapp-1-fixture"),
            ("t pk_live_fixture1234 t", "pk_live_fixture1234"),
            (
                "-----BEGIN PRIVATE KEY-----\nbody-fixture\n-----END PRIVATE KEY-----",
                "body-fixture",
            ),
            ("token=a1,b2-fixture)", "b2-fixture"),
        ] {
            let out = redact(log);
            assert!(
                !out.contains(secret) && out.contains("[redacted]"),
                "{log} -> {out}"
            );
        }
        assert_eq!(
            redact("keyboard: monkey valid=1"),
            "keyboard: monkey valid=1"
        );
    }
}
