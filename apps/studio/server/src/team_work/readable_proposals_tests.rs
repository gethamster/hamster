//! PostgreSQL contract: a thread's status, for each reader, counts the proposals that reader
//! may read, on the thread's page, in the thread list and for a connected agent.
use super::*;
use crate::{
    agent_access::Grant,
    integrations::external_agents,
    system_mcp::events::{roleplay_eval::teammate, tests as events},
    thread_conversation::readers::fixture,
};
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_status_counts_only_the_proposals_its_reader_may_read() -> anyhow::Result<()> {
    studio_db::test_util::isolated("readable_proposals", exercise).await
}

/// The attention and the activity of `thread` as `who` reads them, on each surface.
async fn read(
    state: &AppState,
    who: &Grant,
    thread: Uuid,
) -> anyhow::Result<Vec<(&'static str, Value, Value)>> {
    let agent =
        external_agents::execute(state, who, "team.get", &json!({"threadId": thread})).await?;
    let page = crate::workspace::project_thread(state, who.actor_id, thread).await?;
    let list =
        crate::workspace::list_threads(state, who.actor_id, Some(who.org_id), Some(who.project_id))
            .await?;
    let row = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(thread))
        .expect("the thread is listed");
    let team = |work: &Value| (work["attention"].clone(), work["activity"].clone());
    let ((agent, agent_does), (page, page_does), (listed, listed_does)) = (
        team(&agent),
        team(&page["teamWork"]),
        team(&row["teamWork"]),
    );
    Ok(vec![
        ("the connected agent", agent, agent_does),
        ("the page", page, page_does),
        ("the list", listed, listed_does),
    ])
}

/// Every surface asks `who` to decide exactly `expected`, or nothing about proposals.
async fn waits_for(
    state: &AppState,
    who: &Grant,
    thread: Uuid,
    expected: &[Uuid],
) -> anyhow::Result<()> {
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    for (on, attention, activity) in read(state, who, thread).await? {
        let waiting = &attention["waitingFor"];
        if expected.is_empty() {
            assert_ne!(waiting["kind"], "knowledge_acceptance", "{on}: {attention}");
            assert_ne!(attention["stage"], "Review needed", "{on}: {attention}");
            assert_ne!(
                activity["reason"], "knowledge_acceptance",
                "{on}: {activity}"
            );
            continue;
        }
        assert_eq!(waiting["kind"], "knowledge_acceptance", "{on}: {attention}");
        assert_eq!(waiting["count"], expected.len(), "{on}: {attention}");
        assert_eq!(waiting["documentIds"], json!(expected), "{on}: {attention}");
        assert_eq!(attention["stage"], "Review needed", "{on}: {attention}");
    }
    Ok(())
}

/// The key of `thread`'s status, the same on every surface.
async fn key(state: &AppState, who: &Grant, thread: Uuid) -> anyhow::Result<String> {
    let mut keys: Vec<String> = read(state, who, thread)
        .await?
        .into_iter()
        .map(|(_, attention, _)| attention["status"]["key"].as_str().unwrap().to_owned())
        .collect();
    keys.dedup();
    assert_eq!(keys.len(), 1, "{keys:?}");
    Ok(keys.remove(0))
}

async fn propose(pool: &PgPool, by: &Grant, thread: Uuid, file: Uuid) -> anyhow::Result<()> {
    let revision = Uuid::new_v4();
    let storage = crate::knowledge_files::storage::Storage::configured()?;
    let object = storage.seed_in_memory(
        &format!("{file}.md"),
        b"---\ntype: decision\ntitle: A proposal\n---\nWe do this.\n".to_vec(),
    );
    let manifest = storage.seed_in_memory(
        &format!("{revision}.json"),
        serde_json::to_vec(&json!({"schema_version": 1, "project_id": by.project_id, "revision": revision, "parent_revision": null, "files": [{"id": file, "path": format!("decisions/{file}.md"), "object": object}]}))?,
    );
    sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,$4,'fixture',$5)")
        .bind(by.project_id).bind(revision).bind(by.actor_id).bind(revision.to_string()).bind(json!(manifest))
        .execute(pool).await?;
    sqlx::query("INSERT INTO knowledge_file_proposals(thread_id,file_id,revision,project_id) VALUES($1,$2,$3,$4)")
        .bind(thread).bind(file).bind(revision).bind(by.project_id)
        .execute(pool).await?;
    Ok(())
}

async fn start(state: &AppState, by: &Grant, idea: &str) -> anyhow::Result<Uuid> {
    let made = crate::workspace::create_thread_as(
        state,
        by.actor_id,
        crate::workspace::CreateThread {
            org_id: by.org_id,
            project_id: Some(by.project_id),
            idea: idea.into(),
            operation_id: idea.replace(' ', "-"),
            attachment_ids: Vec::new(),
        },
    )
    .await?;
    Ok(made["id"].as_str().unwrap().parse()?)
}

/// Delegated work on `thread`, running.
async fn delegate(pool: &PgPool, by: &Grant, thread: Uuid) -> anyhow::Result<()> {
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(conversation).bind(by.org_id).bind(by.project_id).bind(thread).bind(by.actor_id)
        .execute(pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(by.org_id).bind(thread).bind(by.project_id).bind(by.actor_id).bind(conversation.to_string())
        .execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running')")
        .bind(thread).bind(by.org_id).bind(by.project_id).bind(conversation).bind(by.actor_id).bind(by.id)
        .execute(pool).await?;
    Ok(())
}

/// Ana proposes documents on her threads. One is refused to Bob and one no longer inherits
/// the thread's access: his statuses are those of a thread without them.
async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let state = events::state_for(pool.clone()).await?;
    let ana = events::member(&state, "Ana").await?;
    let bob = teammate(&state, &ana, "Bob").await?;

    // A thread built outside a delivery, and one with delegated work.
    let record = start(&state, &ana, "Write the handbook").await?;
    let delegated = start(&state, &ana, "Build the handbook").await?;
    delegate(&pool, &ana, delegated).await?;
    for thread in [record, delegated] {
        let open = fixture::document(&state, &ana, thread).await?;
        let refused = fixture::document(&state, &ana, thread).await?;
        fixture::deny(&state, &bob, refused).await?;
        let kept = fixture::document(&state, &ana, thread).await?;
        fixture::keep_to(&state, &ana, kept).await?;
        // A file with no access rights of its own is read as the project is.
        let loose = Uuid::new_v4();
        for file in [open, refused, kept, loose] {
            propose(&pool, &ana, thread, file).await?;
        }
        waits_for(&state, &ana, thread, &[open, refused, kept, loose]).await?;
        waits_for(&state, &bob, thread, &[open, loose]).await?;

        // Only closed ones are left: nothing waits, as far as Bob can tell.
        sqlx::query("DELETE FROM knowledge_file_proposals WHERE thread_id=$1 AND file_id=ANY($2)")
            .bind(thread)
            .bind([open, loose].as_slice())
            .execute(&pool)
            .await?;
        waits_for(&state, &ana, thread, &[refused, kept]).await?;
        waits_for(&state, &bob, thread, &[]).await?;

        // Finished work reads Done to him. To Ana the open proposals still hold it.
        if thread == delegated {
            sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
                .bind(thread)
                .execute(&pool)
                .await?;
        } else {
            sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,data,operation_id) VALUES($1,$2,$3,$4,'outcome',$5,'finish')")
                .bind(ana.org_id).bind(ana.project_id).bind(thread).bind(ana.actor_id)
                .bind(json!({"state":"finished"}))
                .execute(&pool).await?;
        }
        waits_for(&state, &ana, thread, &[refused, kept]).await?;
        assert_ne!(key(&state, &ana, thread).await?, "done");
        waits_for(&state, &bob, thread, &[]).await?;
        assert_eq!(key(&state, &bob, thread).await?, "done");

        // Once he may read one again it counts for him, and holds the thread.
        sqlx::query("DELETE FROM authz_grants WHERE resource_id=$1 AND effect='deny'")
            .bind(refused)
            .execute(&pool)
            .await?;
        waits_for(&state, &bob, thread, &[refused]).await?;
        assert_ne!(key(&state, &bob, thread).await?, "done");
    }
    Ok(())
}
