//! Browser destinations and recovery for instance sign-in.
use super::*;

/// Request fresh credentials from the upstream provider while preserving the intent.
pub(super) fn provider_redirect(auth_url: &str, use_another_account: bool) -> AppResult<String> {
    if !use_another_account {
        return Ok(auth_url.to_owned());
    }
    let mut target = url::Url::parse(auth_url).map_err(|_| AppError::Unauthorized)?;
    let query: Vec<(String, String)> = target
        .query_pairs()
        .filter(|(name, _)| name != "prompt")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    target.set_query(None);
    target
        .query_pairs_mut()
        .extend_pairs(query)
        .append_pair("prompt", "login");
    Ok(target.into())
}

pub(super) fn return_path(path: Option<&str>) -> AppResult<Option<&str>> {
    let Some(path) = path else { return Ok(None) };
    let lower = path.to_ascii_lowercase();
    if path.len() > 4096
        || !path.starts_with('/')
        || path.starts_with("//")
        || lower.starts_with("/%2f")
        || lower.starts_with("/%5c")
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err(AppError::Invalid(
            "Start sign-in from the instance page you want to open.".into(),
        ));
    }
    let base = url::Url::parse("https://instance.invalid").expect("static origin");
    let target = base.join(path).map_err(|_| {
        AppError::Invalid("Start sign-in from the instance page you want to open.".into())
    })?;
    let credentials = target.fragment().is_some_and(|fragment| {
        url::form_urlencoded::parse(fragment.as_bytes())
            .any(|(name, _)| matches!(name.as_ref(), "invite" | "reset" | "setup" | "join"))
    });
    let continuation = target.path() == "/auth/continue"
        && target.query_pairs().count() == 1
        && target
            .query_pairs()
            .any(|(name, value)| name == "request" && Uuid::try_parse(&value).is_ok());
    if target.origin() != base.origin()
        || (target.path().starts_with("/auth/") && !continuation)
        || target.path() == "/auth"
        || credentials
    {
        return Err(AppError::Invalid(
            "Start sign-in from the instance page you want to open.".into(),
        ));
    }
    Ok(Some(path))
}

pub(super) fn error_code(error: &AppError) -> &'static str {
    match error {
        AppError::Forbidden => "accessDenied",
        AppError::LoginExpired => "expired",
        AppError::Unavailable(_) => "unavailable",
        AppError::Conflict(_) => "existingAccount",
        AppError::InvitationLinkDead => "invitationLinkDead",
        AppError::InvitationOtherAccount => "invitationOtherAccount",
        _ => "providerSignIn",
    }
}

pub(super) fn destination(path: Option<&str>, key: &str, value: &str) -> AppResult<String> {
    let path = return_path(path)?.unwrap_or("/");
    let mut target = url::Url::parse("https://instance.invalid")
        .expect("static origin")
        .join(path)
        .map_err(|_| AppError::Unauthorized)?;
    let query: Vec<(String, String)> = target
        .query_pairs()
        .filter(|(name, _)| !matches!(name.as_ref(), "identityError" | "mfa" | "enroll" | "sso"))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    target.set_query(None);
    target
        .query_pairs_mut()
        .extend_pairs(query)
        .append_pair(key, value);
    let fragment = target
        .fragment()
        .map(|fragment| format!("#{fragment}"))
        .unwrap_or_default();
    Ok(format!(
        "{}?{}{fragment}",
        target.path(),
        target.query().unwrap_or_default()
    ))
}

pub(super) fn failure(path: Option<&str>, code: &str) -> AppResult<Response> {
    Ok(axum::response::Redirect::to(&destination(path, "identityError", code)?).into_response())
}

pub(super) fn response(result: AppResult<Response>) -> AppResult<Response> {
    match result {
        Err(AppError::Forbidden) => Ok(super::response(
            StatusCode::FORBIDDEN,
            json!({
                "error":"This account does not have access to this instance. Use another account or ask an administrator for access.",
                "code":"access_denied"
            }),
        )),
        result => result,
    }
}

pub(super) fn methods(policy: &Value, recovery: bool) -> Value {
    let local = local_authentication_allowed(policy);
    json!({
        "password": local || recovery,
        "passkey": local && policy["passkeysType"].as_str() != Some("PASSKEYS_TYPE_NOT_ALLOWED")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_switch_requests_fresh_login_without_changing_the_authorization_intent() {
        let url = "https://identity.example/oauth/v2/authorize?state=original&prompt=select_account&code_challenge=proof&redirect_uri=https%3A%2F%2Finstance.example%2Fidps%2Fcallback";
        assert_eq!(provider_redirect(url, false).unwrap(), url);
        let switched = url::Url::parse(&provider_redirect(url, true).unwrap()).unwrap();
        let query: std::collections::HashMap<_, _> = switched.query_pairs().collect();
        assert_eq!(
            query.get("prompt").map(|value| value.as_ref()),
            Some("login")
        );
        assert_eq!(
            query.get("state").map(|value| value.as_ref()),
            Some("original")
        );
        assert_eq!(
            query.get("code_challenge").map(|value| value.as_ref()),
            Some("proof")
        );
        assert_eq!(
            query.get("redirect_uri").map(|value| value.as_ref()),
            Some("https://instance.example/idps/callback")
        );
    }

    #[test]
    fn destinations_allow_instance_pages_and_refuse_external_or_callback_routes() {
        for path in [
            "/",
            "/projects/team?view=active",
            "/oauth/authorize?client_id=example",
            "/?view=active#settings/projects/example/source",
        ] {
            assert_eq!(return_path(Some(path)).unwrap(), Some(path));
        }
        for path in [
            "https://outside.test/",
            "//outside.test/",
            "/%2foutside.test",
            "/\\outside.test",
            "/auth/callback",
            "/auth/continue?request=wrong",
            "/a/../auth/callback",
            "/?x=\n",
            "/#reset=secret",
        ] {
            assert!(return_path(Some(path)).is_err(), "{path}");
        }
    }

    #[test]
    fn failure_preserves_page_and_replaces_old_signin_state() {
        assert_eq!(
            destination(
                Some("/projects/team?view=active&mfa=old&identityError=expired#settings/projects/example/source"),
                "identityError",
                "accessDenied"
            )
            .unwrap(),
            "/projects/team?view=active&identityError=accessDenied#settings/projects/example/source"
        );
    }

    #[test]
    fn destination_strips_auto_sso_query_param() {
        assert_eq!(
            destination(Some("/?sso=1"), "identityError", "accessDenied").unwrap(),
            "/?identityError=accessDenied"
        );
        assert_eq!(
            destination(
                Some("/?sso=1&next=/threads/1"),
                "identityError",
                "cancelled"
            )
            .unwrap(),
            "/?next=%2Fthreads%2F1&identityError=cancelled"
        );
    }

    #[test]
    fn methods_follow_policy_and_offer_designated_recovery_password() {
        assert_eq!(
            methods(
                &json!({"allowLocalAuthentication":true,"passkeysType":"PASSKEYS_TYPE_ALLOWED"}),
                false
            ),
            json!({"password":true,"passkey":true})
        );
        assert_eq!(
            methods(&json!({"allowLocalAuthentication":false}), false),
            json!({"password":false,"passkey":false})
        );
        assert_eq!(
            methods(&json!({"allowLocalAuthentication":false}), true),
            json!({"password":true,"passkey":false})
        );
        assert_eq!(
            methods(
                &json!({"allowLocalAuthentication":true,"passkeysType":"PASSKEYS_TYPE_NOT_ALLOWED"}),
                false
            ),
            json!({"password":true,"passkey":false})
        );
    }

    #[tokio::test]
    async fn mfa_redirect_keeps_navigation_fragment_after_verification_parameters() {
        let response = redirect_completion(super::super::response(
            StatusCode::ACCEPTED,
            json!({"flowId":"verification", "mfaEnrollmentRequired":true,
                "returnPath":"/?view=active#settings/projects/example/source"}),
        ))
        .await
        .unwrap();
        assert_eq!(
            response.headers()[header::LOCATION],
            "/?view=active&mfa=verification&enroll=1#settings/projects/example/source"
        );
    }
}
