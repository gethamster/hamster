//! What some reader of the project may not read teaches it nothing: neither before nor after
//! the access was narrowed.
use super::*;

impl World {
    async fn publish(&self, operation: &str, documents: &[(Uuid, &str)]) -> anyhow::Result<()> {
        let files = documents
            .iter()
            .map(|(id, text)| {
                (
                    *id,
                    format!("notes/{id}.md"),
                    format!("---\ntype: note\ntitle: \"Note {id}\"\n---\n{text}\n"),
                )
            })
            .collect();
        knowledge_files::apply_system(
            &self.state,
            self.project,
            self.alice,
            operation,
            files,
            &Storage::configured()?,
        )
        .await?;
        Ok(())
    }

    /// A document's own access record, under its project or a thread.
    async fn place(&self, document: Uuid, parent: Uuid) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,'{\"format\":\"okf\",\"deleted\":false}')")
            .bind(document).bind(self.org).bind(self.project).bind(parent).bind(self.alice)
            .execute(&self.state.pool).await?;
        Ok(())
    }

    /// A titled thread and its conversation.
    async fn titled(&self, title: &str) -> anyhow::Result<(Uuid, Uuid)> {
        let conversation = self.conversation(self.alice, true).await?;
        let thread: Uuid =
            sqlx::query_scalar("SELECT thread_id FROM agent_conversations WHERE id=$1")
                .bind(conversation)
                .fetch_one(&self.state.pool)
                .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'A brief.')")
            .bind(thread)
            .bind(title)
            .execute(&self.state.pool)
            .await?;
        Ok((thread, conversation))
    }

    async fn comment(
        &self,
        thread: Option<Uuid>,
        document: Option<Uuid>,
        body: &str,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,body,operation_id) VALUES($1,$2,$3,$4,'comment',$5,$6,$7,$8)")
            .bind(self.org).bind(self.project).bind(thread).bind(self.alice)
            .bind(document.map(|_| "document")).bind(document.map(|id| id.to_string()))
            .bind(body).bind(format!("comment-{}", Uuid::new_v4()))
            .execute(&self.state.pool).await?;
        Ok(())
    }

    async fn refuse(&self, resource: Uuid, user: Uuid) -> anyhow::Result<()> {
        let refused = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND 'read'=ANY(actions) ORDER BY id LIMIT 1")
            .bind(Uuid::new_v4()).bind(self.org).bind(resource).bind(user)
            .execute(&self.state.pool).await?;
        anyhow::ensure!(refused.rows_affected() == 1, "a role that can read");
        Ok(())
    }

    /// The recorded text that is still kept.
    async fn kept(&self) -> anyhow::Result<String> {
        let kept: Vec<String> = sqlx::query_scalar(
            "SELECT excerpt FROM vocabulary_evidence WHERE project_id=$1 AND excerpt IS NOT NULL",
        )
        .bind(self.project)
        .fetch_all(&self.state.pool)
        .await?;
        Ok(kept.join("\n"))
    }

    /// Alice tells Chief a new name in `conversation`, and Chief records it.
    async fn names(&self, conversation: Uuid, name: &str) -> anyhow::Result<Value> {
        let said = format!("We call the ordered steps before a launch the {name}.");
        self.say(self.alice, conversation, &said).await?;
        let mut ctx = browser_context(&self.state, self.alice, self.org, None).await?;
        ctx.conversation_id = Some(conversation);
        ctx.project_id = Some(self.project);
        let correction = json!({"operationId":format!("name-{}", Uuid::new_v4()),"preferred":name,
            "definition":"The ordered steps before a launch."});
        Ok(correct_from_conversation(&self.state, &ctx, correction).await?)
    }
}

const CLOSED: [&str; 11] = [
    "Heronry", "Kestrel", "Osprey", "Bittern", "Plover", "Curlew", "Dunlin", "Avocet", "Godwit",
    "Redshank", "Whinchat",
];

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_learns_nothing_from_what_a_reader_may_not_read()
-> anyhow::Result<()> {
    isolated("vocabulary_closed", |w| async move {
        let (open, refused, on_thread, on_private) =
            (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let on_unplaced = Uuid::new_v4();
        w.publish("first", &[
            (open, "The Lantern shows open work."),
            (refused, "The Heronry holds the first plan."),
            (on_thread, "The Kestrel holds the second plan."),
            (on_private, "The Osprey holds the third plan."),
            (on_unplaced, "The Whinchat holds the fourth plan."),
        ]).await?;
        let (thread, conversation) = w.titled("The Bittern title").await?;
        let (private, _) = w.titled("The Plover title").await?;
        let (unplaced, _) = w.titled("The Redshank title").await?;
        let (shared_thread, shared_conversation) = w.titled("The Beacon title").await?;
        for (document, parent) in [
            (open, w.project),
            (refused, w.project),
            (on_thread, thread),
            (on_private, private),
            (on_unplaced, unplaced),
        ] {
            w.place(document, parent).await?;
        }
        w.comment(None, Some(refused), "The Curlew is on the refused document.").await?;
        w.comment(Some(thread), None, "The Dunlin is on the refused thread.").await?;
        w.comment(Some(shared_thread), Some(open), "The Harbour is on open work.").await?;
        w.say(w.alice, conversation, "The Avocet is said on the refused thread.").await?;
        w.say(w.alice, shared_conversation, "The Pier is said on open work.").await?;
        evidence::record(
            &w.state, w.org, w.project, evidence::Source::Delivery,
            &format!("delivery:{thread}/done"), None, "Godwit: what the delivery built.",
        ).await?;
        let shared_words = ["Lantern", "Beacon", "Harbour", "Pier"];

        // While every reader may read all of it, all of it is recorded.
        record::sweep(&w.state, w.org, w.project).await?;
        let kept = w.kept().await?;
        for word in CLOSED.iter().chain(&shared_words) {
            assert!(kept.contains(word), "{word} is recorded: {kept}");
        }

        // Access is narrowed after a run took the text and before the run reads it.
        let run = w.claim().await?;
        w.refuse(refused, w.bob).await?;
        w.refuse(thread, w.bob).await?;
        sqlx::query("UPDATE resources SET private=true WHERE id=$1")
            .bind(private).execute(&w.state.pool).await?;
        // A private thread that names no project, and a document under it.
        sqlx::query("UPDATE resources SET project_id=NULL,private=(kind='thread') WHERE id=ANY($1)")
            .bind(vec![unplaced, on_unplaced]).execute(&w.state.pool).await?;
        let snapshot = w.snapshot(run.id).await?.to_string();
        let kept = w.kept().await?;
        for word in CLOSED {
            assert!(!snapshot.contains(word), "{word} is not shown to the run: {snapshot}");
            assert!(!kept.contains(word), "the text with {word} is deleted: {kept}");
        }
        for word in shared_words {
            assert!(snapshot.contains(word), "{word} is shown to the run: {snapshot}");
        }
        let withdrawn: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM vocabulary_evidence WHERE project_id=$1 AND state='revoked' AND excerpt IS NULL",
        ).bind(w.project).fetch_one(&w.state.pool).await?;
        assert_eq!(withdrawn, CLOSED.len() as i64);

        // What is written there later is not recorded; what is written on open work still is.
        w.say(w.alice, conversation, "The Whimbrel is said later.").await?;
        w.comment(Some(thread), None, "The Whimbrel is a later comment.").await?;
        w.comment(None, Some(on_private), "The Whimbrel is on a private thread's document.").await?;
        w.comment(Some(shared_thread), None, "The Jetty is a later comment.").await?;
        sqlx::query("UPDATE workspace_threads SET title='The Whimbrel title' WHERE id=ANY($1)")
            .bind(vec![thread, private]).execute(&w.state.pool).await?;
        sqlx::query("UPDATE resources SET updated_at=now() WHERE id=ANY($1)")
            .bind(vec![thread, private]).execute(&w.state.pool).await?;
        w.publish("second", &[
            (refused, "The Whimbrel holds the first plan."),
            (on_private, "The Whimbrel holds the third plan."),
            (on_unplaced, "The Whimbrel holds the fourth plan."),
            (open, "The Quay shows open work."),
        ]).await?;
        record::sweep(&w.state, w.org, w.project).await?;
        let kept = w.kept().await?;
        assert!(!kept.contains("Whimbrel"), "{kept}");
        assert!(kept.contains("Jetty") && kept.contains("Quay"), "{kept}");

        // Nor does it confirm a name from a private conversation.
        let graph = knowledge_files::system_graph(&w.state, w.project).await?;
        for (name, confirmed) in [("Whimbrel", false), ("Kestrel", false), ("Quay", true), ("Jetty", true)] {
            assert_eq!(
                corroborated(&w.state, w.project, &graph, &[name.to_owned()]).await?,
                confirmed,
                "{name}"
            );
        }
        Ok(())
    })
    .await
}

/// A new name said to Chief where not every reader can read it waits for shared use.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_new_name_from_a_closed_thread_waits_for_shared_use()
-> anyhow::Result<()> {
    isolated("vocabulary_closed_name", |w| async move {
        let (_, open) = w.titled("Open work").await?;
        let (refused, on_refused) = w.titled("Work refused to Bob").await?;
        let (private, on_private) = w.titled("Private work").await?;
        w.refuse(refused, w.bob).await?;
        sqlx::query("UPDATE resources SET private=true WHERE id=$1")
            .bind(private)
            .execute(&w.state.pool)
            .await?;

        for conversation in [on_refused, on_private] {
            let answer = w.names(conversation, "Runway").await?;
            assert_eq!(answer["held"], true, "{answer}");
            assert!(w.term("Runway").await?.is_none());
        }
        let answer = w.names(open, "Slipway").await?;
        assert_eq!(answer["applied"], true, "{answer}");
        assert!(w.term("Slipway").await?.is_some());

        // Once the name is used where everyone can read it, the same words are recorded.
        w.say(w.alice, open, "The Runway is ready.").await?;
        let answer = w.names(on_refused, "Runway").await?;
        assert_eq!(answer["applied"], true, "{answer}");
        assert!(w.term("Runway").await?.is_some());
        Ok(())
    })
    .await
}

/// A run is offered the terms of another project only while its member may read that project.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_run_sees_only_neighbour_terms_its_member_may_read()
-> anyhow::Result<()> {
    isolated("vocabulary_neighbours", |w| async move {
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other)
            .bind(w.org)
            .execute(&w.state.pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(other).bind(w.org).bind(w.alice).execute(&w.state.pool).await?;
        let mut tx = w.state.pool.begin().await?;
        settings::ensure(&mut tx, w.org, other).await?;
        tx.commit().await?;
        let draft = terms::Draft {
            preferred: "Beacon".into(),
            definition: "The light people steer by.".into(),
            ..terms::Draft::default()
        };
        terms::correct(&w.state, w.org, other, w.alice, None, &draft, "studio:test", "beacon")
            .await?;

        let (_, conversation) = w.titled("Open work").await?;
        w.say(w.alice, conversation, "The Beacon is part of our launch.").await?;
        let run = w.claim().await?;
        assert_eq!(run.actor, w.alice);
        let offered = w.snapshot(run.id).await?["otherProjects"].clone();
        assert_eq!(offered[0]["project"], json!(other), "{offered}");
        assert_eq!(offered[0]["names"], json!(["Beacon"]), "{offered}");

        w.refuse(other, w.bob).await?;
        let offered = w.snapshot(run.id).await?["otherProjects"].clone();
        assert_eq!(offered[0]["project"], json!(other), "another member's access does not matter");
        w.refuse(other, w.alice).await?;
        let offered = w.snapshot(run.id).await?["otherProjects"].clone();
        assert_eq!(offered, json!([]));
        Ok(())
    })
    .await
}

/// What only one person's private message names reaches no other member, in the status or in a
/// run over their own text, while it still waits for, and gets, shared use.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_names_no_private_name_to_another_member() -> anyhow::Result<()> {
    isolated("vocabulary_private_names", |w| async move {
        let (thread, open) = w.titled("Open work").await?;
        let alices = w.conversation(w.alice, false).await?;
        let bobs = w.conversation(w.bob, false).await?;

        // A name only Alice's private message uses is held.
        w.say(w.alice, alices, "Lighthouse is behind schedule.").await?;
        let run = w.claim().await?;
        let cited = World::evidence_id(&w.snapshot(run.id).await?, "Lighthouse");
        let answer = w.propose(json!({"runId":run.id,"operations":[
            {"op":"createTerm","term":{"preferred":"Lighthouse","definition":"Lighthouse is a project."},"evidence":[cited]}]})).await?;
        assert_eq!(answer["held"][0]["name"], "Lighthouse", "{answer}");

        // Another one is refused, in a run that also holds shared text.
        w.say(w.alice, open, "A pitch is the agreed thing we build.").await?;
        w.say(w.alice, alices, "Nightjar is late.").await?;
        let nightjar = |run: Uuid, cited: Value| {
            json!({"runId":run,"operations":[
                {"op":"createTerm","term":{"preferred":"Nightjar","definition":"The agreed thing we build."},"evidence":[cited]}]})
        };
        let run = w.claim().await?;
        let cited = World::evidence_id(&w.snapshot(run.id).await?, "pitch");
        let answer = w.propose(nightjar(run.id, cited)).await?;
        assert_eq!(answer["outcome"], "rejected", "{answer}");

        // Bob reads the status in both ways: how many and why, never which.
        let user = CurrentUser {
            user_id: w.bob,
            session_id: Uuid::new_v4(),
        };
        let Json(web) = super::super::status(State(w.state.clone()), user, Path(w.project)).await?;
        let mut ctx = browser_context(&w.state, w.bob, w.org, None).await?;
        ctx.project_id = Some(w.project);
        let agent = execute(&w.state, &ctx, "vocabulary.status", json!({})).await?;
        for status in [web, agent] {
            let text = status.to_string();
            assert!(!text.contains("Lighthouse") && !text.contains("Nightjar"), "{text}");
            assert_eq!(status["held"]["byReason"], json!({"private_only":1}), "{text}");
            assert_eq!(status["held"]["names"], json!([]), "{text}");
            assert_eq!(
                status["runs"][0]["summary"]["reasons"],
                json!([{"at":"operations[0]","code":"name_not_in_evidence"}]),
                "{text}"
            );
        }

        // Alice's next run still learns what was refused, by name; a run for Bob does not.
        let run = w.claim().await?;
        assert_eq!(run.actor, w.alice);
        let snapshot = w.snapshot(run.id).await?;
        assert_eq!(snapshot["lastRefusal"][0]["name"], "Nightjar", "{snapshot}");
        let cited = World::evidence_id(&snapshot, "pitch");
        w.propose(nightjar(run.id, cited)).await?;
        sqlx::query("UPDATE vocabulary_evidence SET state='held' WHERE excerpt LIKE 'Nightjar%'")
            .execute(&w.state.pool)
            .await?;
        w.say(w.bob, bobs, "My own plan is quiet.").await?;
        let run = w.claim().await?;
        assert_eq!(run.actor, w.bob);
        let snapshot = w.snapshot(run.id).await?;
        assert_eq!(
            snapshot["lastRefusal"],
            json!([{"at":"operations[0]","code":"name_not_in_evidence"}])
        );
        assert!(!snapshot.to_string().contains("Nightjar"), "{snapshot}");
        w.propose(json!({"runId":run.id,"noChange":{"reason":"nothing new"}})).await?;

        // Alice's held name was kept with its message, and shared use brings it back.
        w.comment(Some(thread), None, "The Lighthouse ships next week.").await?;
        record::sweep(&w.state, w.org, w.project).await?;
        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        let private = World::evidence_id(&snapshot, "behind schedule");
        let shared = World::evidence_id(&snapshot, "ships next week");
        assert!(private.is_string() && shared.is_string(), "{snapshot}");
        let answer = w.propose(json!({"runId":run.id,"operations":[
            {"op":"createTerm","term":{"preferred":"Lighthouse","definition":"Lighthouse ships next week."},"evidence":[private, shared]}]})).await?;
        assert_eq!(answer["outcome"], "applied", "{answer}");
        assert!(w.term("Lighthouse").await?.is_some());
        Ok(())
    })
    .await
}
