use super::*;
use crate::sandbox_access::SandboxAccess;
use std::collections::HashMap;

fn offline_access() -> SandboxAccess {
    SandboxAccess::new(
        "http://127.0.0.1:9".into(),
        "tenant".into(),
        None,
        "/nonexistent/identity.json".into(),
    )
}

fn settings(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |name| map.get(name).cloned()
}

const BROKERED: [(&str, &str); 4] = [
    ("STUDIO_GITHUB_AUTHORITY", "access"),
    ("STUDIO_GITHUB_APP_ID", "7"),
    ("STUDIO_GITHUB_APP_SLUG", "hamster"),
    ("STUDIO_GITHUB_CLIENT_ID", "Iv1.hamster"),
];

#[test]
fn access_mode_starts_with_no_secret_and_refuses_one() {
    let app = GitHubApp::from_lookup(settings(&BROKERED), || Some(offline_access()))
        .expect("access mode")
        .expect("configured");
    let Authority::Access(client) = &app.authority else {
        panic!("access mode");
    };
    assert_eq!(client.expected().app_id, 7);
    for secret in [
        "STUDIO_GITHUB_CLIENT_SECRET",
        "STUDIO_GITHUB_CLIENT_SECRET_FILE",
        "STUDIO_GITHUB_PRIVATE_KEY",
        "STUDIO_GITHUB_PRIVATE_KEY_FILE",
    ] {
        let mut pairs = BROKERED.to_vec();
        pairs.push((secret, "/run/secret"));
        let refused = GitHubApp::from_lookup(settings(&pairs), || Some(offline_access()));
        assert!(
            refused.err().is_some_and(|error| error
                .to_string()
                .contains("keeps the GitHub App's secrets out")),
            "{secret}"
        );
    }
    assert!(GitHubApp::from_lookup(settings(&BROKERED), || None).is_err());
    assert!(GitHubApp::from_lookup(settings(&BROKERED[..3]), || Some(offline_access())).is_err());
    assert!(
        GitHubApp::from_lookup(settings(&[("STUDIO_GITHUB_AUTHORITY", "platform")]), || {
            Some(offline_access())
        })
        .is_err()
    );
}

#[test]
fn key_mode_reads_its_settings_as_before() {
    assert!(
        GitHubApp::from_lookup(settings(&[]), || None)
            .expect("unconfigured")
            .is_none()
    );
    let half = GitHubApp::from_lookup(settings(&BROKERED[1..]), || Some(offline_access()));
    assert!(
        half.err()
            .is_some_and(|error| error.to_string().contains("must be set together"))
    );
    let mut pairs = BROKERED[1..].to_vec();
    pairs.extend([
        ("STUDIO_GITHUB_CLIENT_SECRET", "secret"),
        ("STUDIO_GITHUB_PRIVATE_KEY", "not a key"),
    ]);
    let bad = GitHubApp::from_lookup(settings(&pairs), || None);
    assert!(
        bad.err()
            .is_some_and(|error| error.to_string().contains("not an RSA PEM key"))
    );
}
