use super::*;

fn registration() -> Operation {
    Operation {
        key: "project-registration:v1:standalone:deliver".into(),
        kind: "project-registration".into(),
        payload: json!({"schema_version":1,"scope":"standalone","projects":[{"id":"5d80a6aa-0d97-5fbc-b906-18eb04917759","slug":"deliver","name":"Deliver","tenant_id":"standalone","concurrency":1,"isolation":"native","repository_slug":"deliver","runtime":"local"}]}),
    }
}
fn registration_receipt(op: &Operation) -> serde_json::Value {
    let mut project = op.payload["projects"][0].clone();
    project.as_object_mut().unwrap().remove("repository_slug");
    project["repository"] = json!({"id":"12345678-1234-4234-8234-123456789abc","slug":"deliver"});
    project["disposition"] = json!("created");
    json!({"id":operation_id("test",op).unwrap(),"kind":op.kind,"state":"succeeded","result":{"schema_version":1,"scope":"standalone","projects":[project]}})
}
fn registration_supported() {
    let manifest = Manifest {
        installation_id: "test".into(),
        endpoint: "http://127.0.0.1:1".into(),
        token_file: "unused".into(),
        operations: vec![registration()],
    };
    assert!(
        manifest.validate().is_ok(),
        "valid frozen registration payload must be supported"
    );
}
#[test]
fn registration_direct_and_recovered_success_verify_every_tuple() {
    registration_supported();
    let op = registration();
    for recovered in [false, true] {
        for field in [
            "valid",
            "id",
            "slug",
            "name",
            "tenant_id",
            "concurrency",
            "isolation",
            "runtime",
            "repository",
            "disposition",
            "count",
            "unknown",
        ] {
            let mut receipt = registration_receipt(&op);
            match field {
                "valid" => {}
                "count" => receipt["result"]["projects"] = json!([]),
                "repository" => {
                    receipt["result"]["projects"][0][field] = json!({"id":"bad","slug":"deliver"})
                }
                "concurrency" => receipt["result"]["projects"][0][field] = json!(2),
                _ => receipt["result"]["projects"][0][field] = json!("wrong"),
            }
            let mut replies = vec![
                (
                    200,
                    json!({"version":1,"idempotency":true,"operations":["project-registration"]}),
                    false,
                ),
                (404, json!({}), false),
            ];
            if recovered {
                replies.push((500, json!({"error":"private-data"}), false));
            }
            replies.push((200, receipt, false));
            let mut mock = Mock::new(replies);
            mock.manifest.operations = vec![op.clone()];
            let result = Client::new(&mock.manifest).unwrap().apply(&mock.manifest);
            assert_eq!(
                result.is_ok(),
                field == "valid",
                "{field} recovered={recovered}"
            );
            assert_eq!(
                mock.requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|r| r.starts_with("PUT"))
                    .count(),
                1
            );
        }
    }
}
#[test]
fn registration_old_capability_causes_zero_put() {
    registration_supported();
    let mut mock = Mock::new(vec![(200, caps(), false)]);
    mock.manifest.operations = vec![registration()];
    assert!(
        Client::new(&mock.manifest)
            .unwrap()
            .apply(&mock.manifest)
            .is_err()
    );
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
}
#[test]
fn registration_rejects_duplicate_wire_keys_before_value_conversion() {
    let text = serde_json::to_string(&registration()).unwrap().replace(
        "\"runtime\":\"local\"",
        "\"runtime\":\"remote\",\"runtime\":\"local\"",
    );
    assert!(serde_json::from_str::<Operation>(&text).is_err());
}

fn registration_caps() -> serde_json::Value {
    json!({"version":1,"idempotency":true,"operations":["project-registration"]})
}
#[test]
fn registration_truncated_put_body_recovers_original_id_without_replay() {
    for delay in [Duration::ZERO, Duration::from_millis(150)] {
        for outcome in ["succeeded", "wrong-tuple", "wrong-id", "absent", "running"] {
            let op = registration();
            let mut recovered = registration_receipt(&op);
            match outcome {
                "wrong-tuple" => recovered["result"]["projects"][0]["slug"] = json!("wrong"),
                "wrong-id" => recovered["id"] = json!("wrong"),
                "running" => recovered["state"] = json!("running"),
                _ => {}
            }
            let mut mock = Mock::responses(
                vec![
                    (200, registration_caps(), false),
                    (404, json!({}), false),
                    (200, registration_receipt(&op), false),
                    (
                        if outcome == "absent" { 404 } else { 200 },
                        recovered,
                        false,
                    ),
                ],
                delay,
                true,
            );
            mock.manifest.operations = vec![op.clone()];
            if outcome != "succeeded" {
                mock.manifest.operations.push(Operation {
                    key: "dependent".into(),
                    ..op
                });
            }
            let result = Client::with_timeout(&mock.manifest, Duration::from_millis(100))
                .unwrap()
                .apply(&mock.manifest);
            assert_eq!(
                result.is_ok(),
                outcome == "succeeded",
                "{outcome} {delay:?}: {:?}",
                result.as_ref().err()
            );
            let requests = mock.requests.lock().unwrap();
            assert_eq!(requests.len(), 4, "{outcome} {delay:?}");
            assert_eq!(requests.iter().filter(|r| r.starts_with("PUT ")).count(), 1);
            let id = operation_id("test", &registration()).unwrap();
            assert_eq!(
                requests[2].lines().next().unwrap(),
                format!("PUT /v1/setup/operations/{id} HTTP/1.1")
            );
            assert_eq!(
                requests[3].lines().next().unwrap(),
                format!("GET /v1/setup/operations/{id} HTTP/1.1")
            );
        }
    }
}

#[test]
fn registration_complete_invalid_put_body_does_not_recover() {
    let op = registration();
    let mut wrong = registration_receipt(&op);
    wrong["result"]["projects"][0]["slug"] = json!("wrong");
    let valid = registration_receipt(&op).to_string();
    let duplicate = valid.replacen("\"scope\":", "\"scope\":null,\"scope\":", 1);
    for body in [json!("{"), wrong, json!(duplicate)] {
        let mut mock = Mock::new(vec![
            (200, registration_caps(), false),
            (404, json!({}), false),
            (200, body, false),
            (200, registration_receipt(&op), false),
        ]);
        mock.manifest.operations = vec![op.clone()];
        assert!(
            Client::new(&mock.manifest)
                .unwrap()
                .apply(&mock.manifest)
                .is_err()
        );
        // A valid GET receipt was available but must not override an invalid PUT receipt.
        mock.handle.take().unwrap().join().unwrap();
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests.iter().filter(|r| r.starts_with("PUT ")).count(), 1);
    }
}

#[test]
fn registration_confirmed_safe_slug_grammar_roundtrips_authenticated_receipts() {
    for slug in [
        "1deliver", "_deliver", "-deliver", "deliver_", "deliver-", "0", "_", "-",
    ] {
        let mut op = registration();
        op.payload["projects"][0]["slug"] = json!(slug);
        op.payload["projects"][0]["repository_slug"] = json!(slug);
        let parsed = serde_json::from_value::<Operation>(serde_json::to_value(&op).unwrap());
        assert!(parsed.is_ok(), "valid slug {slug}");
        let mut receipt = registration_receipt(&op);
        receipt["result"]["projects"][0]["slug"] = json!(slug);
        receipt["result"]["projects"][0]["repository"]["slug"] = json!(slug);
        let mut mock = Mock::new(vec![
            (200, registration_caps(), false),
            (404, json!({}), false),
            (200, receipt, false),
        ]);
        mock.manifest.operations = vec![op];
        assert!(
            Client::new(&mock.manifest)
                .unwrap()
                .apply(&mock.manifest)
                .is_ok()
        );
    }
}
#[test]
fn registration_typed_payload_bounds_and_unknown_fields() {
    let base = registration();
    for (field, value) in [
        ("id", json!("5D80A6AA-0D97-5FBC-B906-18EB04917759")),
        ("id", json!("not-a-uuid")),
        ("slug", json!("Deliver")),
        ("slug", json!("a".repeat(65))),
        ("slug", json!("../deliver")),
        ("repository_slug", json!("https://token@host/repo")),
        ("repository_slug", json!("a/b")),
        ("name", json!(" \t")),
        ("name", json!("x\u{0085}")),
        ("name", json!("é".repeat(129))),
        ("tenant_id", json!("local")),
        ("runtime", json!("remote")),
        ("isolation", json!("container")),
        ("concurrency", json!(0)),
        ("concurrency", json!(65)),
        ("concurrency", json!(1.0)),
        ("concurrency", json!("1")),
        ("unexpected", json!(true)),
    ] {
        let mut op = base.clone();
        op.payload["projects"][0][field] = value;
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_err(),
            "{field}"
        );
    }
    for field in base.payload["projects"][0].as_object().unwrap().keys() {
        let mut op = base.clone();
        op.payload["projects"][0]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_err(),
            "missing {field}"
        );
    }
    for (field, value) in [
        ("schema_version", json!(1.0)),
        ("schema_version", json!(2)),
        ("scope", json!("local")),
        ("extra", json!(0)),
        ("projects", json!([])),
        (
            "projects",
            json!(vec![base.payload["projects"][0].clone(); 101]),
        ),
    ] {
        let mut op = base.clone();
        op.payload[field] = value;
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_err(),
            "{field}"
        );
    }
    for field in ["id", "slug", "repository_slug"] {
        let mut second = base.payload["projects"][0].clone();
        second["id"] = json!("11111111-1111-4111-8111-111111111111");
        second["slug"] = json!("other");
        second["repository_slug"] = json!("other");
        second[field] = base.payload["projects"][0][field].clone();
        let mut op = base.clone();
        op.payload["projects"].as_array_mut().unwrap().push(second);
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_err(),
            "duplicate {field}"
        );
    }
    for (field, value) in [
        ("name", json!("é".repeat(128))),
        ("concurrency", json!(64)),
        ("isolation", json!("vm")),
    ] {
        let mut op = base.clone();
        op.payload["projects"][0][field] = value;
        assert!(
            serde_json::from_value::<Operation>(serde_json::to_value(op).unwrap()).is_ok(),
            "valid {field}"
        );
    }
}
#[test]
fn registration_duplicate_and_unknown_success_fields_are_rejected_direct_and_recovered() {
    for recovered in [false, true] {
        for field in [
            "schema_version",
            "scope",
            "projects",
            "repository",
            "runtime",
        ] {
            let valid = registration_receipt(&registration()).to_string();
            let key = format!("\"{field}\":");
            let duplicate = valid.replacen(&key, &format!("\"{field}\":null,{key}"), 1);
            let mut replies = vec![(200, registration_caps(), false), (404, json!({}), false)];
            if recovered {
                replies.push((500, json!({}), false));
            }
            replies.push((200, json!(duplicate), false));
            let mut mock = Mock::new(replies);
            mock.manifest.operations = vec![registration()];
            assert!(
                Client::new(&mock.manifest)
                    .unwrap()
                    .apply(&mock.manifest)
                    .is_err()
            );
        }
    }
}
#[test]
fn registration_uncertainty_and_terminal_states_block_dependent_writes() {
    for state in ["running", "failed", "superseded", "absent", "succeeded"] {
        let mut result = registration_receipt(&registration());
        result["state"] = json!(state);
        let status = if state == "absent" { 404 } else { 200 };
        if state == "succeeded" {
            result["result"]["scope"] = json!("local");
        }
        let mut mock = Mock::new(vec![
            (200, registration_caps(), false),
            (404, json!({}), false),
            (500, json!({"error":"sensitive /path token"}), false),
            (status, result, false),
        ]);
        mock.manifest.operations = vec![
            registration(),
            Operation {
                key: "next".into(),
                ..registration()
            },
        ];
        let error = Client::new(&mock.manifest)
            .unwrap()
            .apply(&mock.manifest)
            .err()
            .unwrap()
            .to_string();
        assert!(!error.contains("sensitive"));
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests.iter().filter(|r| r.starts_with("PUT")).count(), 1);
        assert_eq!(requests[1].lines().next(), requests[3].lines().next());
    }
}
#[test]
fn registration_known_repository_identity_cannot_change_but_first_uuid_is_server_owned() {
    let mut first = registration_receipt(&registration());
    first["result"]["projects"][0]["repository"]["id"] =
        json!("22222222-2222-4222-8222-222222222222");
    let second = registration_receipt(&registration());
    let mut mock = Mock::new(vec![
        (200, registration_caps(), false),
        (200, first, false),
        (200, registration_caps(), false),
        (200, second, false),
    ]);
    mock.manifest.operations = vec![registration()];
    let client = Client::new(&mock.manifest).unwrap();
    assert!(client.status(&mock.manifest).is_ok());
    assert!(client.status(&mock.manifest).is_err());
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.starts_with("GET"))
    );
}
#[test]
fn registration_repository_uniqueness_order_and_reconciled_disposition() {
    let mut op = registration();
    let mut second = op.payload["projects"][0].clone();
    second["id"] = json!("11111111-1111-4111-8111-111111111111");
    second["slug"] = json!("other");
    second["repository_slug"] = json!("other");
    op.payload["projects"]
        .as_array_mut()
        .unwrap()
        .push(second.clone());
    for mode in ["valid", "duplicate-repository", "reverse"] {
        let mut receipt = registration_receipt(&op);
        second.as_object_mut().unwrap().remove("repository_slug");
        second["repository"] = json!({"slug":"other","id":if mode=="duplicate-repository" {"12345678-1234-4234-8234-123456789abc"} else {"33333333-3333-4333-8333-333333333333"}});
        second["disposition"] = json!("reconciled");
        receipt["result"]["projects"]
            .as_array_mut()
            .unwrap()
            .push(second.clone());
        if mode == "reverse" {
            receipt["result"]["projects"]
                .as_array_mut()
                .unwrap()
                .reverse();
        }
        let mut mock = Mock::new(vec![
            (200, registration_caps(), false),
            (200, receipt, false),
        ]);
        mock.manifest.operations = vec![op.clone()];
        assert_eq!(
            Client::new(&mock.manifest)
                .unwrap()
                .status(&mock.manifest)
                .is_ok(),
            mode == "valid"
        );
    }
}
#[test]
fn other_kind_duplicate_payload_behavior_and_hash_stay_compatible() {
    let op:Operation=serde_json::from_str(r#"{"key":"pool","kind":"account-pool","payload":{"secret":"old","secret":"private-payload"}}"#).unwrap();
    assert_eq!(op.payload, json!({"secret":"private-payload"}));
    assert_eq!(
        operation_id("test", &op).unwrap(),
        receipt("succeeded")["id"]
    );
}
