//! Shared secret-pattern redaction for agent tool outputs, conversation projections,
//! outbound Slack messages, and build logs.
//!
//! Two redaction levels are provided:
//!
//! - [`redact_secrets`]: High-precision credential DLP for developer-facing and model-facing
//!   text (tool outputs, conversation streams/transcripts, Slack messages). Redacts unambiguous
//!   secret formats (PEM private keys, OpenShell placeholders, GitHub/AWS/Stripe/Slack/OpenAI/
//!   Anthropic/GitLab/npm/Google/webhook tokens, bare JWTs, `x-access-token:…@` URLs, and
//!   `Authorization: Bearer|Basic|Token …` / bare `Bearer <token>` values) without corrupting
//!   normal code snippets, UUIDs, git commit SHAs, Studio URLs, or Markdown prose.
//! - [`redact_log`]: Full build-log and trace-snapshot redaction, adding broader header
//!   (`Cookie`, `Set-Cookie`, generic `Authorization`) and named key/value assignment rules
//!   (`password=`, `token:`, `secret_key=`, etc.).
use regex::{Captures, Regex};
use std::borrow::Cow;
use std::sync::LazyLock;

/// Replacement token inserted in place of redacted credentials.
pub const MASK: &str = "[redacted]";

/// High-precision patterns safe for arbitrary developer text, code, and Markdown.
static SECRET_PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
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
            r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{32,}",
            MASK.to_owned(),
        ),
        (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", MASK.to_owned()),
        (
            r#"(?i)(\baws_secret_access_key["']?\s*[:=]\s*["']?)[A-Za-z0-9/+=]{40}(\z|[^A-Za-z0-9/+=])"#,
            format!("${{1}}{MASK}${{2}}"),
        ),
        (r"\b[sr]k_live_[A-Za-z0-9]+", MASK.to_owned()),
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
    .map(|(pattern, replacement)| {
        (
            Regex::new(pattern).expect("secret redaction pattern"),
            replacement,
        )
    })
    .collect()
});

/// `Authorization: Bearer|Basic|Token <value>`. The setup placeholder `<your token>` (or
/// `<your-token>`, `<your_token>`) is kept, so setup copy that a model rewrote with a real
/// space stays copyable.
static AUTHORIZATION_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(\bauthorization\s*[:=]\s*(?:bearer|basic|token)\s+)((?i:<your[ _-]token>)|[^\s'\x22]+)",
    )
    .expect("authorization redaction pattern")
});

fn is_placeholder(value: &str) -> bool {
    value.len() == "<your token>".len()
        && value.starts_with('<')
        && value.ends_with('>')
        && value[1..value.len() - 1]
            .to_ascii_lowercase()
            .replace(['-', '_'], " ")
            == "your token"
}

/// Bare `Bearer <token>` matcher used by [`redact_secrets`] with a token-shape guard so
/// ordinary English prose (such as "bearer authentication" or "bearer credentials") is
/// left untouched.
static BARE_BEARER_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\bbearer\s+)([A-Za-z0-9._~+/=-]{8,})").expect("bearer redaction pattern")
});

/// Additional broader patterns used only for build logs and trace snapshots ([`redact_log`]).
static LOG_EXTRA_PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    [
        (
            r"\beyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]*",
            MASK.to_owned(),
        ),
        (r"\b[sr]k_test_[A-Za-z0-9]+", MASK.to_owned()),
        (
            r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{8,}",
            format!("${{1}}{MASK}"),
        ),
        (
            r"(?i)\b((?:set-)?cookies?\s*[:=]\s*)[^\r\n]*",
            format!("${{1}}{MASK}"),
        ),
        (
            r#"(?i)(\b(?:[a-z0-9_-]*(?:[_-]key|api[_-]?key|token|secret|passw(?:or)?d|passphrase|authorization)|(?:[a-z0-9_-]*[_-])?(?:pwd|session(?:[_-]?id)?|sid|auth|credentials?|cookies?))(?:\\?["'])?\s*(?:=>|[=:])\s*)(?:(?:bearer|basic|token)\s+)?(?:\[redacted\]|\\"(?:[^"\\]|\\[^"])*\\"|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\\?["'][^\r\n]*|[^\s"'&]+)"#,
            format!("${{1}}{MASK}"),
        ),
        // After the rule above, which reads quotes and `=>`: this one takes the rest of a header
        // value that has an `&`.
        (
            r"(?i)(authorization\s*[:=]\s*(?:bearer\s+|basic\s+|token\s+)?)[^\s'\x22]+",
            format!("${{1}}{MASK}"),
        ),
    ]
    .into_iter()
    .map(|(pattern, replacement)| (Regex::new(pattern).expect("log redaction pattern"), replacement))
    .collect()
});

/// Returns `true` when `token` looks like a credential rather than an ordinary English word
/// (for example "authentication", "credentials", "Authentication", or "authorization").
fn looks_like_bearer_token(token: &str) -> bool {
    let has_digit_or_symbol = token
        .bytes()
        .any(|b| b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-'));
    if has_digit_or_symbol {
        return true;
    }
    let has_inner_upper = token.bytes().skip(1).any(|b| b.is_ascii_uppercase());
    let has_lower = token.bytes().any(|b| b.is_ascii_lowercase());
    (has_inner_upper && has_lower) || token.len() >= 24
}

/// Redact high-precision credential patterns from `input`, returning `Cow::Borrowed` when
/// no pattern matches.
///
/// Safe for code snippets, UUIDs, git SHAs, Studio/Foundry URLs, Slack links, and Markdown.
pub fn redact_secrets(input: &str) -> Cow<'_, str> {
    let mut current: Cow<'_, str> = Cow::Borrowed(input);
    for (pattern, replacement) in SECRET_PATTERNS.iter() {
        if let Cow::Owned(replaced) = pattern.replace_all(&current, replacement.as_str()) {
            current = Cow::Owned(replaced);
        }
    }
    if AUTHORIZATION_PATTERN.is_match(&current) {
        let mut changed = false;
        let replaced = AUTHORIZATION_PATTERN.replace_all(&current, |caps: &Captures<'_>| {
            if is_placeholder(&caps[2]) {
                caps[0].to_owned()
            } else {
                changed = true;
                format!("{}{MASK}", &caps[1])
            }
        });
        if changed {
            current = Cow::Owned(replaced.into_owned());
        }
    }
    if BARE_BEARER_PATTERN.is_match(&current) {
        let mut changed = false;
        let replaced = BARE_BEARER_PATTERN.replace_all(&current, |caps: &Captures<'_>| {
            let prefix = &caps[1];
            let raw_token = &caps[2];
            let trimmed = raw_token.trim_end_matches('.');
            let trailing_dots = &raw_token[trimmed.len()..];
            if trimmed.len() >= 8 && looks_like_bearer_token(trimmed) {
                changed = true;
                format!("{prefix}{MASK}{trailing_dots}")
            } else {
                caps[0].to_owned()
            }
        });
        if changed {
            current = Cow::Owned(replaced.into_owned());
        }
    }
    current
}

/// Redact credentials from a build log or trace snapshot using both high-precision secret
/// patterns and broader log-specific header/assignment rules.
pub fn redact_log(log: &str) -> String {
    let text = redact_secrets(log).into_owned();
    LOG_EXTRA_PATTERNS
        .iter()
        .fold(text, |text, (pattern, replacement)| {
            pattern
                .replace_all(&text, replacement.as_str())
                .into_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::{redact_log, redact_secrets};
    use std::borrow::Cow;

    #[test]
    fn redact_secrets_keeps_the_token_placeholder_copyable() {
        for text in [
            "OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<your token>",
            "OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer <your token>",
            "Authorization: Bearer <your token>",
            "`OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer <your-token>`",
        ] {
            assert!(matches!(redact_secrets(text), Cow::Borrowed(_)), "{text}");
        }
        assert_eq!(
            redact_secrets("Authorization=Bearer abcDEF123456789xyz"),
            "Authorization=Bearer [redacted]"
        );
        assert_eq!(
            redact_secrets("Authorization: Bearer <abc123realtoken>"),
            "Authorization: Bearer [redacted]"
        );
        assert_eq!(
            redact_secrets("Authorization: Bearer <correcthorsebattery>"),
            "Authorization: Bearer [redacted]"
        );
        assert_eq!(
            redact_secrets("authorization=bearer realtoken"),
            "authorization=bearer [redacted]"
        );
    }

    #[test]
    fn redact_secrets_scrubs_all_supported_credential_formats() {
        let gh_classic = format!("ghp_{}", "A".repeat(36));
        let gh_pat = format!("github_pat_{}", "B".repeat(30));
        let aws_akia = concat!("AKIA", "IOSFODNN7EXAMPLE");
        let aws_asia = concat!("ASIA", "IOSFODNN7EXAMPLE");
        let aws_secret = concat!("wJalrXUtnFEMI/", "K7MDENG/bPxRfiCYEXAMPLEKEY");
        let aws_secret_eq = concat!("wJalrXUtnFEMI/", "K7MDENG/bPxRfiCYEXAMPLEKE=");
        let stripe_live = concat!("sk_live_", "51NxFixtureSecretKey1234");
        let stripe_pub = concat!("pk_live_", "51NxFixturePubKey1234");
        let slack_bot = concat!("xoxb-", "1234567890-1234567890123-fixtureTokenABC");
        let slack_app = concat!("xapp-", "1-A01234567-1234567890123-fixtureAppToken");
        let openai_key = concat!("sk-", "proj-fixtureOpenAiKey1234567890");
        let anthropic_key = concat!("sk-", "ant-api03-fixtureAnthropicKey1234567890");
        let webhook_secret = concat!("whsec_", "fixtureWebhookSigningKey1234");
        let gitlab_pat = concat!("glpat-", "fixtureGitLabToken1234");
        let npm_token = concat!("npm_", "fixtureNpmToken123456");
        let google_key = concat!("AIza", "SyFixtureGoogleApiKey12345");
        let jwt = concat!(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
            "eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        );
        let pem = concat!(
            "-----BEGIN RSA PRIVATE",
            " KEY-----\nMIIEpAIBAAKCAQEAfixture\n-----END RSA PRIVATE KEY-----"
        );

        for (input, secret) in [
            (format!("token: {gh_classic}"), gh_classic.as_str()),
            (format!("pat={gh_pat}"), gh_pat.as_str()),
            (
                format!("clone https://x-access-token:{gh_classic}@github.com/o/r"),
                gh_classic.as_str(),
            ),
            (format!("AWS_ACCESS_KEY_ID={aws_akia}"), aws_akia),
            (format!("AWS_ACCESS_KEY_ID={aws_asia}"), aws_asia),
            (format!("AWS_SECRET_ACCESS_KEY={aws_secret}"), aws_secret),
            (
                format!("AWS_SECRET_ACCESS_KEY={aws_secret_eq} ok"),
                aws_secret_eq,
            ),
            (format!("STRIPE={stripe_live}"), stripe_live),
            (format!("PUB={stripe_pub}"), stripe_pub),
            (format!("SLACK={slack_bot}"), slack_bot),
            (format!("APP={slack_app}"), slack_app),
            (format!("OPENAI={openai_key}"), openai_key),
            (format!("ANTHROPIC={anthropic_key}"), anthropic_key),
            (format!("WHSEC={webhook_secret}"), webhook_secret),
            (format!("GLPAT={gitlab_pat}"), gitlab_pat),
            (format!("NPM={npm_token}"), npm_token),
            (format!("GOOGLE={google_key}"), google_key),
            (format!("JWT={jwt}"), jwt),
            (pem.to_owned(), concat!("MIIE", "pAIBAAKCAQEAfixture")),
            (
                concat!("Authorization: Bearer ", "abc.def-123").to_owned(),
                concat!("abc.", "def-123"),
            ),
            (
                concat!("Authorization: Basic ", "dXNlcjpwYXNz").to_owned(),
                concat!("dXNlcj", "pwYXNz"),
            ),
            (
                concat!("Use Bearer ", "tok_9876543210 to call").to_owned(),
                concat!("tok_", "9876543210"),
            ),
            (
                "ENV openshell:resolve:env:v1_SECRET ok".to_owned(),
                "openshell:resolve:env:v1_SECRET",
            ),
        ] {
            let out = redact_secrets(&input);
            assert!(
                !out.contains(secret) && out.contains("[redacted]"),
                "expected secret {secret:?} to be redacted in {input:?} -> {out:?}"
            );
        }
    }

    #[test]
    fn redact_secrets_preserves_normal_developer_text_and_borrows() {
        let safe_samples = [
            // Git commit SHAs (short and full 40-char)
            "Merged commit 94f76d7 and 2bd39dd71f738416b9bc8f1ae140841a14aca8ff into main.",
            // UUIDs, thread/change/document IDs
            "Thread de486aa3-64a9-4015-a79f-2d18839b1993 and doc 5c3c1be2-0278-49fc-b4c0-1ffdaa819479.",
            // Foundry & Studio URLs (including query strings)
            "Open in Hamster: https://foundry.tryhamster.com/#thread=de486aa3-64a9-4015-a79f-2d18839b1993",
            "https://foundry.tryhamster.com/api/v1/threads?q=secret&limit=20&cursor=2026-12-04T00:00:00Z",
            // Test/sandbox keys and short/unsigned JWT-shaped test fixtures in code/docs
            concat!(
                "const STRIPE_DOC_EXAMPLE = 'sk_test_",
                "51NxExampleFixture1234';"
            ),
            concat!(
                "const TEST_JWT = 'eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
                "eyJzdWIiOiJ0ZXN0In0.sig';"
            ),
            concat!(
                "const UNSIGNED_JWT = 'eyJhbGciOiJub25lIn0.",
                "eyJzdWIiOiJ0ZXN0In0.';"
            ),
            // Base64 strings in code
            "const PAYLOAD_B64 = 'SGVsbG8gd29ybGQsIHRoaXMgaXMgYSBiYXNlNjQgc3RyaW5nIGluIGNvZGU=';",
            // Slack mrkdwn links and formatting
            "*<https://foundry.tryhamster.com/#change=b7aee483|View change>*\n> Ready for review in <#C01234567>",
            // Rust & TypeScript code snippets with words like token, key, session_id, auth, password, pwd
            "pub fn post(token: &str, session_id: Uuid, authorization: Option<String>) -> AppResult<()> { let api_key = cfg.primary_key; }",
            "const res = await fetch(url, { credentials: 'include', headers: { accept: 'application/json' } });",
            // Ordinary prose mentioning bearer/cookie/password/pwd (including sentence punctuation and Title Case)
            "The endpoint uses bearer authentication and bearer credentials over HTTPS; cookies: enabled; pwd: /workspace.",
            "Use bearer authentication. Bearer Authentication and Bearer Credentials stay readable.",
            // Normal hashes and base64 digests
            "sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6",
            "Content-Digest: sha-256=:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=:",
            // Markdown tables and code blocks
            "| Column | Value |\n| --- | --- |\n| `token` | `valid` |\n| `auth` | `ok` |",
        ];

        for sample in safe_samples {
            let out = redact_secrets(sample);
            assert_eq!(out, sample, "false positive on safe input: {sample:?}");
            assert!(
                matches!(out, Cow::Borrowed(_)),
                "expected zero-copy Cow::Borrowed for safe input: {sample:?}"
            );
        }
    }

    #[test]
    fn redact_log_keeps_full_build_log_redaction_behavior() {
        let token = format!("ghp_{}", "a".repeat(36));
        let log = format!(
            "clone https://x-access-token:{token}@github.com/o/r\nAuthorization: Bearer abc.def-123\nENV openshell:resolve:env:KEY\nuse github_pat_{} ok\nbuild passed",
            "B".repeat(30)
        );
        let out = redact_log(&log);
        for secret in [&token, "abc.def-123", "openshell:resolve", "github_pat_"] {
            assert!(!out.contains(secret), "{secret} in {out}");
        }
        assert!(out.contains("build passed") && out.contains("github.com/o/r"));
        assert_eq!(
            redact_secrets("Use Bearer tok_9876543210."),
            "Use Bearer [redacted]."
        );

        for (log, secret) in [
            (r#"{\"password\":\"esc-fixture\",\"a\":1}"#, "esc-fixture"),
            ("secret_key=k-fixture-1;tail", "tail"),
            ("passphrase: pp-fixture", "pp-fixture"),
            ("sid=s-fixture", "s-fixture"),
            ("cookies: c-fixture", "c-fixture"),
            ("token=a1,b2-fixture)", "b2-fixture"),
            (r#"{:password=>"ruby-fixture"}"#, "ruby-fixture"),
            (r#""password" => "php-fixture""#, "php-fixture"),
            (r#"{:authorization=>"Basic b-fixture"}"#, "b-fixture"),
            ("Authorization => Basic b-fixture", "b-fixture"),
            ("Authorization: Basic b-fixture", "b-fixture"),
            ("Authorization: Bearer b-fixture", "b-fixture"),
            ("authorization: token b-fixture", "b-fixture"),
            ("Authorization: b-fixture", "b-fixture"),
            ("authorization=b-fixture", "b-fixture"),
            ("Authorization: a&b-fixture", "b-fixture"),
            ("Proxy-Authorization: Basic b-fixture", "b-fixture"),
            ("proxyAuthorization: Basic b-fixture", "b-fixture"),
            (r#"{"Authorization":"Basic b-fixture"}"#, "b-fixture"),
            ("-H 'Authorization: Basic b-fixture'", "b-fixture"),
        ] {
            let out = redact_log(log);
            assert!(
                !out.contains(secret) && out.contains("[redacted]"),
                "{log} -> {out}"
            );
        }
        // A value with no closing quote, as in a text that was cut, is masked to the line's end.
        for log in [
            r#"password="two words-fixture"#,
            "password='two words-fixture",
            r#"{\"password\":\"two words-fixture"#,
            r#"{"Authorization":"Basic words-fixture"#,
        ] {
            let out = redact_log(&format!("{log}\nbuild failed"));
            assert!(
                !out.contains("words") && out.ends_with("[redacted]\nbuild failed"),
                "{log} -> {out}"
            );
        }
        assert_eq!(
            redact_log("keyboard: monkey valid=1"),
            "keyboard: monkey valid=1"
        );
    }
}
