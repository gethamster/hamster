//! A document put on a thread is dated by its first publication, however far back in the
//! project's history that is, and the thread page reads that date from the attach event.
use super::*;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_a_thread_document_keeps_its_first_publication_from_long_ago() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("thread_first_publication", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'History','history')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let created = crate::workspace::create_thread_as(
        &state,
        actor,
        crate::workspace::CreateThread {
            org_id: org,
            project_id: Some(project),
            idea: "A thread with old knowledge".into(),
            thread_kind: "work".into(),
            parent_thread_ids: vec![],
            operation_id: "first-publication-thread".into(),
            attachment_ids: vec![],
        },
    )
    .await?;
    let thread: Uuid = serde_json::from_value(created["id"].clone())?;
    let storage = Storage::configured()?;
    let note = |id: Uuid, n: usize| {
        (
            id,
            format!("notes/{id}.md"),
            format!("---\ntype: note\ntitle: \"Note {n}\"\n---\nVersion {n}.\n"),
        )
    };
    // The old note is in the first of 121 publications, past the newest 100; the late note
    // first appears in publication 80.
    let (old, late, busy) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    apply_system(
        &state,
        project,
        actor,
        "p0",
        vec![note(old, 0), note(busy, 0)],
        &storage,
    )
    .await?;
    for n in 1..=120 {
        let mut upserts = vec![note(busy, n)];
        if n == 80 {
            upserts.push(note(late, n));
        }
        apply_system(&state, project, actor, &format!("p{n}"), upserts, &storage).await?;
    }
    let published = |n: usize| {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
            "SELECT created_at FROM knowledge_file_publications WHERE project_id=$1 ORDER BY created_at,revision OFFSET $2 LIMIT 1",
        )
        .bind(project)
        .bind(n as i64)
        .fetch_one(&state.pool)
    };
    let (first, eightieth) = (published(0).await?, published(80).await?);
    assert_eq!(
        first_publication(&state, project, old)
            .await?
            .map(|(at, _)| at),
        Some(first)
    );
    assert_eq!(
        first_publication(&state, project, late)
            .await?
            .map(|(at, _)| at),
        Some(eightieth)
    );
    assert_eq!(
        first_publication(&state, project, Uuid::new_v4()).await?,
        None
    );

    // Putting it on the thread keeps the date on the event.
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    attach(&state, &authority, thread, old).await?;
    attach(&state, &authority, thread, late).await?;
    let shown = |detail: &Value, id: Uuid| {
        detail["records"]["artifacts"]
            .as_array()
            .and_then(|artifacts| artifacts.iter().find(|a| a["documentId"] == json!(id)))
            .map(|artifact| artifact["publishedAt"].clone())
    };
    let at = |time: chrono::DateTime<chrono::Utc>| Some(json!(time));
    let detail = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(shown(&detail, old), at(first));
    assert_eq!(shown(&detail, late), at(eightieth));

    // An event recorded before it kept the date shows none, reads no history, and is filled
    // once by the pass at start.
    sqlx::query("UPDATE audit_events SET data=data-'publishedAt'-'publishedBy' WHERE action=$1 AND resource_id=$2")
        .bind(ATTACHED)
        .bind(old)
        .execute(&state.pool)
        .await?;
    let detail = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(shown(&detail, old), Some(Value::Null));
    assert_eq!(keep_first_publications_pass(&state).await?, (1, 0));
    assert_eq!(keep_first_publications_pass(&state).await?, (0, 0));
    let detail = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(shown(&detail, old), at(first));
    assert_eq!(shown(&detail, late), at(eightieth));
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_a_lesson_brought_to_a_thread_is_an_artifact_with_no_decision()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("thread_reference_proposal", reference).await
}

/// A lesson (no lifecycle status) an agent brings with `propose_knowledge` goes on the thread as
/// an artifact, not as a proposal waiting for Accept; one stored as a proposal before is moved
/// there by the pass at start. A proposed decision still waits for its decision.
async fn reference(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Lessons','lessons')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let created = crate::workspace::create_thread_as(
        &state,
        actor,
        crate::workspace::CreateThread {
            org_id: org,
            project_id: Some(project),
            idea: "A thread with a lesson".into(),
            thread_kind: "work".into(),
            parent_thread_ids: vec![],
            operation_id: "reference-proposal-thread".into(),
            attachment_ids: vec![],
        },
    )
    .await?;
    let thread: Uuid = serde_json::from_value(created["id"].clone())?;
    let storage = Storage::configured()?;
    let (lesson, older, decision) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let doc = |id: Uuid, path: &str, frontmatter: &str| {
        (
            id,
            path.to_owned(),
            format!("---\n{frontmatter}\n---\nBody.\n"),
        )
    };
    apply_system(
        &state,
        project,
        actor,
        "lessons",
        vec![
            doc(lesson, "notes/lessons/a.md", "type: note\ntitle: A lesson"),
            doc(
                older,
                "notes/lessons/b.md",
                "type: note\ntitle: An older lesson",
            ),
            doc(
                decision,
                "decisions/c.md",
                "type: decision\ntitle: A decision\nsupabuild:\n  status: proposed",
            ),
        ],
        &storage,
    )
    .await?;
    let head: Uuid =
        sqlx::query_scalar("SELECT revision FROM knowledge_file_heads WHERE project_id=$1")
            .bind(project)
            .fetch_one(&pool)
            .await?;
    let bring = |file: Uuid| json!({"fileId":file,"revision":head});
    let mut tx = state.pool.begin().await?;
    acceptance::propose(&state, &mut tx, actor, org, thread, &bring(lesson)).await?;
    acceptance::propose(&state, &mut tx, actor, org, thread, &bring(decision)).await?;
    tx.commit().await?;
    // The older lesson was stored as a proposal, as `propose` did before.
    sqlx::query("INSERT INTO knowledge_file_proposals(thread_id,file_id,revision,project_id,expected_accepted_revision,applicability) VALUES($1,$2,$3,$4,NULL,'')")
        .bind(thread).bind(older).bind(head).bind(project).execute(&pool).await?;

    let proposed = |detail: &Value| {
        detail["knowledgeProposals"].as_array().map(|items| {
            items
                .iter()
                .map(|p| p["fileId"].clone())
                .collect::<Vec<_>>()
        })
    };
    let artifacts = |detail: &Value| {
        let mut ids: Vec<String> = detail["records"]["artifacts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["documentId"].as_str().map(str::to_owned))
            .collect();
        ids.sort();
        ids
    };
    let detail = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(
        proposed(&detail),
        Some(vec![json!(decision)]),
        "only the decision waits; the older lesson is not offered"
    );
    assert!(
        artifacts(&detail).contains(&lesson.to_string()),
        "the lesson is the thread's artifact"
    );

    assert_eq!(place_reference_proposals_pass(&state).await?, 1);
    assert_eq!(place_reference_proposals_pass(&state).await?, 0);
    let rows: Vec<Uuid> =
        sqlx::query_scalar("SELECT file_id FROM knowledge_file_proposals WHERE thread_id=$1")
            .bind(thread)
            .fetch_all(&pool)
            .await?;
    assert_eq!(
        rows,
        vec![decision],
        "the thread waits only on the decision"
    );
    let detail = crate::workspace::project_thread(&state, actor, thread).await?;
    let mut expected = [lesson.to_string(), older.to_string()];
    expected.sort();
    assert!(
        expected.iter().all(|id| artifacts(&detail).contains(id)),
        "both lessons are artifacts: {:?}",
        artifacts(&detail)
    );
    Ok(())
}
