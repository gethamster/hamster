//! A text the database refuses: it is cleaned where it can be, and it never holds up the others.
use super::*;

/// A note as its author publishes it.
fn note(id: Uuid, body: &str) -> (Uuid, String, String) {
    let content = format!("---\ntype: note\ntitle: Note\n---\n{body}\n");
    (id, format!("notes/{}.md", id.simple()), content)
}

/// Makes `notes` the project's first knowledge with their exact bytes, as a Studio that did not
/// clean them at publishing stored them.
async fn stored_before(w: &World, notes: Vec<(Uuid, String, String)>) -> anyhow::Result<()> {
    let (storage, revision) = (Storage::configured()?, Uuid::new_v4());
    let mut files = Vec::new();
    for (id, path, content) in notes {
        let key = format!("projects/{}/files/{id}", w.project);
        let object = storage.put(&key, content.into_bytes()).await?;
        files.push(json!({"id":id,"path":path,"object":object}));
    }
    let manifest = json!({"schema_version":1,"project_id":w.project,"revision":revision,"parent_revision":null,"files":files});
    let key = format!("projects/{}/manifests/{revision}.json", w.project);
    let reference = storage.put(&key, serde_json::to_vec(&manifest)?).await?;
    sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,'stored-before','sha',$4)")
        .bind(w.project).bind(revision).bind(w.alice).bind(json!(reference)).execute(&w.state.pool).await?;
    sqlx::query("INSERT INTO knowledge_file_heads(project_id,revision) VALUES($1,$2)")
        .bind(w.project)
        .bind(revision)
        .execute(&w.state.pool)
        .await?;
    Ok(())
}

async fn publish(w: &World, operation: &str, note: (Uuid, String, String)) -> anyhow::Result<()> {
    let storage = Storage::configured()?;
    knowledge_files::apply_system(
        &w.state,
        w.project,
        w.alice,
        operation,
        vec![note],
        &storage,
    )
    .await?;
    Ok(())
}

/// A published document with U+0000, which Postgres refuses in text, is read like any other. The
/// sweep used to stop at it every five minutes, and no document after it was read.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_reads_past_a_document_with_a_zero_character() -> anyhow::Result<()>
{
    isolated("vocabulary_zero_character", |w| async move {
        // Documents are read in the order of their IDs: the one with the character comes first.
        let (broken, sound) = (Uuid::from_u128(1), Uuid::from_u128(2));
        stored_before(
            &w,
            vec![
                note(broken, "A harbour\0master runs the harbour."),
                note(sound, "A quay is where ships are loaded."),
            ],
        )
        .await?;
        let swept = record::sweep(&w.state, w.org, w.project).await?;
        assert_eq!(swept.documents, 2);
        let texts: Vec<String> = sqlx::query_scalar(
            "SELECT excerpt FROM vocabulary_evidence WHERE project_id=$1 ORDER BY reference",
        )
        .bind(w.project)
        .fetch_all(&w.state.pool)
        .await?;
        assert_eq!(texts.len(), 2);
        assert!(
            texts[0].contains("A harbour master runs the harbour."),
            "{texts:?}"
        );
        assert!(
            texts[1].contains("A quay is where ships are loaded."),
            "{texts:?}"
        );
        let again = record::sweep(&w.state, w.org, w.project).await?;
        assert_eq!(again, record::Swept::default());

        // A heading in the code reaches the same table without the sweep.
        evidence::record(
            &w.state,
            w.org,
            w.project,
            evidence::Source::Inventory,
            "inventory:acme/web@1",
            None,
            "New anchors: doc:docs/port.md#Tide\0table",
        )
        .await?;
        let heading: String = sqlx::query_scalar(
            "SELECT excerpt FROM vocabulary_evidence WHERE reference='inventory:acme/web@1'",
        )
        .fetch_one(&w.state.pool)
        .await?;
        assert_eq!(heading, "New anchors: doc:docs/port.md#Tide table");
        Ok(())
    })
    .await
}

/// What Studio publishes itself (a delivery's result, a decision, an amendment) is stored without
/// the character too, so no other reader meets it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_a_zero_character_is_not_stored_in_a_document() -> anyhow::Result<()> {
    isolated("vocabulary_zero_published", |w| async move {
        let id = Uuid::from_u128(1);
        publish(&w, "one", note(id, "A harbour\0master runs the harbour.")).await?;
        let graph = knowledge_files::system_graph(&w.state, w.project).await?;
        assert_eq!(
            graph.nodes[&id].content,
            note(id, "A harbour master runs the harbour.").2
        );
        Ok(())
    })
    .await
}

/// A document the database refuses for any reason does not end the round: the others are read,
/// what left knowledge is withdrawn, and it is tried again when knowledge moves or a day later,
/// not every five minutes.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_round_goes_on_after_a_refused_document() -> anyhow::Result<()> {
    isolated("vocabulary_refused_document", |w| async move {
        // A sequence keeps its count when the refused insert is rolled back.
        sqlx::raw_sql(
            "CREATE SEQUENCE tries; \
             CREATE FUNCTION refuse_text() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
               PERFORM nextval('tries'); RAISE EXCEPTION 'refused by this test' USING ERRCODE='22021'; END $$; \
             CREATE TRIGGER refuse_text BEFORE INSERT ON vocabulary_evidence FOR EACH ROW \
               WHEN (NEW.excerpt LIKE '%Refuse this.%') EXECUTE FUNCTION refuse_text();",
        )
        .execute(&w.state.pool)
        .await?;
        let tries = || {
            sqlx::query_scalar::<_, i64>("SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM tries")
                .fetch_one(&w.state.pool)
        };
        let a_day_later = || {
            sqlx::query("UPDATE vocabulary_settings SET bootstrap=jsonb_set(bootstrap,'{record,retryAfter}','\"2026-01-01T00:00:00Z\"')")
                .execute(&w.state.pool)
        };
        let sweep = || record::sweep(&w.state, w.org, w.project);

        // What an earlier round read from a document that is no longer there.
        evidence::record(
            &w.state,
            w.org,
            w.project,
            evidence::Source::Knowledge,
            &format!("document:{}@0", Uuid::from_u128(9)),
            None,
            "A retired note.",
        )
        .await?;
        publish(&w, "one", note(Uuid::from_u128(1), "Refuse this.")).await?;
        publish(&w, "two", note(Uuid::from_u128(2), "A quay is where ships are loaded.")).await?;
        let first = sweep().await?;
        assert_eq!((first.documents, first.withdrawn), (1, 1));
        assert_eq!(tries().await?, 1);

        // Five minutes later nothing is read again.
        assert_eq!(sweep().await?, record::Swept::default());
        assert_eq!(tries().await?, 1);

        // Knowledge moved: the new document is read and the refused one tried again.
        publish(&w, "three", note(Uuid::from_u128(3), "A tug pulls ships.")).await?;
        assert_eq!(sweep().await?.documents, 1);
        assert_eq!(tries().await?, 2);

        // Knowledge stands still: a day later it is tried again, and read once it can be.
        a_day_later().await?;
        assert_eq!(sweep().await?.documents, 0);
        assert_eq!(tries().await?, 3);
        sqlx::query("DROP TRIGGER refuse_text ON vocabulary_evidence")
            .execute(&w.state.pool)
            .await?;
        assert_eq!(sweep().await?.documents, 0, "its time has not come");
        a_day_later().await?;
        assert_eq!(sweep().await?.documents, 1);
        assert_eq!(sweep().await?, record::Swept::default());
        Ok(())
    })
    .await
}

/// Makes the database refuse every text with these words, until the trigger is dropped.
async fn refuse_some(w: &World) -> anyhow::Result<()> {
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_text() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           RAISE EXCEPTION 'refused by this test' USING ERRCODE='22021'; END $$; \
         CREATE TRIGGER refuse_text BEFORE INSERT ON vocabulary_evidence FOR EACH ROW \
           WHEN (NEW.excerpt LIKE '%Refuse this%') EXECUTE FUNCTION refuse_text();",
    )
    .execute(&w.state.pool)
    .await?;
    Ok(())
}

/// Whether the sweep has read the current knowledge to its end.
async fn marked(w: &World) -> anyhow::Result<bool> {
    let mark: Option<String> = sqlx::query_scalar(
        "SELECT bootstrap->'record'->>'revision' FROM vocabulary_settings WHERE project_id=$1",
    )
    .bind(w.project)
    .fetch_one(&w.state.pool)
    .await?;
    let head = knowledge_files::head(&w.state, w.project).await?;
    Ok(mark.is_some() && mark == head.map(|head| head.to_string()))
}

/// When every new document is refused, the fault is hardly in their texts: the round fails and
/// the documents stay unread, so the next round reads them once the fault is gone.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_round_fails_when_every_document_is_refused() -> anyhow::Result<()> {
    isolated("vocabulary_all_refused", |w| async move {
        sqlx::query("INSERT INTO vocabulary_settings(project_id,org_id,next_due_at,review_due_at) VALUES($1,$2,now(),now()) ON CONFLICT DO NOTHING").bind(w.project).bind(w.org).execute(&w.state.pool).await?;
        refuse_some(&w).await?;
        let sweep = || record::sweep(&w.state, w.org, w.project);
        publish(&w, "one", note(Uuid::from_u128(1), "Refuse this first.")).await?;
        publish(&w, "two", note(Uuid::from_u128(2), "Refuse this too.")).await?;
        let failed = sweep().await;
        assert!(matches!(failed, Err(AppError::Database(_))), "{failed:?}");
        assert!(!marked(&w).await?);

        sqlx::query("DROP TRIGGER refuse_text ON vocabulary_evidence")
            .execute(&w.state.pool)
            .await?;
        assert_eq!(sweep().await?.documents, 2, "the fault is gone");
        assert!(marked(&w).await?);
        Ok(())
    })
    .await
}

/// Documents refused before with the same text never fail a round, whatever else changes: only
/// new ones do. Otherwise two bad documents in a small workspace would fail every round.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_known_bad_documents_never_fail_a_round() -> anyhow::Result<()> {
    isolated("vocabulary_known_bad", |w| async move {
        refuse_some(&w).await?;
        let sweep = || record::sweep(&w.state, w.org, w.project);
        let retired = |id: u128, body: &str| {
            let (id, path, _) = note(Uuid::from_u128(id), body);
            let content = format!(
                "---\ntype: note\ntitle: Note\nsupabuild:\n  status: retired\n---\n{body}\n"
            );
            (id, path, content)
        };
        for (id, body) in [(1, "Refuse this first."), (2, "Refuse this too."), (3, "A tug pulls ships.")] {
            publish(&w, &format!("new-{id}"), note(Uuid::from_u128(id), body)).await?;
        }
        assert_eq!(sweep().await?.documents, 1);
        assert!(marked(&w).await?);

        // The sound one is retired: only the two bad ones are left to read.
        publish(&w, "retire-sound", retired(3, "A tug pulls ships.")).await?;
        assert!(!marked(&w).await?);
        let swept = sweep().await?;
        assert_eq!((swept.documents, swept.withdrawn), (0, 1));
        assert!(marked(&w).await?);

        // A day later both are tried again.
        sqlx::query("UPDATE vocabulary_settings SET bootstrap=jsonb_set(bootstrap,'{record,retryAfter}','\"2026-01-01T00:00:00Z\"')")
            .execute(&w.state.pool)
            .await?;
        assert_eq!(sweep().await?, record::Swept::default());

        // One of the bad ones is retired.
        publish(&w, "retire-bad", retired(1, "Refuse this first.")).await?;
        assert_eq!(sweep().await?, record::Swept::default());
        assert!(marked(&w).await?);

        // Two new texts, both refused, do fail the round, and only once.
        publish(&w, "revised", note(Uuid::from_u128(2), "Refuse this, revised.")).await?;
        publish(&w, "four", note(Uuid::from_u128(4), "Refuse this as well.")).await?;
        let failed = sweep().await;
        assert!(matches!(failed, Err(AppError::Database(_))), "{failed:?}");
        assert!(!marked(&w).await?);
        assert_eq!(sweep().await?, record::Swept::default(), "five minutes later");
        assert!(marked(&w).await?);
        Ok(())
    })
    .await
}
