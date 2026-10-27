use super::*;

#[test]
fn validates_okf_without_rewriting_unknown_fields_or_unicode() {
    let content =
        "---\ntype: Feature\nprovenance: {custom: '保留'}\nunknown: [one, two]\n---\n# Café\n";
    let file = File {
        id: Uuid::new_v4(),
        path: "decisions/review.md".into(),
        content: content.into(),
    };
    validate(std::slice::from_ref(&file)).expect("valid OKF");
    assert_eq!(file.content.as_bytes(), content.as_bytes());
    let renamed = File {
        path: "renamed/review.md".into(),
        ..file.clone()
    };
    validate(std::slice::from_ref(&renamed)).expect("rename preserves stable identity");
    assert_eq!(renamed.id, file.id);
}

#[test]
fn rejects_traversal_missing_type_and_duplicate_identity() {
    let mut file = File {
        id: Uuid::new_v4(),
        path: "../escape.md".into(),
        content: "---\ntype: Feature\n---\nbody".into(),
    };
    assert!(validate(std::slice::from_ref(&file)).is_err());
    file.path = "feature.md".into();
    assert!(validate(&[file.clone(), file.clone()]).is_err());
    file.content = "---\ntitle: Feature\n---\nbody".into();
    assert!(validate(&[file]).is_err());
}

#[test]
fn reserved_okf_names_cannot_be_published_as_concepts() {
    for path in [
        "index.md",
        "log.md",
        "decisions/index.md",
        "decisions/log.md",
    ] {
        let file = File {
            id: Uuid::new_v4(),
            path: path.into(),
            content: "---\ntype: Feature\n---\nbody\n".into(),
        };
        assert!(validate(&[file]).is_err(), "accepted reserved path {path}");
    }
}
