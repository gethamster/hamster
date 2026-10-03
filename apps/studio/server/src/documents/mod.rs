mod edits;
mod model;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{
        Path, Query, State, WebSocketUpgrade,
        ws::{Message as WsMessage, WebSocket},
    },
    http::{HeaderMap, header},
    response::Response,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
pub use edits::{apply_text_edit, apply_text_edit_operation};
use futures::SinkExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, broadcast};
use uuid::Uuid;
use yrs::{
    ReadTxn, Transact,
    sync::{Message, SyncMessage},
    updates::{decoder::Decode, encoder::Encode},
};

const MAX_UPDATE: usize = 1024 * 1024;
#[derive(Clone)]
pub struct DocumentHub {
    rooms: Arc<Mutex<HashMap<Uuid, broadcast::Sender<Vec<u8>>>>>,
}
impl DocumentHub {
    pub async fn new(_pool: PgPool) -> AppResult<Self> {
        Ok(Self {
            rooms: Arc::new(Mutex::new(HashMap::new())),
        })
    }
    async fn room(&self, id: Uuid) -> (broadcast::Sender<Vec<u8>>, broadcast::Receiver<Vec<u8>>) {
        let mut rooms = self.rooms.lock().await;
        let sender = rooms
            .entry(id)
            .or_insert_with(|| broadcast::channel(256).0)
            .clone();
        let receiver = sender.subscribe();
        (sender, receiver)
    }
    async fn broadcast(&self, id: Uuid, bytes: Vec<u8>) {
        if let Some(sender) = self.rooms.lock().await.get(&id) {
            let _ = sender.send(bytes);
        }
    }
    async fn remove_empty(&self, id: Uuid) {
        let mut rooms = self.rooms.lock().await;
        if rooms
            .get(&id)
            .is_some_and(|sender| sender.receiver_count() == 0)
        {
            rooms.remove(&id);
        }
    }
}
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/documents", post(create))
        .route("/api/v1/documents/{id}", get(get_document))
        .route("/api/v1/documents/{id}/connection", post(connection))
        .route("/api/v1/documents/{id}/sync", get(sync))
        .route(
            "/api/v1/documents/{id}/checkpoints",
            post(checkpoint).get(revisions),
        )
        .route(
            "/api/v1/documents/{id}/checkpoints/{checkpoint}",
            get(revision),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    org_id: Uuid,
    parent_id: Uuid,
    title: String,
    body: Option<String>,
    document: Option<Value>,
}
async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Create>,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            user.user_id,
            input.org_id,
            input.parent_id,
            "create",
        )
        .await?;
    let id = create_json_in_transaction(
        &mut tx,
        user.user_id,
        input.org_id,
        input.parent_id,
        &input.title,
        input.body.as_deref().unwrap_or(""),
        input.document.as_ref(),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(project(&state, user.user_id, id).await?))
}
pub async fn create_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    parent: Uuid,
    title: &str,
    body: &str,
) -> AppResult<Uuid> {
    create_json_in_transaction(tx, actor, org, parent, title, body, None).await
}
pub async fn create_json_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    parent: Uuid,
    title: &str,
    body: &str,
    document: Option<&Value>,
) -> AppResult<Uuid> {
    if title.trim().is_empty() || title.len() > 512 || body.len() > MAX_UPDATE {
        return Err(AppError::Invalid("Invalid document title or size.".into()));
    }
    let document = document
        .cloned()
        .unwrap_or_else(|| model::plain_document(body));
    if document.to_string().len() > MAX_UPDATE {
        return Err(AppError::Invalid("Document is too large.".into()));
    }
    let snapshot = model::initial_snapshot(&document)?;
    let id = Uuid::new_v4();
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1 AND org_id=$2")
            .bind(parent)
            .bind(org)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(AppError::NotFound)?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)").bind(id).bind(org).bind(project).bind(parent).bind(actor).bind(json!({"title":title,"body":body,"document":document})).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO documents(document_id,snapshot,initial_document) VALUES($1,$2,$3)")
        .bind(id)
        .bind(snapshot)
        .bind(document)
        .execute(&mut **tx)
        .await?;
    Ok(id)
}
async fn org(pool: &PgPool, id: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='document'")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)
}
async fn get_document(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    Ok(Json(project(&state, user.user_id, id).await?))
}
pub async fn project(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let org = org(&state.pool, id).await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, id, "read")
        .await?;
    let mut v = project_in_transaction(&mut tx, id).await?;
    let mut permissions = serde_json::Map::new();
    for action in ["read", "edit", "comment", "review", "approve"] {
        let allowed = state
            .authz
            .check_in_tx(&mut tx, actor, org, id, action)
            .await
            .is_ok();
        permissions.insert(action.to_owned(), json!(allowed));
    }
    v["permissions"] = Value::Object(permissions);
    tx.commit().await?;
    Ok(v)
}
pub async fn project_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> AppResult<Value> {
    let row=sqlx::query("SELECT r.data,r.version,d.sequence FROM resources r JOIN documents d ON d.document_id=r.id WHERE r.id=$1").bind(id).fetch_optional(&mut **tx).await?.ok_or(AppError::NotFound)?;
    let mut value: Value = row.get("data");
    value["id"] = json!(id);
    value["documentId"] = json!(id);
    value["version"] = json!(row.get::<i64, _>("version"));
    value["sequence"] = json!(row.get::<i64, _>("sequence"));
    Ok(value)
}
async fn load_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    lock: bool,
) -> AppResult<(yrs::Doc, i64)> {
    let query = if lock {
        "SELECT snapshot,snapshot_sequence,sequence FROM documents WHERE document_id=$1 FOR UPDATE"
    } else {
        "SELECT snapshot,snapshot_sequence,sequence FROM documents WHERE document_id=$1 FOR SHARE"
    };
    let row = sqlx::query(query)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AppError::NotFound)?;
    let updates:Vec<Vec<u8>>=sqlx::query_scalar("SELECT update_data FROM document_updates WHERE document_id=$1 AND sequence>$2 ORDER BY sequence").bind(id).bind(row.get::<i64,_>("snapshot_sequence")).fetch_all(&mut **tx).await?;
    Ok((
        model::load(&row.get::<Vec<u8>, _>("snapshot"), &updates)?,
        row.get("sequence"),
    ))
}
pub async fn checkpoint_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    document_id: Uuid,
    actor: Uuid,
) -> AppResult<Uuid> {
    let (doc, sequence) = load_in_tx(tx, document_id, true).await?;
    let (document, body) = model::projection(&doc);
    let snapshot = doc
        .transact()
        .encode_state_as_update_v1(&yrs::StateVector::default());
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO document_checkpoints(id,document_id,sequence,snapshot,document,body,actor_id) VALUES($1,$2,$3,$4,$5,$6,$7)").bind(id).bind(document_id).bind(sequence).bind(snapshot).bind(document).bind(body).bind(actor).execute(&mut **tx).await?;
    Ok(id)
}
async fn checkpoint(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let org = org(&state.pool, id).await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, id, "review")
        .await?;
    let checkpoint = checkpoint_in_transaction(&mut tx, id, user.user_id).await?;
    tx.commit().await?;
    Ok(Json(json!({"id":checkpoint,"documentId":id})))
}
pub(crate) async fn revisions(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    Ok(Json(list_revisions(&state, user.user_id, id).await?))
}

pub async fn list_revisions(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    let org = org(&state.pool, id).await?;
    state.authz.check(actor, org, id, "read").await?;
    let rows=sqlx::query("SELECT id,sequence,actor_id,created_at FROM document_checkpoints WHERE document_id=$1 ORDER BY created_at DESC LIMIT 100").bind(id).fetch_all(&state.pool).await?;
    Ok(json!(rows.iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"sequence":r.get::<i64,_>("sequence"),"actorId":r.get::<Uuid,_>("actor_id"),"createdAt":r.get::<chrono::DateTime<chrono::Utc>,_>("created_at")})).collect::<Vec<_>>()))
}
pub(crate) async fn revision(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, checkpoint)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        get_revision(&state, user.user_id, id, checkpoint).await?,
    ))
}

pub async fn get_revision(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    checkpoint: Uuid,
) -> AppResult<Value> {
    let org = org(&state.pool, id).await?;
    state.authz.check(actor, org, id, "read").await?;
    let row = sqlx::query(
        "SELECT document,body,sequence FROM document_checkpoints WHERE document_id=$1 AND id=$2",
    )
    .bind(id)
    .bind(checkpoint)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok(
        json!({"id":checkpoint,"documentId":id,"document":row.get::<Value,_>("document"),"body":row.get::<String,_>("body"),"sequence":row.get::<i64,_>("sequence")}),
    )
}
fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
async fn connection(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let org = org(&state.pool, id).await?;
    state.authz.check(user.user_id, org, id, "read").await?;
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| AppError::Unavailable("Document connection unavailable.".into()))?;
    let token = URL_SAFE_NO_PAD.encode(bytes);
    sqlx::query("DELETE FROM document_connection_grants WHERE expires_at<now()")
        .execute(&state.pool)
        .await?;
    sqlx::query("INSERT INTO document_connection_grants(token_hash,document_id,actor_id,session_id,expires_at) VALUES($1,$2,$3,$4,now()+interval '60 seconds')").bind(token_hash(&token)).bind(id).bind(user.user_id).bind(user.session_id).execute(&state.pool).await?;
    Ok(Json(
        json!({"url":format!("/api/v1/documents/{id}/sync?grant={token}"),"expiresIn":60}),
    ))
}
#[derive(Deserialize)]
struct Grant {
    grant: String,
}
async fn sync(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(grant): Query<Grant>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> AppResult<Response> {
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        != Some(state.config.public_origin.as_str())
        || grant.grant.len() != 43
    {
        return Err(AppError::Forbidden);
    }
    let consumed=sqlx::query("UPDATE document_connection_grants SET consumed_at=now() WHERE token_hash=$1 AND document_id=$2 AND actor_id=$3 AND session_id=$4 AND expires_at>now() AND consumed_at IS NULL RETURNING token_hash").bind(token_hash(&grant.grant)).bind(id).bind(user.user_id).bind(user.session_id).fetch_optional(&state.pool).await?;
    if consumed.is_none() {
        return Err(AppError::Unauthorized);
    }
    let org = org(&state.pool, id).await?;
    state.authz.check(user.user_id, org, id, "read").await?;
    Ok(ws
        .max_message_size(MAX_UPDATE)
        .on_upgrade(move |socket| serve(socket, state, user, id, org)))
}
async fn authorized(
    state: &AppState,
    user: CurrentUser,
    id: Uuid,
    org: Uuid,
    action: &str,
) -> AppResult<()> {
    let active = crate::auth::session_active(state, user.session_id, user.user_id).await?;
    if !active {
        return Err(AppError::Unauthorized);
    }
    state.authz.check(user.user_id, org, id, action).await
}
async fn serve(mut socket: WebSocket, state: AppState, user: CurrentUser, id: Uuid, org: Uuid) {
    let (room, mut receiver) = state.documents.room(id).await;
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    if let Ok(mut tx) = state.pool.begin().await {
        if let Ok((doc, _)) = load_in_tx(&mut tx, id, false).await {
            let start =
                Message::Sync(SyncMessage::SyncStep1(doc.transact().state_vector())).encode_v1();
            let _ = socket.send(WsMessage::Binary(start.into())).await;
        }
    }
    'connection: loop {
        tokio::select! {
         _=interval.tick()=>{if authorized(&state,user,id,org,"read").await.is_err(){break}},
         event=receiver.recv()=>{match event {Ok(bytes)=>{if authorized(&state,user,id,org,"read").await.is_err() || socket.send(WsMessage::Binary(bytes.into())).await.is_err(){break}},Err(broadcast::error::RecvError::Lagged(_))=>break,Err(_)=>break}},
         input=socket.recv()=>{let Some(Ok(input))=input else{break};match input {
          WsMessage::Binary(bytes)=>{if authorized(&state,user,id,org,"read").await.is_err(){break}match handle(&state,user,id,org,&bytes,&room).await {Ok(messages)=>{for bytes in messages{if socket.send(WsMessage::Binary(bytes.into())).await.is_err(){break 'connection}}},Err(e)=>{let _=socket.send(WsMessage::Binary(Message::Auth(Some(e.to_string())).encode_v1().into())).await;break}}},
          WsMessage::Close(_)=>break,WsMessage::Ping(bytes)=>{let _=socket.send(WsMessage::Pong(bytes)).await;},_=>{}
         }}
        }
    }
    let _ = socket.close().await;
    drop(receiver);
    state.documents.remove_empty(id).await;
}
async fn handle(
    state: &AppState,
    user: CurrentUser,
    id: Uuid,
    org: Uuid,
    bytes: &[u8],
    room: &broadcast::Sender<Vec<u8>>,
) -> AppResult<Vec<Vec<u8>>> {
    let message = Message::decode_v1(bytes)
        .map_err(|_| AppError::Invalid("Invalid document message.".into()))?;
    match message {
        Message::Sync(SyncMessage::SyncStep1(sv)) => {
            let mut tx = state.pool.begin().await?;
            state
                .authz
                .check_in_tx(&mut tx, user.user_id, org, id, "read")
                .await?;
            let (doc, _) = load_in_tx(&mut tx, id, false).await?;
            let response = Message::Sync(SyncMessage::SyncStep2(
                doc.transact().encode_state_as_update_v1(&sv),
            ))
            .encode_v1();
            tx.commit().await?;
            Ok(vec![response])
        }
        Message::Sync(SyncMessage::Update(update))
        | Message::Sync(SyncMessage::SyncStep2(update)) => {
            let ack = write_update(state, user.user_id, id, &update, None, true).await?;
            Ok(vec![ack])
        }

        Message::Awareness(mut update) => {
            if bytes.len() > 16384 {
                return Err(AppError::Invalid("Presence update too large.".into()));
            }
            if update.clients.len() > 1 {
                return Err(AppError::Invalid(
                    "Presence is limited to this editor.".into(),
                ));
            }
            let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
                .bind(user.user_id)
                .fetch_one(&state.pool)
                .await?;
            for entry in update.clients.values_mut() {
                let mut presence: Value = serde_json::from_str(&entry.json)
                    .map_err(|_| AppError::Invalid("Invalid editor presence.".into()))?;
                if presence.is_null() {
                    continue;
                }
                if !presence.is_object() {
                    return Err(AppError::Invalid("Invalid editor presence.".into()));
                }
                presence["user"] = json!({"id":user.user_id,"name":name,"color":"#6d65d8"});
                entry.json = presence.to_string().into();
            }
            let _ = room.send(Message::Awareness(update).encode_v1());
            Ok(vec![])
        }
        Message::AwarenessQuery => Ok(vec![]),
        _ => Err(AppError::Invalid("Unsupported document message.".into())),
    }
}

async fn write_update(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    update: &[u8],
    expected_version: Option<i64>,
    allow_noop_read: bool,
) -> AppResult<Vec<u8>> {
    let org = org(&state.pool, id).await?;
    let mut tx = state.pool.begin().await?;
    let (ack, changed) = write_update_in_transaction(
        state,
        &mut tx,
        actor,
        org,
        id,
        update,
        expected_version,
        allow_noop_read,
    )
    .await?;
    tx.commit().await?;
    if changed {
        state
            .documents
            .broadcast(
                id,
                Message::Sync(SyncMessage::Update(update.to_vec())).encode_v1(),
            )
            .await;
    }
    Ok(ack)
}

#[allow(clippy::too_many_arguments)]
async fn write_update_in_transaction(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
    update: &[u8],
    expected_version: Option<i64>,
    allow_noop_read: bool,
) -> AppResult<(Vec<u8>, bool)> {
    state.authz.check_in_tx(tx, actor, org, id, "read").await?;
    let (doc, sequence) = load_in_tx(tx, id, true).await?;
    let current_version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    if expected_version.is_some_and(|version| version != current_version) {
        return Err(AppError::Conflict(
            "The document changed. Read its current version before editing.".into(),
        ));
    }
    if !allow_noop_read {
        state.authz.check_in_tx(tx, actor, org, id, "edit").await?;
    }
    let before = doc
        .transact()
        .encode_state_as_update_v1(&yrs::StateVector::default());
    let update_decoded = yrs::Update::decode_v1(&update)
        .map_err(|_| AppError::Invalid("Invalid collaborative update.".into()))?;
    doc.transact_mut()
        .apply_update(update_decoded)
        .map_err(|_| AppError::Invalid("Collaborative update could not be applied.".into()))?;
    let next = sequence + 1;
    let (document, body) = model::projection(&doc);
    model::validate_document(&document)?;
    let snapshot = doc
        .transact()
        .encode_state_as_update_v1(&yrs::StateVector::default());
    if snapshot == before {
        let ack = Message::Custom(127, doc.transact().state_vector().encode_v1()).encode_v1();
        return Ok((ack, false));
    }
    state.authz.check_in_tx(tx, actor, org, id, "edit").await?;
    if snapshot.len() > MAX_UPDATE * 8 {
        return Err(AppError::Invalid(
            "Document exceeds the supported size.".into(),
        ));
    }
    sqlx::query("INSERT INTO document_updates(document_id,sequence,actor_id,update_data) VALUES($1,$2,$3,$4)").bind(id).bind(next).bind(actor).bind(&update).execute(&mut **tx).await?;
    if next % 64 == 0 {
        sqlx::query("UPDATE documents SET snapshot=$2,snapshot_sequence=$3 WHERE document_id=$1")
            .bind(id)
            .bind(snapshot)
            .bind(next)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM document_updates WHERE document_id=$1 AND sequence<=$2")
            .bind(id)
            .bind(next)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query("UPDATE documents SET sequence=$2,updated_at=now() WHERE document_id=$1")
        .bind(id)
        .bind(next)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE resources SET data=jsonb_set(jsonb_set(data,'{document}',$2),'{body}',$3),version=version+1,updated_at=now() WHERE id=$1").bind(id).bind(document).bind(json!(body)).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'document.update',$4)").bind(org).bind(actor).bind(id).bind(json!({"sequence":next})).execute(&mut **tx).await?;
    let ack = Message::Custom(127, doc.transact().state_vector().encode_v1()).encode_v1();
    Ok((ack, true))
}

/// The caller supplies an actor authenticated by the service capability boundary.
/// Deltas merge with human edits; whole-document replacement is intentionally absent.
pub async fn apply_update(
    state: &AppState,
    actor: Uuid,
    document: Uuid,
    update: &[u8],
    expected_version: Option<i64>,
) -> AppResult<Value> {
    if update.len() > MAX_UPDATE {
        return Err(AppError::Invalid("Document update is too large.".into()));
    }
    write_update(state, actor, document, update, expected_version, false).await?;
    project(state, actor, document).await
}
