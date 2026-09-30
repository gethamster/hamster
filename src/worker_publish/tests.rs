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
#[test]
fn live_reservation_binds_all_publication_fields_and_revocation() {
    let request = request();
    let (_, recipe) = request.identity().unwrap();
    let id = json!("e".repeat(64));
    let receipt = json!({"schema_version":1,"id":id,"state":"admitted","lease_expiry":1000,"identity":{"schema_version":1,"scope":request.scope,"project_id":request.project_id,"run_id":request.run_id,"built_commit":request.built_commit,"recipe_hash":recipe}});
    verify_reservation(&request, &recipe, &id, &receipt, 100.0).unwrap();
    for (field, value) in [
        ("state", json!("released")),
        ("state", json!("expired")),
        ("lease_expiry", json!(100)),
        ("lease_expiry", json!(4000)),
        ("id", json!("f".repeat(64))),
        ("schema_version", json!(2)),
    ] {
        let mut changed = receipt.clone();
        changed[field] = value;
        assert!(verify_reservation(&request, &recipe, &id, &changed, 100.0).is_err());
    }
    for field in [
        "scope",
        "project_id",
        "run_id",
        "built_commit",
        "recipe_hash",
    ] {
        let mut changed = receipt.clone();
        changed["identity"][field] = json!("wrong");
        assert!(verify_reservation(&request, &recipe, &id, &changed, 100.0).is_err());
    }
    for decision in [
        json!({"endpoint":"http://evil.example","token_file":"/run/system/admission-token","reservation_id":"e".repeat(64)}),
        json!({"endpoint":"http://registry-admission:8092","token_file":"/controller/secret","reservation_id":"e".repeat(64)}),
        json!({"endpoint":"http://registry-admission:8092","token_file":"/run/system/admission-token","reservation_id":"../evil"}),
    ] {
        assert!(live_reservation(&decision).is_err());
    }
}
#[test]
fn automated_mode_cannot_use_legacy_boolean_and_published_reuse_needs_no_lease() {
    struct Live;
    impl Backend for Live {
        fn live_admission_required(&self) -> bool {
            true
        }
    }
    let mut request = request();
    let (_, recipe) = request.identity().unwrap();
    request.registry_admission = Some(json!({"scope":"local","admitted":true,"checked_at":100}));
    assert!(check_admission(&Live, &request, &recipe, false).is_err());
    assert!(check_admission(&Live, &request, &recipe, true).is_ok());
    request.registry_admission = None;
    assert!(check_admission(&Live, &request, &recipe, false).is_err());
    request.mode = Some("automated".into());
    request.validate().unwrap();
    assert!(check_admission(&Live, &request, &recipe, false).is_err());
}
#[test]
fn reservation_bounds_actual_image_before_push() {
    let receipt = json!({"identity":{"estimated_publish_bytes":100}});
    assert!(verify_reserved_size(&receipt, &json!({"Size":100})).is_ok());
    for image in [json!({"Size":101}), json!({}), json!({"Size":-1})] {
        assert!(verify_reserved_size(&receipt, &image).is_err());
    }
    assert!(
        verify_reserved_size(
            &json!({"identity":{"estimated_publish_bytes":0}}),
            &json!({"Size":0})
        )
        .is_err()
    );
}
