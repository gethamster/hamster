//! Plain-language, strictly sanitized diagnostics for remote Git export and pull request
//! mirroring. Raw `git` stderr and upstream HTTP bodies are only matched for classification
//! and are never echoed to users or stored in the database, so tokens, Authorization headers,
//! and internal URLs cannot leak.
use crate::error::AppError;
use reqwest::StatusCode;
use studio_core::PRODUCT_NAME;

pub(super) const DIVERGED: &str = concat!(
    "The base branch on the other Git host has commits that Our Git does not have. Import them in Settings, or force-sync from ",
    studio_core::product_name!(),
    " to overwrite them."
);

pub(super) const REMOTE_REWRITTEN: &str = concat!(
    "The base branch on the other Git host was rewritten. Import it in Settings to merge it with Our Git, or force-sync from ",
    studio_core::product_name!(),
    " to overwrite it."
);

pub(super) const UNRELATED: &str = concat!(
    "The repository on the other Git host has a different history. Force-sync from ",
    studio_core::product_name!(),
    " to overwrite it, or connect an empty repository."
);

pub(super) const LINEAR_HISTORY: &str = "The other Git host requires linear history on the base branch and rejected a merge commit. Turn that rule off for this access token on the other host.";

pub(super) fn conflict(count: usize, branch: &str) -> String {
    let noun = if count == 1 { "file" } else { "files" };
    format!(
        "Commits on the other Git host conflict with Our Git in {count} {noun}. Resolve them on the branch {branch} and raise it as a change."
    )
}

pub(super) fn is_linear_history(lower: &str) -> bool {
    lower.contains("must not contain merge commits")
        || lower.contains("linear history")
        || lower.contains("merge commits are not allowed")
}

pub(super) fn push_failed() -> String {
    format!(
        "{PRODUCT_NAME} could not push to the remote Git host. Check its address and access token in Settings."
    )
}

pub(super) fn pull_failed() -> String {
    format!(
        "{PRODUCT_NAME} could not open or update a pull request on the remote Git host. Check that the access token can write pull requests."
    )
}

pub(super) fn unreadable() -> String {
    format!(
        "{PRODUCT_NAME} could not read this repository with this access token. Check the address and that the token can write to the repository."
    )
}

/// True when `git push <remote> :refs/heads/<branch>` failed only because the branch is
/// already gone on the remote host.
pub(super) fn is_remote_ref_missing(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("remote ref does not exist")
        || lower.contains("unable to delete") && lower.contains("does not exist")
}

/// Classify a failed `git ls-remote` check (when connecting or replacing an export target).
pub(super) fn classify_git_read(stderr: &str) -> String {
    classify_git_common(stderr).unwrap_or_else(unreadable)
}

/// Classify a failed `git push` (base branch, mirrored PR branch, or branch deletion).
pub(super) fn classify_git_push(stderr: &str, porcelain: &str) -> String {
    let combined = format!("{stderr}\n{porcelain}").to_ascii_lowercase();
    if is_linear_history(&combined) {
        return LINEAR_HISTORY.into();
    }
    if is_protected_branch(&combined) {
        return "The remote branch is protected and rejected the push. Allow this access token to push to the branch on the remote host.".into();
    }
    if combined.contains("non-fast-forward")
        || combined.contains("fetch first")
        || porcelain
            .lines()
            .any(|line| line.starts_with('!') && line.contains("\t[rejected]"))
    {
        return DIVERGED.into();
    }
    classify_git_common(stderr).unwrap_or_else(push_failed)
}

/// Classify a failed remote branch deletion (`git push <remote> :refs/heads/<branch>`).
pub(super) fn classify_git_delete(stderr: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    if is_protected_branch(&lower) {
        return "The remote branch is protected and could not be deleted. Allow this access token to delete mirrored branches on the remote host.".into();
    }
    classify_git_common(stderr).unwrap_or_else(|| {
        format!(
            "{PRODUCT_NAME} could not delete the mirrored branch on the remote Git host. Check that the access token can write to the repository."
        )
    })
}

/// Classify a failed admin force-sync push (`git push --force-with-lease`).
pub(super) fn classify_git_force_push(stderr: &str, porcelain: &str) -> String {
    let combined = format!("{stderr}\n{porcelain}").to_ascii_lowercase();
    if is_protected_branch(&combined)
        || (combined.contains("remote rejected") && combined.contains("non-fast-forward"))
    {
        return "The remote branch is protected and rejected the force-sync. Allow this access token to force-push to the branch on the remote host, then try again.".into();
    }
    if combined.contains("stale info")
        || combined.contains("failed to push some refs")
            && combined.contains("[rejected]")
            && combined.contains("stale")
    {
        return "The remote branch changed during force-sync. Try force-sync again.".into();
    }
    classify_git_common(stderr).unwrap_or_else(push_failed)
}

fn is_protected_branch(lower: &str) -> bool {
    lower.contains("protected branch")
        || lower.contains("branch protection")
        || lower.contains("gh006")
        || lower.contains("pre-receive hook declined")
        || lower.contains("cannot force-push")
        || lower.contains("cannot force push")
        || (lower.contains("force-push") && lower.contains("not allowed"))
        || (lower.contains("force push") && lower.contains("not allowed"))
        || lower.contains("denynonfastforwards")
        || lower.contains("cannot delete protected")
        || lower.contains("cannot delete this branch")
}

fn classify_git_common(stderr: &str) -> Option<String> {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("low speed") {
        return Some(format!(
            "{PRODUCT_NAME} timed out while talking to the remote Git host. Try again in a few minutes."
        ));
    }
    if lower.contains("returned error: 429")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
    {
        return Some(format!(
            "The remote Git host rate-limited this request. {PRODUCT_NAME} tries again automatically."
        ));
    }
    if lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("bad credentials")
        || lower.contains("http basic: access denied")
        || lower.contains("unauthorized")
        || lower.contains("returned error: 401")
    {
        return Some(
            "The remote Git host rejected the access token. Replace the token in Settings.".into(),
        );
    }
    if lower.contains("returned error: 403")
        || lower.contains("write access to repository not granted")
        || lower.contains("permission to ") && lower.contains(" denied")
        || lower.contains("not allowed to push")
        || lower.contains("insufficient permission")
        || lower.contains("access to this repository is denied")
    {
        return Some(
            "The access token cannot write to this repository. Grant repository write access and replace the token in Settings."
                .into(),
        );
    }
    if lower.contains("repository not found")
        || lower.contains("returned error: 404")
        || lower.contains("does not exist")
    {
        return Some(
            "The remote repository was not found. Check the repository address and token access in Settings."
                .into(),
        );
    }
    if lower.contains("could not resolve host")
        || lower.contains("failed to connect")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("ssl")
        || lower.contains("tls")
        || lower.contains("unable to access")
    {
        return Some(format!(
            "{PRODUCT_NAME} could not reach the remote Git host. Check the repository address and network access."
        ));
    }
    None
}

/// Classify a non-2xx HTTP response from a remote Git host's pull request API.
/// Only status code and coarse keywords in the body are inspected; the body is never echoed.
pub(super) fn classify_api_response(status: StatusCode, body_text: &str) -> String {
    let lower = body_text.to_ascii_lowercase();
    match status.as_u16() {
        401 => {
            "The remote Git host rejected the access token for pull requests. Replace the token in Settings."
                .into()
        }
        403 => {
            if lower.contains("rate limit") || lower.contains("abuse") {
                format!(
                    "The remote Git host rate-limited pull request updates. {PRODUCT_NAME} tries again automatically."
                )
            } else {
                "The access token cannot manage pull requests on this repository. Grant pull-request write access and replace the token in Settings."
                    .into()
            }
        }
        404 => {
            "The remote repository or pull request API was not found. Check the repository address and token access in Settings."
                .into()
        }
        422 => {
            "The remote Git host rejected the pull request. Check that the base branch exists and the token can open pull requests."
                .into()
        }
        429 => format!(
            "The remote Git host rate-limited pull request updates. {PRODUCT_NAME} tries again automatically."
        ),
        code @ 500..=599 => format!(
            "The remote Git host returned a server error ({code}). {PRODUCT_NAME} tries again automatically."
        ),
        _ => pull_failed(),
    }
}

/// Classify a transport error from `reqwest` without leaking URLs or headers.
pub(super) fn classify_transport_error(error: &reqwest::Error) -> AppError {
    if error.is_timeout() {
        AppError::Unavailable(format!(
            "{PRODUCT_NAME} timed out while talking to the remote Git host. {PRODUCT_NAME} tries again automatically."
        ))
    } else {
        AppError::Unavailable(format!(
            "{PRODUCT_NAME} could not reach the remote Git host API. Check the repository address and network access."
        ))
    }
}

/// Convert an `AppError` produced during export or pull reconciliation into a safe,
/// user-facing diagnostic without leaking internal error details.
pub(super) fn classify_app_error(error: &AppError, fallback: fn() -> String) -> String {
    match error {
        AppError::Unavailable(message) | AppError::Invalid(message) => message.clone(),
        _ => fallback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_stderr_is_classified_and_never_echoed() {
        let secret = "ghp_super_secret_token_12345";
        let internal_url =
            "https://x-access-token:ghp_super_secret_token_12345@internal.local/team/app.git";

        let auth = classify_git_push(
            &format!(
                "remote: Invalid username or token. Authentication failed for '{internal_url}'"
            ),
            "",
        );
        assert!(auth.contains("rejected the access token"), "{auth}");
        assert!(!auth.contains(secret));
        assert!(!auth.contains("internal.local"));
        assert!(!auth.contains("Studio"));
        assert!(!auth.contains("Supabuild"));

        let perm = classify_git_push(
            &format!(
                "remote: Permission to team/app.git denied to {secret}.\nfatal: unable to access '{internal_url}': The requested URL returned error: 403"
            ),
            "",
        );
        assert!(perm.contains("cannot write to this repository"), "{perm}");
        assert!(!perm.contains(secret));

        let protected = classify_git_push(
            "remote: error: GH006: Protected branch update failed for refs/heads/main.",
            "!\trefs/heads/export:refs/heads/main\t[remote rejected] (protected branch hook declined)\n",
        );
        assert!(protected.contains("protected"), "{protected}");

        let not_found = classify_git_read(
            "remote: Repository not found.\nfatal: repository 'https://github.com/acme/missing.git/' not found",
        );
        assert!(not_found.contains("was not found"), "{not_found}");
        assert!(!not_found.contains("acme/missing"));

        let rate = classify_git_push(
            "fatal: unable to access '...': The requested URL returned error: 429",
            "",
        );
        assert!(rate.contains("rate-limited"), "{rate}");

        // A port number or path containing "429" must not mask a 401/403 error.
        let port_429_auth = classify_git_push(
            "fatal: Authentication failed for 'https://git.example.com:4290/team/app.git/'",
            "",
        );
        assert!(
            port_429_auth.contains("rejected the access token"),
            "{port_429_auth}"
        );

        let timeout = classify_git_push(
            "fatal: unable to access '...': Operation timed out after 30000 milliseconds",
            "",
        );
        assert!(timeout.contains("timed out"), "{timeout}");
        assert!(timeout.contains(PRODUCT_NAME), "{timeout}");

        let net = classify_git_push(
            "fatal: unable to access '...': Could not resolve host: git.example.com",
            "",
        );
        assert!(net.contains("could not reach"), "{net}");
        assert!(!net.contains("git.example.com"));
    }

    #[test]
    fn api_responses_are_classified_and_never_echoed() {
        let secret_body = r#"{"message":"Resource not accessible by personal access token","token":"glpat-secret-999"}"#;
        let forbidden = classify_api_response(StatusCode::FORBIDDEN, secret_body);
        assert!(
            forbidden.contains("cannot manage pull requests"),
            "{forbidden}"
        );
        assert!(!forbidden.contains("glpat-secret-999"));
        assert!(!forbidden.contains("Studio"));

        let unauth =
            classify_api_response(StatusCode::UNAUTHORIZED, r#"{"message":"Bad credentials"}"#);
        assert!(unauth.contains("rejected the access token"), "{unauth}");

        let rate_403 = classify_api_response(
            StatusCode::FORBIDDEN,
            r#"{"message":"API rate limit exceeded"}"#,
        );
        assert!(rate_403.contains("rate-limited"), "{rate_403}");

        let rate_429 = classify_api_response(StatusCode::TOO_MANY_REQUESTS, "");
        assert!(rate_429.contains("rate-limited"), "{rate_429}");

        let missing = classify_api_response(StatusCode::NOT_FOUND, r#"{"message":"Not Found"}"#);
        assert!(missing.contains("was not found"), "{missing}");

        let server = classify_api_response(StatusCode::BAD_GATEWAY, "<html>502</html>");
        assert!(server.contains("502"), "{server}");
        assert!(!server.contains("<html>"));
    }

    #[test]
    fn force_push_errors_are_classified_and_sanitized() {
        let protected = classify_git_force_push(
            "remote: error: denying non-fast-forward refs/heads/main (you should pull first)\nTo https://x-token:secret123@git.example.com/team/app.git\n",
            "!\trefs/heads/export:refs/heads/main\t[remote rejected] (non-fast-forward)\n",
        );
        assert!(protected.contains("protected"), "{protected}");
        assert!(protected.contains("force-sync"), "{protected}");
        assert!(!protected.contains("secret123"));
        assert!(!protected.contains("Studio"));

        let stale = classify_git_force_push(
            "To https://git.example.com/team/app.git\n ! [rejected] export -> main (stale info)\nerror: failed to push some refs",
            "!\trefs/heads/export:refs/heads/main\t[rejected] (stale info)\n",
        );
        assert!(stale.contains("changed during force-sync"), "{stale}");
    }

    #[test]
    fn already_deleted_remote_ref_is_detected() {
        assert!(is_remote_ref_missing(
            "error: unable to delete 'hamster/1234/feat-abcd1234': remote ref does not exist\nerror: failed to push some refs to 'https://github.com/acme/app.git'"
        ));
        assert!(!is_remote_ref_missing(
            "remote: error: GH006: Protected branch update failed"
        ));
    }

    #[test]
    fn linear_history_is_named_before_protected_branch() {
        let stderr = "remote: error: GH006: Protected branch update failed for refs/heads/main.\nremote: - Changes must not contain merge commits (secret-token-xyz).\n";
        let porcelain =
            "!\trefs/heads/export:refs/heads/main\t[remote rejected] (pre-receive hook declined)\n";
        let classified = classify_git_push(stderr, porcelain);
        assert_eq!(classified, LINEAR_HISTORY);
        assert!(!classified.contains("secret-token-xyz"));
        assert!(!classified.contains("GH006"));
    }
}
