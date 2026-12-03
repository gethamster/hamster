//! Database exercise for the slot checks, run from the managed Releases database test.
use super::*;

/// Runs against a Releases stand-in that records what Studio retires.
pub(crate) async fn exercise(state: &AppState, org: Uuid, project: Uuid) -> anyhow::Result<()> {
    use axum::extract::{Query, RawQuery};
    use std::sync::{Arc, Mutex};

    type Retired = Arc<Mutex<Vec<String>>>;
    let retired = Retired::default();
    let held = Arc::new(Mutex::new(json!([])));
    let gone = Uuid::new_v4();
    let scope = format!("/v1/managed/{org}/{project}/preparations");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let record = |retired: Retired, scope: String| {
        move |RawQuery(query): RawQuery| async move {
            retired
                .lock()
                .unwrap()
                .push(format!("{scope}?{}", query.unwrap_or_default()));
            axum::http::StatusCode::NO_CONTENT
        }
    };
    let listing = held.clone();
    let app = Router::new()
        .route(
            &scope,
            get(move || async move { Json(listing.lock().unwrap().clone()) })
                .delete(record(retired.clone(), "project".into())),
        )
        .route(
            &format!("/v1/managed/{org}/{gone}/preparations"),
            axum::routing::delete(record(retired.clone(), "gone".into())),
        )
        .route(
            "/v1/managed/elsewhere/other/preparations",
            axum::routing::delete(record(retired.clone(), "elsewhere".into())),
        )
        .route(
            "/v1/managed/projects",
            get(move |Query(_): Query<std::collections::HashMap<String, String>>| async move {
                Json(json!([{"tenant_id":org,"project_id":project},{"tenant_id":org,"project_id":gone},
                    {"tenant_id":"elsewhere","project_id":"other"}]))
            }),
        );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let runtime = |base: &str| {
        json!({"platform":"linux/amd64","base_image":format!("registry.example/thread@sha256:{}", base.repeat(64)),
            "implementation":"c".repeat(64),"base_archive_sha256":base.repeat(64),"toolchains":{}})
    };
    // SAFETY: this ignored database probe runs alone in its own process.
    unsafe {
        std::env::set_var("STUDIO_DEPENDENCY_PREPARATION_URL", &endpoint);
        std::env::set_var("STUDIO_DEPENDENCY_PREPARATION_TOKEN", "p".repeat(32));
        std::env::set_var(
            "STUDIO_DEPENDENCY_RUNTIMES_JSON",
            json!([runtime("b")]).to_string(),
        );
    }
    let result: anyhow::Result<()> = async {
        // The Studio that started last names the runtimes; the one it replaces stands down.
        let old_start: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT now()").fetch_one(&state.pool).await?;
        let new_start = old_start + chrono::Duration::seconds(30);
        assert!(slots::current_studio(state, old_start, &[runtime("a")]).await?);
        assert!(slots::current_studio(state, new_start, &[runtime("b")]).await?);
        assert!(!slots::current_studio(state, old_start, &[runtime("a")]).await?);
        assert!(slots::current_studio(state, new_start, &[runtime("b")]).await?);
        // A Studio release with the same thread image: both keep working.
        assert!(slots::current_studio(state, old_start, &[runtime("b")]).await?);
        // A rollback starts the earlier release again, later: it takes over.
        assert!(slots::current_studio(state, new_start + chrono::Duration::seconds(30), &[runtime("a")]).await?);
        assert!(!slots::current_studio(state, new_start, &[runtime("b")]).await?);
        assert!(slots::current_studio(state, new_start + chrono::Duration::seconds(60), &[runtime("b")]).await?);
        // A release that was taken back: the newer Studio stopped and says nothing more,
        // so the older one that still runs takes over.
        assert!(!slots::current_studio(state, old_start, &[runtime("a")]).await?);
        sqlx::query("UPDATE dependency_preparation_runtimes SET seen_at=now()-interval '6 minutes'").execute(&state.pool).await?;
        assert!(slots::current_studio(state, old_start, &[runtime("a")]).await?);
        assert!(slots::current_studio(state, new_start + chrono::Duration::seconds(90), &[runtime("b")]).await?);

        let upstream = |build: &str, workspace: &str, base: &str, finished: bool| {
            let mut requested = runtime(base);
            requested["repository_name"] = json!("component");
            json!({"build":{"id":build,"state":if finished {"succeeded"} else {"running"},
                    "configuration":{"repository_id":"43","platform":"linux/amd64",
                        "preparation":{"workspace":workspace,"ecosystem":"rust","runtime":requested}}},
                "result":if finished {json!({"outcome":{"status":"succeeded","artifacts":[]}})} else {Value::Null}})
        };
        let selection = |workspace: &str| json!({"workspace":workspace,"ecosystem":"rust","fingerprint":"f".repeat(64)});
        let commit = "a".repeat(40);
        // Waiting for a build on the current thread image.
        save(state, project, "43", "linux/amd64", &selection("wanted"), &commit, &json!({}), "wanted-build", &json!({})).await?;
        // Waiting for a build that names the thread image of an earlier release.
        save(state, project, "43", "linux/amd64", &selection("stale"), &commit, &json!({}), "stale-build", &json!({})).await?;
        // Releases refused the request that would replace the slot's build.
        save(state, project, "43", "linux/amd64", &selection("refused"), &commit, &json!({}), "", &slots::unrequested(NotTaken::answered(502))).await?;
        // Releases did not take the request; the slot's finished build is what a later one gets back.
        save(state, project, "43", "linux/amd64", &selection("later"), &commit, &json!({}), "", &slots::unrequested(NotTaken::default())).await?;
        *held.lock().unwrap() = json!([
            upstream("wanted-build", "wanted", "b", false),
            upstream("stale-build", "stale", "a", false),
            upstream("refused-old-build", "refused", "a", false),
            upstream("later-build", "later", "b", true),
            upstream("unknown-build", "unknown", "b", true),
        ]);
        let client = client(state, project).await?.expect("preparation client");
        let current = client.get("preparations").await?;
        slots::retire_unwanted(state, project, &client, &[runtime("b")], &current).await?;
        // The record says which repository to request again, whatever a process remembers.
        assert_eq!(slots::unsettled(state, project, &current).await?, vec!["43".to_owned()]);
        let slot = |workspace: &str| format!("project?repository_id=43&workspace={workspace}&ecosystem=rust&platform=linux%2Famd64");
        assert_eq!(*retired.lock().unwrap(), vec![slot("stale"), slot("refused"), slot("unknown")]);
        let stale: (String, Value) = sqlx::query_as("SELECT build_id,status FROM project_dependency_preparations WHERE project_id=$1 AND workspace='stale'")
            .bind(project).fetch_one(&state.pool).await?;
        assert_eq!(stale.0, "");
        assert_eq!(stale.1["result"]["outcome"]["status"], "failed");
        // Requested again and recorded: nothing is unsettled, also when another Studio
        // retires the slot of a build this one still waits for.
        save(state, project, "43", "linux/amd64", &selection("stale"), &commit, &json!({}), "wanted-build", &json!({})).await?;
        assert!(slots::unsettled(state, project, &current).await?.is_empty());
        save(state, project, "43", "linux/amd64", &selection("stale"), &commit, &json!({}), "retired-elsewhere", &json!({})).await?;
        assert_eq!(slots::unsettled(state, project, &current).await?, vec!["43".to_owned()]);
        sqlx::query("DELETE FROM project_dependency_preparations WHERE project_id=$1 AND workspace='stale'").bind(project).execute(&state.pool).await?;
        let wanted: String = sqlx::query_scalar("SELECT build_id FROM project_dependency_preparations WHERE project_id=$1 AND workspace='wanted'")
            .bind(project).fetch_one(&state.pool).await?;
        assert_eq!(wanted, "wanted-build");

        // A Studio that is being replaced reads results and retires nothing: "unknown" is
        // still held by Releases, and a newer Studio with another thread image has started.
        retired.lock().unwrap().clear();
        let mut passes = slots::Passes::default();
        assert!(slots::current_studio(state, new_start + chrono::Duration::seconds(120), &[runtime("a")]).await?);
        reconcile(state, project, &mut passes).await?;
        assert!(retired.lock().unwrap().is_empty());
        assert!(slots::current_studio(state, new_start + chrono::Duration::seconds(150), &[runtime("b")]).await?);

        // A project that is gone: its scope is retired; a tenant Studio does not know is left.
        slots::retire_orphans(state).await?;
        assert_eq!(*retired.lock().unwrap(), vec!["gone?".to_owned()]);

        // An archived project needs no preparation.
        retired.lock().unwrap().clear();
        sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1").bind(project).execute(&state.pool).await?;
        reconcile(state, project, &mut passes).await?;
        assert_eq!(*retired.lock().unwrap(), vec!["project?".to_owned()]);
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM project_dependency_preparations WHERE project_id=$1")
            .bind(project).fetch_one(&state.pool).await?;
        assert_eq!(rows, 0);
        slots::retire_orphans(state).await?;
        assert!(retired.lock().unwrap().contains(&"project?".to_owned()));
        sqlx::query("UPDATE projects SET archived_at=NULL WHERE id=$1").bind(project).execute(&state.pool).await?;
        Ok(())
    }
    .await;
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("STUDIO_DEPENDENCY_PREPARATION_URL");
        std::env::remove_var("STUDIO_DEPENDENCY_PREPARATION_TOKEN");
        std::env::remove_var("STUDIO_DEPENDENCY_RUNTIMES_JSON");
    }
    server.abort();
    result
}
