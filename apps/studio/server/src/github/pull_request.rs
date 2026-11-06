//! A delivered thread's screenshots on its pull request. GitHub's attachment upload accepts
//! no third-party App token, so Studio stores the images in the repository itself, as a
//! parentless commit under a ref outside branches and tags (not cloned, no push events),
//! and the pull request's description shows them from that commit.
use super::{GitHubApp, InstallationToken, unavailable};
use crate::error::{AppError, AppResult};
use base64::Engine;
use serde_json::{Value, json};

#[cfg(test)]
#[path = "pull_request_tests.rs"]
mod tests;

/// What Studio checks and changes on a pull request.
pub struct PullRequest {
    pub head_ref: String,
    pub head_repository: u64,
    pub body: String,
}

fn sha(value: &Value) -> AppResult<String> {
    value["sha"]
        .as_str()
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(unavailable)
}

impl GitHubApp {
    /// Write access to one repository's contents and pull requests, and nothing else.
    pub async fn pull_request_token(
        &self,
        installation: u64,
        repository: u64,
    ) -> AppResult<InstallationToken> {
        let value = self
            .send(
                self.http
                    .post(format!(
                        "{}/app/installations/{installation}/access_tokens",
                        self.api
                    ))
                    .bearer_auth(self.jwt()?)
                    .json(&json!({"repository_ids": [repository], "permissions": {"contents": "write", "pull_requests": "write"}})),
            )
            .await?;
        serde_json::from_value(value).map_err(|_| unavailable())
    }

    /// `files` (path, bytes) as one parentless commit that `reference` (`refs/…`) points at,
    /// created or moved there. Returns the commit; when the ref already holds the same files,
    /// its commit, unchanged.
    pub async fn store_files(
        &self,
        token: &str,
        full_name: &str,
        reference: &str,
        message: &str,
        files: &[(&str, &[u8])],
    ) -> AppResult<String> {
        let repo = format!("{}/repos/{full_name}/git", self.api);
        let mut tree = Vec::with_capacity(files.len());
        for (path, bytes) in files {
            let content = base64::engine::general_purpose::STANDARD.encode(bytes);
            let blob = self
                .send(
                    self.http
                        .post(format!("{repo}/blobs"))
                        .bearer_auth(token)
                        .json(&json!({"content": content, "encoding": "base64"})),
                )
                .await?;
            tree.push(json!({"path": path, "mode": "100644", "type": "blob", "sha": sha(&blob)?}));
        }
        let tree = self
            .send(
                self.http
                    .post(format!("{repo}/trees"))
                    .bearer_auth(token)
                    .json(&json!({"tree": tree})),
            )
            .await?;
        let tree = sha(&tree)?;
        let path = reference.strip_prefix("refs/").ok_or_else(unavailable)?;
        let current = match self
            .send(
                self.http
                    .get(format!("{repo}/ref/{path}"))
                    .bearer_auth(token),
            )
            .await
        {
            Ok(found) => Some(sha(&found["object"])?),
            Err(AppError::NotFound) => None,
            Err(error) => return Err(error),
        };
        if let Some(current) = &current {
            let commit = self
                .send(
                    self.http
                        .get(format!("{repo}/commits/{current}"))
                        .bearer_auth(token),
                )
                .await?;
            if sha(&commit["tree"])? == tree {
                return Ok(current.clone());
            }
        }
        let commit = self
            .send(
                self.http
                    .post(format!("{repo}/commits"))
                    .bearer_auth(token)
                    .json(&json!({"message": message, "tree": tree, "parents": []})),
            )
            .await?;
        let commit = sha(&commit)?;
        let moved = match current {
            None => self
                .http
                .post(format!("{repo}/refs"))
                .json(&json!({"ref": reference, "sha": commit})),
            Some(_) => self
                .http
                .patch(format!("{repo}/refs/{path}"))
                .json(&json!({"sha": commit, "force": true})),
        };
        self.send(moved.bearer_auth(token)).await?;
        Ok(commit)
    }

    pub async fn pull_request(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
    ) -> AppResult<PullRequest> {
        let value = self
            .send(
                self.http
                    .get(format!("{}/repos/{full_name}/pulls/{number}", self.api))
                    .bearer_auth(token),
            )
            .await?;
        Ok(PullRequest {
            head_ref: value["head"]["ref"]
                .as_str()
                .ok_or_else(unavailable)?
                .to_owned(),
            head_repository: value["head"]["repo"]["id"].as_u64().unwrap_or(0),
            body: value["body"].as_str().unwrap_or_default().to_owned(),
        })
    }

    pub async fn set_pull_request_body(
        &self,
        token: &str,
        full_name: &str,
        number: u64,
        body: &str,
    ) -> AppResult<()> {
        self.send(
            self.http
                .patch(format!("{}/repos/{full_name}/pulls/{number}", self.api))
                .bearer_auth(token)
                .json(&json!({"body": body})),
        )
        .await?;
        Ok(())
    }

    /// A stored file as an image link: GitHub serves it to whoever can read the repository,
    /// a private one included.
    pub fn file_url(&self, full_name: &str, commit: &str, path: &str) -> String {
        format!("{}/{full_name}/blob/{commit}/{path}?raw=true", self.web)
    }
}
