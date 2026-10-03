use system_setup::bootstrap::init::initialize;

#[test]
fn invalid_scope_does_not_create_state() {
    let parent = tempfile::tempdir().unwrap();
    let state = parent.path().join("state");
    assert!(initialize("unknown", &state).is_err());
    assert!(!state.exists());
}
