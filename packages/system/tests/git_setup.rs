#[path = "../src/git_setup.rs"]
mod git_setup;

#[test]
fn invalid_scope_cannot_contact_api_or_read_state() {
    let error = git_setup::register("../other", std::path::Path::new("/does-not-exist"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("scope"));
}

#[test]
fn mismatched_credentials_fail_before_network_access() {
    let directory = std::env::temp_dir().join(format!("system-git-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(
        directory.join("credentials.json"),
        r#"{"scope":"local","git_operator":"secret-value"}"#,
    )
    .unwrap();
    let error = git_setup::register("standalone", &directory)
        .unwrap_err()
        .to_string();
    std::fs::remove_dir_all(directory).unwrap();
    assert!(error.contains("another scope"));
    assert!(!error.contains("secret-value"));
}
