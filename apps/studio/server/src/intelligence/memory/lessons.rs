//! Lessons dreamed from private evidence stay private offers until their owner
//! explicitly shares one into a project. Sharing publishes an OKF lesson through the
//! existing knowledge publication path. Like every lesson it needs no accept: it is a
//! lesson to know for matching work, and only an accepted one binds like a method.
use super::{Caller, Channel, admit, document, dreaming::Lesson, store::Scope};
use crate::{
    AppState,
    error::{AppError, AppResult},
    knowledge_files::{self, Storage},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// Records deduplicated offers in the run's transaction. A lesson the owner already
/// declined or shared is not offered again.
pub(super) async fn offer(
    tx: &mut Transaction<'_, Postgres>,
    scope: Scope,
    run: Uuid,
    lessons: &[Lesson],
) -> AppResult<Vec<Uuid>> {
    let mut offers = Vec::new();
    for lesson in lessons {
        let id = Uuid::new_v4();
        let inserted: Option<Uuid> = sqlx::query_scalar("INSERT INTO memory_lesson_offers(id,org_id,owner_id,run_id,digest,title,body,applies_to,evidence_ids) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(org_id,owner_id,digest) DO NOTHING RETURNING id")
            .bind(id).bind(scope.org).bind(scope.owner).bind(run).bind(document::digest(&lesson.body))
            .bind(&lesson.title).bind(&lesson.body).bind(&lesson.applies_to).bind(&lesson.evidence)
            .fetch_optional(&mut **tx).await?;
        offers.extend(inserted);
    }
    Ok(offers)
}

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Share {
    operation_id: String,
    offer_id: Uuid,
    decision: String,
    #[serde(default)]
    project_id: Option<Uuid>,
}

fn slug(title: &str) -> String {
    let slug: String = document::normalize(title)
        .split(' ')
        .take(8)
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    if slug.is_empty() {
        "lesson".into()
    } else {
        slug
    }
}

fn render(offer: Uuid, title: &str, body: &str, applies_to: &[String]) -> AppResult<String> {
    #[derive(serde::Serialize)]
    struct Provenance {
        kind: &'static str,
        offer: Uuid,
        authorization: &'static str,
    }
    #[derive(serde::Serialize)]
    struct Extension<'a> {
        applies_to: &'a [String],
        // The ADR 0010 lesson contract: one capture yields one lesson. The offer is the
        // capture; its private evidence is never published, only this opaque reference.
        capture_id: &'a str,
        source: [&'a str; 1],
        provenance: Provenance,
        recorded: String,
    }
    #[derive(serde::Serialize)]
    struct Front<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        title: &'a str,
        supabuild: Extension<'a>,
    }
    let capture = format!("memory-lesson-offer:{offer}");
    let yaml = serde_yaml::to_string(&Front {
        kind: "lesson",
        title,
        supabuild: Extension {
            applies_to,
            recorded: chrono::Utc::now().format("%Y-%m-%d").to_string(),
            capture_id: &capture,
            source: [&capture],
            provenance: Provenance {
                kind: "private-memory-lesson",
                offer,
                authorization: "shared by its source owner",
            },
        },
    })
    .map_err(anyhow::Error::from)?;
    Ok(format!("---\n{yaml}---\n{}\n", body.trim_end()))
}

pub(super) async fn share(
    state: &AppState,
    caller: &Caller<'_>,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    let input: Share = serde_json::from_value(args.clone()).map_err(|_| {
        AppError::Invalid("Provide operationId, offerId, decision and projectId.".into())
    })?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    // Only the person decides on a private derivative, in Studio where offers are shown;
    // neither an agent turn nor a connected client shares for them.
    if !matches!(caller.channel, Channel::Browser) || !caller.private() {
        return Err(AppError::Forbidden);
    }
    let scope = caller.scope();
    let mut tx = state.pool.begin().await?;
    admit(&mut tx, caller).await?;
    if let Some(replay) =
        super::records::receipt(&mut tx, caller.ctx, "memory.lesson_share", args).await?
    {
        tx.commit().await?;
        return Ok(replay);
    }
    let row = sqlx::query("SELECT state,title,body,applies_to,digest FROM memory_lesson_offers WHERE id=$1 AND org_id=$2 AND owner_id=$3 FOR UPDATE")
        .bind(input.offer_id).bind(scope.org).bind(scope.owner).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if row.get::<String, _>("state") != "offered" {
        return Err(AppError::Conflict(
            "This lesson offer was already decided.".into(),
        ));
    }
    let result = match (input.decision.as_str(), input.project_id) {
        ("decline", None) => {
            sqlx::query("UPDATE memory_lesson_offers SET state='declined',body='',decided_at=now() WHERE id=$1")
                .bind(input.offer_id).execute(&mut *tx).await?;
            json!({"offerId":input.offer_id,"outcome":"declined","committed":true})
        }
        ("share", Some(project)) => {
            state
                .authz
                .check_in_tx(&mut tx, scope.owner, scope.org, project, "edit")
                .await?;
            let in_org: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id=$1 AND org_id=$2 AND kind='project')")
                .bind(project).bind(scope.org).fetch_one(&mut *tx).await?;
            if !in_org {
                return Err(AppError::NotFound);
            }
            let title: String = row.get("title");
            let body: String = row.get("body");
            let applies_to: Vec<String> = row.get("applies_to");
            // Deduplicate against the project's published corpus by normalized wording.
            let head = knowledge_files::head(state, project).await?;
            let mut existing = None;
            if head.is_some() {
                let snapshot =
                    knowledge_files::load_unchecked(state, project, head, storage).await?;
                let digest: String = row.get("digest");
                existing = snapshot.files.iter().find_map(|(id, _, content, _)| {
                    knowledge_files::okf::parse(content)
                        .ok()
                        .filter(|c| document::digest(&c.body) == digest)
                        .map(|_| *id)
                });
            }
            let (document_id, revision, outcome) = match existing {
                Some(id) => (id, head, "deduplicated"),
                None => {
                    let id = Uuid::new_v4();
                    let path = format!("lessons/{}-{}.md", slug(&title), &id.to_string()[..8]);
                    let content = render(input.offer_id, &title, &body, &applies_to)?;
                    let (revision, _) = knowledge_files::apply_system_tx(
                        state,
                        &mut tx,
                        project,
                        scope.owner,
                        &format!("memory-lesson:{}", input.offer_id),
                        None,
                        vec![(id, path, content)],
                        storage,
                    )
                    .await?;
                    (id, Some(revision), "published")
                }
            };
            sqlx::query("UPDATE memory_lesson_offers SET state='shared',body='',project_id=$2,document_id=$3,revision=$4,decided_at=now() WHERE id=$1")
                .bind(input.offer_id).bind(project).bind(document_id).bind(revision).execute(&mut *tx).await?;
            json!({"offerId":input.offer_id,"outcome":outcome,"projectId":project,"documentId":document_id,
                "revision":revision,"standing":"reference","committed":true,
                "note":"The lesson applies now: later work it matches gets it as a lesson to know. It does not bind like a decision."})
        }
        _ => {
            return Err(AppError::Invalid(
                "Share with a projectId, or decline without one.".into(),
            ));
        }
    };
    super::records::finish(
        &mut tx,
        caller.ctx,
        "memory.lesson_share",
        args,
        scope.org,
        &result,
    )
    .await?;
    tx.commit().await?;
    Ok(result)
}
