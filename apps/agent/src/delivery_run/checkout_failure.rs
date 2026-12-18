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
    /// The sandbox's egress proxy refused the host: an administrator has to allow it.
    HostRefused,
    /// The host's name did not resolve or it did not answer: often a mistyped, moved or
    /// deleted repository address, or a host that is down.
    HostUnreachable,
    /// Anything else.
    Other,
}

impl Cause {
    pub(super) fn of(error: &str) -> Self {
        let error = error.to_ascii_lowercase();
        let any = |needles: &[&str]| needles.iter().any(|needle| error.contains(needle));
        if error.contains("git operation timed out") {
            Self::Timeout
        } else if error.contains("remote branch") && error.contains("not found in upstream") {
            Self::NoBaseBranch
        } else if any(&[
            "from proxy after connect",
            "connect tunnel failed",
            "could not resolve proxy",
            "returned error: 407",
        ]) {
            Self::HostRefused
        } else if any(&[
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
                "The sandbox is not allowed to reach the host of a repository this work needs. How should the work go on?"
            }
            Self::HostUnreachable => {
                "The host of a repository this work needs did not answer. How should the work go on?"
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
            Self::HostRefused => "Retry after an admin allows the host",
            Self::HostUnreachable => "Retry after the address is fixed",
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
                "Studio prepares the sandbox's repository access. The sandbox refused this host, so an administrator has to allow it for sandboxes."
            }
            Self::HostUnreachable => {
                "Check that the repository's address is right and its host is up, in the project's Source settings. Then retry."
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
                "Git operation failed: fatal: unable to access 'https://h/acme/web.git/': Received HTTP code 403 from proxy after CONNECT",
                Cause::HostRefused,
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
            assert_eq!(Cause::of(error), cause, "{error}");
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
            Cause::Other,
        ] {
            assert!(cause.question().chars().count() <= 140, "{cause:?}");
            assert!(!cause.question().contains("Chief"), "{cause:?}");
            assert_eq!(cause.options()[0], "Continue without it (recommended)");
            assert_eq!(cause.options().len(), 3);
        }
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
