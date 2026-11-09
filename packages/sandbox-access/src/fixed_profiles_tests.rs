use super::*;
use std::sync::atomic::Ordering;

fn fixed(id: &str) -> ProviderProfile {
    PROFILES
        .as_ref()
        .expect("fixed profiles parse")
        .iter()
        .find(|profile| profile.id == id)
        .expect("fixed profile")
        .clone()
}

fn hosts(profile: &ProviderProfile) -> Vec<(&str, u32, &str)> {
    profile
        .endpoints
        .iter()
        .map(|e| (e.host.as_str(), e.port, e.protocol.as_str()))
        .collect()
}

fn binaries(profile: &ProviderProfile) -> Vec<&str> {
    profile.binaries.iter().map(|b| b.path.as_str()).collect()
}

#[test]
fn github_user_lowers_the_studio_example() {
    let profile = fixed("github-user");
    assert_eq!(profile.display_name, "GitHub member");
    assert_eq!(
        profile.category,
        ProviderProfileCategory::SourceControl as i32
    );
    let [credential] = profile.credentials.as_slice() else {
        panic!("one credential");
    };
    assert_eq!(credential.name, "user_token");
    assert_eq!(credential.env_vars, ["GITHUB_USER_TOKEN"]);
    assert!(credential.required);
    assert_eq!(
        (
            credential.auth_style.as_str(),
            credential.header_name.as_str()
        ),
        ("bearer", "authorization")
    );
    let refresh = credential.refresh.as_ref().expect("gateway refresh");
    assert_eq!(
        refresh.strategy,
        ProviderCredentialRefreshStrategy::Oauth2RefreshToken as i32
    );
    assert_eq!(
        refresh.token_url,
        "https://github.com/login/oauth/access_token"
    );
    assert_eq!(
        refresh.refresh_before,
        Some(prost_types::Duration {
            seconds: 1800,
            nanos: 0
        })
    );
    let material: Vec<_> = refresh
        .material
        .iter()
        .map(|m| (m.name.as_str(), m.required, m.secret))
        .collect();
    assert_eq!(
        material,
        [
            ("client_id", true, false),
            ("client_secret", true, true),
            ("refresh_token", true, true),
        ]
    );
    assert_eq!(
        hosts(&profile),
        [("github.com", 443, "rest"), ("api.github.com", 443, "rest")]
    );
    for endpoint in &profile.endpoints {
        assert_eq!(endpoint.access, NetworkAccessPreset::ReadWrite as i32);
        assert_eq!(endpoint.enforcement, NetworkEnforcementMode::Enforce as i32);
        assert!(endpoint.rules.is_empty());
    }
    assert_eq!(
        binaries(&profile),
        ["/usr/bin/git", "/usr/bin/gh", "/usr/local/bin/system-agent"]
    );
}

#[test]
fn github_installation_lowers_clone_and_fetch_only() {
    let profile = fixed("github-installation");
    assert_eq!(profile.display_name, "GitHub repositories");
    let [credential] = profile.credentials.as_slice() else {
        panic!("one credential");
    };
    assert_eq!(credential.env_vars, ["GITHUB_INSTALLATION_TOKEN"]);
    assert!(credential.refresh.is_none(), "Studio rotates this token");
    assert_eq!(
        hosts(&profile),
        [("github.com", 443, "rest"), ("api.github.com", 443, "rest")]
    );
    let [git, api] = profile.endpoints.as_slice() else {
        panic!("two endpoints");
    };
    assert_eq!(git.access, NetworkAccessPreset::Unspecified as i32);
    let rules: Vec<_> = git
        .rules
        .iter()
        .map(|rule| {
            let allow = rule.allow.as_ref().expect("allow rule");
            (allow.method.as_str(), allow.path.as_str())
        })
        .collect();
    assert_eq!(
        rules,
        [
            ("GET", "**"),
            ("HEAD", "**"),
            ("POST", "/**/git-upload-pack")
        ]
    );
    assert_eq!(api.access, NetworkAccessPreset::ReadOnly as i32);
    for endpoint in &profile.endpoints {
        assert_eq!(endpoint.enforcement, NetworkEnforcementMode::Enforce as i32);
    }
    assert_eq!(
        binaries(&profile),
        ["/usr/bin/git", "/usr/local/bin/system-agent"]
    );
}

#[test]
fn profile_fields_this_lowering_does_not_carry_are_refused() {
    let (_, user) = FILES[0];
    let (_, installation) = FILES[1];
    for (text, edit) in [
        (
            user.replacen("version: 1", "version: 1\ninference_capable: true", 1),
            "profile",
        ),
        (
            user.replacen(
                "required: true",
                "required: true\n    stable_placeholder: true",
                1,
            ),
            "credential",
        ),
        (
            user.replacen(
                "enforcement: enforce",
                "enforcement: enforce\n    tls: skip",
                1,
            ),
            "endpoint",
        ),
        (
            installation.replacen("method: HEAD,", "method: HEAD, command: x,", 1),
            "rule",
        ),
        (user.replacen("version: 1", "version: 2", 1), "version"),
        (
            user.replacen("oauth2_refresh_token", "oauth2_client_credentials", 1),
            "strategy",
        ),
    ] {
        assert_ne!(
            text,
            if edit == "rule" { installation } else { user },
            "{edit} edit applies"
        );
        assert!(parse(&text).is_err(), "{edit} edit is refused");
    }
}

async fn operator(
    fixture: &crate::test_fixture::Fixture,
) -> (open_shell_client::OpenShellClient<Channel>, Binding) {
    let binding = fixture
        .app
        .store
        .prepare("tenant-a")
        .expect("private fixture binding");
    let client = crate::provision::admin_client(&fixture.app)
        .await
        .expect("authenticated operator channel");
    (client, binding)
}

fn imports(fixture: &crate::test_fixture::Fixture) -> Vec<String> {
    fixture
        .state
        .profile_imports
        .lock()
        .expect("fixture profile imports")
        .clone()
}

const USER: &str = "docker/tenant-a/github-user";
const INSTALLATION: &str = "docker/tenant-a/github-installation";

#[tokio::test]
async fn missing_profiles_are_imported_once_and_stored_ones_are_never_changed() {
    let fixture = crate::test_fixture::fixture().await;
    let (mut client, binding) = operator(&fixture).await;
    ensure(&mut client, &binding).await.expect("first ensure");
    assert_eq!(imports(&fixture), [USER, INSTALLATION]);
    assert_eq!(
        fixture.state.profiles.lock().await[USER],
        fixed("github-user")
    );

    // A tenant's customised copy stays exactly as stored.
    let mut customised = fixed("github-user");
    customised.description = "customised by the operator".into();
    customised.endpoints.truncate(1);
    fixture
        .state
        .profiles
        .lock()
        .await
        .insert(USER.into(), customised.clone());
    ensure(&mut client, &binding).await.expect("second ensure");
    assert_eq!(imports(&fixture), [USER, INSTALLATION]);
    assert_eq!(fixture.state.profiles.lock().await[USER], customised);
}

#[tokio::test]
async fn a_profile_another_enrollment_imported_first_counts_as_imported() {
    let fixture = crate::test_fixture::fixture().await;
    let (mut client, binding) = operator(&fixture).await;
    let mut theirs = fixed("github-user");
    theirs.description = "imported by a concurrent enrollment".into();
    fixture
        .state
        .profiles
        .lock()
        .await
        .insert(USER.into(), theirs.clone());
    // The first lookup misses it, so the import meets "already exists".
    *fixture
        .state
        .profile_lookup_misses
        .lock()
        .expect("fixture profile lookup misses") = 1;
    ensure(&mut client, &binding)
        .await
        .expect("an already-stored profile is success");
    assert_eq!(imports(&fixture), [INSTALLATION]);
    assert_eq!(fixture.state.profiles.lock().await[USER], theirs);
}

#[tokio::test]
async fn a_gateway_error_or_refusal_fails_the_enrollment() {
    let fixture = crate::test_fixture::fixture().await;
    let (mut client, binding) = operator(&fixture).await;
    *fixture
        .state
        .profile_import_status
        .lock()
        .expect("fixture profile import status") = Some(14);
    let error = ensure(&mut client, &binding)
        .await
        .expect_err("an unavailable gateway fails");
    assert_eq!(
        (error.0, error.1),
        (StatusCode::BAD_GATEWAY, "provider_profile_import_failed")
    );

    *fixture
        .state
        .profile_import_status
        .lock()
        .expect("fixture profile import status") = None;
    fixture
        .state
        .profile_import_refused
        .store(true, Ordering::SeqCst);
    let error = ensure(&mut client, &binding)
        .await
        .expect_err("a refused import fails");
    assert_eq!(
        (error.0, error.1),
        (StatusCode::BAD_GATEWAY, "provider_profile_import_refused")
    );
    assert!(fixture.state.profiles.lock().await.is_empty());
    assert!(imports(&fixture).is_empty());
}
