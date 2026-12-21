//! Why a repository checkout failed, read from Git's own error, so the owner's question names
//! the cause and the step that fixes it. A deleted, empty, refused or slow repository each
//! asked the same "cannot be reached" question before, which blamed sandbox host access.
//!
//! Git runs with `LC_ALL=C` in the sandbox, so its messages are in English. Anything not
//! recognised keeps the general question.

/// The cause of a failed checkout, as far as Git's error shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// A Git command ran past its time limit (`source_checkout::git`).
    Timeout,
    /// The base branch is not on the remote: the repository has no commits yet, or the
    /// branch was renamed or deleted.
    NoBaseBranch,
    /// The host answered that the repository does not exist or refused the credential.
    NotFoundOrNoAccess,
    /// The sandbox's egress proxy answered the CONNECT with 403. OpenShell's proxy sends 403
    /// both when policy does not allow the host (`policy_denied`) and when the host's name
    /// does not resolve (`ssrf_denied`, "destination resolution failed"); curl shows only
    /// the status, so a mistyped address and a host not yet allowed look the same.
    HostRefused,
    /// The host did not answer: the proxy could not reach it (502, 504, or it closed the
    /// CONNECT with no answer), or, without a proxy, its name did not resolve or it refused
    /// the connection.
    HostUnreachable,
    /// The sandbox could not use its own egress proxy: the proxy's name did not resolve, it
    /// refused the connection, it asked for credentials (407) or it was not ready (503).
    /// Nothing about the repository is known.
    SandboxNetwork,
    /// Anything else.
    Other,
}

/// The status the egress proxy answered a CONNECT with, as curl reports it (curl 7.7x and 8).
fn proxy_status(error: &str) -> Option<u16> {
    let status = |rest: &str| rest.get(..3)?.parse().ok();
    if let Some((_, rest)) = error.split_once("connect tunnel failed, response ") {
        return status(rest);
    }
    let (before, _) = error.split_once(" from proxy after connect")?;
    let (_, rest) = before.rsplit_once("received http code ")?;
    status(rest)
}

/// The host of the sandbox's egress proxy (`HTTPS_PROXY`), lower case: curl names the proxy,
/// not the repository's host, when it cannot connect to the proxy.
pub(super) fn egress_proxy_host() -> Option<String> {
    let proxy = std::env::var("HTTPS_PROXY")
        .or_else(|_| std::env::var("https_proxy"))
        .ok()?;
    let url = url::Url::parse(&proxy).ok()?;
    Some(url.host_str()?.to_ascii_lowercase())
}

impl Cause {
    /// `proxy` is the egress proxy's host when Git runs through one ([`egress_proxy_host`]).
    pub(super) fn of(error: &str, proxy: Option<&str>) -> Self {
        let error = error.to_ascii_lowercase();
        let any = |needles: &[&str]| needles.iter().any(|needle| error.contains(needle));
        let proxy_unreachable = proxy
            .is_some_and(|proxy| error.contains(&format!("failed to connect to {proxy} port")));
        if error.contains("git operation timed out") {
            Self::Timeout
        } else if error.contains("remote branch") && error.contains("not found in upstream") {
            Self::NoBaseBranch
        } else if let Some(status) = proxy_status(&error) {
            match status {
                403 => Self::HostRefused,
                407 | 503 => Self::SandboxNetwork,
                502 | 504 => Self::HostUnreachable,
                _ => Self::Other,
            }
        } else if proxy_unreachable || any(&["could not resolve proxy"]) {
            Self::SandboxNetwork
        } else if any(&[
            "proxy connect aborted",
            "could not resolve host",
            "failed to connect to",
            "connection refused",
            "connection timed out",
        ]) {
            Self::HostUnreachable
        } else if any(&[
            "repository not found",
            "' not found",
            "does not exist",
            "authentication failed",
            "could not read username",
            "could not read password",
            "permission denied",
            "returned error: 401",
            "returned error: 403",
            "returned error: 404",
        ]) {
            Self::NotFoundOrNoAccess
        } else {
            Self::Other
        }
    }

    /// The question for the thread's owner: at most 140 characters, the cause first.
    pub(super) fn question(self) -> &'static str {
        match self {
            Self::Timeout => {
                "A repository this work needs took more than 2 minutes to download. How should the work go on?"
            }
            Self::NoBaseBranch => {
                "A repository this work needs has no base branch yet. It may have no commits. How should the work go on?"
            }
            Self::NotFoundOrNoAccess => {
                "A repository this work needs was not found, or Hamster has no access to it. How should the work go on?"
            }
            Self::HostRefused => {
                "The sandbox could not open the host of a repository this work needs. How should the work go on?"
            }
            Self::HostUnreachable => {
                "The host of a repository this work needs did not answer. How should the work go on?"
            }
            Self::SandboxNetwork => {
                "The sandbox's network did not work, so a repository this work needs was not downloaded. How should the work go on?"
            }
            Self::Other => {
                "A repository this work needs cannot be checked out in the sandbox. How should the work go on?"
            }
        }
    }

    /// The answers offered, the recommended one first: the work goes on without the
    /// repository unless the owner chooses to wait for it.
    pub(super) fn options(self) -> [&'static str; 3] {
        let retry = match self {
            Self::Timeout => "Try the download again",
            Self::NoBaseBranch => "Retry after a first commit is pushed",
            Self::NotFoundOrNoAccess => "Retry after access is fixed",
            Self::HostRefused => "Retry after the address or access is fixed",
            Self::HostUnreachable => "Retry after the address is fixed",
            Self::SandboxNetwork => "Retry the checkout",
            Self::Other => "Retry the checkout",
        };
        [
            "Continue without it (recommended)",
            retry,
            "Stop this thread",
        ]
    }

    /// The step that fixes the cause, for the question's context.
    pub(super) fn fix(self) -> &'static str {
        match self {
            Self::Timeout => {
                "Each Git command in the sandbox stops after 2 minutes, and a large repository can take longer. Retrying can work when the host was slow."
            }
            Self::NoBaseBranch => {
                "Push a first commit to the repository's base branch, or choose the branch that exists in the project's Source settings. Then retry."
            }
            Self::NotFoundOrNoAccess => {
                "Check that the repository still exists under this name, and that Hamster can still read it, in the project's Source settings. Then retry."
            }
            Self::HostRefused => {
                "The sandbox's proxy refused this host: its address may be wrong, or sandboxes may not be allowed to reach it. Check the address in the project's Source settings. If it is right, an administrator has to allow the host for sandboxes."
            }
            Self::HostUnreachable => {
                "Check that the repository's address is right and its host is up, in the project's Source settings. Then retry."
            }
            Self::SandboxNetwork => {
                "The sandbox could not use its network proxy. This is not a problem with the repository. A retry can work; if it fails again, an administrator has to check the sandbox's network."
            }
            Self::Other => {
                "Studio prepares the sandbox's repository access. Check the repository in the project's Source settings, then retry."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real Git 2.x errors as `source_checkout::git` formats them (`{error:#}`).
    #[test]
    fn each_git_failure_has_its_own_cause() {
        let cases = [
            (
                "Git operation timed out: deadline has elapsed",
                Cause::Timeout,
            ),
            (
                "Git operation failed: fatal: Remote branch main not found in upstream origin",
                Cause::NoBaseBranch,
            ),
            (
                "Git operation failed: remote: Repository not found.\nfatal: repository 'https://github.com/acme/web.git/' not found",
                Cause::NotFoundOrNoAccess,
            ),
            (
                "Git operation failed: fatal: repository '/srv/git/acme/web.git' does not exist",
                Cause::NotFoundOrNoAccess,
            ),
            (
                "Git operation failed: fatal: unable to access 'https://h/acme/web.git/': The requested URL returned error: 403",
                Cause::NotFoundOrNoAccess,
            ),
            (
                "Git operation failed: fatal: Authentication failed for 'https://h/acme/web.git/'",
                Cause::NotFoundOrNoAccess,
            ),
            (
                "Git operation failed: fatal: unable to access 'https://h/x.git/': Could not resolve host: h",
                Cause::HostUnreachable,
            ),
            (
                "Git operation failed: fatal: unable to access 'https://h/x.git/': Failed to connect to h port 443: Connection refused",
                Cause::HostUnreachable,
            ),
            (
                "The project's repositories could not be listed: 503",
                Cause::Other,
            ),
        ];
        for (error, cause) in cases {
            assert_eq!(Cause::of(error, None), cause, "{error}");
        }
    }

    /// Git through the sandbox's egress proxy (`HTTPS_PROXY=http://10.200.0.1:3128`), as curl
    /// 8 and 7.7x word each answer of OpenShell's proxy. A mistyped host and a host policy does
    /// not allow both get 403 (`ssrf_denied` / `policy_denied`); curl does not show the body.
    #[test]
    fn git_through_the_egress_proxy_is_classed_by_the_proxys_answer() {
        let access =
            "Git operation failed: fatal: unable to access 'https://github.con/acme/web.git/': ";
        let cases = [
            ("CONNECT tunnel failed, response 403", Cause::HostRefused),
            (
                "Received HTTP code 403 from proxy after CONNECT",
                Cause::HostRefused,
            ),
            (
                "CONNECT tunnel failed, response 502",
                Cause::HostUnreachable,
            ),
            (
                "CONNECT tunnel failed, response 504",
                Cause::HostUnreachable,
            ),
            ("Proxy CONNECT aborted", Cause::HostUnreachable),
            ("CONNECT tunnel failed, response 503", Cause::SandboxNetwork),
            (
                "Received HTTP code 407 from proxy after CONNECT",
                Cause::SandboxNetwork,
            ),
            (
                "Failed to connect to 10.200.0.1 port 3128 after 2 ms: Couldn't connect to server",
                Cause::SandboxNetwork,
            ),
            (
                "Failed to connect to 10.200.0.1 port 3128: Connection refused",
                Cause::SandboxNetwork,
            ),
            ("Could not resolve proxy: egress", Cause::SandboxNetwork),
            // A host on NO_PROXY is dialled directly; its failure is still the host's.
            (
                "Failed to connect to git.internal port 443 after 3 ms: Couldn't connect to server",
                Cause::HostUnreachable,
            ),
        ];
        for (curl, cause) in cases {
            let error = format!("{access}{curl}");
            assert_eq!(Cause::of(&error, Some("10.200.0.1")), cause, "{curl}");
        }
    }

    #[test]
    fn every_question_fits_and_recommends_continuing() {
        for cause in [
            Cause::Timeout,
            Cause::NoBaseBranch,
            Cause::NotFoundOrNoAccess,
            Cause::HostRefused,
            Cause::HostUnreachable,
            Cause::SandboxNetwork,
            Cause::Other,
        ] {
            assert!(cause.question().chars().count() <= 140, "{cause:?}");
            assert!(!cause.question().contains("Chief"), "{cause:?}");
            assert_eq!(cause.options()[0], "Continue without it (recommended)");
            assert_eq!(cause.options().len(), 3);
        }
        // A 403 from the proxy may be a mistyped address too: both steps are named.
        assert!(
            Cause::HostRefused
                .fix()
                .contains("the project's Source settings")
        );
        // The sandbox's own network is not the repository's: no Source settings advice.
        assert!(!Cause::SandboxNetwork.fix().contains("Source settings"));
        // The sandbox's host admission is named only when the host was refused.
        assert!(Cause::HostRefused.fix().contains("administrator"));
        assert!(!Cause::NotFoundOrNoAccess.fix().contains("administrator"));
        // A mistyped or deleted host is not an administrator's job: it points at Source settings.
        assert!(!Cause::HostUnreachable.fix().contains("administrator"));
        assert!(
            Cause::HostUnreachable
                .fix()
                .contains("the project's Source settings")
        );
    }
}
