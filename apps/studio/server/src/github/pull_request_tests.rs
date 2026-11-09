use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;

async fn reply(
    State(calls): State<Calls>,
    method: Method,
    Path(path): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    assert_eq!(headers["authorization"], "Bearer fixture-token");
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut calls = calls.lock().unwrap();
    let sha = |c: char| json!({"sha": c.to_string().repeat(40)});
    let ref_exists = calls
        .iter()
        .any(|(m, p, _)| m == "POST" && p.ends_with("git/refs"));
    // Two files make tree e…; one file, tree f….
    let tree = if body["tree"].as_array().map(Vec::len) == Some(2) {
        'e'
    } else {
        'f'
    };
    calls.push((method.to_string(), path.clone(), body));
    match (method.as_str(), path.as_str()) {
        ("POST", p) if p.ends_with("git/blobs") => {
            (StatusCode::CREATED, Json(sha('b'))).into_response()
        }
        ("POST", p) if p.ends_with("git/trees") => {
            (StatusCode::CREATED, Json(sha(tree))).into_response()
        }
        ("GET", p) if p.contains("git/ref/") && ref_exists => {
            Json(json!({"object": sha('c')})).into_response()
        }
        ("GET", p) if p.contains("git/commits/") => Json(json!({"tree": sha('e')})).into_response(),
        ("POST", p) if p.ends_with("git/commits") => {
            (StatusCode::CREATED, Json(sha('d'))).into_response()
        }
        ("POST", p) if p.ends_with("git/refs") => {
            (StatusCode::CREATED, Json(json!({"ref":"x"}))).into_response()
        }
        ("PATCH", p) if p.contains("git/refs/") => Json(json!({"ref":"x"})).into_response(),
        ("GET", "repos/owner/repo/pulls/92") => {
            Json(json!({"head":{"ref":"system/4ab24ef5-green","repo":{"id":7}},"body":null}))
                .into_response()
        }
        ("PATCH", "repos/owner/repo/pulls/92") => Json(json!({})).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn writes(calls: &Calls) -> Vec<(String, String)> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, _, _)| method != "GET")
        .map(|(method, path, _)| (method.clone(), path.clone()))
        .collect()
}

#[tokio::test]
async fn screenshots_are_stored_under_a_ref_and_shown_in_the_pull_request() {
    let calls = Calls::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .route("/{*path}", any(reply))
        .with_state(calls.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let app = GitHubApp {
        app_id: 1,
        slug: "fixture".into(),
        client_id: String::new(),
        client_secret: String::new(),
        private_key: jsonwebtoken::EncodingKey::from_secret(b"unused"),
        api: format!("http://{address}"),
        web: "https://github.com".into(),
        callback: None,
        http: reqwest::Client::new(),
    };
    let reference = "refs/system/screenshots/thread";
    let files: [(&str, &[u8]); 2] = [("before.png", b"one"), ("after.png", b"two")];
    let commit = app
        .store_files("fixture-token", "owner/repo", reference, "Shots", &files)
        .await
        .unwrap();
    assert_eq!(commit, "d".repeat(40));
    {
        let calls = calls.lock().unwrap();
        let bodies: Vec<&Value> = calls.iter().map(|(_, _, body)| body).collect();
        assert_eq!(bodies[0], &json!({"content":"b25l","encoding":"base64"}));
        assert_eq!(bodies[1]["content"], "dHdv");
        assert_eq!(
            bodies[2]["tree"],
            json!([
                {"path":"before.png","mode":"100644","type":"blob","sha":"b".repeat(40)},
                {"path":"after.png","mode":"100644","type":"blob","sha":"b".repeat(40)}
            ])
        );
        assert_eq!(
            calls[3].1,
            "repos/owner/repo/git/ref/system/screenshots/thread"
        );
        // A parentless commit: nothing of the repository's history comes with it.
        assert_eq!(bodies[4]["parents"], json!([]));
        assert_eq!(bodies[5], &json!({"ref": reference, "sha": "d".repeat(40)}));
        assert_eq!(calls.len(), 6);
    }
    // A retry with the same files keeps the ref's commit: no new commit, no ref move.
    let before = writes(&calls).len();
    let again = app
        .store_files("fixture-token", "owner/repo", reference, "Shots", &files)
        .await
        .unwrap();
    assert_eq!(again, "c".repeat(40));
    let new: Vec<_> = writes(&calls).split_off(before);
    assert!(
        new.iter()
            .all(|(_, path)| path.ends_with("git/blobs") || path.ends_with("git/trees")),
        "{new:?}"
    );
    // Different files move the existing ref to a new commit.
    app.store_files(
        "fixture-token",
        "owner/repo",
        reference,
        "Shots",
        &files[1..],
    )
    .await
    .unwrap();
    {
        let calls = calls.lock().unwrap();
        let (method, path, body) = calls.last().unwrap();
        assert_eq!(
            (method.as_str(), path.as_str()),
            (
                "PATCH",
                "repos/owner/repo/git/refs/system/screenshots/thread"
            )
        );
        assert_eq!(body, &json!({"sha": "d".repeat(40), "force": true}));
    }
    let pull = app
        .pull_request("fixture-token", "owner/repo", 92)
        .await
        .unwrap();
    assert_eq!(
        (
            pull.head_ref.as_str(),
            pull.head_repository,
            pull.body.as_str()
        ),
        ("system/4ab24ef5-green", 7, "")
    );
    app.set_pull_request_body("fixture-token", "owner/repo", 92, "Body")
        .await
        .unwrap();
    assert_eq!(
        calls.lock().unwrap().last().unwrap().2,
        json!({"body":"Body"})
    );
    assert_eq!(
        app.file_url("owner/repo", &commit, "after.png"),
        format!("https://github.com/owner/repo/blob/{commit}/after.png?raw=true")
    );
    server.abort();
}
