//! What the agent is told about its files after a move or a restart (`recovery::Files`):
//! what the lifecycle owner reported about the disk, and nothing it did not report.
use super::*;

/// How generation 1 ended: the memory ran out, a command asked for Docker, or a loss.
#[derive(Clone, Copy, PartialEq)]
enum Ended {
    StepUp,
    Docker,
    Lost,
}

pub(super) async fn told(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    const COPIED: &str = "The files under /sandbox were copied from the earlier sandbox";
    const KEPT: &str = "restarted in place, so its files are kept";
    const GONE: &str = "so its files are not recovered";
    const RESTORED: &str = "restored from the code checkpoint";
    const UNKNOWN: &str =
        "System does not know if the files of the earlier sandbox are in this one. Look first:";
    let copied = |from: &str| json!({"origin":"copied","from":from});
    let empty = json!({"origin":"empty"});
    // Each case: how it ended, whether a code checkpoint was saved, whether it goes on in
    // the sandbox it had, what the owner reports of the disk, and the one text that is true.
    let cases = [
        (Ended::StepUp, false, false, copied("old"), COPIED),
        // The owner places no checkpoint over copied files, so none was restored.
        (Ended::StepUp, true, false, copied("old"), COPIED),
        (Ended::Docker, true, false, copied("old"), COPIED),
        // No machine was free for the move: the thread goes on where it was.
        (Ended::StepUp, true, true, empty.clone(), KEPT),
        (Ended::Docker, false, true, empty.clone(), KEPT),
        (Ended::Lost, false, true, copied("older"), KEPT),
        (Ended::Lost, false, false, empty.clone(), GONE),
        (Ended::Lost, true, false, empty, RESTORED),
        // An owner from before the report, a copy of another sandbox, a disk seen gone.
        (Ended::StepUp, false, false, Value::Null, UNKNOWN),
        (Ended::Lost, true, false, Value::Null, UNKNOWN),
        (Ended::StepUp, false, false, copied("other"), UNKNOWN),
        (
            Ended::Lost,
            false,
            true,
            json!({"origin":"unknown"}),
            UNKNOWN,
        ),
    ];
    for (index, (ended, saved, same, disk, said)) in cases.into_iter().enumerate() {
        let case = format!("case {index}: {disk}");
        let thread = moved(state, pool, ids, ended, saved, same, disk).await?;
        let notice: String = sqlx::query_scalar(
            "SELECT text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=2",
        )
        .bind(thread)
        .fetch_one(pool)
        .await?;
        for text in [COPIED, KEPT, GONE, RESTORED, UNKNOWN] {
            assert_eq!(notice.contains(text), text == said, "{case}: {notice}");
        }
        // `team.get` and the thread's progress say the same.
        let shown = Box::pin(status(state, ids.2, ids.0, thread)).await?;
        let recovery = &shown["recovery"];
        assert_eq!(
            (
                &recovery["filesCopied"],
                &recovery["filesLost"],
                &recovery["filesUnknown"],
                recovery["checkpointId"].is_string(),
            ),
            (
                &json!(said == COPIED),
                &json!(said == GONE),
                &json!(said == UNKNOWN),
                said == RESTORED,
            ),
            "{case}: {recovery}"
        );
        let progress = shown["progress"].as_str().unwrap_or_default();
        for (text, truth) in [
            ("its files were copied to the new sandbox", COPIED),
            ("files were kept", KEPT),
            ("files were not recovered", GONE),
            ("code checkpoint saved at", RESTORED),
            ("it is not known if the files", UNKNOWN),
        ] {
            assert_eq!(progress.contains(text), truth == said, "{case}: {progress}");
        }
        // Coding was writing: only files that are known to be there lost no work for sure.
        let window = recovery["captureWindowSeconds"].as_i64();
        match said {
            COPIED | KEPT => assert_eq!(window, Some(0), "{case}: {recovery}"),
            RESTORED => assert!(window >= Some(20), "{case}: {recovery}"),
            _ => assert_eq!(window, None, "{case}: {recovery}"),
        }
    }
    Ok(())
}

/// A thread whose generation 1 was coding when it ended, and which goes on in generation 2.
async fn moved(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    ended: Ended,
    saved: bool,
    same: bool,
    disk: Value,
) -> anyhow::Result<Uuid> {
    let thread = bare_thread(pool, ids, "running").await?;
    let old = format!("old-{thread}");
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-files')")
        .bind(thread).bind(&old).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'tm-files','http://127.0.0.1:18854/sandboxes/tm-files/')")
        .bind(Uuid::new_v4()).bind(thread).bind(&old).execute(pool).await?;
    sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,$2,'claude',1,'running',1,$3)")
        .bind(thread).bind(format!("files-{thread}")).bind(ids.2).execute(pool).await?;
    if saved {
        sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories,created_at) VALUES($1,$2,$3,1,1,1,$4,'[]',now()-interval '20 seconds')")
            .bind(Uuid::new_v4()).bind(thread).bind("f".repeat(64)).bind(&old).execute(pool).await?;
    }
    let mut lost =
        json!({"action":"lost","threadId":thread,"generation":1,"reason":"sandbox deleted"});
    match ended {
        Ended::StepUp => {
            lost["reason"] = json!(
                "The sandbox ran out of memory and moves up to Large if a machine for it is free; interrupted commands must not be replayed automatically"
            );
            lost["stepUp"] = json!({"from":"standard","to":"large","because":"out_of_memory"});
        }
        Ended::Docker => lost["move"] = json!("docker"),
        Ended::Lost => {}
    }
    lifecycle_action(state, &lost).await?;
    let (next, name) = if same {
        (old.clone(), "tm-files")
    } else {
        (format!("new-{thread}"), "tm-files-2")
    };
    let mut activate = json!({"action":"activate","threadId":thread,"generation":2,"sandboxId":next,
        "sandboxName":name,"routeUrl":format!("http://127.0.0.1:18854/sandboxes/{name}/")});
    if !disk.is_null() {
        activate["disk"] = disk;
        if activate["disk"]["from"] == "old" {
            activate["disk"]["from"] = json!(old);
        }
    }
    lifecycle_action(state, &activate).await?;
    Ok(thread)
}
