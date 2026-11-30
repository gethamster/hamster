//! A document's threads come from the records that already link them: a decision recorded on a
//! thread, a thread that brought the document in later, and a thread holding a version that
//! revises it. A reader who cannot read the threads sees none.
use super::*;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_document_names_the_threads_that_contributed_it() -> anyhow::Result<()> {
    studio_db::test_util::isolated("origin_threads", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Origins','origins')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let mut threads = Vec::new();
    for idea in [
        "Where it was decided",
        "Where it was brought in",
        "Where it was revised",
    ] {
        let created = crate::workspace::create_thread_as(
            &state,
            actor,
            crate::workspace::CreateThread {
                org_id: org,
                project_id: Some(project),
                idea: idea.into(),
                operation_id: format!("origin-{idea}"),
                attachment_ids: vec![],
            },
        )
        .await?;
        threads.push(serde_json::from_value::<Uuid>(created["id"].clone())?);
    }
    let (decided_on, brought_on, revised_on) = (threads[0], threads[1], threads[2]);
    let (decision, note, reviser) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

    // A proposal decided on a thread, with no artifact: its proposal row is gone, the decision
    // record keeps the thread.
    let revision = Uuid::new_v4();
    sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,'publish','',$4)")
        .bind(project).bind(revision).bind(actor).bind(json!({}))
        .execute(&pool).await?;
    sqlx::query("INSERT INTO knowledge_file_acceptances(id,project_id,thread_id,file_id,revision,previous_revision,applicability,actor_id,operation_id,action,result_revision,rationale,superseded,channel) VALUES($1,$2,$3,$4,$5,NULL,'',$6,'decide','accept',NULL,'','[]','studio')")
        .bind(Uuid::new_v4()).bind(project).bind(decided_on).bind(decision).bind(revision).bind(actor)
        .execute(&pool).await?;
    for document in [reviser, note] {
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'document',$4,$5)")
            .bind(document).bind(org).bind(project).bind(actor)
            .bind(json!({"format":"okf","fileId":document,"projectId":project}))
            .execute(&pool).await?;
    }
    // A pending version that revises it, on another thread.
    sqlx::query(
        "INSERT INTO workspace_artifacts(document_id,thread_id,kind) VALUES($1,$2,'decision')",
    )
    .bind(reviser)
    .bind(revised_on)
    .execute(&pool)
    .await?;
    // A note published an hour before a thread put it on itself.
    sqlx::query(
        "INSERT INTO workspace_artifacts(document_id,thread_id,kind) VALUES($1,$2,'document')",
    )
    .bind(note)
    .bind(brought_on)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,$4,$5)")
        .bind(org).bind(actor).bind(note).bind(thread::ATTACHED)
        .bind(json!({"threadId": brought_on, "publishedAt": chrono::Utc::now() - chrono::Duration::hours(1), "publishedBy": "Ana"}))
        .execute(&pool).await?;

    let roles = |links: Vec<Link>| {
        links
            .into_iter()
            .map(|l| (l.thread, l.role))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        roles(contributing(&state, actor, org, decision, &[reviser]).await?),
        vec![(decided_on, PROPOSED), (revised_on, REVISED)]
    );
    assert_eq!(
        roles(contributing(&state, actor, org, note, &[]).await?),
        vec![(brought_on, BROUGHT)]
    );
    // The single thread a decision event and the document page name is the first of them.
    assert_eq!(
        crate::thread_conversation::document_thread_summary(&state, actor, org, decision).await?,
        Some((decided_on, "Where it was decided".to_owned()))
    );
    // Someone who cannot read the threads sees none of them.
    assert!(
        contributing(&state, Uuid::new_v4(), org, decision, &[reviser])
            .await?
            .is_empty()
    );
    Ok(())
}
