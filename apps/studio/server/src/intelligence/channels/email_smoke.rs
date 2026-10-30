//! Rejected email advances durably without hiding pending native dispatch.
use super::*;

pub(super) async fn exercise(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    _resource: Uuid,
) -> anyhow::Result<()> {
    let resource = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'thread',$3)",
    )
    .bind(resource)
    .bind(org)
    .bind(actor)
    .execute(&state.pool)
    .await?;
    let connection = Uuid::new_v4();
    let original = studio_core::env::var("STUDIO_CHANNEL_CONNECTIONS_JSON")?;
    let mut configured: Vec<Value> = serde_json::from_str(&original)?;
    configured.push(json!({"connectionId":connection,"organizationId":org,"provider":"email","providerWorkspace":"inbox@example.com","resourceId":resource,"trustedMta":"mx.example.com"}));
    // The owning broker smoke runs alone; this fixture configuration is process-local.
    unsafe {
        std::env::set_var(
            "STUDIO_CHANNEL_CONNECTIONS_JSON",
            serde_json::to_string(&configured)?,
        );
    }
    let reject = |uid, after, reason| json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","threadKey":"email-rejection","uidValidity":42,"uid":uid,"afterUid":after,"reason":reason});
    for (uid, reason) in [
        (1, "message-too-large"),
        (2, "invalid-message"),
        (3, "sender-authentication"),
    ] {
        assert_eq!(
            ok(state, "channel.reject", reject(uid, uid - 1, reason)).await?["afterUid"],
            uid
        );
    }
    // An identical retry after a lost receipt is terminal and creates no duplicate.
    ok(
        state,
        "channel.reject",
        reject(3, 2, "sender-authentication"),
    )
    .await?;
    let count: i64=sqlx::query_scalar("SELECT count(*) FROM intelligence_events WHERE connection_id=$1 AND kind='channel.rejected'").bind(connection).fetch_one(&state.pool).await?;
    assert_eq!(count, 3);
    assert_eq!(
        ok(
            state,
            "channel.cursor",
            json!({"connectionId":connection,"provider":"email"})
        )
        .await?["afterUid"],
        3
    );
    assert_eq!(
        request(
            state,
            "channel.reject",
            reject(4, 3, "invalid-message"),
            "channel.cursor",
            false
        )
        .await?
        .0,
        StatusCode::UNAUTHORIZED
    );
    let mut wrong = reject(4, 3, "invalid-message");
    wrong["uidValidity"] = json!(99);
    assert_eq!(
        request(state, "channel.reject", wrong, "channel.reject", false)
            .await?
            .0,
        StatusCode::CONFLICT
    );

    let context = super::super::super::browser_context(state, actor, org, Some(resource)).await?;
    channels::execute(state,&context,"channelbinding.create",json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"owner@example.com","actorId":actor,"resourceId":resource})).await?;
    let text = "Valid mail after three rejected messages";
    let admission=ok(state,"channel.admit",json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"owner@example.com","threadKey":"<valid@example.com>","providerMessageId":"42:4","bodyDigest":hex::encode(sha2::Sha256::digest(text.as_bytes())),"text":text,"authenticationEvidence":{"trustedMta":"mx.example.com","dmarcAlignedPass":true,"messageId":"<valid@example.com>","uidValidity":42,"uid":4}})).await?;
    assert_eq!(admission["accepted"], true);
    assert_eq!(
        request(
            state,
            "channel.reject",
            reject(5, 3, "invalid-message"),
            "channel.reject",
            false
        )
        .await?
        .0,
        StatusCode::CONFLICT,
        "pending native dispatch must fence later rejections"
    );
    let receipt = json!({"sessionId":"email-security-smoke","uidValidity":42,"uid":4,"connectionId":connection,"threadKey":"<valid@example.com>"});
    let mut binding = receipt.clone();
    binding["id"] = admission["eventId"].clone();
    binding["leaseId"] = admission["leaseId"].clone();
    binding["conversationId"] = admission["conversationId"].clone();
    ok(state, "channel.bind", binding).await?;
    ok(state,"event.complete",json!({"id":admission["eventId"],"leaseId":admission["leaseId"],"state":"complete","receipt":receipt})).await?;
    assert_eq!(
        ok(
            state,
            "channel.cursor",
            json!({"connectionId":connection,"provider":"email"})
        )
        .await?["afterUid"],
        4
    );
    ok(state, "channel.reject", reject(5, 4, "invalid-message")).await?;
    assert_eq!(
        ok(
            state,
            "channel.cursor",
            json!({"connectionId":connection,"provider":"email"})
        )
        .await?["afterUid"],
        5
    );
    let unmapped=ok(state,"channel.admit",json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"unmapped@example.com","threadKey":"<unmapped@example.com>","providerMessageId":"42:6","bodyDigest":hex::encode(sha2::Sha256::digest(text.as_bytes())),"text":text,"authenticationEvidence":{"trustedMta":"mx.example.com","dmarcAlignedPass":true,"messageId":"<unmapped@example.com>","uidValidity":42,"uid":6}})).await?;
    assert_eq!(unmapped["accepted"], false);
    assert_eq!(unmapped["rejection"], "sender-authorization");
    assert!(unmapped["auth"].is_null());
    ok(
        state,
        "channel.reject",
        reject(6, 5, "sender-authorization"),
    )
    .await?;
    let member = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Email audience fixture')")
        .bind(member)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_participant(&mut tx, org, resource, actor, member, false)
        .await?;
    tx.commit().await?;
    let message = |uid, thread: &str| json!({"connectionId":connection,"provider":"email","providerWorkspace":"inbox@example.com","externalMemberId":"owner@example.com","threadKey":thread,"providerMessageId":format!("42:{uid}"),"bodyDigest":hex::encode(sha2::Sha256::digest(text.as_bytes())),"text":text,"authenticationEvidence":{"trustedMta":"mx.example.com","dmarcAlignedPass":true,"messageId":thread,"uidValidity":42,"uid":uid}});
    let stale = ok(state, "channel.admit", message(7, "<valid@example.com>")).await?;
    assert_eq!(stale["accepted"], false);
    assert_eq!(stale["rejection"], "channel-context");
    ok(state, "channel.reject", reject(7, 6, "channel-context")).await?;
    let fresh = ok(state, "channel.admit", message(8, "<fresh@example.com>")).await?;
    assert_eq!(fresh["accepted"], true);
    let receipt = json!({"sessionId":"email-security-fresh","uidValidity":42,"uid":8,"connectionId":connection,"threadKey":"<fresh@example.com>"});
    let mut binding = receipt.clone();
    binding["id"] = fresh["eventId"].clone();
    binding["leaseId"] = fresh["leaseId"].clone();
    binding["conversationId"] = fresh["conversationId"].clone();
    ok(state, "channel.bind", binding).await?;
    ok(state,"event.complete",json!({"id":fresh["eventId"],"leaseId":fresh["leaseId"],"state":"complete","receipt":receipt})).await?;
    assert_eq!(
        ok(
            state,
            "channel.cursor",
            json!({"connectionId":connection,"provider":"email"})
        )
        .await?["afterUid"],
        8
    );
    unsafe {
        std::env::set_var("STUDIO_CHANNEL_CONNECTIONS_JSON", original);
    }
    Ok(())
}
