use super::*;
use axum::{Json, Router, extract::State, http::HeaderMap, routing::get};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Barrier;

struct Store {
    resource: Mutex<Value>,
    tokens: Mutex<Vec<String>>,
    barrier: Option<Barrier>,
    reads: AtomicUsize,
}
struct Fixture {
    inbox: Inbox,
    store: Arc<Store>,
    files: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fetch(State(store): State<Arc<Store>>, headers: HeaderMap) -> Json<Value> {
    store
        .tokens
        .lock()
        .unwrap()
        .push(headers["authorization"].to_str().unwrap().into());
    let resource = store.resource.lock().unwrap().clone();
    if let Some(barrier) = &store.barrier
        && store.reads.fetch_add(1, Ordering::SeqCst) < 2
    {
        barrier.wait().await;
    }
    Json(resource)
}
async fn put(
    State(store): State<Arc<Store>>,
    headers: HeaderMap,
    Json(mut value): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    store
        .tokens
        .lock()
        .unwrap()
        .push(headers["authorization"].to_str().unwrap().into());
    let mut resource = store.resource.lock().unwrap();
    if value["metadata"]["resourceVersion"] != resource["metadata"]["resourceVersion"] {
        return Err(StatusCode::CONFLICT);
    }
    let next = resource["metadata"]["resourceVersion"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap()
        + 1;
    value["metadata"]["resourceVersion"] = next.to_string().into();
    *resource = value.clone();
    Ok(Json(value))
}

async fn fixture(concurrent: bool) -> Fixture {
    let resource = json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{
        "name":NAME,"namespace":"team-demo","resourceVersion":"1"},
        "data":{"unrelated":"preserved"}});
    let store = Arc::new(Store {
        resource: Mutex::new(resource),
        tokens: Mutex::new(Vec::new()),
        barrier: concurrent.then(|| Barrier::new(2)),
        reads: AtomicUsize::new(0),
    });
    let route = "/api/v1/namespaces/team-demo/configmaps/system-update-inbox";
    let app = Router::new()
        .route(route, get(fetch).put(put))
        .with_state(store.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}{route}", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let files = tempfile::tempdir().unwrap();
    let token_file = files.path().join("token");
    tokio::fs::write(&token_file, "first-token").await.unwrap();
    let inbox = Inbox {
        client: Client::builder().redirect(Policy::none()).build().unwrap(),
        url,
        namespace: "team-demo".into(),
        token_file,
    };
    Fixture {
        inbox,
        store,
        files,
        task,
    }
}

#[tokio::test]
async fn hosted_requests_round_trip_with_scoped_credentials_and_receipts() {
    let fixture = fixture(false).await;
    let request = Request {
        id: uuid::Uuid::new_v4(),
        action: Action::Track {
            track: super::super::wire::Track::DeveloperPreview,
        },
    };
    fixture.inbox.submit(&request).await.unwrap();
    let value = serde_json::to_value(fixture.inbox.status().await.unwrap()).unwrap();
    assert_eq!(value["pending"], request.id.to_string());
    assert_eq!(value["supported_actions"], json!(SUPPORTED_ACTIONS));
    assert_eq!(
        fixture.store.resource.lock().unwrap()["data"]["unrelated"],
        "preserved"
    );
    assert_eq!(
        fixture.store.tokens.lock().unwrap().as_slice(),
        [
            "Bearer first-token",
            "Bearer first-token",
            "Bearer first-token"
        ]
    );
    // A lost response can retry the original request without replacing it.
    fixture.inbox.submit(&request).await.unwrap();
    let other = Request {
        id: uuid::Uuid::new_v4(),
        action: Action::Check {},
    };
    assert!(matches!(
        fixture.inbox.submit(&other).await,
        Err(AppError::Conflict(_))
    ));
    // The controller acknowledges the exact request and clears it atomically.
    {
        let mut resource = fixture.store.resource.lock().unwrap();
        resource["data"]
            .as_object_mut()
            .unwrap()
            .remove("request.json");
        resource["data"]["status.json"] = serde_json::to_string(&Status {
            request_id: Some(request.id),
            phase: "saved".into(),
            ..Status::default()
        })
        .unwrap()
        .into();
        resource["metadata"]["resourceVersion"] = "3".into();
    }
    tokio::fs::write(fixture.files.path().join("token"), "renewed-token")
        .await
        .unwrap();
    let value = serde_json::to_value(fixture.inbox.status().await.unwrap()).unwrap();
    assert!(value["pending"].is_null());
    assert_eq!(value["status"]["request_id"], request.id.to_string());
    assert_eq!(
        fixture.store.tokens.lock().unwrap().last().unwrap(),
        "Bearer renewed-token"
    );
}

#[tokio::test]
async fn concurrent_writers_cannot_replace_an_accepted_request() {
    let fixture = fixture(true).await;
    let first = Request {
        id: uuid::Uuid::new_v4(),
        action: Action::Check {},
    };
    let second = Request {
        id: uuid::Uuid::new_v4(),
        action: Action::Automatic {},
    };
    let (left, right) = tokio::join!(fixture.inbox.submit(&first), fixture.inbox.submit(&second));
    assert_ne!(left.is_ok(), right.is_ok());
    assert!(
        matches!(left, Err(AppError::Conflict(_))) || matches!(right, Err(AppError::Conflict(_)))
    );
    let stored: Request = record(&fixture.store.resource.lock().unwrap(), "request.json")
        .unwrap()
        .unwrap();
    assert_eq!(stored.id, if left.is_ok() { first.id } else { second.id });
}

#[tokio::test]
async fn unrelated_resources_and_unsupported_actions_are_rejected() {
    let fixture = fixture(false).await;
    let unsupported = Request {
        id: uuid::Uuid::new_v4(),
        action: Action::Schedule {
            schedule: super::super::wire::Schedule::default(),
        },
    };
    assert!(matches!(
        fixture.inbox.submit(&unsupported).await,
        Err(AppError::Invalid(_))
    ));
    assert!(fixture.store.tokens.lock().unwrap().is_empty());
    fixture.store.resource.lock().unwrap()["metadata"]["namespace"] = "team-other".into();
    assert!(fixture.inbox.status().await.is_err());
    for namespace in ["../secrets", "Team-demo", "team/demo", "-demo", "demo-", ""] {
        assert!(!valid_namespace(namespace));
    }
}
