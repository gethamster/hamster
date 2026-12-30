//! One look at the delivery credential when Studio starts. The rule for coding sessions'
//! pushes and a thread's own sign-in both rest on a credential the Git service names, so a
//! setting that is missing or has another name shows in the log.
use super::*;

/// How long until a Git service that does not answer yet is asked again.
const RETRY: Duration = Duration::from_secs(10);

/// Why Studio cannot use a delivery credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Problem {
    Unnamed,
    NoService,
    Merges,
}

impl Problem {
    fn text(self) -> &'static str {
        match self {
            Self::Unnamed => "the Git service knows no name for it",
            Self::NoService => {
                "the Git service's name for it is not in STUDIO_GIT_SERVICE_PRINCIPALS_JSON"
            }
            Self::Merges => {
                "the Git service's name for it is also in STUDIO_GIT_MERGE_SERVICE_PRINCIPALS_JSON"
            }
        }
    }
}

/// Why `principal` is not the service coding sessions push as. A service that merges is
/// Studio itself.
pub(super) fn problem(config: &Config, principal: &Principal) -> Option<Problem> {
    if !config.services.contains(&principal.principal) {
        Some(Problem::NoService)
    } else if config.merge_services.contains(&principal.principal) {
        Some(Problem::Merges)
    } else {
        None
    }
}

/// Logs one warning when Studio has a Git service and cannot use the delivery credential
/// there. It asks in the background, so the start does not wait for the Git service.
pub fn check_delivery_credential() {
    // Without a Git service there is nothing to check.
    let Ok(config) = Config::from_env() else {
        return;
    };
    tokio::spawn(async move {
        match problems(&config, RETRY).await {
            Ok(problems) if problems.is_empty() => {}
            Ok(problems) => {
                let problems = problems.join("; ");
                tracing::warn!(%problems, "Studio cannot use the delivery credential of its Git service");
            }
            Err(status) => {
                tracing::warn!(%status, "Studio could not check the delivery credential of its Git service");
            }
        }
    });
}

/// Each delivery setting Studio cannot use, with the reason and never its value. A Git
/// service that does not answer is asked again after `retry`.
async fn problems(config: &Config, retry: Duration) -> Result<Vec<String>, StatusCode> {
    if config.delivery_authorizations.is_empty() {
        return Ok(vec![format!(
            "neither {DELIVERY_TOKEN} nor {ENROLL_TOKEN} is set"
        )]);
    }
    let client = transport()?;
    let mut found = Vec::new();
    for (setting, authorization) in &config.delivery_authorizations {
        let headers = HeaderMap::from_iter([(header::AUTHORIZATION, authorization.clone())]);
        let problem = loop {
            match authenticate(&client, config, &headers).await {
                Ok(principal) => break problem(config, &principal),
                Err(StatusCode::UNAUTHORIZED) => break Some(Problem::Unnamed),
                Err(_) => tokio::time::sleep(retry).await,
            }
        };
        found.extend(problem.map(|problem| format!("{setting}: {}", problem.text())));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn bearers(credentials: &[(&'static str, &'static str)]) -> Vec<(&'static str, HeaderValue)> {
        credentials
            .iter()
            .map(|(setting, token)| (*setting, bearer(token).unwrap()))
            .collect()
    }

    #[test]
    fn either_setting_is_a_delivery_credential() {
        let read = |delivery: Option<&str>, enroll: Option<&str>| {
            delivery_credentials(delivery.map(Into::into), enroll.map(Into::into)).unwrap()
        };
        assert!(read(None, None).is_empty());
        assert_eq!(read(None, Some("one")), bearers(&[(ENROLL_TOKEN, "one")]));
        assert_eq!(read(Some("one"), None), bearers(&[(DELIVERY_TOKEN, "one")]));
        assert_eq!(
            read(Some("one"), Some("one")),
            bearers(&[(DELIVERY_TOKEN, "one")])
        );
        assert_eq!(
            read(Some("one"), Some("two")),
            bearers(&[(DELIVERY_TOKEN, "one"), (ENROLL_TOKEN, "two")])
        );
    }

    #[tokio::test]
    async fn the_start_names_the_setting_studio_cannot_use() -> anyhow::Result<()> {
        // A Git service that is still starting at the first question, and names each token
        // after itself.
        let asked = std::sync::Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/_auth/me",
            get(move |headers: HeaderMap| {
                let first = asked.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    let token = headers[header::AUTHORIZATION].to_str().unwrap();
                    match token.strip_prefix("Bearer token-") {
                        _ if first => StatusCode::BAD_GATEWAY.into_response(),
                        Some(name) => Json(json!({"principal":name,"write":true})).into_response(),
                        None => StatusCode::UNAUTHORIZED.into_response(),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut config = Config {
            auth_url: auth_url_checked(&format!("http://{address}/_auth/me")).unwrap(),
            services: HashSet::from(["source".into(), "source-contributor".into()]),
            merge_services: HashSet::from(["source".into()]),
            merge_authorization: None,
            read_authorization: None,
            member_authorization: None,
            delivery_authorizations: Vec::new(),
            organization: None,
        };
        let none = "neither STUDIO_OUR_GIT_DELIVERY_TOKEN nor STUDIO_OUR_GIT_ENROLL_TOKEN is set";
        for (credentials, expected) in [
            (&[(ENROLL_TOKEN, "token-source-contributor")][..], None),
            (&[], Some(none)),
            (
                &[(ENROLL_TOKEN, "retired")],
                Some("STUDIO_OUR_GIT_ENROLL_TOKEN: the Git service knows no name for it"),
            ),
            (
                &[(ENROLL_TOKEN, "token-renamed")],
                Some(
                    "STUDIO_OUR_GIT_ENROLL_TOKEN: the Git service's name for it is not in STUDIO_GIT_SERVICE_PRINCIPALS_JSON",
                ),
            ),
            (
                &[
                    (DELIVERY_TOKEN, "token-source"),
                    (ENROLL_TOKEN, "token-source-contributor"),
                ],
                Some(
                    "STUDIO_OUR_GIT_DELIVERY_TOKEN: the Git service's name for it is also in STUDIO_GIT_MERGE_SERVICE_PRINCIPALS_JSON",
                ),
            ),
        ] {
            config.delivery_authorizations = bearers(credentials);
            let expected: Vec<&str> = expected.into_iter().collect();
            let found = problems(&config, Duration::from_millis(1)).await;
            assert_eq!(found.unwrap(), expected);
        }
        task.abort();
        Ok(())
    }
}
