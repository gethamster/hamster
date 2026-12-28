//! A person who begins to write to Chief wakes the project's workspace, so that it is awake when
//! they send. That asks for the start a message asks for, under the message's own access check,
//! and it keeps nothing awake. Opening and reading a page wake nothing (`open_page_smoke`).
use super::stored_reply_smoke::{Asked, asked};
use crate::model_access::smoke::http;
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

impl Asked {
    /// What the page asks when `who` begins to write in a thread, or on Chief's own page.
    async fn begins_to_write(
        &self,
        who: Uuid,
        cookie: &str,
        path: &str,
    ) -> anyhow::Result<StatusCode> {
        let csrf: String =
            sqlx::query_scalar("SELECT csrf_token FROM browser_sessions WHERE user_id=$1")
                .bind(who)
                .fetch_one(&self.state.pool)
                .await?;
        Ok(http(&self.app, path, json!({}), None, cookie, &csrf)
            .await
            .status())
    }

    fn fields(&self) -> [String; 2] {
        [
            format!("/api/v1/threads/{}/wake", self.thread),
            format!("/api/v1/projects/{}/wake", self.project),
        ]
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_a_person_who_begins_to_write_wakes_the_workspace_once() -> anyhow::Result<()> {
    studio_db::test_util::isolated("wake_begins_to_write", |pool| async move {
        let asked = asked(pool).await?;
        let (owner, cookie) = (asked.owner, asked.owner_cookie.as_str());
        for path in asked.fields() {
            for phase in ["suspended", "stopping"] {
                asked.workspace(phase, None).await?;
                let answer = asked.begins_to_write(owner, cookie, &path).await?;
                assert_eq!(answer, StatusCode::NO_CONTENT, "{path}: {phase}");
                let woken = asked.workspace_row().await?;
                assert!(!woken["wake_requested_at"].is_null(), "{path}: {phase}");
                assert_eq!(woken["phase"], phase, "{path}: its owner starts it");
                asked.begins_to_write(owner, cookie, &path).await?;
                assert_eq!(asked.workspace_row().await?, woken, "{path}: one wake");
            }
            asked.workspace("idle", None).await?;
            asked.begins_to_write(owner, cookie, &path).await?;
            assert_eq!(asked.workspace_row().await?["phase"], "active", "{path}");
            // Awake, on its way, or not able to start: a person who writes changes nothing. A
            // message is what counts as use, and what asks for another try after a failed start.
            for (phase, failure) in [
                ("active", None),
                ("starting", None),
                ("requested", None),
                ("requested", Some("access_denied")),
                ("lost", Some("access_denied")),
            ] {
                let before = asked.workspace(phase, failure).await?;
                let answer = asked.begins_to_write(owner, cookie, &path).await?;
                assert_eq!(answer, StatusCode::NO_CONTENT, "{path}: {phase}");
                assert_eq!(asked.workspace_row().await?, before, "{path}: {phase}");
            }
        }
        Ok(())
    })
    .await
}

/// The page of an archived project may still be open in a tab. Writing there asks for a wake that
/// must not start anything; after a restore it wakes the workspace again.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_writing_in_an_archived_project_wakes_nothing() -> anyhow::Result<()> {
    studio_db::test_util::isolated("wake_archived", |pool| async move {
        let asked = asked(pool).await?;
        let (owner, cookie) = (asked.owner, asked.owner_cookie.as_str());
        let [in_thread, to_chief] = asked.fields();
        let archive = |archived: bool| {
            sqlx::query("UPDATE projects SET archived_at=CASE WHEN $2 THEN now() END WHERE id=$1")
                .bind(asked.project)
                .bind(archived)
                .execute(&asked.state.pool)
        };

        archive(true).await?;
        for phase in ["suspended", "stopping", "idle"] {
            let before = asked.workspace(phase, None).await?;
            // Nobody may write in its threads. Chief's own page is open to whoever may read the
            // project, which stays readable: there the wake itself leaves the workspace alone.
            for (path, expected) in [
                (&in_thread, StatusCode::FORBIDDEN),
                (&to_chief, StatusCode::NO_CONTENT),
            ] {
                let answer = asked.begins_to_write(owner, cookie, path).await?;
                assert_eq!(answer, expected, "{path}: {phase}");
                assert_eq!(asked.workspace_row().await?, before, "{path}: {phase}");
            }
        }

        archive(false).await?;
        for path in [&in_thread, &to_chief] {
            asked.workspace("suspended", None).await?;
            let answer = asked.begins_to_write(owner, cookie, path).await?;
            assert_eq!(answer, StatusCode::NO_CONTENT, "{path}: restored");
            let woken = asked.workspace_row().await?;
            assert!(!woken["wake_requested_at"].is_null(), "{path}: restored");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_a_person_who_may_not_write_to_chief_cannot_wake_the_workspace()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("wake_refused", |pool| async move {
        let asked = asked(pool).await?;
        let (teammate, cookie) = (asked.teammate, asked.teammate_cookie.as_str());
        let [in_thread, to_chief] = asked.fields();
        let before = asked.workspace("suspended", None).await?;

        // The teammate's role now has only "read": the thread is open to them, and they may not
        // write in it. ("Read only" may comment, and so may write to Chief.)
        let role = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Reads',ARRAY['read'])",
        )
        .bind(role)
        .bind(asked.org)
        .execute(&asked.state.pool)
        .await?;
        let changed =
            sqlx::query("UPDATE authz_grants SET role_id=$3 WHERE org_id=$1 AND subject_id=$2")
                .bind(asked.org)
                .bind(teammate)
                .bind(role)
                .execute(&asked.state.pool)
                .await?;
        assert_eq!(changed.rows_affected(), 1);
        let authz = &asked.state.authz;
        authz
            .check(teammate, asked.org, asked.thread, "read")
            .await?;
        let answer = asked.begins_to_write(teammate, cookie, &in_thread).await?;
        assert_eq!(answer, StatusCode::FORBIDDEN);
        assert_eq!(asked.workspace_row().await?, before);

        // No longer a member: neither in the thread nor on Chief's own page.
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(asked.org)
            .bind(teammate)
            .execute(&asked.state.pool)
            .await?;
        for path in [&in_thread, &to_chief] {
            let answer = asked.begins_to_write(teammate, cookie, path).await?;
            assert_eq!(answer, StatusCode::FORBIDDEN, "{path}");
            assert_eq!(asked.workspace_row().await?, before, "{path}");
        }

        // A project is no thread and a thread is no project.
        for path in [
            format!("/api/v1/threads/{}/wake", asked.project),
            format!("/api/v1/projects/{}/wake", asked.thread),
        ] {
            let answer = asked
                .begins_to_write(asked.owner, &asked.owner_cookie, &path)
                .await?;
            assert_eq!(answer, StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(asked.workspace_row().await?, before);
        Ok(())
    })
    .await
}
