use super::*;
pub(super) fn request() -> Request {
    serde_json::from_value(json!({"scope":"local","project_slug":"hello","project_id":uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL,b"https://horde.sh/installations/local/projects/hello").to_string(),"run_id":"run-1","built_commit":"a".repeat(40),"tree_sha":"b".repeat(40),"builder_image":format!("rust@sha256:{}","c".repeat(64)),"runtime_image":format!("debian@sha256:{}","d".repeat(64))})).unwrap()
}
#[test]
fn denies_foreign_projects_components_and_paths() {
    let valid = request();
    valid.validate().unwrap();
    for bad in [
        Request {
            project_slug: "system".into(),
            ..valid.clone()
        },
        Request {
            project_id: uuid::Uuid::new_v4().to_string(),
            ..valid.clone()
        },
        Request {
            component: Some("signals".into()),
            ..valid.clone()
        },
        Request {
            run_id: "..".into(),
            ..valid.clone()
        },
        Request {
            dockerfile: "../Dockerfile".into(),
            ..valid.clone()
        },
        Request {
            builder_image: "rust:latest".into(),
            ..valid.clone()
        },
    ] {
        assert!(bad.validate().is_err());
    }
}
#[test]
fn admission_is_scoped_fresh_and_not_bypassed_by_local_cache() {
    let mut request = request();
    assert!(admission(&request, false, 100.0).is_err());
    assert!(admission(&request, true, 100.0).is_ok());
    for decision in [
        json!({"scope":"foundry","admitted":true,"checked_at":100}),
        json!({"scope":"local","admitted":true,"checked_at":39}),
        json!({"scope":"local","admitted":true,"checked_at":101}),
        json!({"scope":"local","admitted":false,"checked_at":100}),
    ] {
        request.registry_admission = Some(decision);
        assert!(admission(&request, false, 100.0).is_err());
    }
    request.registry_admission = Some(json!({"scope":"local","admitted":true,"checked_at":100}));
    assert!(admission(&request, false, 100.0).is_ok());
}
#[test]
fn cached_artifact_requires_published_digest_and_exact_provenance() {
    let request = request();
    let (tag, recipe) = request.identity().unwrap();
    let digest = format!("sha256:{}", "f".repeat(64));
    let mut image = json!({"Architecture":"arm64","Os":"linux","Config":{"Labels":{"org.opencontainers.image.revision":request.built_commit,"sh.horde.tree":request.tree_sha,"sh.horde.recipe":recipe}},"RepoDigests":[]});
    assert!(!published_reuse(&tag, Some(&image), Some(&digest)));
    image["RepoDigests"] = json!([format!("registry:5000/local/hello@{digest}")]);
    assert!(published_reuse(&tag, Some(&image), Some(&digest)));
    verify(&request, &image, &recipe).unwrap();
    image["Config"]["Labels"]["sh.horde.tree"] = json!("wrong");
    assert!(verify(&request, &image, &recipe).is_err());
}
#[test]
fn recipe_hash_matches_legacy_sorted_json() {
    let request = request();
    let (_, recipe) = request.identity().unwrap();
    assert_eq!(
        recipe,
        "0a8049e93062104d1271324da4e0359979f37ab546656d5e0f267c284849e993"
    );
}

#[test]
fn lost_push_response_reconciles_remote_digest_before_reuse() {
    let tag = "registry:5000/local/hello:git-test";
    let digest = format!("sha256:{}", "f".repeat(64));
    let cached = json!({"RepoDigests":[]});
    let published = json!({"RepoDigests":[format!("registry:5000/local/hello@{digest}")]});
    let mut pulled = false;
    let (metadata, actual) =
        reconcile_publication(tag, Some(cached.clone()), Some(digest.clone()), || {
            pulled = true;
            Ok(Some(published.clone()))
        })
        .unwrap();
    assert!(pulled);
    assert_eq!(metadata, Some(published));
    assert_eq!(actual, Some(digest.clone()));
    assert!(
        reconcile_publication(tag, Some(cached.clone()), Some(digest), || Ok(Some(
            cached.clone()
        )))
        .is_err()
    );
    reconcile_publication(tag, Some(cached), None, || {
        panic!("unpublished cache cannot be pulled as a published artifact")
    })
    .unwrap();
}

#[test]
fn unicode_recipe_uses_legacy_ascii_escaping() {
    let request = Request {
        dockerfile: "build/🛠.Dockerfile".into(),
        ..request()
    };
    assert_eq!(
        request.identity().unwrap().1,
        "7dd9349e817260a9f433e9bd1f65c05765ad6d9c6d5e633778480b1cdb995211"
    );
}
