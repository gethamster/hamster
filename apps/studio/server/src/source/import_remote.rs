//! Copy the base branch of a repository on another Git host into a new Our Git
//! repository. The other host's access token is used once and is not stored.
use super::export::{
    Kind, QUICK, TRANSFER, access_token, development, git, parse_remote, pinned, with_pin,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Import {
    kind: Kind,
    remote: String,
    token: String,
}

/// A repository on another host that Studio has read with the person's token.
pub(super) struct Source {
    remote: url::Url,
    pin: Option<String>,
    authorization: String,
}

impl Import {
    /// Read `branch` on the other host, so a wrong address, token or branch is refused
    /// before any repository is created.
    pub(super) async fn check(&self, state: &AppState, branch: &str) -> AppResult<Source> {
        access_token(&self.token)?;
        let development = development(state);
        let remote = parse_remote(&self.remote, development)?;
        let pin = pinned(&remote, development).await?;
        let authorization = self.kind.authorization(&self.token);
        let scratch = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
        let reference = format!("refs/heads/{branch}");
        let listed = git(
            scratch.path(),
            &authorization,
            QUICK,
            &with_pin(&pin, &["ls-remote", remote.as_str(), &reference]),
        )
        .await?;
        if listed.code != 0 || listed.stdout.trim().is_empty() {
            return Err(AppError::Invalid(format!(
                "Studio could not read branch {branch} of this repository with this access token. Check the address, the branch name and the token."
            )));
        }
        Ok(Source {
            remote,
            pin,
            authorization,
        })
    }
}

impl Source {
    /// Fetch all of `branch` into the Git directory `directory`; returns its tip.
    /// ponytail: one request copies the whole branch, ten minutes at most; make it a
    /// background job with progress if large repositories time out.
    pub(super) async fn fetch(
        &self,
        directory: &std::path::Path,
        branch: &str,
    ) -> AppResult<String> {
        let failure = || {
            AppError::Unavailable(
                "Studio could not copy the repository from the other Git host. Try again.".into(),
            )
        };
        let reference = format!("+refs/heads/{branch}:refs/heads/import");
        let fetch = [
            "fetch",
            "--quiet",
            "--no-tags",
            self.remote.as_str(),
            &reference,
        ];
        let fetched = git(
            directory,
            &self.authorization,
            TRANSFER,
            &with_pin(&self.pin, &fetch),
        )
        .await?;
        if fetched.code != 0 {
            return Err(failure());
        }
        let rev = git(
            directory,
            &self.authorization,
            QUICK,
            &["rev-parse", "refs/heads/import"],
        )
        .await?;
        if rev.code == 0 {
            Ok(rev.stdout.trim().to_owned())
        } else {
            Err(failure())
        }
    }
}

/// Push the copied branch to Our Git with Studio's merge credential.
pub(super) async fn push(directory: &std::path::Path, args: &[&str]) -> AppResult<()> {
    let ours = format!("Bearer {}", super::git::our_git_token()?);
    if git(directory, &ours, TRANSFER, args).await?.code == 0 {
        Ok(())
    } else {
        Err(AppError::Unavailable(
            "Our Git did not take the copy of the repository. Import it again with a new name."
                .into(),
        ))
    }
}
