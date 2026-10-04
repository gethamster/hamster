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
fn registered_project_requires_live_admission_independent_of_request_mode() {
    struct Test;
    impl Backend for Test {
        fn live_admission_required(&self) -> bool {
            false
        }
        fn reservation(&self, decision: &Value) -> Result<Value> {
            // The real adapter rejects missing/foreign endpoint and credential paths.
            ensure!(
                decision.get("reservation_id").is_some(),
                "missing reservation"
            );
            Ok(json!({}))
        }
    }
    let registered = Request {
        project_id: uuid::Uuid::new_v4().to_string(),
        project_slug: "registered-project".into(),
        registry_admission: Some(json!({"scope":"local","admitted":true,"checked_at":100})),
        ..request()
    };
    for mode in [None, Some("probe".into()), Some("automated".into())] {
        let changed = Request {
            mode,
            ..registered.clone()
        };
        assert!(check_admission(&Test, &changed, "recipe", false).is_err());
        assert!(check_admission(&Test, &changed, "recipe", true).is_ok());
    }
}

#[test]
fn unregistered_project_and_model_selected_authority_fail_before_backend_io() {
    struct NoIo;
    impl Backend for NoIo {
        fn execute(&self, _: &str, _: &[String], _: Option<&Path>, _: bool) -> Result<String> {
            panic!("unregistered publication touched backend IO")
        }
    }
    let mut unregistered = serde_json::to_value(Request {
        project_id: uuid::Uuid::new_v4().to_string(),
        project_slug: "unregistered-project".into(),
        mode: Some("probe".into()),
        ..request()
    })
    .unwrap();
    assert!(run_with(unregistered.clone(), &NoIo).is_err());
    unregistered["authority_file"] = json!("/workspace/model-policy.json");
    assert!(run_with(unregistered, &NoIo).is_err());
}

#[test]
fn registered_digest_reuse_requires_exact_project_provenance() {
    let registered = Request {
        project_id: uuid::Uuid::new_v4().to_string(),
        project_slug: "registered-project".into(),
        ..request()
    };
    let image = json!({"Architecture":"arm64","Os":"linux","Config":{"Labels":{
        "org.opencontainers.image.revision":registered.built_commit,
        "sh.horde.tree":registered.tree_sha,"sh.horde.recipe":"recipe",
        "sh.horde.project":registered.project_id,"sh.horde.scope":registered.scope,
        "sh.horde.project-slug":registered.project_slug}}});
    verify(&registered, &image, "recipe").unwrap();
    for field in [
        "sh.horde.project",
        "sh.horde.scope",
        "sh.horde.project-slug",
        "sh.horde.component",
        "org.opencontainers.image.revision",
        "sh.horde.tree",
        "sh.horde.recipe",
    ] {
        let mut changed = image.clone();
        changed["Config"]["Labels"][field] = json!("foreign");
        assert!(verify(&registered, &changed, "recipe").is_err());
    }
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

#[test]
fn known_local_and_foundry_recipes_use_the_configured_image_inputs() {
    let request = request();
    recipe::validate_text(
        include_str!("../../../../examples/local-projects/build.Dockerfile"),
        &request.builder_image,
        &request.runtime_image,
    )
    .unwrap();
    for builder in ["BUILDER_IMAGE", "GO_IMAGE"] {
        let dockerfile = format!(
            "# ordinary recipe\n# escape=\\\nARG {builder}\nARG RUNTIME_IMAGE\nFROM ${{{builder}}} AS build\nRUN echo checked\nFROM BUILD AS checks\nRUN echo checked\nFROM $RUNTIME_IMAGE AS runtime\nCOPY --from=0 /app /app\nFROM runtime AS final\nUSER nonroot:nonroot\n"
        );
        recipe::validate_text(&dockerfile, &request.builder_image, &request.runtime_image).unwrap();
    }
    let foundry = format!(
        "FROM {} AS build\nWORKDIR /src\nCOPY . .\nRUN go test ./... && go build ./cmd/signals\nFROM build AS checks\nRUN go vet ./...\nFROM {}\nCOPY --from=BUILD /signals /signals\nUSER nonroot:nonroot\n",
        request.builder_image, request.runtime_image
    );
    recipe::validate_text(&foundry, &request.builder_image, &request.runtime_image).unwrap();
    let mounting = format!(
        "FROM {} AS build\nFROM {}\nRUN --mount=type=bind,from=build,target=/build cp /build/app /app\n",
        request.builder_image, request.runtime_image
    );
    recipe::validate_text(&mounting, &request.builder_image, &request.runtime_image).unwrap();
}
#[test]
fn recipe_rejects_unresolved_foreign_and_ambiguous_image_sources() {
    let request = request();
    let b = &request.builder_image;
    let r = &request.runtime_image;
    let normal = format!("FROM {b} AS build\nFROM {r}\nCOPY --from=build /app /app\n");
    for invalid in [
        String::new(),
        format!("FROM {b} AS build\nFROM {r}\n"),
        format!("FROM {r} AS build\nFROM {b}\nCOPY --from=build /app /app\n"),
        format!("# syntax=docker/dockerfile:1\n{normal}"),
        format!("# escape=`\n{normal}"),
        format!(
            "FROM --platform=linux/arm64 {b} AS build\nFROM {r}\nCOPY --from=build /app /app\n"
        ),
        format!("FROM scratch AS build\nFROM {r}\nCOPY --from=build /app /app\n"),
        format!("ARG BASE={b}\nFROM ${{BASE}} AS build\nFROM {r}\nCOPY --from=build /app /app\n"),
        format!("FROM ${{BUILDER_IMAGE}} AS build\nFROM {r}\nCOPY --from=build /app /app\n"),
        format!(
            "ARG BUILDER_IMAGE\nFROM ${{BUILDER_IMAGE:-rust:latest}} AS build\nFROM {r}\nCOPY --from=build /app /app\n"
        ),
        format!("FROM {b} AS build\nFROM 0\n"),
        format!("FROM {b} AS build\nFROM {r}\nCOPY --from=attacker:latest /app /app\n"),
        format!("FROM {b} AS build\nFROM {r}\nCOPY --from=9 /app /app\n"),
        format!("FROM {b} AS build\nFROM {r} AS runtime\nCOPY --from=runtime /app /app\n"),
        format!(
            "FROM {b} AS build\nFROM {r}\nRUN --mount=type=bind,from=attacker:latest,target=/app true\n"
        ),
        format!("FROM {b} AS build\nFROM {r}\nRUN --mount=from=build,from=attacker:latest true\n"),
        format!("FROM {b} AS build\nFROM {r}\nRUN --mount=type=image,from=build true\n"),
        format!("{normal}ONBUILD COPY --from=attacker:latest /app /app\n"),
        format!("{normal}RUN <<EOF\nFROM attacker:latest\nEOF\n"),
        format!("FROM {b} AS build\nFROM {r} AS BUILD\nCOPY --from=build /app /app\n"),
        format!("FROM {b} AS 0\nFROM {r}\nCOPY --from=0 /app /app\n"),
        format!("{normal}COPY --from build /app /app\n"),
        format!("{normal}ADD --from=build /app /app\n"),
        format!("{normal}RUN --network=host true\n"),
        format!("{normal}RUN --mount= true\n"),
        format!("{normal}ARG BAD ARG\n"),
        format!("{normal}RUN\n"),
        format!("{normal}UNKNOWN x\n"),
        format!("RUN true\n{normal}"),
        format!("ARG\n{normal}"),
        format!("{normal}RUN true \\"),
        format!("{normal}RUN true {}\n", "\\\\"),
        format!("{normal}RUN true\rcomment\n"),
        format!("{normal}RUN null\0\n"),
    ] {
        assert!(
            recipe::validate_text(&invalid, b, r).is_err(),
            "accepted unsupported recipe {invalid:?}"
        );
    }
}
#[test]
fn archived_recipe_is_bounded_regular_utf8_and_cannot_escape_checkout() {
    use std::os::unix::fs::symlink;
    let request = request();
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::NamedTempFile::new().unwrap();
    let recipe = format!(
        "FROM {} AS build\nFROM {}\nCOPY --from=build /app /app\n",
        request.builder_image, request.runtime_image
    );
    std::fs::write(root.path().join("Dockerfile"), &recipe).unwrap();
    recipe::validate(
        root.path(),
        "Dockerfile",
        &request.builder_image,
        &request.runtime_image,
    )
    .unwrap();
    symlink(external.path(), root.path().join("escape")).unwrap();
    symlink(root.path().join("Dockerfile"), root.path().join("indirect")).unwrap();
    for path in ["escape", "indirect", "missing", "."] {
        assert!(
            recipe::validate(
                root.path(),
                path,
                &request.builder_image,
                &request.runtime_image
            )
            .is_err()
        );
    }
    std::fs::write(root.path().join("Dockerfile"), [0xff]).unwrap();
    assert!(
        recipe::validate(
            root.path(),
            "Dockerfile",
            &request.builder_image,
            &request.runtime_image
        )
        .is_err()
    );
    std::fs::write(root.path().join("Dockerfile"), " ".repeat(65537)).unwrap();
    assert!(
        recipe::validate(
            root.path(),
            "Dockerfile",
            &request.builder_image,
            &request.runtime_image
        )
        .is_err()
    );
    assert!(
        recipe::validate_text(
            &" ".repeat(65537),
            &request.builder_image,
            &request.runtime_image
        )
        .is_err()
    );
    assert!(
        recipe::validate_text(
            &format!("{recipe}{}", "RUN true\n".repeat(1025)),
            &request.builder_image,
            &request.runtime_image
        )
        .is_err()
    );
}
#[test]
fn buildkit_mount_key_casing_and_csv_quoting_cannot_hide_foreign_image_sources() {
    let request = request();
    for mount in [
        "type=bind,FROM=foreign:latest,target=/x",
        "type=bind,\"from=foreign:latest\",target=/x",
        "type=bind,from=build,FROM=foreign:latest,target=/x",
        "type=bind,from=0,target=/x",
    ] {
        let recipe = format!(
            "FROM {} AS build\nFROM {}\nCOPY --from=build /app /app\nRUN --mount={mount} true\n",
            request.builder_image, request.runtime_image
        );
        assert!(
            recipe::validate_text(&recipe, &request.builder_image, &request.runtime_image).is_err(),
            "BuildKit mount source bypass accepted"
        );
    }
}

#[test]
fn host_publication_requires_an_explicit_scoped_loopback_transport() {
    struct Host(Option<&'static str>);
    impl Backend for Host {
        fn docker_host(&self) -> Option<String> {
            Some("unix:///var/run/docker.sock".into())
        }
        fn publish_endpoint(&self) -> Option<String> {
            self.0.map(str::to_owned)
        }
    }
    let (tag, _) = request().identity().unwrap();
    assert!(transport_tag(&Host(None), &tag).is_err());
    for endpoint in [
        "registry:5000",
        "127.0.0.1",
        "127.0.0.1:0",
        "127.0.0.1:65536",
        "http://127.0.0.1:17450",
        "127.0.0.1:17450/foreign",
        "user@localhost:17450",
        "localhost:17450?query",
    ] {
        assert!(
            transport_tag(&Host(Some(endpoint)), &tag).is_err(),
            "accepted {endpoint}"
        );
    }
    let mapped = transport_tag(&Host(Some("127.0.0.1:17450")), &tag).unwrap();
    assert_eq!(
        mapped.strip_prefix("127.0.0.1:17450/"),
        tag.strip_prefix("registry:5000/")
    );
}
