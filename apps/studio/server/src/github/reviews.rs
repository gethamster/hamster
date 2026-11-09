//! Repository-scoped review requests. These credentials never reach a browser.
use super::*;

impl GitHubApp {
    #[cfg(test)]
    pub(crate) fn review_fixture(api: String) -> Self {
        Self {
            app_id: 1,
            slug: "fixture".into(),
            client_id: String::new(),
            client_secret: String::new(),
            private_key: jsonwebtoken::EncodingKey::from_secret(b"unused"),
            api,
            web: String::new(),
            callback: None,
            http: reqwest::Client::new(),
        }
    }
    pub(crate) async fn review_token(
        &self,
        installation: u64,
        repository: u64,
        write: bool,
    ) -> AppResult<String> {
        let granted = self
            .send(
                self.http
                    .get(format!("{}/app/installations/{installation}", self.api))
                    .bearer_auth(self.jwt()?),
            )
            .await?;
        let permissions = requested_permissions(&granted["permissions"], write);
        let value = self
            .send(
                self.http
                    .post(format!(
                        "{}/app/installations/{installation}/access_tokens",
                        self.api
                    ))
                    .bearer_auth(self.jwt()?)
                    .json(&json!({"repository_ids":[repository],"permissions":permissions})),
            )
            .await?;
        value["token"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(unavailable)
    }

    pub(crate) async fn can_review_and_merge(&self, installation: u64) -> AppResult<bool> {
        let value = self
            .send(
                self.http
                    .get(format!("{}/app/installations/{installation}", self.api))
                    .bearer_auth(self.jwt()?),
            )
            .await?;
        Ok(value["permissions"]["contents"] == "write"
            && value["permissions"]["pull_requests"] == "write")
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

fn requested_permissions(granted: &Value, write: bool) -> Value {
    let level = if write { "write" } else { "read" };
    let mut permissions = json!({"contents":level,"pull_requests":level});
    for optional in ["checks", "statuses"] {
        if matches!(granted[optional].as_str(), Some("read" | "write")) {
            permissions[optional] = json!("read");
        }
    }
    permissions
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_tokens_do_not_request_ungranted_check_permissions() {
        assert_eq!(
            requested_permissions(&json!({"contents":"read","pull_requests":"read"}), false),
            json!({"contents":"read","pull_requests":"read"})
        );
        assert_eq!(
            requested_permissions(&json!({"checks":"write","statuses":"read"}), true),
            json!({"contents":"write","pull_requests":"write","checks":"read","statuses":"read"})
        );
    }
}
