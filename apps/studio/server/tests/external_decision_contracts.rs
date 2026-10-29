// The full contract module is compiled; these tests exercise a subset of it.
#[allow(dead_code)]
#[path = "../src/integrations/external_decisions/contracts.rs"]
mod contracts;
use contracts::*;
use uuid::Uuid;
fn request() -> serde_json::Value {
    serde_json::json!({"operationId":"create-1","threadId":Uuid::nil(),"expectedVersion":1,"respondentId":Uuid::nil(),"action":"review","payload":{"artifactId":Uuid::nil(),"version":2,"decision":"approved","comment":"Fine"}})
}
#[test]
fn rejects_forged_fields() {
    for field in [
        "actorId",
        "orgId",
        "projectId",
        "human",
        "redirectUri",
        "originGrant",
    ] {
        let mut v = request();
        v[field] = serde_json::json!("x");
        assert!(serde_json::from_value::<ExternalDecisionRequest>(v).is_err());
    }
    let mut v = request();
    v["payload"]["actorId"] = serde_json::json!("x");
    assert!(serde_json::from_value::<ExternalDecisionRequest>(v).is_err());
    assert!(
        serde_json::from_value::<HumanResponse>(
            serde_json::json!({"operationId":"response","decision":"approve","payload":{}})
        )
        .is_err()
    );
}
#[test]
fn normalized_identity() {
    let a: ExternalDecisionRequest = serde_json::from_value(request()).unwrap();
    let mut v = request();
    v["expiresInSeconds"] = serde_json::json!(900);
    let b: ExternalDecisionRequest = serde_json::from_value(v).unwrap();
    assert_eq!(a.fingerprint(), b.fingerprint());
    let identity = SubmissionIdentity::new(Uuid::nil(), Uuid::nil(), Uuid::nil(), &a);
    assert_eq!(identity.creation_operation_id, "create-1");
    for field in [
        "operationId",
        "threadId",
        "respondentId",
        "expectedVersion",
        "expiresInSeconds",
        "payload",
    ] {
        let mut v = request();
        v[field] = match field {
            "operationId" => serde_json::json!("other"),
            "threadId" | "respondentId" => serde_json::json!(Uuid::new_v4()),
            "expectedVersion" => serde_json::json!(2),
            "expiresInSeconds" => serde_json::json!(60),
            _ => {
                serde_json::json!({"artifactId":Uuid::nil(),"version":3,"decision":"approved","comment":"Fine"})
            }
        };
        let b: ExternalDecisionRequest = serde_json::from_value(v).unwrap();
        assert_ne!(a.fingerprint(), b.fingerprint());
    }
}
#[test]
fn bounds_and_actions() {
    for expiry in [59, 3601] {
        let mut v = request();
        v["expiresInSeconds"] = serde_json::json!(expiry);
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(v)
                .unwrap()
                .validate()
                .is_err()
        );
    }
    for (action, payload) in [
        (
            "accept",
            serde_json::json!({"commit":"a".repeat(40),"validationId":"v","previewId":"p","artifactDigest":"sha256:abc"}),
        ),
        (
            "release",
            serde_json::json!({"acceptanceOperationId":"accepted"}),
        ),
    ] {
        let mut v = request();
        v["action"] = serde_json::json!(action);
        v["payload"] = payload;
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(v)
                .unwrap()
                .validate()
                .is_ok()
        );
    }
    let mut v = request();
    v["action"] = serde_json::json!("promote");
    assert!(serde_json::from_value::<ExternalDecisionRequest>(v).is_err());
}
#[test]
fn cas() {
    assert!(ChallengeState::Pending.can_transition_to(ChallengeState::Approved));
    assert!(ChallengeState::Pending.can_transition_to(ChallengeState::Declined));
    assert!(ChallengeState::Approved.can_transition_to(ChallengeState::Admitted));
    assert!(ChallengeState::Admitted.can_transition_to(ChallengeState::Completed));
    for s in [
        ChallengeState::Completed,
        ChallengeState::Declined,
        ChallengeState::Expired,
    ] {
        assert!(!s.can_transition_to(ChallengeState::Pending));
        assert!(!s.can_transition_to(ChallengeState::Admitted));
    }
    assert!(!ChallengeState::Pending.can_transition_to(ChallengeState::Completed));
}

#[test]
fn rejects_invalid_typed_payloads_and_identity() {
    for field in ["operationId", "expectedVersion"] {
        let mut value = request();
        value[field] = if field == "operationId" {
            serde_json::json!(" ")
        } else {
            serde_json::json!(-1)
        };
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    for payload in [
        serde_json::json!({"artifactId":Uuid::nil(),"version":-1,"decision":"approved","comment":"Fine"}),
        serde_json::json!({"artifactId":Uuid::nil(),"version":2,"decision":"approved","comment":"\u{0000}"}),
        serde_json::json!({"artifactId":Uuid::nil(),"version":2,"decision":"approved","comment":"x".repeat(16_385)}),
    ] {
        let mut value = request();
        value["payload"] = payload;
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    let mut value = request();
    value["action"] = serde_json::json!("accept");
    value["payload"] = serde_json::json!({"commit":"invalid","validationId":"v","previewId":"p","artifactDigest":"digest"});
    assert!(
        serde_json::from_value::<ExternalDecisionRequest>(value.clone())
            .unwrap()
            .validate()
            .is_err()
    );
    value["action"] = serde_json::json!("release");
    value["payload"] = serde_json::json!({"acceptanceOperationId":""});
    assert!(
        serde_json::from_value::<ExternalDecisionRequest>(value.clone())
            .unwrap()
            .validate()
            .is_err()
    );
}
#[test]
fn wire_roundtrip_and_server_witness_are_separate() {
    let req: ExternalDecisionRequest = serde_json::from_value(request()).unwrap();
    let hash = req.fingerprint();
    let serialized = serde_json::to_value(&req).unwrap();
    assert_eq!(serialized["action"], "review");
    assert!(serialized.get("proposal").is_none());
    assert_eq!(
        serde_json::from_value::<ExternalDecisionRequest>(serialized).unwrap(),
        req
    );
    let witness = AdmissionWitness {
        origin_grant: Uuid::new_v4(),
        auth_revision: 1,
        source_versions: vec![SourceVersion {
            resource_id: Uuid::nil(),
            version: 2,
        }],
        canonical_evidence: serde_json::json!({"artifactId":Uuid::nil(),"version":2}),
        expires_at: chrono::Utc::now(),
    };
    assert_eq!(
        serde_json::from_value::<AdmissionWitness>(serde_json::to_value(&witness).unwrap())
            .unwrap(),
        witness
    );
    assert_eq!(req.fingerprint(), hash);
    let response: HumanResponse =
        serde_json::from_value(serde_json::json!({"operationId":"respond","decision":"decline"}))
            .unwrap();
    assert_eq!(response.decision, HumanDecision::Decline);
}

#[test]
fn canonical_operation_ids_and_review_comments() {
    for id in ["", "with space", "slash/id", "é", &"x".repeat(129)] {
        let mut value = request();
        value["operationId"] = serde_json::json!(id);
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
        let response: HumanResponse =
            serde_json::from_value(serde_json::json!({"operationId":id,"decision":"approve"}))
                .unwrap();
        assert!(response.validate().is_err());
        value["operationId"] = serde_json::json!("valid:_.-1");
        value["action"] = serde_json::json!("release");
        value["payload"] = serde_json::json!({"acceptanceOperationId":id});
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    let response: HumanResponse = serde_json::from_value(
        serde_json::json!({"operationId":"valid:_.-1","decision":"approve"}),
    )
    .unwrap();
    assert!(response.validate().is_ok());
    for comment in [" ".to_string(), "é".repeat(2001)] {
        let mut value = request();
        value["payload"]["decision"] = serde_json::json!("changes_requested");
        value["payload"]["comment"] = serde_json::json!(comment);
        assert!(
            serde_json::from_value::<ExternalDecisionRequest>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
    }
    let original: ExternalDecisionRequest = serde_json::from_value(request()).unwrap();
    let mut changed = request();
    changed["action"] = serde_json::json!("release");
    changed["payload"] = serde_json::json!({"acceptanceOperationId":"accepted-1"});
    assert_ne!(
        original.fingerprint(),
        serde_json::from_value::<ExternalDecisionRequest>(changed)
            .unwrap()
            .fingerprint()
    );
    assert!(
        serde_json::from_value::<HumanResponse>(
            serde_json::json!({"operationId":"valid","decision":"approved"})
        )
        .is_err()
    );
}

/// Statement outcome against the isolated schema; `rows` is the last statement's count.
struct Outcome {
    ok: bool,
    rows: u64,
    error: String,
}

async fn sql(pool: &sqlx::PgPool, statement: &str) -> Outcome {
    match sqlx::raw_sql(statement).execute(pool).await {
        Ok(done) => Outcome {
            ok: true,
            rows: done.rows_affected(),
            error: String::new(),
        },
        Err(error) => Outcome {
            ok: false,
            rows: 0,
            error: error.to_string(),
        },
    }
}

/// Challenge immutability and lifecycle constraints against the real migrated schema.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_challenge_lifecycle() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("challenge_lifecycle", 4).await?;
    let pool = scratch.pool();
    let outcome = challenge_lifecycle(&pool).await;
    scratch.drop().await?;
    outcome
}

async fn accepts(pool: &sqlx::PgPool, statement: &str) -> bool {
    sql(pool, statement).await.ok
}

async fn rejects(pool: &sqlx::PgPool, statement: &str) -> bool {
    !sql(pool, statement).await.ok
}

async fn challenge_lifecycle(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    let id = "00000000-0000-0000-0000-000000000001";
    let fixture = format!(
        "INSERT INTO organizations(id,name,slug) VALUES('{id}','Challenge','challenge');\
         INSERT INTO users(id,name) VALUES('{id}','Respondent');\
         INSERT INTO projects(id,org_id,name,slug) VALUES('{id}','{id}','Challenge','challenge');\
         INSERT INTO resources(id,org_id,project_id,kind,creator_id) VALUES('{id}','{id}','{id}','thread','{id}');\
         INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) \
         VALUES('{id}','{id}','{id}','{id}','fixture','Challenge','challenge-token',now()+interval '1 hour');"
    );
    let setup = sql(pool, &fixture).await;
    assert!(setup.ok, "{}", setup.error);
    let insert = "INSERT INTO external_decision_challenges(id,org_id,project_id,requester_actor_id,creation_operation_id,thread_id,expected_version,respondent_id,action,payload,request_hash,normalized_request,origin_grant_id,auth_revision,source_versions,canonical_evidence,expires_in_seconds) VALUES('00000000-0000-0000-0000-000000000002','00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000001','create-1','00000000-0000-0000-0000-000000000001',1,'00000000-0000-0000-0000-000000000001','review','{}',repeat('a',64),'{}','00000000-0000-0000-0000-000000000001',1,'[]','{}',900)";
    let update = |set: &str| format!("UPDATE external_decision_challenges SET {set}");
    let other = |sql: &str| {
        sql.replace("'create-1'", "'other'")
            .replace("000000000002", "000000000003")
    };
    let approve = "state='approved',response_operation_id='response',human_decision='approve',responded_by=respondent_id,responded_at=clock_timestamp()";
    let created = sql(pool, insert).await;
    assert!(created.ok, "{}", created.error);

    // A pending challenge cannot be completed, answered or owned out of order.
    for mutation in [
        "state='completed',human_decision='approve',response_operation_id='response',responded_by=respondent_id,responded_at=clock_timestamp(),owning_operation_id='owner',owning_receipt='{}'",
        "response_operation_id='response',human_decision='approve',responded_by=respondent_id,responded_at=clock_timestamp()",
        "owning_operation_id='owner'",
        "owning_receipt='{}'",
    ] {
        assert!(
            rejects(pool, &update(mutation)).await,
            "accepted {mutation}"
        );
    }
    // Creation cannot forge terminal state, receipts, durations, ids or responses.
    let forged = [
        other(insert)
            .replace("expires_in_seconds)", "expires_in_seconds,state)")
            .replace(",900)", ",900,'expired')"),
        other(insert)
            .replace("expires_in_seconds)", "expires_in_seconds,owning_receipt)")
            .replace(",900)", ",900,'{}')"),
        other(insert).replace(",900)", ",59)"),
        other(insert).replace(",900)", ",3601)"),
        insert
            .replace("'create-1'", "'forged space'")
            .replace("000000000002", "000000000003"),
        other(insert)
            .replace(
                "expires_in_seconds)",
                "expires_in_seconds,response_operation_id,human_decision,responded_by,responded_at)",
            )
            .replace(
                ",900)",
                ",900,'forged','approve','00000000-0000-0000-0000-000000000001',clock_timestamp())",
            ),
    ];
    for statement in &forged {
        assert!(rejects(pool, statement).await, "accepted {statement}");
    }

    // Approved -> admitted -> rejected keeps the owner and refuses receipts.
    assert!(accepts(pool, &update(approve)).await);
    assert!(rejects(pool, &update("owning_receipt='{}'")).await);
    assert!(
        accepts(
            pool,
            &update("state='admitted',owning_operation_id='owner'")
        )
        .await
    );
    assert!(accepts(pool, &update("state='rejected'")).await);
    assert!(rejects(pool, &update("owning_receipt='{}'")).await);
    assert!(rejects(pool, &update("owning_operation_id=NULL")).await);

    // Terminal states are final.
    for terminal in ["declined", "expired", "rejected"] {
        assert!(accepts(pool, "DELETE FROM external_decision_challenges").await);
        assert!(accepts(pool, insert).await);
        let response = if terminal == "declined" {
            ",response_operation_id='decline',human_decision='decline',responded_by=respondent_id,responded_at=clock_timestamp()"
        } else {
            ""
        };
        assert!(accepts(pool, &update(&format!("state='{terminal}'{response}"))).await);
        for mutation in [
            "owning_operation_id='owner'",
            "owning_receipt='{}'",
            "response_operation_id='forged',human_decision='approve',responded_by=respondent_id,responded_at=clock_timestamp()",
        ] {
            assert!(
                rejects(pool, &update(mutation)).await,
                "{terminal} accepted {mutation}"
            );
        }
    }

    // One live challenge per creation operation; a completed challenge is immutable.
    assert!(accepts(pool, "DELETE FROM external_decision_challenges").await);
    assert!(accepts(pool, insert).await);
    assert!(rejects(pool, &insert.replace("000000000002", "000000000003")).await);
    assert!(accepts(pool, &update(approve)).await);
    assert!(
        accepts(
            pool,
            &update("state='admitted',owning_operation_id='owner'")
        )
        .await
    );
    assert!(accepts(pool, &update("state='completed',owning_receipt='{}'")).await);
    for mutation in [
        "owning_receipt='{\"changed\":true}'",
        "owning_operation_id='other'",
        "response_operation_id='other'",
        "state='pending'",
        "auth_revision=2",
        "origin_grant_id='00000000-0000-0000-0000-000000000002'",
    ] {
        assert!(
            rejects(pool, &update(mutation)).await,
            "completed accepted {mutation}"
        );
    }

    // Expiry is anchored to the insert's clock, not the transaction start.
    for duration in [60, 3600] {
        assert!(accepts(pool, "DELETE FROM external_decision_challenges").await);
        let delayed = format!(
            "BEGIN; SELECT pg_sleep(0.1); {}; DO $$ BEGIN IF EXISTS(SELECT FROM external_decision_challenges WHERE expires_at-created_at <> interval '1 second'*expires_in_seconds OR created_at < clock_timestamp()-interval '80 milliseconds') THEN RAISE EXCEPTION 'timestamp anchor drift'; END IF; END $$; COMMIT;",
            insert.replace(",900)", &format!(",{duration})"))
        );
        let output = sql(pool, &delayed).await;
        assert!(output.ok, "{}", output.error);
    }

    // A pending challenge has exactly one winner when two responses race.
    assert!(accepts(pool, "DELETE FROM external_decision_challenges").await);
    assert!(accepts(pool, insert).await);
    let racing = pool.clone();
    let first = tokio::spawn(async move {
        sql(&racing, "BEGIN; UPDATE external_decision_challenges SET state='approved',response_operation_id='response',human_decision='approve',responded_by=respondent_id,responded_at=clock_timestamp() WHERE state='pending';SELECT pg_sleep(0.3);COMMIT;").await
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let second = sql(
        pool,
        "UPDATE external_decision_challenges SET state='declined',response_operation_id='other',human_decision='decline',responded_by=respondent_id,responded_at=clock_timestamp() WHERE state='pending'",
    )
    .await;
    let first = first.await?;
    assert!(first.ok, "{}", first.error);
    assert!(second.ok, "{}", second.error);
    assert_eq!(second.rows, 0, "the losing response must update nothing");
    Ok(())
}
