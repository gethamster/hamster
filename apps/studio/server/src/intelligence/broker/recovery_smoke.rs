use super::*;

async fn admin(state: &AppState, actor: Uuid, path: &str, body: Value) -> anyhow::Result<()> {
    post(state, crate::authz::router(), actor, path, body).await
}

async fn post(
    state: &AppState,
    router: axum::Router<AppState>,
    actor: Uuid,
    path: &str,
    body: Value,
) -> anyhow::Result<()> {
    let mut state = state.clone();
    let mut config = (*state.config).clone();
    config.smoke_token = Some("fixture".into());
    state.config = Arc::new(config);
    let token = format!("{}fixturemail", Uuid::new_v4().simple());
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'fixture','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(actor)
        .bind(hex::encode(sha2::Sha256::digest(token.as_bytes())))
        .execute(&state.pool).await?;
    let cookie = format!(
        "studio-session-{}={token}",
        &hex::encode(sha2::Sha256::digest(state.config.public_origin.as_bytes()))[..12]
    );
    let response = router
        .with_state(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .header("origin", "http://localhost")
                .header("cookie", cookie)
                .header("x-studio-csrf", "fixture")
                .body(Body::from(body.to_string()))?,
        )
        .await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "{path}: {status} {}",
        String::from_utf8_lossy(&bytes)
    );
    Ok(())
}

async fn enqueue(
    state: &AppState,
    scope: &Value,
    resource: Uuid,
    connection: Uuid,
    thread: &Value,
    operation: &str,
) -> anyhow::Result<Value> {
    enqueue_to(
        state,
        scope,
        resource,
        connection,
        thread,
        operation,
        "owner@example.com",
    )
    .await
}

async fn enqueue_to(
    state: &AppState,
    scope: &Value,
    resource: Uuid,
    connection: Uuid,
    thread: &Value,
    operation: &str,
    recipient: &str,
) -> anyhow::Result<Value> {
    let payload = json!({"provider":"email","recipient":recipient,"subject":"Recovery regression","text":"Retained reply","messageDomain":"studio.invalid"});
    ok(
        state,
        "event.enqueue",
        json!({
            "scope":scope,"resourceId":resource,"producer":"system-agent:human-channel",
            "operationId":operation,"direction":"outbox","kind":"channel.message",
            "connectionId":connection,"threadKey":thread,
            "bodyDigest":hex::encode(sha2::Sha256::digest(payload.to_string().as_bytes())),
            "payload":payload
        }),
    )
    .await
}

async fn snapshot(state: &AppState, ids: &[Uuid]) -> anyhow::Result<Value> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_agg(to_jsonb(e) ORDER BY cursor) FROM intelligence_events e WHERE id=ANY($1)",
    )
    .bind(ids)
    .fetch_one(&state.pool)
    .await?)
}

pub(super) async fn exercise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    resource: Uuid,
    connection: Uuid,
) -> anyhow::Result<()> {
    let ready = ok(state, "channel.email.ready", json!({"connectionId":connection,"providerWorkspace":"inbox@example.com","threadKey":"email-confirmations"})).await?;
    let input = ready["emails"][0]["input"].clone();
    let admitted = ok(state, "channel.admit", input.clone()).await?;
    assert_eq!(admitted["accepted"], true);
    let conversation = c::id(&admitted, "conversationId")?;
    let scope = json!({"organizationId":org,"conversationId":conversation,"actorId":actor,"sessionId":"email-recovery-session"});
    ok(state, "channel.bind", json!({"id":admitted["eventId"],"leaseId":admitted["leaseId"],"conversationId":conversation,"connectionId":connection,"threadKey":input["threadKey"],"sessionId":"email-recovery-session"})).await?;

    let mut stale = Vec::new();
    for n in 0..19 {
        stale.push(c::id(
            &enqueue(
                state,
                &scope,
                resource,
                connection,
                &input["threadKey"],
                &format!("recovery-stale-{n}"),
            )
            .await?,
            "id",
        )?);
    }
    let before = snapshot(state, &stale).await?;
    admin(
        state,
        actor,
        &format!("/api/v1/admin/organizations/{org}/groups"),
        json!({"name":"Unrelated recovery group 19"}),
    )
    .await?;
    super::super::session_context(state, &scope).await?;
    let current = enqueue(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "recovery-current-19",
    )
    .await?;
    let batch = json!({"connectionId":connection,"limit":20});
    let recovered = ok(state, "channel.deliveries", batch.clone()).await?;
    assert_eq!(
        recovered["deliveries"].as_array().unwrap().len(),
        1,
        "control: 19 stale + 1 current fits the limit on old and new code"
    );
    assert_eq!(recovered["deliveries"][0]["id"], current["id"]);
    ok(state, "event.complete", json!({"scope":scope,"id":current["id"],"leaseId":recovered["deliveries"][0]["leaseId"],"state":"complete","receipt":{"fixture":"no-provider-effect"}})).await?;
    assert_eq!(snapshot(state, &stale).await?, before);

    stale.push(c::id(
        &enqueue(
            state,
            &scope,
            resource,
            connection,
            &input["threadKey"],
            "recovery-stale-19",
        )
        .await?,
        "id",
    )?);
    let before = snapshot(state, &stale).await?;
    admin(
        state,
        actor,
        &format!("/api/v1/admin/organizations/{org}/groups"),
        json!({"name":"Unrelated recovery group 20"}),
    )
    .await?;
    let context = super::super::session_context(state, &scope).await?;
    for row in before.as_array().unwrap() {
        assert_ne!(row["context"]["policyRevision"], context.policy_revision);
        assert_eq!(row["state"], "queued");
        assert_eq!(row["attempts"], 0);
    }
    let current = enqueue(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "recovery-current-20",
    )
    .await?;
    let direct = enqueue(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "recovery-direct-current",
    )
    .await?;
    let lease = ok(
        state,
        "event.lease",
        json!({"scope":scope,"id":direct["id"],"leaseSeconds":120}),
    )
    .await?;
    assert!(lease["leaseId"].is_string());
    assert_eq!(lease["reconcileOnly"], false);
    let recovered = ok(state, "channel.deliveries", batch.clone()).await?;
    assert_eq!(
        recovered["deliveries"].as_array().unwrap().len(),
        1,
        "20 stale witnesses must not occupy the first recovery batch"
    );
    assert_eq!(recovered["deliveries"][0]["id"], current["id"]);
    assert!(recovered["deliveries"][0]["leaseId"].is_string());
    assert_eq!(recovered["deliveries"][0]["reconcileOnly"], false);
    assert_eq!(snapshot(state, &stale).await?, before);
    assert_eq!(
        ok(state, "channel.deliveries", batch.clone()).await?["deliveries"],
        json!([]),
        "a live lease cannot admit a second send"
    );

    // A revoked binding refuses current-revision envelopes without bumping the policy revision.
    let context = super::super::super::browser_context(state, actor, org, Some(resource)).await?;
    let binding = channels::execute(state,&context,"channelbinding.create",json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"second@example.com","actorId":actor,"resourceId":resource})).await?;
    let after = ok(
        state,
        "channel.cursor",
        json!({"connectionId":connection,"provider":"email"}),
    )
    .await?["afterUid"]
        .as_i64()
        .unwrap();
    let text = "Recovery revoked binding witness.";
    let message = "<recovery-revoked-binding@example.com>";
    let raw = json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"second@example.com","threadKey":message,"providerMessageId":format!("42:{}",after+1),"bodyDigest":hex::encode(sha2::Sha256::digest(text.as_bytes())),"text":text,"authenticationEvidence":{"trustedMta":"mx.example.com","dmarcAlignedPass":true,"messageId":message,"uidValidity":42,"uid":after+1}});
    let staged = ok(state, "channel.email.stage", json!({"connectionId":connection,"providerWorkspace":"inbox@example.com","threadKey":message,"afterUid":after,"input":raw,"subject":"Recovery revoked binding","replyTo":message})).await?;
    let confirmation = c::id(&staged, "confirmationId")?;
    let digest: String = sqlx::query_scalar("SELECT digest FROM email_confirmations WHERE id=$1")
        .bind(confirmation)
        .fetch_one(&state.pool)
        .await?;
    post(
        state,
        channels::email_confirmations::router(),
        actor,
        &format!("/api/v1/email-confirmations/{confirmation}"),
        json!({"digest":digest,"decision":"confirm"}),
    )
    .await?;
    let envelope: Value =
        sqlx::query_scalar("SELECT envelope FROM email_confirmations WHERE id=$1")
            .bind(confirmation)
            .fetch_one(&state.pool)
            .await?;
    let mut second = envelope["input"].clone();
    second["confirmationId"] = json!(confirmation);
    let admitted = ok(state, "channel.admit", second.clone()).await?;
    assert_eq!(admitted["accepted"], true);
    let refused_conversation = c::id(&admitted, "conversationId")?;
    ok(state, "channel.bind", json!({"id":admitted["eventId"],"leaseId":admitted["leaseId"],"conversationId":refused_conversation,"connectionId":connection,"threadKey":second["threadKey"],"sessionId":"email-revoked-binding-session"})).await?;
    let refused_scope = json!({"organizationId":org,"conversationId":refused_conversation,"actorId":actor,"sessionId":"email-revoked-binding-session"});
    let mut refused = Vec::new();
    for n in 0..20 {
        refused.push(c::id(
            &enqueue_to(
                state,
                &refused_scope,
                resource,
                connection,
                &second["threadKey"],
                &format!("recovery-revoked-binding-{n}"),
                "second@example.com",
            )
            .await?,
            "id",
        )?);
    }
    let revision = super::super::session_context(state, &scope)
        .await?
        .policy_revision;
    channels::execute(
        state,
        &context,
        "channelbinding.revoke",
        json!({"id":binding["id"]}),
    )
    .await?;
    assert_eq!(
        super::super::session_context(state, &scope)
            .await?
            .policy_revision,
        revision,
        "binding revocation does not bump the policy revision"
    );
    assert!(matches!(
        super::super::session_context(state, &refused_scope).await,
        Err(AppError::Forbidden)
    ));
    let before_refused = snapshot(state, &refused).await?;
    for row in before_refused.as_array().unwrap() {
        assert_eq!(row["context"]["policyRevision"], json!(revision));
    }
    let live = enqueue(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "recovery-live-binding",
    )
    .await?;
    let recovered = ok(state, "channel.deliveries", batch.clone()).await?;
    assert_eq!(
        recovered["deliveries"].as_array().unwrap().len(),
        1,
        "20 current-revision envelopes on a revoked binding must not occupy the recovery batch"
    );
    assert_eq!(recovered["deliveries"][0]["id"], live["id"]);
    ok(state, "event.complete", json!({"scope":scope,"id":live["id"],"leaseId":recovered["deliveries"][0]["leaseId"],"state":"complete","receipt":{"fixture":"no-provider-effect"}})).await?;
    let after_refused = snapshot(state, &refused).await?;
    for row in after_refused.as_array().unwrap() {
        assert_eq!(row["state"], "queued");
        assert_eq!(row["attempts"], 0);
    }
    assert_eq!(after_refused, before_refused);

    let revoked = enqueue(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "recovery-revoked",
    )
    .await?;
    let revoked_ids = [c::id(&revoked, "id")?];
    let before_revoke = snapshot(state, &revoked_ids).await?;
    admin(
        state,
        actor,
        &format!("/api/v1/admin/organizations/{org}/members/{actor}"),
        json!({"active":false}),
    )
    .await?;
    assert!(matches!(
        super::super::session_context(state, &scope).await,
        Err(AppError::Forbidden)
    ));
    assert_eq!(
        request(
            state,
            "event.lease",
            json!({"scope":scope,"id":revoked["id"],"leaseSeconds":120}),
            "event.lease",
            false
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ok(state, "channel.deliveries", batch).await?["deliveries"],
        json!([])
    );
    assert_eq!(snapshot(state, &revoked_ids).await?, before_revoke);
    assert_eq!(snapshot(state, &stale).await?, before);
    // Restore the shared fixture owner with the same write change_membership performs.
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE memberships SET active=true WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        org,
        "membership.status",
        json!({"userId":actor,"active":true}),
    )
    .await?;
    tx.commit().await?;
    super::super::session_context(state, &scope).await?;
    Ok(())
}
