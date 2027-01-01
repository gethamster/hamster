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

/// Recovery withdraws each envelope of `before` stamped with an older policy revision: it
/// becomes `suppressed` with `deliveryConfirmed` false and its lease ends. The reason joins any
/// earlier receipt. Attempts and every other field stay as they were.
async fn withdrawn(state: &AppState, ids: &[Uuid], before: &Value) -> anyhow::Result<Value> {
    let after = snapshot(state, ids).await?;
    let mut expected = before.clone();
    for (row, now) in expected
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(after.as_array().unwrap())
    {
        let mut receipt = if row["receipt"].is_null() {
            json!({})
        } else {
            row["receipt"].clone()
        };
        receipt["suppressedReason"] = json!("policy-revision-changed");
        receipt["deliveryConfirmed"] = json!(false);
        row["receipt"] = receipt;
        row["state"] = json!("suppressed");
        for field in ["lease_id", "lease_owner", "lease_until"] {
            row[field] = Value::Null;
        }
        row["updated_at"] = now["updated_at"].clone();
    }
    assert_eq!(after, expected);
    Ok(after)
}

/// Enqueues one full recovery batch of envelopes for a conversation.
async fn fill(
    state: &AppState,
    scope: &Value,
    resource: Uuid,
    connection: Uuid,
    thread: &Value,
    recipient: &str,
    tag: &str,
) -> anyhow::Result<Vec<Uuid>> {
    let mut ids = Vec::new();
    for n in 0..20 {
        let operation = format!("{tag}-{n}");
        let receipt = enqueue_to(
            state, scope, resource, connection, thread, &operation, recipient,
        )
        .await?;
        ids.push(c::id(&receipt, "id")?);
    }
    Ok(ids)
}

/// Recovery leases only `live` although the refused envelopes, older in cursor order, hold
/// the current policy revision; they keep their state and attempts. `live` then completes
/// without a provider effect.
async fn recovers_only(
    state: &AppState,
    connection: Uuid,
    scope: &Value,
    live: &Value,
    refused: &[Uuid],
    why: &str,
) -> anyhow::Result<()> {
    let revision = super::super::session_context(state, scope)
        .await?
        .policy_revision;
    let before = snapshot(state, refused).await?;
    for row in before.as_array().unwrap() {
        assert_eq!(row["context"]["policyRevision"], json!(revision), "{why}");
        assert_eq!(row["state"], "queued");
        assert_eq!(row["attempts"], 0);
    }
    let recovered = ok(
        state,
        "channel.deliveries",
        json!({"connectionId":connection,"limit":20}),
    )
    .await?;
    assert_eq!(
        recovered["deliveries"].as_array().unwrap().len(),
        1,
        "{why}"
    );
    assert_eq!(recovered["deliveries"][0]["id"], live["id"]);
    ok(state, "event.complete", json!({"scope":scope,"id":live["id"],"leaseId":recovered["deliveries"][0]["leaseId"],"state":"complete","receipt":{"fixture":"no-provider-effect"}})).await?;
    assert_eq!(snapshot(state, refused).await?, before);
    Ok(())
}

/// Confirms and admits one email from `member`, mapped to `actor`, through the connection's
/// current configuration, and binds the new conversation to `session`. Returns its scope,
/// thread key and binding. Creating the conversation bumps the policy revision.
async fn admit_confirmed(
    state: &AppState,
    owner: Uuid,
    actor: Uuid,
    org: Uuid,
    connection: Uuid,
    member: &str,
    session: &str,
) -> anyhow::Result<(Value, Value, Uuid)> {
    let config = channels::configured(connection)?;
    let context =
        super::super::super::browser_context(state, owner, org, Some(config.resource_id)).await?;
    let binding = channels::execute(state,&context,"channelbinding.create",json!({"connectionId":connection,"provider":"email","providerWorkspace":config.provider_workspace,"externalMemberId":member,"actorId":actor,"resourceId":config.resource_id})).await?;
    let after = ok(
        state,
        "channel.cursor",
        json!({"connectionId":connection,"provider":"email"}),
    )
    .await?["afterUid"]
        .as_i64()
        .unwrap();
    let text = format!("Recovery witness for {session}.");
    let message = format!("<{session}@example.com>");
    let raw = json!({"connectionId":connection,"provider":"email","providerWorkspace":config.provider_workspace,"externalMemberId":member,"threadKey":message,"providerMessageId":format!("42:{}",after+1),"bodyDigest":hex::encode(sha2::Sha256::digest(text.as_bytes())),"text":text,"authenticationEvidence":{"trustedMta":"mx.example.com","dmarcAlignedPass":true,"messageId":message,"uidValidity":42,"uid":after+1}});
    let staged = ok(state, "channel.email.stage", json!({"connectionId":connection,"providerWorkspace":config.provider_workspace,"threadKey":message,"afterUid":after,"input":raw,"subject":"Recovery witness","replyTo":message})).await?;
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
    let mut input = envelope["input"].clone();
    input["confirmationId"] = json!(confirmation);
    let admitted = ok(state, "channel.admit", input.clone()).await?;
    assert_eq!(admitted["accepted"], true);
    let conversation = c::id(&admitted, "conversationId")?;
    ok(state, "channel.bind", json!({"id":admitted["eventId"],"leaseId":admitted["leaseId"],"conversationId":conversation,"connectionId":connection,"threadKey":input["threadKey"],"sessionId":session})).await?;
    let scope = json!({"organizationId":org,"conversationId":conversation,"actorId":actor,"sessionId":session});
    Ok((scope, input["threadKey"].clone(), c::id(&binding, "id")?))
}

fn configure(connections: &str) {
    // The owning broker smoke runs alone; email_smoke restores the original configuration.
    unsafe {
        std::env::set_var("STUDIO_CHANNEL_CONNECTIONS_JSON", connections);
    }
}

/// Repointing the connection to another resource or mailbox refuses envelopes of its former
/// configuration without a policy change. `change` edits this connection's configured entry;
/// `former` is a live conversation's scope, resource and thread key under the original one.
async fn repointed(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    connection: Uuid,
    former: (&Value, Uuid, &Value),
    tag: &str,
    change: impl FnOnce(&mut Value),
) -> anyhow::Result<()> {
    let (scope, resource, thread) = former;
    let original = studio_core::env::var("STUDIO_CHANNEL_CONNECTIONS_JSON")?;
    let mut entries: Vec<Value> = serde_json::from_str(&original)?;
    change(
        entries
            .iter_mut()
            .find(|entry| entry["connectionId"] == json!(connection))
            .unwrap(),
    );
    let repointed = serde_json::to_string(&entries)?;
    configure(&repointed);
    // Admission bumps the policy revision, so it precedes the refused envelopes.
    let member = format!("{tag}@example.com");
    let (witness, witness_thread, _) =
        admit_confirmed(state, actor, actor, org, connection, &member, tag).await?;
    let target = channels::configured(connection)?.resource_id;
    configure(&original);
    let refused = fill(
        state,
        scope,
        resource,
        connection,
        thread,
        "owner@example.com",
        tag,
    )
    .await?;
    configure(&repointed);
    let live = enqueue_to(
        state,
        &witness,
        target,
        connection,
        &witness_thread,
        &format!("{tag}-live"),
        &member,
    )
    .await?;
    recovers_only(
        state,
        connection,
        &witness,
        &live,
        &refused,
        "envelopes of a repointed connection must not occupy the recovery batch",
    )
    .await?;
    configure(&original);
    Ok(())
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
    // An earlier send may have reached SMTP: its outcome is unknown and its receipt says so.
    let possible = ok(
        state,
        "event.lease",
        json!({"scope":scope,"id":stale[0],"leaseSeconds":120}),
    )
    .await?;
    ok(state, "event.complete", json!({"scope":scope,"id":stale[0],"leaseId":possible["leaseId"],"state":"unknown","receipt":{"reason":"smtp-outcome-unproven"}})).await?;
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
    let withdrawn_rows = withdrawn(state, &stale, &before).await?;
    assert_eq!(
        ok(state, "channel.deliveries", batch.clone()).await?["deliveries"],
        json!([])
    );
    assert_eq!(
        snapshot(state, &stale).await?,
        withdrawn_rows,
        "a second recovery pass changes nothing more"
    );

    let fresh = fill(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "owner@example.com",
        "recovery-stale-batch",
    )
    .await?;
    let before = snapshot(state, &fresh).await?;
    // One envelope is mid-send: its lease is live when recovery runs.
    let held = ok(
        state,
        "event.lease",
        json!({"scope":scope,"id":fresh[0],"leaseSeconds":120}),
    )
    .await?;
    assert!(held["leaseId"].is_string());
    let leased = snapshot(state, &fresh[..1]).await?;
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
    assert_eq!(
        snapshot(state, &fresh[..1]).await?,
        leased,
        "recovery never withdraws an envelope under a live lease"
    );
    withdrawn(state, &fresh[1..], &json!(before.as_array().unwrap()[1..])).await?;
    assert_eq!(snapshot(state, &stale).await?, withdrawn_rows);
    // Stands in for the held lease running out; nothing records it.
    sqlx::query("UPDATE intelligence_events SET lease_until=now()-interval '1 second' WHERE id=$1")
        .bind(fresh[0])
        .execute(&state.pool)
        .await?;
    let expired = snapshot(state, &fresh[..1]).await?;
    assert_eq!(
        ok(state, "channel.deliveries", batch.clone()).await?["deliveries"],
        json!([]),
        "a live lease cannot admit a second send"
    );
    withdrawn(state, &fresh[..1], &expired).await?;
    stale.extend(fresh);
    let before = snapshot(state, &stale).await?;

    // A revoked binding refuses current-revision envelopes without bumping the policy revision.
    let (refused_scope, refused_thread, binding) = admit_confirmed(
        state,
        actor,
        actor,
        org,
        connection,
        "second@example.com",
        "email-revoked-binding-session",
    )
    .await?;
    let refused = fill(
        state,
        &refused_scope,
        resource,
        connection,
        &refused_thread,
        "second@example.com",
        "recovery-revoked-binding",
    )
    .await?;
    let revision = super::super::session_context(state, &scope)
        .await?
        .policy_revision;
    let context = super::super::super::browser_context(state, actor, org, Some(resource)).await?;
    channels::execute(
        state,
        &context,
        "channelbinding.revoke",
        json!({"id":binding}),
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
    let live = enqueue(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "recovery-live-binding",
    )
    .await?;
    recovers_only(
        state,
        connection,
        &scope,
        &live,
        &refused,
        "20 current-revision envelopes on a revoked binding must not occupy the recovery batch",
    )
    .await?;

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
    // The fixture owner is the only actor, and an admin cannot suspend themselves, so this is
    // the same write change_membership performs for another admin.
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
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
        json!({"userId":actor,"active":false}),
    )
    .await?;
    tx.commit().await?;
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
    // Deactivation bumps the policy revision, so the envelope can never send again.
    withdrawn(state, &revoked_ids, &before_revoke).await?;
    assert_eq!(snapshot(state, &stale).await?, before);
    // Restore the shared fixture owner the same way.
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

    // An ended session generation refuses its envelopes without a policy change.
    let ended = fill(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "owner@example.com",
        "recovery-ended-session",
    )
    .await?;
    crate::integrations::conversations::transcripts::end(
        &state.pool,
        conversation,
        "email-recovery-session",
        "recovery-smoke",
    )
    .await?;
    channels::bind_session(state, conversation, "email-recovery-session-2").await?;
    let scope = json!({"organizationId":org,"conversationId":conversation,"actorId":actor,"sessionId":"email-recovery-session-2"});
    let live = enqueue(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "recovery-new-session",
    )
    .await?;
    recovers_only(
        state,
        connection,
        &scope,
        &live,
        &ended,
        "envelopes of an ended session must not occupy the recovery batch",
    )
    .await?;

    let elsewhere = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'thread',$3)",
    )
    .bind(elsewhere)
    .bind(org)
    .bind(actor)
    .execute(&state.pool)
    .await?;
    repointed(
        state,
        actor,
        org,
        connection,
        (&scope, resource, &input["threadKey"]),
        "recovery-repointed-resource",
        |entry| entry["resourceId"] = json!(elsewhere),
    )
    .await?;
    repointed(
        state,
        actor,
        org,
        connection,
        (&scope, resource, &input["threadKey"]),
        "recovery-repointed-mailbox",
        |entry| entry["providerWorkspace"] = json!("second-inbox@example.com"),
    )
    .await?;

    // An invited member whose invitation lapses is no longer valid, without a policy change.
    let invitee = Uuid::new_v4();
    let subject = format!("recovery-invitee-{invitee}");
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,google_subject,name) VALUES($1,$2,'Recovery invitee')")
        .bind(invitee)
        .bind(&subject)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO browser_invitations(id,google_subject,org_id,expires_at) VALUES($1,$2,$3,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(&subject).bind(org)
        .execute(&mut *tx).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(invitee)
        .execute(&mut *tx)
        .await?;
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        invitee,
        org,
        "membership.invitation_accept",
        json!({}),
    )
    .await?;
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, org, invitee)
        .await?;
    tx.commit().await?;
    let (invited, invited_thread, _) = admit_confirmed(
        state,
        actor,
        invitee,
        org,
        connection,
        "invitee@example.com",
        "email-invitee-session",
    )
    .await?;
    let lapsed = fill(
        state,
        &invited,
        resource,
        connection,
        &invited_thread,
        "invitee@example.com",
        "recovery-lapsed-member",
    )
    .await?;
    // Stands in for the invitation's expiry passing; nothing records it.
    sqlx::query("UPDATE browser_invitations SET expires_at=now()-interval '1 second' WHERE google_subject=$1 AND org_id=$2")
        .bind(&subject).bind(org)
        .execute(&state.pool).await?;
    assert!(matches!(
        super::super::session_context(state, &invited).await,
        Err(AppError::Forbidden)
    ));
    // The owner's thread predates the invitee, so its audience matches the current one again.
    let live = enqueue(
        state,
        &scope,
        resource,
        connection,
        &input["threadKey"],
        "recovery-member-live",
    )
    .await?;
    recovers_only(
        state,
        connection,
        &scope,
        &live,
        &lapsed,
        "envelopes of a lapsed member must not occupy the recovery batch",
    )
    .await?;
    Ok(())
}
