//! Removes credentials from a build log before it is stored.
//!
//! Delegates to [`system_secret_redact::redact_log`], which covers OpenShell
//! `openshell:resolve:` placeholders, GitHub tokens (`ghp_`, `gho_`, `ghs_`,
//! `ghu_`, `github_pat_`), `x-access-token:…@` URL credentials,
//! `Authorization` / `Bearer` values, `Cookie` headers, named secret
//! assignments (`password:`, `token=`, JSON fields), bare JWTs, AWS access
//! keys, Stripe, Slack, GitLab, npm, Google and webhook-signing tokens, and
//! PEM private-key blocks.

/// `log` with every credential replaced by `[redacted]`.
pub(crate) fn redact(log: &str) -> String {
    system_secret_redact::redact_log(log)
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
