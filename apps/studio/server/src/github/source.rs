//! Read the final GitHub merge and tree, never infer approval from a branch push.
use super::{GitHubApp, Repository, unavailable, urlencode};
use crate::error::{AppError, AppResult};
use chrono::{DateTime, Utc};
use serde_json::Value;

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;

pub struct MergedCommit {
    pub commit_sha: String,
    pub tree_sha: String,
    pub pull_request: u64,
    pub merged_at: DateTime<Utc>,
}
fn oid(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|value| {
            matches!(value.len(), 40 | 64)
                && value.bytes().all(|byte| byte.is_ascii_hexdigit())
                && !value.bytes().all(|byte| byte == b'0')
        })
        .map(str::to_ascii_lowercase)
}
impl GitHubApp {
    async fn source_get(&self, token: &str, path: &str) -> AppResult<Value> {
        let mut authorization = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| unavailable())?;
        authorization.set_sensitive(true);
        let mut response = self
            .http
            .get(format!("{}{path}", self.api))
            .header(reqwest::header::AUTHORIZATION, authorization)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .send()
            .await
            .map_err(|_| unavailable())?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::NotFound);
        }
        if response.status() != reqwest::StatusCode::OK {
            return Err(unavailable());
        }
        let origin = url::Url::parse(&self.api)
            .map_err(|_| unavailable())?
            .origin();
        if response.url().origin() != origin {
            return Err(unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
    }
    pub async fn merged_revision(
        &self,
        installation: u64,
        repository: &Repository,
        branch: &str,
    ) -> AppResult<Option<MergedCommit>> {
        let token = self
            .installation_token(installation, Some(&[repository.id]))
            .await?;
        self.read_merged_revision(&token.token, repository, branch)
            .await
    }
    async fn read_merged_revision(
        &self,
        token: &str,
        repository: &Repository,
        branch: &str,
    ) -> AppResult<Option<MergedCommit>> {
        let prefix = format!("/repos/{}", repository.full_name);
        let head = match self
            .source_get(token, &format!("{prefix}/branches/{}", urlencode(branch)))
            .await
        {
            Ok(head) => head,
            Err(AppError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        let commit = oid(&head["commit"]["sha"]).ok_or_else(unavailable)?;
        for page in 1..=10 {
            let pulls = self
                .source_get(
                    token,
                    &format!("{prefix}/commits/{commit}/pulls?per_page=100&page={page}"),
                )
                .await?;
            let pulls = pulls.as_array().ok_or_else(unavailable)?;
            for pull in pulls {
                if pull["base"]["repo"]["id"].as_u64() != Some(repository.id)
                    || pull["base"]["ref"].as_str() != Some(branch)
                    || pull["merge_commit_sha"].as_str() != Some(commit.as_str())
                    || pull["merged_at"].is_null()
                {
                    continue;
                }
                let merged_at = pull["merged_at"]
                    .as_str()
                    .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                    .ok_or_else(unavailable)?
                    .with_timezone(&Utc);
                let number = pull["number"]
                    .as_u64()
                    .filter(|number| *number > 0)
                    .ok_or_else(unavailable)?;
                let object = self
                    .source_get(token, &format!("{prefix}/git/commits/{commit}"))
                    .await?;
                if oid(&object["sha"]).as_deref() != Some(commit.as_str()) {
                    return Err(unavailable());
                }
                return Ok(Some(MergedCommit {
                    commit_sha: commit,
                    tree_sha: oid(&object["tree"]["sha"]).ok_or_else(unavailable)?,
                    pull_request: number,
                    merged_at,
                }));
            }
            if pulls.len() < 100 {
                return Ok(None);
            }
        }
        Err(unavailable())
    }
}
