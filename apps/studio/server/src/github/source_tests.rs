use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::get,
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

#[tokio::test]
async fn only_final_merges_for_the_selected_repository_and_branch_are_observed() {
    async fn reply(
        State(mode): State<Arc<AtomicU8>>,
        Path(path): Path<String>,
        headers: HeaderMap,
    ) -> Json<Value> {
        assert_eq!(headers["authorization"], "Bearer fixture-token");
        let commit = "a".repeat(40);
        if path.ends_with("branches/main") {
            return Json(json!({"commit":{"sha":commit}}));
        }
        if path.contains("/pulls") {
            let mode = mode.load(Ordering::Relaxed);
            return Json(
                json!([{"number":6,"merged_at":if mode==1 {Value::Null}else{json!("2026-11-04T05:00:39Z")},"merge_commit_sha":if mode==2{"c".repeat(40)}else{commit},"base":{"ref":if mode==3{"other"}else{"main"},"repo":{"id":if mode==4{2}else{1}}}}]),
            );
        }
        Json(json!({"sha":commit,"tree":{"sha":"b".repeat(40)}}))
    }
    let mode = Arc::new(AtomicU8::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .route("/{*path}", get(reply))
        .with_state(mode.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let app = GitHubApp {
        app_id: 1,
        slug: "fixture".into(),
        client_id: String::new(),
        client_secret: String::new(),
        private_key: jsonwebtoken::EncodingKey::from_secret(b"unused"),
        api: format!("http://{address}"),
        web: String::new(),
        http: reqwest::Client::new(),
    };
    let repository = Repository {
        id: 1,
        full_name: "owner/repo".into(),
        default_branch: "main".into(),
        private: true,
    };
    let observed = app
        .read_merged_revision("fixture-token", &repository, "main")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(observed.commit_sha, "a".repeat(40));
    assert_eq!(observed.tree_sha, "b".repeat(40));
    assert_eq!(observed.pull_request, 6);
    for value in 1..=4 {
        mode.store(value, Ordering::Relaxed);
        assert!(
            app.read_merged_revision("fixture-token", &repository, "main")
                .await
                .unwrap()
                .is_none()
        );
    }
    server.abort();
}
