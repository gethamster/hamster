//! PostgreSQL contract: a failed investigation keeps why and when it ended, the suggestions
//! say so, and a person tries a failed feedback investigation again once, as one new job.
use super::{failure::Failure, load_job, worker};
use crate::telemetry::investigate_tests::{TRACE, World, investigations};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

type Ended = (String, Option<String>, Option<String>, bool);

impl World {
    /// A feedback report whose investigation failed, and that investigation.
    async fn failed_report(&self, code: Option<&str>) -> anyhow::Result<(Uuid, Uuid)> {
        let event = self.report("complete").await?;
        let job = self
            .job(&format!("feedback:{event}"), "feedback", "failed")
            .await?;
        sqlx::query(
            "UPDATE signals_discovery_jobs SET analysis_failure_code=$2,reference=$3 WHERE id=$1",
        )
        .bind(job)
        .bind(code)
        .bind(json!({"feedbackId":event}))
        .execute(&self.state.pool)
        .await?;
        Ok((event, job))
    }

    async fn report(&self, state: &str) -> anyhow::Result<Uuid> {
        let event = Uuid::new_v4();
        sqlx::query("INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload,state,thread_key) VALUES($1,$2,$3,'studio:signals.feedback',$1::text,'inbox','signals.feedback.received','fixture',$4,$5,'project-feedback:reporter')")
            .bind(event).bind(self.org).bind(self.project)
            .bind(json!({"title":"Export stops","summary":"The export stops at half.",
                "evidence":{"feedbackId":event,"body":"The export stops at half of the rows."}}))
            .bind(state).execute(&self.state.pool).await?;
        Ok(event)
    }

    /// The jobs made from these reports, oldest report first; `None` for a report still queued.
    async fn taken(&self, reports: &[Uuid]) -> anyhow::Result<Vec<Option<Uuid>>> {
        Ok(sqlx::query_scalar("SELECT job.id FROM intelligence_events event LEFT JOIN signals_discovery_jobs job ON job.source_key='feedback:'||event.id AND event.state='complete' WHERE event.id=ANY($1) ORDER BY event.cursor")
            .bind(reports).fetch_all(&self.state.pool).await?)
    }

    async fn job(&self, key: &str, kind: &str, state: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,summary,reference,state) VALUES($1,$2,$3,$4,$5,'Export stops','The old general sentence.','{\"scope\":\"product\"}',$6)")
            .bind(id).bind(self.org).bind(self.project).bind(key).bind(kind).bind(state)
            .execute(&self.state.pool).await?;
        Ok(id)
    }

    async fn try_again(&self, project: Uuid, job: Uuid) -> anyhow::Result<(StatusCode, Value)> {
        let request = json!({"operationId":Uuid::new_v4(),"kind":"feedback",
            "evidence":{"investigationId":job}});
        self.send(project, "POST", "investigate", Some(request))
            .await
    }

    async fn listed(&self, job: Uuid) -> anyhow::Result<Value> {
        let (_, list) = self.send(self.project, "GET", "suggestions", None).await?;
        let items = list["items"].as_array().cloned().unwrap_or_default();
        Ok(items
            .into_iter()
            .find(|item| item["id"] == json!(job))
            .unwrap_or_default())
    }

    async fn ended(&self, job: Uuid) -> anyhow::Result<Ended> {
        Ok(sqlx::query_as("SELECT state,analysis_outcome,analysis_failure_code,analysis_finished_at IS NOT NULL FROM signals_discovery_jobs WHERE id=$1")
            .bind(job).fetch_one(&self.state.pool).await?)
    }

    async fn jobs(&self) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM signals_discovery_jobs")
                .fetch_one(&self.state.pool)
                .await?,
        )
    }

    /// Asserts that trying `job` again is refused with `status`, says `why`, and adds no job.
    async fn refused(
        &self,
        project: Uuid,
        job: Uuid,
        status: StatusCode,
        why: &str,
    ) -> anyhow::Result<()> {
        let before = self.jobs().await?;
        let (answered, body) = self.try_again(project, job).await?;
        assert_eq!(answered, status, "{body}");
        assert!(body.to_string().contains(why), "{why}: {body}");
        assert_eq!(self.jobs().await?, before, "a refused retry adds no job");
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_failed_investigation_says_why_and_when() -> anyhow::Result<()> {
    investigations("investigation_failure", async |world| {
        let state = &world.state;
        let job = world.job("feedback:a", "feedback", "pending").await?;
        let turn = Failure::turn(&json!({"message":"private upstream text",
            "failure":{"code":"model_call_unavailable"}}));
        // Two workers settle it at once: one reason stays.
        let loaded = load_job(state, job).await?;
        worker::settle(state, &loaded, Err(turn)).await?;
        worker::settle(state, &loaded, Err("deadline_expired".into())).await?;
        let failed = Some("failed".to_owned());
        assert_eq!(
            world.ended(job).await?,
            ("failed".into(), failed.clone(), Some("model_call_unavailable".into()), true)
        );
        let item = world.listed(job).await?;
        assert!(item["summary"].as_str().is_some_and(|text| text.starts_with("Hamster could not use the model")), "{item}");
        assert!(item["finished_at"].is_string() && item["created_at"].is_string(), "{item}");
        assert!(!item.to_string().contains("private upstream text"));

        // A good run keeps its time too, and has no reason.
        let good = world.job("feedback:good", "feedback", "pending").await?;
        let analysis = serde_json::from_value(json!({"outcome":"suggested","summary":"Exports stop.",
            "observations":["Half of the rows"],"hypotheses":[],"evidenceIds":["evidence-1"]}))?;
        worker::settle(state, &load_job(state, good).await?, Ok(analysis)).await?;
        assert_eq!(world.ended(good).await?, ("suggested".into(), Some("suggested".into()), None, true));
        assert!(world.listed(good).await?["finished_at"].is_string());

        // A job from before reasons were saved says so.
        let old = world.job("feedback:old", "feedback", "failed").await?;
        let item = world.listed(old).await?;
        assert_eq!(item["summary"], "Hamster could not finish this investigation. The reason was not saved.");
        assert_eq!(item["finished_at"], Value::Null);

        // Turning the hand-off off ends the waiting jobs and says so. An incident whose
        // analysis ended keeps its outcome, and a settle that comes later changes nothing.
        let waiting = world.job("feedback:b", "feedback", "pending").await?;
        let analysed = world.job("incident:c", "incident", "thread_pending").await?;
        sqlx::query("UPDATE signals_discovery_jobs SET analysis_outcome='suggested',analysis_finished_at='2026-12-30T07:00:00Z' WHERE id=$1")
            .bind(analysed).execute(&state.pool).await?;
        let loaded = load_job(state, waiting).await?;
        let (status, body) = world.send(world.project, "DELETE", "handoff", None).await?;
        assert!(status.is_success(), "{status} {body}");
        worker::settle(state, &loaded, Err("deadline_expired".into())).await?;
        assert_eq!(world.ended(waiting).await?, ("failed".into(), failed, Some("handoff_off".into()), true));
        assert_eq!(
            world.listed(waiting).await?["summary"],
            "Incident analysis was turned off before this investigation finished."
        );
        assert_eq!(world.ended(analysed).await?, ("failed".into(), Some("suggested".into()), None, true));
        let kept: bool = sqlx::query_scalar("SELECT analysis_finished_at='2026-12-30T07:00:00Z' FROM signals_discovery_jobs WHERE id=$1")
            .bind(analysed).fetch_one(&state.pool).await?;
        assert!(kept, "a finished analysis keeps its time");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_failed_report_is_tried_again_once() -> anyhow::Result<()> {
    investigations("investigation_retry", async |world| {
        let (event, failed) = world.failed_report(Some("deadline_expired")).await?;
        assert_eq!(world.listed(failed).await?["can_retry"], true);

        // Clicks at the same moment, and a later one, give one job.
        let click = || world.try_again(world.project, failed);
        let (a, b, c, d) = tokio::try_join!(click(), click(), click(), click())?;
        for (status, item) in [&a, &b, &c, &d] {
            assert_eq!(
                (*status, &item["id"]),
                (StatusCode::OK, &a.1["id"]),
                "{item}"
            );
        }
        assert_eq!(click().await?.1["id"], a.1["id"]);
        assert_eq!(world.jobs().await?, 2);
        assert_eq!(
            world.listed(failed).await?["can_retry"],
            false,
            "it was tried again"
        );

        // The new job reads the report from its event, not the old job's failure.
        let retry: Uuid = serde_json::from_value(a.1["id"].clone())?;
        assert_eq!(
            (&a.1["status"], &a.1["summary"]),
            (&json!("pending"), &json!("The export stops at half."))
        );
        assert!(
            world
                .evidence(retry)
                .await?
                .to_string()
                .contains("half of the rows")
        );

        // A retry that failed can be tried again, on the same report.
        let loaded = load_job(&world.state, retry).await?;
        worker::settle(&world.state, &loaded, Err("unparseable_reply".into())).await?;
        assert_eq!(world.listed(retry).await?["can_retry"], true);
        let (status, second) = world.try_again(world.project, retry).await?;
        assert_eq!(status, StatusCode::OK, "{second}");
        let key: String =
            sqlx::query_scalar("SELECT source_key FROM signals_discovery_jobs WHERE id=$1")
                .bind(serde_json::from_value::<Uuid>(second["id"].clone())?)
                .fetch_one(&world.state.pool)
                .await?;
        assert_eq!(key, format!("feedback:{event}:retry:{retry}"));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_retry_that_cannot_run_is_refused() -> anyhow::Result<()> {
    investigations("investigation_retry_refused", async |world| {
        let pool = &world.state.pool;
        let conflict = StatusCode::CONFLICT;
        let (event, failed) = world.failed_report(None).await?;

        // Another project, another kind, an unknown job, and one that did not fail.
        world.refused(world.other, failed, StatusCode::NOT_FOUND, "").await?;
        world.refused(world.project, Uuid::new_v4(), StatusCode::NOT_FOUND, "").await?;
        let trace = world.job("trace:a", "trace", "failed").await?;
        world.refused(world.project, trace, StatusCode::NOT_FOUND, "").await?;
        assert_eq!(world.listed(trace).await?["can_retry"], false);
        let running = world.job("feedback:run", "feedback", "pending").await?;
        world.refused(world.project, running, conflict, "Only a failed investigation").await?;

        // A withdrawn report, and one whose event is gone or is another project's.
        let entry = async |status: &str| {
            sqlx::query("INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload,thread_key) VALUES($1,$2,$3,'studio:feedback.entry',$1::text,'observe','feedback.entry','fixture',$4,'project-feedback:reporter')")
                .bind(Uuid::new_v4()).bind(world.org).bind(world.project)
                .bind(json!({"feedbackId":event,"type":"withdrawal","status":status}))
                .execute(pool).await
        };
        entry("withdrawn").await?;
        world.refused(world.project, failed, conflict, "was withdrawn").await?;
        assert_eq!(world.listed(failed).await?["can_retry"], false, "a withdrawn report");
        entry("new").await?;
        assert_eq!(world.listed(failed).await?["can_retry"], true, "the latest status counts");
        let gone = world.job(&format!("feedback:{}", Uuid::new_v4()), "feedback", "failed").await?;
        world.refused(world.project, gone, conflict, "no longer saved").await?;
        let (elsewhere, theirs) = world.failed_report(None).await?;
        sqlx::query("UPDATE intelligence_events SET resource_id=$2 WHERE id=$1")
            .bind(elsewhere).bind(world.other).execute(pool).await?;
        world.refused(world.project, theirs, conflict, "no longer saved").await?;

        // No cursor yet: nothing would run the job, so a trace is refused too.
        let grant: Uuid = sqlx::query_scalar("DELETE FROM signals_discovery_cursors RETURNING grant_id")
            .fetch_one(pool).await?;
        world.refused(world.project, failed, conflict, "not ready for this project yet").await?;
        assert!(world.investigate(TRACE).await.is_err());

        // The hand-off is turned off while a retry is on its way: the retry waits, then stops.
        let enroll = || sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id) VALUES($1,$2)")
            .bind(world.project).bind(grant).execute(pool);
        enroll().await?;
        let before = world.jobs().await?;
        let mut off = pool.begin().await?;
        sqlx::query("DELETE FROM signals_discovery_cursors").execute(&mut *off).await?;
        let (answer, traced, ()) = tokio::join!(
            world.try_again(world.project, failed),
            world.investigate(TRACE),
            async {
                tokio::time::sleep(Duration::from_millis(700)).await;
                off.commit().await.expect("the hand-off is off");
            }
        );
        assert_eq!(answer?.0, conflict);
        assert!(traced.is_err());
        assert_eq!(world.jobs().await?, before, "no job is left without a worker");
        enroll().await?;

        // The hand-off's member can read the project but not create work: no job would run.
        let (member, role) = (Uuid::new_v4(), Uuid::new_v4());
        let owner: Uuid = sqlx::query_scalar("SELECT actor_id FROM agent_connections WHERE id=$1")
            .bind(grant).fetch_one(pool).await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Reader')").bind(member).execute(pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(world.org).bind(member).execute(pool).await?;
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Reads',$3)")
            .bind(role).bind(world.org).bind(vec!["read"]).execute(pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$2,'user',$3,$4,'allow','tenant_identity')")
            .bind(Uuid::new_v4()).bind(world.org).bind(member).bind(role).execute(pool).await?;
        let run_as = async |actor: Uuid| {
            sqlx::query("UPDATE agent_connections SET actor_id=$2 WHERE id=$1")
                .bind(grant).bind(actor).execute(pool).await
        };
        run_as(member).await?;
        world.refused(world.project, failed, conflict, "has stopped for this project").await?;
        run_as(owner).await?;
        sqlx::query("UPDATE agent_connections SET expires_at=now()-interval '1 minute' WHERE id=$1")
            .bind(grant).execute(pool).await?;
        world.refused(world.project, failed, conflict, "has stopped for this project").await?;
        sqlx::query("UPDATE agent_connections SET expires_at=now()+interval '1 day' WHERE id=$1")
            .bind(grant).execute(pool).await?;

        // Every guard above let go, so the report can be tried; off, it cannot.
        assert_eq!(world.listed(failed).await?["can_retry"], true);
        let (status, _) = world.send(world.project, "DELETE", "handoff", None).await?;
        assert!(status.is_success());
        world.refused(world.project, failed, conflict, "Investigate is off for this project").await?;

        // A person who may only read sees no button, and a request is refused.
        sqlx::query("UPDATE authz_grants SET role_id=$2 WHERE subject_id=$1")
            .bind(owner).bind(role).execute(pool).await?;
        assert_eq!(world.listed(failed).await?["can_retry"], false);
        world.refused(world.project, failed, StatusCode::FORBIDDEN, "").await?;
        // So does one who may create work but not run it.
        sqlx::query("UPDATE authz_roles SET actions=ARRAY['read','create'] WHERE id=$1")
            .bind(role).execute(pool).await?;
        world.state.authz.check(owner, world.org, world.project, "create").await?;
        world.refused(world.project, failed, StatusCode::FORBIDDEN, "").await?;
        assert_eq!(world.listed(failed).await?["can_retry"], false);
        Ok(())
    })
    .await
}

/// Nothing here answers for the assistant, so a report that became a job stays waiting.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_reports_become_jobs_one_at_a_time() -> anyhow::Result<()> {
    investigations("one_report_at_a_time", async |world| {
        let pool = &world.state.pool;
        let grant: Uuid = sqlx::query_scalar("SELECT grant_id FROM signals_discovery_cursors")
            .fetch_one(pool).await?;
        // The pass fails on the assistant; what it took in is what counts.
        let pass = || worker::tick(&world.state, world.project, grant, chrono::Utc::now());
        let mut reports = vec![];
        for _ in 0..3 {
            reports.push(world.report("queued").await?);
        }

        // An operator's hand-off whose member may not run agents takes nothing in.
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe {
            std::env::set_var("STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON",
                json!([{"project_id":world.project,"grant_id":grant}]).to_string());
        }
        let (role, held): (Uuid, Uuid) = (Uuid::new_v4(), sqlx::query_scalar(
            "SELECT role_id FROM authz_grants WHERE subject_id=$1").bind(world.actor).fetch_one(pool).await?);
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Creates',ARRAY['read','create'])")
            .bind(role).bind(world.org).execute(pool).await?;
        let run_with = async |role: Uuid| {
            sqlx::query("UPDATE authz_grants SET role_id=$2 WHERE subject_id=$1")
                .bind(world.actor).bind(role).execute(pool).await
        };
        run_with(role).await?;
        let _ = pass().await;
        assert_eq!(world.taken(&reports).await?, [None; 3], "nobody could investigate them");
        run_with(held).await?;

        // Two Studios at once take in one report, the oldest, and the rest stay queued.
        let _ = tokio::join!(pass(), pass());
        let _ = pass().await;
        let taken = world.taken(&reports).await?;
        assert!(matches!(taken[..], [Some(_), None, None]), "{taken:?}");

        // Try again and an incident do not wait for it.
        let (_, failed) = world.failed_report(None).await?;
        let (status, retry) = world.try_again(world.project, failed).await?;
        assert_eq!(status, StatusCode::OK, "{retry}");
        let retry: Uuid = serde_json::from_value(retry["id"].clone())?;
        let incident = world.job("incident:between", "incident", "pending").await?;
        let connection = crate::agent_access::active_grant(&world.state, grant, world.project).await?;
        for _ in 0..2 {
            let claimed = worker::claim(&mut *pool.acquire().await?, &connection).await?
                .expect("a job that is not the waiting report");
            assert!([retry, incident].contains(&claimed.id));
            worker::settle(&world.state, &claimed, Err("deadline_expired".into())).await?;
        }

        // Once the report's job ends, the next one is taken in.
        let first = load_job(&world.state, taken[0].expect("a job")).await?;
        worker::settle(&world.state, &first, Err("deadline_expired".into())).await?;
        let _ = pass().await;
        let taken = world.taken(&reports).await?;
        assert!(matches!(taken[..], [Some(_), Some(_), None]), "{taken:?}");
        Ok(())
    })
    .await
}
