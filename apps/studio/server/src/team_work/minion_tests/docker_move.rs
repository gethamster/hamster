//! A planned move to Docker by replacement (`recovery::MOVED_TO_DOCKER`) is recorded and
//! shown as a move; a real loss beside it keeps `provider_lost` and its loss wording.
use super::*;

pub(super) async fn moved_not_lost(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let (org, _, actor, _) = ids;
    let moved = replaced(state, pool, ids, Some("docker"), false).await?;
    let lost = replaced(state, pool, ids, None, false).await?;
    let ended = |thread: Uuid| {
        sqlx::query_scalar::<_, String>(
            "SELECT revoke_reason FROM team_delivery_bindings WHERE thread_id=$1 AND generation=1",
        )
        .bind(thread)
        .fetch_one(pool)
    };
    assert_eq!(ended(moved).await?, "moved_to_docker");
    assert_eq!(
        ended(lost).await?,
        "provider_lost",
        "a real loss is unchanged"
    );

    let shown = Box::pin(status(state, actor, org, moved)).await?;
    assert_eq!(shown["recovery"]["moved"], true, "{shown}");
    assert_eq!(
        shown["recovery"]["trigger"], "docker compose up -d",
        "{shown}"
    );
    let progress = shown["progress"].as_str().unwrap();
    assert!(
        progress.starts_with("Delivery sandbox moved to Docker after generation 1; the code continues from the code checkpoint saved at")
            && !progress.contains("loss")
            && !progress.contains("Capture window"),
        "{progress}"
    );
    let continuation: String = sqlx::query_scalar(
        "SELECT text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=2",
    )
    .bind(moved)
    .fetch_one(pool)
    .await?;
    assert!(
        continuation.starts_with(
            "System moved this thread's environment to a Docker-capable sandbox after generation 1"
        ) && continuation.contains("restored from the code checkpoint"),
        "{continuation}"
    );

    let shown = Box::pin(status(state, actor, org, lost)).await?;
    assert_eq!(shown["recovery"]["moved"], false, "{shown}");
    assert_eq!(
        shown["recovery"]["trigger"],
        Value::Null,
        "a loss names no trigger"
    );
    assert!(
        shown["progress"]
            .as_str()
            .unwrap()
            .starts_with("Delivery sandbox replaced after provider-confirmed loss of generation 1"),
        "{shown}"
    );

    // No machine was free for the move: the owner starts the sandbox the thread had.
    let back = replaced(state, pool, ids, Some("docker"), true).await?;
    let shown = Box::pin(status(state, actor, org, back)).await?;
    let recovery = &shown["recovery"];
    assert_eq!(
        (&recovery["moved"], &recovery["restarted"]),
        (&json!(false), &json!(true)),
        "{shown}"
    );
    assert_eq!(recovery["filesLost"], false, "{shown}");
    let progress = shown["progress"].as_str().unwrap();
    assert!(
        progress.starts_with("Delivery sandbox restarted in place after generation 1")
            && progress.contains("its move to a sandbox that can run Docker did not take place"),
        "{progress}"
    );
    let continuation: String = sqlx::query_scalar(
        "SELECT text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=2",
    )
    .bind(back)
    .fetch_one(pool)
    .await?;
    assert!(
        continuation.starts_with("System restarted this thread's environment after generation 1")
            && continuation.contains("Do what you can without Docker"),
        "{continuation}"
    );
    Ok(())
}

/// A running thread whose generation 1 saved a checkpoint, then ended with `move` and
/// was replaced in a new sandbox, or with `back` started again in its own. While it waits for the new sandbox the thread says what
/// is happening: moving, or recovering.
async fn replaced(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    to: Option<&str>,
    back: bool,
) -> anyhow::Result<Uuid> {
    let (org, _, actor, _) = ids;
    let thread = bare_thread(pool, ids, "running").await?;
    let sandbox = format!("before-{thread}");
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-move')")
        .bind(thread).bind(&sandbox).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'tm-move','http://127.0.0.1:18853/sandboxes/tm-move/')")
        .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).execute(pool).await?;
    sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories,created_at) VALUES($1,$2,$3,1,1,1,$4,'[]',now()-interval '20 seconds')")
        .bind(Uuid::new_v4()).bind(thread).bind("e".repeat(64)).bind(&sandbox).execute(pool).await?;
    let mut lost = json!({"action":"lost","threadId":thread,"generation":1,
        "reason":"Docker requested; this sandbox cannot copy its workspace, so it is replaced on Docker from its last checkpoint"});
    if let Some(to) = to {
        lost["move"] = json!(to);
        lost["trigger"] = json!("docker compose up -d");
    }
    let reported = lifecycle_action(state, &lost).await?;
    assert_eq!(reported["moved"], to.is_some(), "{reported}");
    let waiting =
        Box::pin(status(state, actor, org, thread)).await?["attention"]["waitingFor"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
    if to.is_some() {
        assert!(
            waiting.starts_with(
                "The delivery environment is moving to a sandbox that can run Docker, because the agent ran: docker compose up -d."
            ),
            "{waiting}"
        );
    } else {
        assert!(
            waiting.starts_with("The delivery environment stopped serving;"),
            "{waiting}"
        );
    }
    let (next, name) = if back {
        (sandbox, "tm-move")
    } else {
        (format!("after-{thread}"), "tm-move-2")
    };
    lifecycle_action(
        state,
        &json!({"action":"activate","threadId":thread,"generation":2,"sandboxId":next,
            "disk":{"origin":"empty"},"sandboxName":name,"routeUrl":format!("http://127.0.0.1:18853/sandboxes/{name}/")}),
    )
    .await?;
    Ok(thread)
}
