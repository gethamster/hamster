//! Review of the bot's ambient engagement decisions (Settings → Integrations): an organization
//! admin reads each decision, with the message burst and what the bot did, and labels it. The
//! labels give the team precision at the thresholds (features/slack-and-teams-team-bots.md,
//! "Feedback loop and evals"). Same admin check as the app's settings.
use super::{Provider, setup};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, put},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row, postgres::PgRow};
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// What a label says. `helpful` and `not_helpful` judge a note the bot posted; the other two
/// judge a decision that stayed silent, so precision reads only from posted decisions.
const POSTED_LABELS: [&str; 2] = ["helpful", "not_helpful"];
const SILENT_LABELS: [&str; 2] = ["should_have_posted", "correct_silence"];
const OUTCOMES: [&str; 3] = ["vetoed", "decided", "failed"];
const NOTE_MAX_CHARS: usize = 1000;
const PAGE_DEFAULT: i64 = 20;
const PAGE_MAX: i64 = 50;
/// "Near a threshold" is within this distance of the engage threshold, where a wrong
/// threshold changes the outcome. Reviewing these first tunes the threshold fastest.
const NEAR_THRESHOLD: f64 = 0.1;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}/decisions",
            get(list),
        )
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}/decisions/{decision}",
            get(show),
        )
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}/decisions/{decision}/label",
            put(set_label).delete(clear_label),
        )
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
    posted: Option<bool>,
    outcome: Option<String>,
    /// `true` lists labelled decisions only, `false` unlabelled only.
    labelled: Option<bool>,
    near_threshold: Option<bool>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    limit: Option<i64>,
    /// The cursor: the `next` of the previous page.
    before_at: Option<DateTime<Utc>>,
    before_id: Option<Uuid>,
}

impl Filter {
    fn check(&self) -> AppResult<()> {
        if let Some(outcome) = &self.outcome
            && !OUTCOMES.contains(&outcome.as_str())
        {
            return Err(AppError::Invalid(
                "The outcome must be vetoed, decided or failed.".into(),
            ));
        }
        if self.before_at.is_some() != self.before_id.is_some() {
            return Err(AppError::Invalid(
                "Give both beforeAt and beforeId, as the last page returned them.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct LabelInput {
    label: String,
    #[serde(default)]
    note: Option<String>,
}

const SELECT: &str = "SELECT d.id, d.conversation_id, d.thread_id, d.outcome, d.should_engage, d.suggested_mode, d.posted, d.model, d.detail, d.excerpt, d.failure, d.created_at, \
    l.label, l.note, l.labelled_by, u.name AS labelled_by_name, l.labelled_at \
    FROM chat_decisions d \
    JOIN chat_installs i ON i.id=d.install_id \
    LEFT JOIN chat_decision_labels l ON l.decision_id=d.id \
    LEFT JOIN users u ON u.id=l.labelled_by \
    WHERE i.org_id=$1 AND i.provider=$2";

/// The filters shared by the list, as `$3..$9`.
const FILTERS: &str = " AND ($3::bool IS NULL OR d.posted=$3) \
    AND ($4::text IS NULL OR d.outcome=$4) \
    AND ($5::bool IS NULL OR (l.decision_id IS NOT NULL)=$5) \
    AND ($6::timestamptz IS NULL OR d.created_at>=$6) \
    AND ($7::timestamptz IS NULL OR d.created_at<$7) \
    AND ($8::bool IS NULL OR $8=false OR (CASE WHEN jsonb_typeof(d.detail->'engage_p')='number' AND jsonb_typeof(d.detail->'thresholds'->'engage')='number' \
        THEN abs((d.detail->>'engage_p')::float8-(d.detail->'thresholds'->>'engage')::float8)<=$9 ELSE false END))";

async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Query(filter): Query<Filter>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    page(&state.pool, org, provider, &filter).await.map(Json)
}

async fn page(pool: &PgPool, org: Uuid, provider: Provider, filter: &Filter) -> AppResult<Value> {
    filter.check()?;
    let limit = filter.limit.unwrap_or(PAGE_DEFAULT).clamp(1, PAGE_MAX);
    let sql = format!(
        "{SELECT}{FILTERS} AND ($10::timestamptz IS NULL OR (d.created_at,d.id)<($10::timestamptz,$11::uuid)) ORDER BY d.created_at DESC, d.id DESC LIMIT $12"
    );
    let rows = sqlx::query(&sql)
        .bind(org)
        .bind(provider.as_str())
        .bind(filter.posted)
        .bind(&filter.outcome)
        .bind(filter.labelled)
        .bind(filter.from)
        .bind(filter.to)
        .bind(filter.near_threshold)
        .bind(NEAR_THRESHOLD)
        .bind(filter.before_at)
        .bind(filter.before_id)
        .bind(limit + 1)
        .fetch_all(pool)
        .await?;
    let more = rows.len() as i64 > limit;
    let decisions: Vec<Value> = rows.iter().take(limit as usize).map(view).collect();
    let next = more
        .then(|| decisions.last())
        .flatten()
        .map(|last| json!({"beforeAt": last["createdAt"], "beforeId": last["id"]}));
    Ok(json!({
        "decisions": decisions,
        "next": next,
        "summary": summary(pool, org, provider, filter.from, filter.to).await?,
    }))
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider, decision)): Path<(Uuid, String, Uuid)>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    one(&state.pool, org, provider, decision).await.map(Json)
}

async fn one(pool: &PgPool, org: Uuid, provider: Provider, decision: Uuid) -> AppResult<Value> {
    let row = sqlx::query(&format!("{SELECT} AND d.id=$3"))
        .bind(org)
        .bind(provider.as_str())
        .bind(decision)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(view(&row))
}

async fn set_label(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider, decision)): Path<(Uuid, String, Uuid)>,
    Json(input): Json<LabelInput>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    label(&state.pool, org, provider, decision, user.user_id, input)
        .await
        .map(Json)
}

async fn label(
    pool: &PgPool,
    org: Uuid,
    provider: Provider,
    decision: Uuid,
    by: Uuid,
    input: LabelInput,
) -> AppResult<Value> {
    let current = one(pool, org, provider, decision).await?;
    let posted = current["posted"].as_bool().unwrap_or(false);
    let (fits, others) = if posted {
        (POSTED_LABELS, "a note the bot posted")
    } else {
        (SILENT_LABELS, "a decision to stay silent")
    };
    if !fits.contains(&input.label.as_str()) {
        return Err(AppError::Invalid(format!(
            "For {others}, the label is {} or {}.",
            fits[0], fits[1]
        )));
    }
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty());
    if note.is_some_and(|note| note.chars().count() > NOTE_MAX_CHARS) {
        return Err(AppError::Invalid(format!(
            "The note can be at most {NOTE_MAX_CHARS} characters."
        )));
    }
    sqlx::query(
        "INSERT INTO chat_decision_labels(decision_id,label,note,labelled_by) VALUES($1,$2,$3,$4) \
         ON CONFLICT (decision_id) DO UPDATE SET label=EXCLUDED.label, note=EXCLUDED.note, labelled_by=EXCLUDED.labelled_by, labelled_at=now()",
    )
    .bind(decision)
    .bind(&input.label)
    .bind(note)
    .bind(by)
    .execute(pool)
    .await?;
    one(pool, org, provider, decision).await
}

async fn clear_label(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider, decision)): Path<(Uuid, String, Uuid)>,
) -> AppResult<Json<Value>> {
    let provider = setup::admin(&state, &user, org, &provider).await?;
    // Reads first, so a decision of another organization is not found rather than cleared.
    one(&state.pool, org, provider, decision).await?;
    sqlx::query("DELETE FROM chat_decision_labels WHERE decision_id=$1")
        .bind(decision)
        .execute(&state.pool)
        .await?;
    one(&state.pool, org, provider, decision).await.map(Json)
}

/// Precision of the posted notes: of posted decisions an admin labelled, the share labelled
/// helpful. Silent decisions report how many were labelled and how many should have posted.
async fn summary(
    pool: &PgPool,
    org: Uuid,
    provider: Provider,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
) -> AppResult<Value> {
    let row = sqlx::query(
        "SELECT \
           count(*) FILTER (WHERE d.posted) AS posted, \
           count(*) FILTER (WHERE d.posted AND l.label IS NOT NULL) AS posted_labelled, \
           count(*) FILTER (WHERE d.posted AND l.label='helpful') AS helpful, \
           count(*) FILTER (WHERE NOT d.posted) AS silent, \
           count(*) FILTER (WHERE NOT d.posted AND l.label IS NOT NULL) AS silent_labelled, \
           count(*) FILTER (WHERE NOT d.posted AND l.label='should_have_posted') AS should_have_posted \
         FROM chat_decisions d JOIN chat_installs i ON i.id=d.install_id \
         LEFT JOIN chat_decision_labels l ON l.decision_id=d.id \
         WHERE i.org_id=$1 AND i.provider=$2 AND ($3::timestamptz IS NULL OR d.created_at>=$3) AND ($4::timestamptz IS NULL OR d.created_at<$4)",
    )
    .bind(org)
    .bind(provider.as_str())
    .bind(from)
    .bind(to)
    .fetch_one(pool)
    .await?;
    let count = |name: &str| row.get::<i64, _>(name);
    let (labelled, helpful) = (count("posted_labelled"), count("helpful"));
    Ok(json!({
        "posted": count("posted"),
        "postedLabelled": labelled,
        "helpful": helpful,
        // None until a posted decision is labelled: no label, no rate.
        "precision": (labelled > 0).then(|| helpful as f64 / labelled as f64),
        "silent": count("silent"),
        "silentLabelled": count("silent_labelled"),
        "shouldHavePosted": count("should_have_posted"),
    }))
}

/// One decision as the review page reads it: the burst, what the bot did and why, the label.
fn view(row: &PgRow) -> Value {
    let detail: Value = row.get("detail");
    let cite_id = detail["cite"].as_str();
    let candidates = detail["candidates"].as_array().cloned().unwrap_or_default();
    let cite = cite_id.and_then(|id| candidates.iter().find(|c| c["id"] == id));
    let labelled_at = row.get::<Option<DateTime<Utc>>, _>("labelled_at");
    let label = row.get::<Option<String>, _>("label").map(|label| {
        json!({
            "label": label,
            "note": row.get::<Option<String>, _>("note"),
            "labelledBy": row.get::<Option<Uuid>, _>("labelled_by"),
            "labelledByName": row.get::<Option<String>, _>("labelled_by_name"),
            "labelledAt": labelled_at,
        })
    });
    json!({
        "id": row.get::<Uuid, _>("id"),
        "createdAt": row.get::<DateTime<Utc>, _>("created_at"),
        "conversationId": row.get::<String, _>("conversation_id"),
        "threadId": row.get::<String, _>("thread_id"),
        "outcome": row.get::<String, _>("outcome"),
        "shouldEngage": row.get::<bool, _>("should_engage"),
        "suggestedMode": row.get::<Option<String>, _>("suggested_mode"),
        "posted": row.get::<bool, _>("posted"),
        "model": row.get::<Option<String>, _>("model"),
        "excerpt": row.get::<Option<String>, _>("excerpt"),
        "failure": row.get::<Option<String>, _>("failure"),
        "engageP": detail["engage_p"],
        "thresholds": detail["thresholds"],
        "reason": detail["reason"],
        "suppressedReason": detail["suppressed_reason"],
        "cite": cite,
        "candidates": candidates,
        "answers": detail["answers"],
        "post": detail["post"],
        "label": label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn decision(
        pool: &PgPool,
        install: Uuid,
        event: &str,
        outcome: &str,
        posted: bool,
        detail: Value,
        age: &str,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query(&format!("INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,posted,detail,excerpt,created_at) VALUES($1,$2,'C1','1.1',$3,'ambient_engagement',$4,$5,$6,'Person 1: hello',now()-interval '{age}')"))
            .bind(id).bind(install).bind(event).bind(outcome).bind(posted).bind(detail).execute(pool).await?;
        Ok(id)
    }

    fn input(label: &str) -> LabelInput {
        LabelInput {
            label: label.into(),
            note: Some("  looked right  ".into()),
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_decisions_list_filter_label_and_summarise_per_organization()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_decisions_review", |pool| async move {
            let (org, install) = super::super::worker::tests::install(&pool).await?;
            let (other_org, other_install) = super::super::worker::tests::install(&pool).await?;
            let user: Uuid = sqlx::query_scalar("INSERT INTO users(id,name) VALUES(gen_random_uuid(),'Reviewer') RETURNING id")
                .fetch_one(&pool).await?;
            let near = json!({"engage_p": 0.7, "thresholds": {"engage": 0.75, "reply": 0.8}, "cite": "doc-1",
                "candidates": [{"id": "doc-1", "title": "A decision", "score": 4.2}]});
            let far = json!({"engage_p": 0.2, "thresholds": {"engage": 0.75, "reply": 0.8}});
            let posted_a = decision(&pool, install, "E1", "decided", true, near.clone(), "3 hours").await?;
            let posted_b = decision(&pool, install, "E2", "decided", true, near, "2 hours").await?;
            let silent = decision(&pool, install, "E3", "decided", false, far, "1 hour").await?;
            let vetoed = decision(&pool, install, "E4", "vetoed", false, json!({"reason": "too_short"}), "30 minutes").await?;
            let foreign = decision(&pool, other_install, "E5", "vetoed", false, json!({}), "10 minutes").await?;
            let provider = Provider::Slack;

            // Newest first, scoped to the organization.
            let all = page(&pool, org, provider, &Filter::default()).await?;
            let ids: Vec<&str> = all["decisions"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
            assert_eq!(ids, [vetoed, silent, posted_b, posted_a].map(|id| id.to_string()).iter().map(String::as_str).collect::<Vec<_>>());
            assert!(one(&pool, org, provider, foreign).await.is_err(), "another organization's decision is not found");
            assert_eq!(one(&pool, other_org, provider, foreign).await?["id"], foreign.to_string());

            // Filters and paging.
            let pool_ref = &pool;
            let only = |f: Filter| async move { page(pool_ref, org, provider, &f).await.map(|v| v["decisions"].as_array().unwrap().len()) };
            assert_eq!(only(Filter { posted: Some(true), ..Default::default() }).await?, 2);
            assert_eq!(only(Filter { outcome: Some("vetoed".into()), ..Default::default() }).await?, 1);
            assert_eq!(only(Filter { near_threshold: Some(true), ..Default::default() }).await?, 2);
            assert_eq!(only(Filter { to: Some(Utc::now() - chrono::Duration::minutes(90)), ..Default::default() }).await?, 2);
            assert!(page(&pool, org, provider, &Filter { outcome: Some("bogus".into()), ..Default::default() }).await.is_err());
            let first = page(&pool, org, provider, &Filter { limit: Some(3), ..Default::default() }).await?;
            assert_eq!(first["decisions"].as_array().unwrap().len(), 3);
            let next = &first["next"];
            let second = page(&pool, org, provider, &Filter {
                limit: Some(3),
                before_at: Some(next["beforeAt"].as_str().unwrap().parse()?),
                before_id: Some(next["beforeId"].as_str().unwrap().parse()?),
                ..Default::default()
            }).await?;
            assert_eq!(second["decisions"][0]["id"], posted_a.to_string());
            assert!(second["next"].is_null());

            // Labels must fit the decision; a note is trimmed; relabelling replaces.
            assert!(label(&pool, org, provider, posted_a, user, input("correct_silence")).await.is_err());
            assert!(label(&pool, org, provider, silent, user, input("helpful")).await.is_err());
            assert!(label(&pool, other_org, provider, posted_a, user, input("helpful")).await.is_err());
            let labelled = label(&pool, org, provider, posted_a, user, input("helpful")).await?;
            assert_eq!(labelled["label"]["note"], "looked right");
            assert_eq!(labelled["label"]["labelledByName"], "Reviewer");
            assert_eq!(labelled["cite"]["title"], "A decision");
            label(&pool, org, provider, posted_b, user, input("not_helpful")).await?;
            label(&pool, org, provider, posted_b, user, input("helpful")).await?;
            label(&pool, org, provider, silent, user, input("should_have_posted")).await?;
            let too_long = LabelInput { label: "helpful".into(), note: Some("x".repeat(NOTE_MAX_CHARS + 1)) };
            assert!(label(&pool, org, provider, posted_a, user, too_long).await.is_err());

            let unlabelled = Filter { labelled: Some(false), ..Default::default() };
            assert_eq!(only(unlabelled).await?, 1);

            // Precision: of labelled posted decisions, the share labelled helpful.
            let s = &page(&pool, org, provider, &Filter::default()).await?["summary"];
            assert_eq!((s["posted"].as_i64(), s["postedLabelled"].as_i64(), s["helpful"].as_i64()), (Some(2), Some(2), Some(2)));
            assert_eq!(s["precision"].as_f64(), Some(1.0));
            assert_eq!((s["silent"].as_i64(), s["silentLabelled"].as_i64(), s["shouldHavePosted"].as_i64()), (Some(2), Some(1), Some(1)));
            label(&pool, org, provider, posted_b, user, input("not_helpful")).await?;
            let s = &page(&pool, org, provider, &Filter::default()).await?["summary"];
            assert_eq!(s["precision"].as_f64(), Some(0.5));
            // No label, no rate.
            assert!(page(&pool, other_org, provider, &Filter::default()).await?["summary"]["precision"].is_null());

            // Clearing a label leaves the decision unlabelled.
            sqlx::query("DELETE FROM chat_decision_labels WHERE decision_id=$1").bind(silent).execute(&pool).await?;
            assert!(one(&pool, org, provider, silent).await?["label"].is_null());
            Ok(())
        })
        .await
    }

    #[test]
    fn a_label_set_is_closed_and_split_by_whether_the_bot_posted() {
        let mut all: Vec<&str> = POSTED_LABELS.into_iter().chain(SILENT_LABELS).collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 4);
        let filter = Filter {
            before_at: Some(Utc::now()),
            ..Default::default()
        };
        assert!(filter.check().is_err(), "a half cursor is refused");
    }
}
