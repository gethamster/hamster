//! A member's Git connection on a Git request: Studio checks the `hog_` token itself, runs
//! the member's live project rights, and forwards the request to the Git service with an
//! installation credential, never the member's token.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

/// The Git connection token the request presents, as HTTP Basic (any user name, the token
/// as password) or Bearer. `None` when it presents another credential or none.
/// `Some(Err)` when it presents a `hog_` token in a form Studio does not accept.
pub(super) fn presented(headers: &HeaderMap) -> Option<Result<String, StatusCode>> {
    presented_with(headers, crate::agent_access::GIT_TOKEN_PREFIX)
}

/// [`presented`], for the tokens that start with `prefix`.
pub(super) fn presented_with(
    headers: &HeaderMap,
    prefix: &str,
) -> Option<Result<String, StatusCode>> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?.to_str().ok()?;
    let token = if let Some(token) = value.strip_prefix("Bearer ") {
        token.trim().to_owned()
    } else {
        let encoded = value.strip_prefix("Basic ")?;
        let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
        decoded.split_once(':')?.1.to_owned()
    };
    if !token.starts_with(prefix) {
        return None;
    }
    if values.next().is_some() {
        return Some(Err(StatusCode::UNAUTHORIZED));
    }
    Some(Ok(token))
}

/// The live Git connection of `token`. A token that names none is `UNAUTHORIZED`, so Git asks
/// its credential helper again; too many of those from one address are refused for a minute.
pub(super) async fn authenticate(
    state: &AppState,
    token: &str,
    target: &Target,
    address: Option<&str>,
) -> Result<GitMember, StatusCode> {
    let key = address.unwrap_or("unknown");
    if super::super::limits::git_failures_exceeded(key) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let access = match target.access {
        Access::Read => "read",
        _ => "write",
    };
    match crate::agent_access::authenticate_git_token(state, token, address, access).await {
        Ok(Some(member)) => Ok(member),
        Ok(None) => {
            super::super::limits::record_git_failure(key);
            Err(StatusCode::UNAUTHORIZED)
        }
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// The member's live rights for the target, as an MCP connection rechecks them: the tenant
/// role, then Read Git or Write Git on a project that connects the repository.
pub(super) async fn authorize(
    state: &AppState,
    config: &Config,
    member: &GitMember,
    target: &Target,
    listed: &[String],
) -> Result<Uuid, StatusCode> {
    match tenant_roles::recheck_agent(state, member.user).await {
        Ok(_) => {}
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => {
            return Err(StatusCode::FORBIDDEN);
        }
        Err(_) => return Err(StatusCode::SERVICE_UNAVAILABLE),
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    check_rights(state, &mut transaction, config, member.user, target, listed).await?;
    transaction
        .commit()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(member.user)
}

/// Headers carrying the installation's read credential, for listings Studio makes itself.
pub(super) fn reader(config: &Config) -> Result<HeaderMap, StatusCode> {
    let value = config
        .read_authorization
        .clone()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(HeaderMap::from_iter([(header::AUTHORIZATION, value)]))
}

/// The headers to forward an authorized request with. A member's request goes on with the
/// installation's `read` credential for reads and its `member` credential for writes, and
/// without the member's token or cookies. A thread's request goes on with the delivery
/// credential in the same way. Any other request keeps its own.
pub(super) fn forwarded(
    headers: &HeaderMap,
    config: &Config,
    target: &Target,
    caller: &Caller,
) -> Result<HeaderMap, StatusCode> {
    let credential = match (caller, &target.access) {
        (Caller::Host(_), _) => return Ok(headers.clone()),
        (_, Access::Admin) => None,
        (Caller::Thread(_), _) => config
            .delivery_authorizations
            .first()
            .map(|(_, credential)| credential.clone()),
        (Caller::Member(_), Access::Read) => config.read_authorization.clone(),
        (Caller::Member(_), Access::Write | Access::Receive) => config.member_authorization.clone(),
    }
    .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut result = headers.clone();
    result.remove(header::COOKIE);
    result.insert(header::AUTHORIZATION, credential);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(value: &str) -> HeaderMap {
        HeaderMap::from_iter([(header::AUTHORIZATION, value.parse().unwrap())])
    }

    #[test]
    fn a_git_token_is_found_as_basic_password_or_bearer() {
        let token = format!("hog_{}", "a".repeat(43));
        let basic = STANDARD.encode(format!("hamster-oss:{token}"));
        assert_eq!(
            presented(&with(&format!("Basic {basic}"))),
            Some(Ok(token.clone()))
        );
        assert_eq!(
            presented(&with(&format!("Bearer {token}"))),
            Some(Ok(token))
        );
        assert_eq!(presented(&with("Bearer test-proof")), None);
        let other = STANDARD.encode("user:password");
        assert_eq!(presented(&with(&format!("Basic {other}"))), None);
        assert_eq!(presented(&HeaderMap::new()), None);
    }

    #[test]
    fn a_member_request_is_forwarded_with_an_installation_credential() {
        let config = Config {
            auth_url: auth_url_checked("http://127.0.0.1:1/_auth/me").unwrap(),
            services: HashSet::new(),
            merge_services: HashSet::new(),
            merge_authorization: None,
            read_authorization: Some(HeaderValue::from_static("Bearer read")),
            member_authorization: Some(HeaderValue::from_static("Bearer member")),
            delivery_authorizations: Vec::new(),
            organization: None,
        };
        let mut headers = with(&format!("Bearer hog_{}", "a".repeat(43)));
        headers.insert(header::COOKIE, HeaderValue::from_static("session=x"));
        let caller = Caller::Member(GitMember {
            connection: Uuid::nil(),
            user: Uuid::nil(),
            ceiling: crate::agent_access::Ceiling::Write,
        });
        for (access, expected) in [
            (Access::Read, "Bearer read"),
            (Access::Write, "Bearer member"),
            (Access::Receive, "Bearer member"),
        ] {
            let target = Target {
                repository: Some("team/app".into()),
                access,
            };
            let sent = forwarded(&headers, &config, &target, &caller).unwrap();
            assert_eq!(sent[header::AUTHORIZATION], expected);
            assert!(!sent.contains_key(header::COOKIE));
        }
        let host = Caller::Host(Principal {
            principal: "delivery".into(),
            write: true,
        });
        let target = Target {
            repository: Some("team/app".into()),
            access: Access::Read,
        };
        assert_eq!(
            forwarded(&headers, &config, &target, &host).unwrap(),
            headers
        );
    }
}

#[cfg(test)]
#[path = "member_db_tests.rs"]
mod db_tests;
