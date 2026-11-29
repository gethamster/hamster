//! A thread parked on a person's answer, or whose work ended, is stopped within minutes
//! even when its runtime never asks; a running one keeps the long backstop, and an open
//! preview or a queued message keeps a parked one up.
use super::*;

/// One active thread environment in `state` whose work and environment (its last
/// delivery) last changed `changed` minutes ago, and whose preview was last used `used`
/// minutes ago (`None`: never).
async fn parked_thread(
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    state: &str,
    changed: i32,
    used: Option<i32>,
) -> anyhow::Result<Uuid> {
    let thread = bare_thread(pool, ids, state).await?;
    let sandbox = thread.to_string();
    sqlx::query("UPDATE team_work SET workspace_observation=$2,updated_at=now()-make_interval(mins=>$3) WHERE thread_id=$1")
        .bind(thread)
        .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":sandbox,"sandboxName":"tm-parked","generation":1,"phase":"active","draftCheckpoint":"a".repeat(64)}))
        .bind(changed)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at,updated_at) VALUES($1,'openshell','active',1,$2,'tm-parked',CASE WHEN $3::int IS NOT NULL THEN now()-make_interval(mins=>$3) END,now()-make_interval(mins=>$4))")
        .bind(thread).bind(&sandbox).bind(used).bind(changed).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,1,$3,'tm-parked','http://127.0.0.1:1/','{3000}')")
        .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).execute(pool).await?;
    Ok(thread)
}

pub(super) async fn parked(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let ids = (org, project, actor, grant);
    // (label, work state, minutes since the work changed, minutes since preview use,
    // whether Studio asks to stop it now).
    let cases = [
        ("a question asked 4 minutes ago", "waiting", 4, None, true),
        ("a question asked 2 minutes ago", "waiting", 2, None, false),
        ("work completed 3 minutes ago", "completed", 3, None, true),
        ("work completed a minute ago", "completed", 1, None, false),
        ("work failed 3 minutes ago", "failed", 3, None, true),
        (
            "a session ready for a message for 3 minutes",
            "ready",
            3,
            None,
            true,
        ),
        (
            "a running turn quiet for 30 minutes",
            "running",
            30,
            None,
            false,
        ),
        (
            "completed, preview open a minute ago",
            "completed",
            10,
            Some(1),
            false,
        ),
        (
            "completed, preview closed 3 minutes ago",
            "completed",
            10,
            Some(3),
            true,
        ),
    ];
    let mut threads = Vec::new();
    for (label, work, changed, used, stops) in cases {
        threads.push((
            label,
            parked_thread(pool, ids, work, changed, used).await?,
            stops,
        ));
    }
    // A message queued for a parked thread keeps it up: it runs a turn next.
    let queued = parked_thread(pool, ids, "waiting", 10, None).await?;
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,origin_actor_id,operation_id,state) VALUES($1,$2,'the answer',$3,'parked-answer','queued')")
        .bind(Uuid::new_v4()).bind(queued).bind(actor).execute(pool).await?;
    threads.push(("a parked thread with a queued message", queued, false));
    while idle_one(state).await? {}
    for (label, thread, stops) in threads {
        let phase: String =
            sqlx::query_scalar("SELECT phase FROM team_delivery_environments WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(pool)
                .await?;
        let expected = if stops { "suspend_requested" } else { "active" };
        assert_eq!(phase, expected, "{label}");
        if stops {
            let asked: (String, String) = sqlx::query_as(
                "SELECT operation_id,draft_checkpoint FROM team_delivery_suspensions WHERE thread_id=$1 AND generation=1",
            )
            .bind(thread)
            .fetch_one(pool)
            .await?;
            assert_eq!(
                asked,
                ("backstop:1".into(), "a".repeat(64)),
                "{label}: Studio's ask keeps the thread's draft"
            );
        }
    }
    Ok(())
}
