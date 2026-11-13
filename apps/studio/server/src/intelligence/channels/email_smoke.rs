//! Rejected email advances durably without hiding pending native dispatch.
use super::*;
use crate::integrations::conversations::fake_harness::Environment;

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
    let _restore = Environment::keys(&["STUDIO_CHANNEL_CONNECTIONS_JSON"]);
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
    channels::email_confirmations::tests::exercise(state, actor, org, resource, connection, 3)
        .await?;
    super::recovery_smoke::exercise(state, actor, org, resource, connection).await
}
