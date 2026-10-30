//! Reach retained host listeners without changing their persisted runtime owners.
use crate::error::{AppError, AppResult};
use std::collections::HashMap;

pub(crate) fn configured() -> AppResult<HashMap<String, url::Url>> {
    parse(
        &studio_core::env::var("STUDIO_RETAINED_RUNTIME_TRANSPORT_JSON")
            .unwrap_or_else(|_| "{}".into()),
    )
}

fn parse(raw: &str) -> AppResult<HashMap<String, url::Url>> {
    let invalid = || AppError::Unavailable("Retained runtime transport is invalid.".into());
    let entries: HashMap<String, String> = serde_json::from_str(raw).map_err(|_| invalid())?;
    entries
        .into_iter()
        .map(|(owner, target)| {
            let owner = super::base(&owner)?;
            let target = url::Url::parse(&target).map_err(|_| invalid())?;
            if owner.scheme() != "http"
                || !owner
                    .host_str()
                    .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "[::1]"))
                || target.scheme() != "http"
                || target.host_str() != Some("host.docker.internal")
                || target.port_or_known_default() != owner.port_or_known_default()
                || !target.username().is_empty()
                || target.password().is_some()
                || target.path() != "/"
                || target.query().is_some()
                || target.fragment().is_some()
            {
                return Err(invalid());
            }
            Ok((owner.to_string(), target))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_transport_changes_only_the_host_connection() {
        let routes =
            parse(r#"{"http://127.0.0.1:17316":"http://host.docker.internal:17316/"}"#).unwrap();
        assert_eq!(
            routes["http://127.0.0.1:17316/"].as_str(),
            "http://host.docker.internal:17316/"
        );
        assert!(parse("{}").unwrap().is_empty());
        for target in [
            "http://host.docker.internal:17317/",
            "https://host.docker.internal:17316/",
            "http://example.com:17316/",
            "http://user@host.docker.internal:17316/",
            "http://host.docker.internal:17316/session",
            "http://host.docker.internal:17316/?secret=value",
            "http://host.docker.internal:17316/#fragment",
        ] {
            assert!(
                parse(&serde_json::json!({"http://127.0.0.1:17316/":target}).to_string()).is_err()
            );
        }
        assert!(parse(r#"{"https://example.com/":"http://host.docker.internal/"}"#).is_err());
    }
}
