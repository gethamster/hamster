//! Repository-scoped review requests. These credentials never reach a browser.
use super::*;
use crate::github::{
    authority::{BinderRow, Grant},
    repositories::{sync_renamed_repository, valid_repository_name},
};

/// GitHub's answer to one request, whose redirects are never followed.
enum Answer {
    Json(Value),
    /// GitHub answered 301, 307 or 308, as it does under a renamed repository's old name.
    Moved,
}

impl GitHubApp {
    pub(crate) async fn review_token(&self, grant: &Grant, write: bool) -> AppResult<String> {
        let granted = self
            .authority
            .installation(grant.installation)
            .await?
            .permissions;
        let requested = requested_permissions(&granted, write);
        Ok(self.token_for(grant, Some(&requested)).await?.token)
    }

    pub(crate) async fn can_review_and_merge(&self, installation: u64) -> AppResult<bool> {
        let permissions = self.authority.installation(installation).await?.permissions;
        Ok(
            permissions.get("contents").map(String::as_str) == Some("write")
                && permissions.get("pull_requests").map(String::as_str) == Some("write"),
        )
    }

    /// A request for `repository`, at the `path` its name gives. When GitHub redirects
    /// because the repository was renamed or transferred, its `Location` is ignored: the
    /// current name comes from the repository's id, with the same token and on the same API
    /// host, is stored, and the request goes out once more under it. A redirected request
    /// did nothing on GitHub, so repeating a write is safe.
    pub(crate) async fn repository_request(
        &self,
        pool: &sqlx::PgPool,
        repository: &BinderRow,
        method: reqwest::Method,
        path: impl Fn(&str) -> String,
        token: &str,
        body: Option<&Value>,
    ) -> AppResult<Value> {
        let recorded = path(&repository.full_name);
        if let Answer::Json(value) = self
            .review_send(method.clone(), &recorded, token, body)
            .await?
        {
            return Ok(value);
        }
        let (full_name, default_branch) = self
            .resolve_repository_by_id(token, repository.repository_id)
            .await?;
        if full_name == repository.full_name {
            return Err(unavailable());
        }
        if let Err(error) = sync_renamed_repository(
            pool,
            repository.installation_id,
            repository.repository_id,
            &full_name,
            default_branch.as_deref(),
        )
        .await
        {
            tracing::warn!(repository = repository.repository_id, %error, "a repository's new GitHub name was not stored");
        }
        self.review_request(method, &path(&full_name), token, body)
            .await
    }

    /// The name and default branch GitHub has now for a repository id.
    pub(crate) async fn resolve_repository_by_id(
        &self,
        token: &str,
        repository_id: i64,
    ) -> AppResult<(String, Option<String>)> {
        let repository = self
            .review_request(
                reqwest::Method::GET,
                &format!("/repositories/{repository_id}"),
                token,
                None,
            )
            .await?;
        let full_name = repository["full_name"]
            .as_str()
            .filter(|name| {
                repository["id"].as_i64() == Some(repository_id) && valid_repository_name(name)
            })
            .ok_or_else(unavailable)?;
        Ok((
            full_name.to_owned(),
            repository["default_branch"].as_str().map(str::to_owned),
        ))
    }

    /// One request to `path`; a redirect is an error.
    async fn review_request(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> AppResult<Value> {
        match self.review_send(method, path, token, body).await? {
            Answer::Json(value) => Ok(value),
            Answer::Moved => Err(unavailable()),
        }
    }

    async fn review_send(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> AppResult<Answer> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("hamster-system-studio")
            .build()
            .map_err(|_| unavailable())?;
        let mut request = client
            .request(method, format!("{}{path}", self.api))
            .bearer_auth(token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28");
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|_| unavailable())?;
        let status = response.status();
        if matches!(status.as_u16(), 301 | 307 | 308) {
            return Ok(Answer::Moved);
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::NotFound);
        }
        if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(AppError::Unavailable(
                "GitHub review or merge permission is unavailable for this repository.".into(),
            ));
        }
        if status.is_client_error() {
            return Err(AppError::Conflict("GitHub rejected the operation. Refresh the change and check its required reviews and branch protections.".into()));
        }
        if !status.is_success() {
            return Err(unavailable());
        }
        if response
            .content_length()
            .is_some_and(|size| size > 2 * 1024 * 1024)
        {
            return Err(AppError::Invalid(
                "GitHub review exceeds the supported size.".into(),
            ));
        }
        use futures::StreamExt;
        let mut chunks = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|_| unavailable())?;
            if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(AppError::Invalid(
                    "GitHub review exceeds the supported size.".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes)
            .map(Answer::Json)
            .map_err(|_| unavailable())
    }
}

fn requested_permissions(granted: &Permissions, write: bool) -> Permissions {
    let level = if write { "write" } else { "read" };
    let mut requested = permissions(&[("contents", level), ("pull_requests", level)]);
    for optional in ["checks", "statuses"] {
        if matches!(
            granted.get(optional).map(String::as_str),
            Some("read" | "write")
        ) {
            requested.insert(optional.into(), "read".into());
        }
    }
    requested
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_tokens_do_not_request_ungranted_check_permissions() {
        assert_eq!(
            requested_permissions(
                &permissions(&[("contents", "read"), ("pull_requests", "read")]),
                false
            ),
            permissions(&[("contents", "read"), ("pull_requests", "read")])
        );
        assert_eq!(
            requested_permissions(
                &permissions(&[("checks", "write"), ("statuses", "read")]),
                true
            ),
            permissions(&[
                ("contents", "write"),
                ("pull_requests", "write"),
                ("checks", "read"),
                ("statuses", "read")
            ])
        );
    }
}
