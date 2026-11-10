//! Repository-scoped review requests. These credentials never reach a browser.
use super::*;
use crate::github::authority::Grant;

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

    pub(crate) async fn review_request(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> AppResult<Value> {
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
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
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
