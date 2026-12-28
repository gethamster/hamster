//! A thread names its conversation with Chief from Studio's own records. The project's
//! workspace may be asleep, starting, lost or unable to start: that must not take Chief's
//! stored answer off the thread, and a page read must not touch the workspace.
use super::CreateThread;
use super::projection_perf_smoke::{get_thread_http, seed_second_viewer};
use crate::AppState;
use crate::integrations::conversations::{self, fake_harness::Environment};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const ANSWER: &str = "The export keeps the old file names.";

pub(super) struct Asked {
    pub(super) state: AppState,
    pub(super) app: axum::Router,
    pub(super) owner: Uuid,
    pub(super) owner_cookie: String,
    /// Another member, "Read only": they may read everything in the organization and comment.
    pub(super) teammate: Uuid,
    pub(super) teammate_cookie: String,
    pub(super) org: Uuid,
    pub(super) project: Uuid,
    pub(super) thread: Uuid,
    pub(super) conversation: Uuid,
    _environment: Environment,
}

/// A thread without delivery work, on which Chief has answered. Nothing listens on the
/// runtime URL: a read that looks for the agent fails instead of finding it.
pub(super) async fn asked(pool: sqlx::PgPool) -> anyhow::Result<Asked> {
    let environment = Environment::capture();
    let (state, auth_app, owner_cookie, session) =
        crate::model_access::smoke::seed(pool.clone()).await?;
    let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":"http://127.0.0.1:9","applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Export','export')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project)
        .bind(org)
        .bind(owner)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id) VALUES($1,$2)")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    let created = super::create_thread_as(
        &state,
        owner,
        CreateThread {
            org_id: org,
            project_id: Some(project),
            idea: "Export file names".into(),
            operation_id: "stored-reply-thread".into(),
            attachment_ids: vec![],
        },
    )
    .await?;
    let thread: Uuid = serde_json::from_value(created["id"].clone())?;
    let conversation = conversations::ensure(
        &state,
        owner,
        org,
        Some(thread),
        Some(project),
        "stored-reply-message",
    )
    .await?;
    sqlx::query("UPDATE agent_conversations SET harness_session_id='chief-session' WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state) VALUES($1,1,'chief-session','active')")
        .bind(conversation)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,0,$2)")
        .bind(conversation)
        .bind(json!({"type":"message.completed","meta":{"id":"answer","at":"2026-12-24T03:00:00Z"},"data":{"turnId":"turn-1","stepIndex":0,"message":ANSWER}}))
        .execute(&pool)
        .await?;
    let (teammate, teammate_cookie) =
        seed_second_viewer(&auth_app, &pool, org, "stored-reply-teammate").await?;
    Ok(Asked {
        app: super::router().with_state(state.clone()),
        state,
        owner,
        owner_cookie,
        teammate,
        teammate_cookie,
        org,
        project,
        thread,
        conversation,
        _environment: environment,
    })
}

impl Asked {
    pub(super) async fn workspace(
        &self,
        phase: &str,
        failure: Option<&str>,
    ) -> anyhow::Result<Value> {
        sqlx::query("UPDATE team_workspaces SET phase=$2,start_failure_class=$3,wake_requested_at=NULL WHERE project_id=$1")
            .bind(self.project)
            .bind(phase)
            .bind(failure)
            .execute(&self.state.pool)
            .await?;
        self.workspace_row().await
    }

    pub(super) async fn workspace_row(&self) -> anyhow::Result<Value> {
        Ok(
            sqlx::query_scalar("SELECT to_jsonb(w) FROM team_workspaces w WHERE project_id=$1")
                .bind(self.project)
                .fetch_one(&self.state.pool)
                .await?,
        )
    }

    /// The thread as `reader` gets it, and Chief's words read with the id it names.
    async fn read(&self, reader: Uuid) -> anyhow::Result<(Value, Option<String>)> {
        let detail = super::project_thread(&self.state, reader, self.thread).await?;
        let Some(id) = detail["conversationId"].as_str() else {
            return Ok((detail, None));
        };
        let history = conversations::stored_history(&self.state, reader, id.parse()?).await?;
        let words = history["events"][0]["data"]["message"]
            .as_str()
            .map(str::to_owned);
        Ok((detail, words))
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_chief_answer_stays_on_the_thread_while_its_workspace_sleeps() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("stored_reply_asleep", |pool| async move {
        let asked = asked(pool).await?;
        for phase in [
            "idle",
            "stopping",
            "suspended",
            "requested",
            "starting",
            "lost",
        ] {
            let before = asked.workspace(phase, None).await?;
            for (who, reader) in [("the owner", asked.owner), ("a teammate", asked.teammate)] {
                let (detail, words) = asked.read(reader).await?;
                assert_eq!(
                    detail["conversationId"],
                    json!(asked.conversation),
                    "{phase}: {who} still gets the conversation"
                );
                assert_eq!(
                    words.as_deref(),
                    Some(ANSWER),
                    "{phase}: {who} reads the stored answer"
                );
                assert_eq!(
                    detail["teamWork"]["activity"]["kind"], "none",
                    "{phase}: a stored answer is not running work"
                );
            }
            assert_eq!(
                asked.workspace_row().await?,
                before,
                "{phase}: reading a thread neither wakes the workspace nor keeps it awake"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_chief_answer_stays_on_the_thread_when_its_workspace_cannot_start()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("stored_reply_failed_start", |pool| async move {
        let asked = asked(pool).await?;
        for phase in ["requested", "lost"] {
            let before = asked.workspace(phase, Some("access_denied")).await?;
            let (detail, words) = asked.read(asked.owner).await?;
            assert_eq!(
                detail["conversationId"],
                json!(asked.conversation),
                "{phase}: a workspace that cannot start does not hide the conversation"
            );
            assert_eq!(words.as_deref(), Some(ANSWER), "{phase}");
            assert_eq!(
                asked.workspace_row().await?,
                before,
                "{phase}: reading a thread is not a request to try the start again"
            );
        }
        Ok(())
    })
    .await
}

/// The other members may read the thread; this one was refused its conversation.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_a_reader_without_access_gets_neither_the_conversation_nor_its_words()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("stored_reply_refused", |pool| async move {
        let asked = asked(pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4())
            .bind(asked.org)
            .bind(asked.conversation)
            .bind(asked.teammate)
            .execute(&asked.state.pool)
            .await?;
        for (phase, failure) in [("suspended", None), ("lost", Some("access_denied"))] {
            asked.workspace(phase, failure).await?;
            let (status, _, body) =
                get_thread_http(&asked.app, asked.thread, &asked.teammate_cookie, None).await?;
            assert_eq!(status, StatusCode::OK, "{phase}: the thread itself stays readable");
            let detail: Value = serde_json::from_slice(&body)?;
            let body = String::from_utf8(body)?;
            assert!(detail["conversationId"].is_null(), "{phase}: {body}");
            assert!(!body.contains(&asked.conversation.to_string()), "{phase}: {body}");
            assert!(!body.contains(ANSWER), "{phase}: {body}");
            assert!(
                conversations::stored_history(&asked.state, asked.teammate, asked.conversation)
                    .await
                    .is_err(),
                "{phase}: knowing the id does not open the conversation"
            );
        }
        Ok(())
    })
    .await
}

/// A browser may hold a page that an earlier Studio sent without the answer. Its marker says
/// "unchanged", as no row of the thread changed since, so the marker must name the new form.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_a_page_kept_without_the_answer_is_read_again() -> anyhow::Result<()> {
    studio_db::test_util::isolated("stored_reply_kept_page", |pool| async move {
        let asked = asked(pool).await?;
        asked.workspace("suspended", None).await?;
        let (status, marker, _) =
            get_thread_http(&asked.app, asked.thread, &asked.owner_cookie, None).await?;
        assert_eq!(status, StatusCode::OK);
        let marker = marker.expect("a thread read carries its marker");
        let (_, digest) = marker
            .strip_prefix("W/\"s")
            .and_then(|rest| rest.split_once(':'))
            .expect("a thread without delivery work has the short marker");
        let kept = format!("W/\"s1:{digest}");
        let (status, _, body) =
            get_thread_http(&asked.app, asked.thread, &asked.owner_cookie, Some(&kept)).await?;
        assert_eq!(status, StatusCode::OK, "the kept page is not current");
        let detail: Value = serde_json::from_slice(&body)?;
        assert_eq!(detail["conversationId"], json!(asked.conversation));
        let (status, _, _) =
            get_thread_http(&asked.app, asked.thread, &asked.owner_cookie, Some(&marker)).await?;
        assert_eq!(
            status,
            StatusCode::NOT_MODIFIED,
            "a current page is still not sent again"
        );
        Ok(())
    })
    .await
}
