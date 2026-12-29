//! The Review modal opened from a Home row: a summary, evidence images and the thread's last
//! events, ending in a link to Hamster. It holds no Approve or Reject: a change is decided from
//! its row's menu.
use super::super::{AppState, Install, Member, cut, grant, id, plain, word};
use super::blocks::{escape, strip};
use super::images;
use super::model::{age, freshness, thread_status, thread_step};
use crate::{
    chat::worker,
    error::{AppError, AppResult},
    media::{self, TargetRef},
    system_mcp::links,
};
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

/// Evidence images shown at most, and the largest one uploaded.
const IMAGES: usize = 3;
const IMAGE_BYTES: u64 = 8 * 1024 * 1024;
const EVENTS: i64 = 5;
/// A slower image is left out, so it never holds up the form.
const EVIDENCE_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

fn mrkdwn(text: &str) -> Value {
    json!({"type":"mrkdwn","text":system_secret_redact::redact_secrets(text),"verbatim":true})
}

fn modal(title: &str, mut blocks: Vec<Value>, url: &str) -> Value {
    blocks.push(json!({"type":"divider"}));
    blocks.push(
        json!({"type":"actions","elements":[{"type":"button","action_id":super::blocks::OPEN,
        "style":"primary","text":plain("Open in Hamster"),"url":url,"value":"review"}]}),
    );
    blocks.truncate(100);
    json!({"type":"modal","title":plain(&cut(title, 24)),"close":plain("Close"),"blocks":blocks})
}

async fn readable(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<()> {
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources r WHERE r.id=$3 AND r.org_id=$1 AND r.project_id=$4
            AND r.id IN (SELECT id FROM authz_permitted_resources($1,$2,ARRAY[$3]::uuid[],'read') allowed(id)))",
    )
    .bind(org)
    .bind(actor)
    .bind(thread)
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    allowed.then_some(()).ok_or(AppError::NotFound)
}

/// The thread's Our Git submissions as media targets, so evidence attached only to a change
/// shows with its thread, as Home's evidence count counts it.
pub(super) async fn submission_targets(state: &AppState, thread: Uuid) -> Vec<TargetRef> {
    submission_targets_for_threads(state, &[thread])
        .await
        .remove(&thread)
        .unwrap_or_default()
}

/// Batched version of [`submission_targets`] for many threads at once (up to 10 newest per thread).
pub(super) async fn submission_targets_for_threads(
    state: &AppState,
    threads: &[Uuid],
) -> HashMap<Uuid, Vec<TargetRef>> {
    if threads.is_empty() {
        return HashMap::new();
    }
    let rows = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT thread_id, id FROM (
            SELECT thread_id, id,
                   ROW_NUMBER() OVER (PARTITION BY thread_id ORDER BY created_at DESC) AS rn
            FROM source_submissions
            WHERE thread_id = ANY($1)
         ) ranked
         WHERE rn <= 10
         ORDER BY thread_id, rn",
    )
    .bind(threads)
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    let mut by_thread: HashMap<Uuid, Vec<TargetRef>> = HashMap::new();
    for (thread_id, submission_id) in rows {
        by_thread
            .entry(thread_id)
            .or_default()
            .push(TargetRef::Change(format!("submission:{submission_id}")));
    }
    by_thread
}

fn decode_sha256(hex_str: &str) -> Option<[u8; 32]> {
    let mut sha = [0u8; 32];
    hex::decode_to_slice(hex_str, &mut sha).ok()?;
    Some(sha)
}

/// Returns the already-uploaded Slack file id for `resolved` if its SHA-256 is remembered for
/// `install_id`, avoiding an object-storage read.
fn cached_slack_image(install_id: Uuid, resolved: &media::SlackImageObject) -> Option<String> {
    let sha = decode_sha256(resolved.object.sha256())?;
    images::remembered(&(install_id, sha))
}

/// The targets in order, each once (a change row's change is also one of its thread's
/// submissions).
pub(super) fn unique(targets: Vec<TargetRef>) -> Vec<TargetRef> {
    let mut kept: Vec<TargetRef> = Vec::with_capacity(targets.len());
    for target in targets {
        if !kept.contains(&target) {
            kept.push(target);
        }
    }
    kept
}

/// Uploads up to [`IMAGES`] images attached to `targets`, as image blocks.
async fn evidence(
    state: &AppState,
    install: &Install,
    org: Uuid,
    actor: Uuid,
    project: Uuid,
    targets: &[TargetRef],
) -> Vec<Value> {
    evidence_files(state, install, org, actor, project, targets, IMAGES)
        .await
        .into_iter()
        .map(|(file, caption)| {
            let mut block = images::block(&file, &caption);
            block["title"] = plain(&cut(&caption, 200));
            block
        })
        .collect()
}

/// Uploads the newest `limit` images attached to `targets` the member may see, as Slack
/// file ids with their captions. Uploads are cached, so Home's previews make the Review
/// form's images ready before it opens.
pub(super) async fn evidence_files(
    state: &AppState,
    install: &Install,
    org: Uuid,
    actor: Uuid,
    project: Uuid,
    targets: &[TargetRef],
    limit: usize,
) -> Vec<(String, String)> {
    let mut shown = Vec::new();
    for target in targets {
        match media::on_target(state, actor, org, project, target).await {
            Ok(items) => shown.extend(items.into_iter().map(|s| s.media)),
            Err(error) => tracing::info!(%error, "Slack review has no media for a target"),
        }
    }
    shown.retain(|m| matches!(m.kind, media::Kind::Image | media::Kind::Html));
    shown.reverse(); // the newest evidence first
    first_usable(shown, limit, |item| async move {
        let caption = if item.caption.trim().is_empty() {
            "Evidence".to_owned()
        } else {
            item.caption.clone()
        };
        let resolved = match media::slack_image_object(state, &item).await {
            Ok(resolved) => resolved,
            Err(error) => {
                tracing::info!(%error, "Slack review skipped an evidence image");
                return None;
            }
        };
        if let Some(file) = cached_slack_image(install.id, &resolved) {
            return Some((file, caption));
        }
        let streamed = match media::stream_slack_image_object(item.id, &resolved).await {
            Ok(s) if s.size <= IMAGE_BYTES => s,
            Ok(_) => return None,
            Err(error) => {
                tracing::info!(%error, "Slack review skipped an evidence image");
                return None;
            }
        };
        let content_type = streamed.media_type.as_str();
        let Ok(chunks) = streamed.stream.try_collect::<Vec<_>>().await else {
            return None;
        };
        let bytes: Vec<u8> = chunks.concat();
        let name = format!(
            "evidence-{}.{}",
            item.id,
            if content_type.contains("png") {
                "png"
            } else {
                "jpg"
            }
        );
        match images::file(
            &install.token,
            install.id,
            bytes,
            &name,
            content_type,
            &caption,
        )
        .await
        {
            Ok(file) => Some((file, caption)),
            Err(error) => {
                tracing::warn!(%error, "Slack review evidence was not uploaded");
                None
            }
        }
    })
    .await
}

/// Loads `items` in order until `limit` of them load, skipping any that don't (an HTML page
/// without a poster, an image over the size limit, a failed upload), so a skipped item never
/// takes the place of a later usable one.
async fn first_usable<T, O, F, Fut>(items: Vec<T>, limit: usize, mut load: F) -> Vec<O>
where
    F: FnMut(T) -> Fut,
    Fut: std::future::Future<Output = Option<O>>,
{
    let mut loaded = Vec::new();
    for item in items {
        if loaded.len() >= limit {
            break;
        }
        if let Some(found) = load(item).await {
            loaded.push(found);
        }
    }
    loaded
}

/// The thread's last few messages `actor` may read, newest last, as context lines. A message in
/// a discussion or on a document, or one forwarded from another conversation, shows only to
/// someone who may read that place, as on the thread's own page.
pub(super) async fn events(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
) -> AppResult<Vec<Value>> {
    let places: Vec<(Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT DISTINCT context_id,provenance->>'sourceId' FROM workspace_messages
          WHERE thread_id=$1 AND (context_id IS NOT NULL OR provenance->>'sourceId' IS NOT NULL)",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    let source = |raw: &str| Uuid::parse_str(raw).ok();
    let mut ids: Vec<Uuid> = places
        .iter()
        .flat_map(|(context, from)| [*context, from.as_deref().and_then(source)])
        .flatten()
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let mut open = std::collections::HashSet::new();
    for chunk in ids.chunks(500) {
        open.extend(
            state
                .authz
                .filter_visible(actor, org, chunk.to_vec(), "read")
                .await?,
        );
    }
    let contexts: Vec<Uuid> = places
        .iter()
        .filter_map(|(context, _)| *context)
        .filter(|context| open.contains(context))
        .collect();
    let closed_sources: Vec<String> = places
        .into_iter()
        .filter_map(|(_, from)| from)
        .filter(|from| source(from).is_some_and(|id| !open.contains(&id)))
        .collect();
    let rows: Vec<(String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT * FROM (SELECT u.name, m.text, m.created_at FROM workspace_messages m JOIN users u ON u.id=m.author_id
          WHERE m.thread_id=$1 AND (m.context_id IS NULL OR m.context_id=ANY($3))
            AND NOT coalesce(m.provenance->>'sourceId','')=ANY($4)
          ORDER BY m.created_at DESC, m.id DESC LIMIT $2) recent ORDER BY created_at",
    )
    .bind(thread)
    .bind(EVENTS)
    .bind(&contexts)
    .bind(&closed_sources)
    .fetch_all(&state.pool)
    .await?;
    let now = Utc::now();
    Ok(rows
        .into_iter()
        .map(|(name, text, at)| {
            let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
            json!({"type":"context","elements":[mrkdwn(&format!(
                "*{}*  ·  {} ago\n{}", escape(&name), age(at, now).replace("just now", "moments"), escape(&cut(line, 280))))]})
        })
        .collect())
}

async fn thread_review(
    state: &AppState,
    install: &Install,
    grant: &crate::agent_access::Grant,
    thread: Uuid,
    change: Option<&str>,
) -> AppResult<Value> {
    let (org, actor, project) = (grant.org_id, grant.actor_id, grant.project_id);
    readable(state, org, actor, project, thread).await?;
    let mut tx = state.pool.begin().await?;
    let mut summaries = crate::workspace::summaries_in_tx(state, &mut tx, actor, &[thread]).await?;
    tx.commit().await?;
    crate::team_work::status::add_to_summaries(state, actor, &mut summaries).await;
    let origin = state.config.origin();
    let (detail, listed) = tokio::join!(
        async {
            crate::source::change_for_actor(state, actor, org, project, change?)
                .await
                .ok()
        },
        crate::source::changes_as_member(state, grant, &[], Some(40), None),
    );
    // The same words as its row on Home, from the same list. Without it the stored ones stay.
    if let Ok(mut listed) = listed {
        if let Some(changes) = listed["changes"].as_array_mut() {
            changes.retain(|listed| id(&listed["threadId"]) == Some(thread));
        }
        crate::source::read_listed_checks(state, grant, &mut listed).await;
        // The opened change was read in full, also when the list is too long or too slow for it.
        if let (Some(detail), Some(changes)) = (&detail, listed["changes"].as_array_mut()) {
            changes.retain(|listed| listed["id"] != detail["id"]);
            let mut opened = detail.clone();
            opened["threadId"] = json!(thread);
            changes.push(opened);
        }
        crate::team_work::name_listed_checks(state, actor, &listed, summaries.iter_mut()).await;
    }
    let summary = summaries.into_iter().next().ok_or(AppError::NotFound)?;
    let title = word(&summary["title"]).unwrap_or("Thread");
    let stage_words = word(&summary["stage"]).unwrap_or("Open");
    let (stage, stalled) = thread_step(&summary);
    let mut blocks = vec![
        json!({"type":"header","text":plain(&cut(title, 150))}),
        json!({"type":"context","elements":[mrkdwn(&strip(stage, thread_status(&summary, stage, stalled)))]}),
    ];
    let mut facts = vec![format!("*{}*", escape(stage_words))];
    if let Some(label) = crate::team_work::status::closed_label(&summary["teamWork"]["attention"]) {
        facts.insert(0, format!("*{label}*"));
    }
    if let Some(owner) = word(&summary["creator"]) {
        facts.push(format!("owner {}", escape(owner)));
    }
    if let Some(at) = word(&summary["updatedAt"]).and_then(|t| t.parse::<DateTime<Utc>>().ok()) {
        facts.push(freshness(at, Utc::now()));
    }
    blocks.push(json!({"type":"context","elements":[mrkdwn(&facts.join("  ·  "))]}));
    let brief = word(&summary["brief"])
        .filter(|b| *b != title)
        .unwrap_or("");
    let mut targets = vec![TargetRef::Thread(thread)];
    let url = if let Some(change) = change {
        if let Some(detail) = &detail {
            blocks.extend(crate::chat::card_render::verdict::review_blocks(
                origin, detail,
            ));
            if let Some(description) = word(&detail["description"]) {
                blocks.push(
                    json!({"type":"section","text":mrkdwn(&escape(&cut(description, 2500)))}),
                );
            }
            let files = detail["files"].as_array().map(Vec::len).unwrap_or(0);
            let (adds, dels) =
                detail["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .fold((0, 0), |(a, d), f| {
                        (
                            a + f["additions"].as_i64().unwrap_or(0),
                            d + f["deletions"].as_i64().unwrap_or(0),
                        )
                    });
            let checks = detail["checks"].as_array().map(Vec::len).unwrap_or(0);
            let branch = word(&detail["branch"]).unwrap_or("");
            let base = word(&detail["baseBranch"]).unwrap_or("main");
            blocks.push(json!({"type":"section","fields":[
                mrkdwn(&format!("*Branch*\n`{}` → `{}`", escape(branch), escape(base))),
                mrkdwn(&format!("*Diff*\n{files} {}  +{adds} −{dels}", if files == 1 { "file" } else { "files" })),
                mrkdwn(&format!("*Checks*\n{}", if checks == 0 { "none reported".to_owned() } else { format!("{checks} reported") })),
                mrkdwn(&format!("*State*\n{}", escape(word(&detail["state"]).unwrap_or("open")))),
            ]}));
        }
        targets.push(TargetRef::Change(change.to_owned()));
        links::change(origin, project, change)
    } else {
        links::thread(origin, &thread.to_string())
    };
    if change.is_none() && !brief.is_empty() {
        blocks.push(json!({"type":"section","text":mrkdwn(&escape(&cut(brief, 2500)))}));
    }
    targets.extend(submission_targets(state, thread).await);
    let targets = unique(targets);
    let pictures = tokio::time::timeout(
        EVIDENCE_LIMIT,
        evidence(state, install, org, actor, project, &targets),
    )
    .await
    .unwrap_or_else(|_| {
        tracing::warn!("Slack form shown without its slow evidence images");
        Vec::new()
    });
    if !pictures.is_empty() {
        blocks.push(json!({"type":"context","elements":[mrkdwn("*EVIDENCE*")]}));
        blocks.extend(pictures);
    }
    let recent = events(state, org, actor, thread).await?;
    if !recent.is_empty() {
        blocks.push(json!({"type":"context","elements":[mrkdwn("*LATEST ON THE THREAD*")]}));
        blocks.extend(recent);
    }
    Ok(modal("Review", blocks, &url))
}

async fn decision_review(
    state: &AppState,
    grant: &crate::agent_access::Grant,
    document: Uuid,
    revision: Uuid,
) -> AppResult<Value> {
    let found = worker::run(
        state,
        grant,
        "knowledge.get",
        json!({"id":document,"revision":revision}),
    )
    .await?;
    let doc = &found["document"];
    let title = word(&doc["title"]).unwrap_or("Decision");
    let content = word(&doc["content"]).unwrap_or("");
    let body = crate::knowledge_files::okf::split(content)
        .map(|(_, body)| body)
        .unwrap_or_else(|_| content.to_owned());
    let mut blocks = vec![json!({"type":"header","text":plain(&cut(title, 150))})];
    let standing = word(&doc["standing"]).unwrap_or("proposed");
    let by = word(&found["proposedBy"]["actor"])
        .map(|name| format!("  ·  by {}", escape(name)))
        .unwrap_or_default();
    blocks.push(json!({"type":"context","elements":[mrkdwn(&format!("*Decision*  ·  {}{by}", escape(standing)))]}));
    if let Some(rationale) = word(&doc["rationale"]) {
        blocks.push(
            json!({"type":"section","text":mrkdwn(&format!("_{}_", escape(&cut(rationale, 600))))}),
        );
    }
    blocks.push(
        json!({"type":"section","text":mrkdwn(&escape(&cut(&decision_text(&body, title), 2800)))}),
    );
    let url = links::document(
        state.config.origin(),
        grant.project_id,
        &document.to_string(),
    );
    Ok(modal("Review decision", blocks, &url))
}

/// The decision body as Slack text: without the heading that repeats the title, and with
/// other Markdown headings shown as bold lines.
fn decision_text(body: &str, title: &str) -> String {
    body.trim()
        .lines()
        .skip_while(|line| {
            line.trim().trim_start_matches('#').trim() == title || line.trim().is_empty()
        })
        .map(|line| match line.trim_start().strip_prefix('#') {
            Some(rest) => format!("*{}*", rest.trim_start_matches('#').trim()),
            None => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Builds the modal for the row named by the clicked button.
pub(in crate::chat::slack::views) async fn form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    raw: &Value,
) -> AppResult<Value> {
    let previous = word(&raw["view"]["private_metadata"])
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_default();
    let project = id(&previous["project"]).ok_or(AppError::Forbidden)?;
    let grant = grant(state, install.id, user, project, person.connection).await?;
    let key = word(&raw["actions"][0]["value"]).ok_or(AppError::Forbidden)?;
    let (kind, rest) = key.split_once(':').ok_or(AppError::Forbidden)?;
    let (org, actor) = (grant.org_id, grant.actor_id);
    match kind {
        "t" | "s" => {
            let thread = rest.parse().map_err(|_| AppError::Forbidden)?;
            thread_review(state, install, &grant, thread, None).await
        }
        "c" => {
            let detail = crate::source::change_for_actor(state, actor, org, project, rest).await?;
            let thread = id(&detail["threadId"]).ok_or(AppError::NotFound)?;
            thread_review(state, install, &grant, thread, Some(rest)).await
        }
        "d" => {
            let (doc, revision) = rest.split_once(':').ok_or(AppError::Forbidden)?;
            let doc = doc.parse().map_err(|_| AppError::Forbidden)?;
            let revision = revision.parse().map_err(|_| AppError::Forbidden)?;
            decision_review(state, &grant, doc, revision).await
        }
        _ => Err(AppError::Forbidden),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_slack_image_hits_pre_stream_for_png_webp_and_html_previews() {
        let install = Uuid::new_v4();
        let orig_sha = "11".repeat(32);
        let preview_sha = "22".repeat(32);
        let make_ref = |sha: &str| -> crate::knowledge_files::storage::ObjectRef {
            serde_json::from_value(json!({
                "store": "s3",
                "key": format!("k/{sha}"),
                "version": "v1",
                "sha256": sha,
            }))
            .expect("object ref")
        };
        let make_item = |media_type: media::MediaType,
                         size: i64,
                         object: Option<&str>,
                         preview: Option<&str>| media::Item {
            id: Uuid::new_v4(),
            org: Uuid::new_v4(),
            project: Uuid::new_v4(),
            uploader: Uuid::new_v4(),
            kind: media_type.kind(),
            media_type,
            size,
            sha256: orig_sha.clone(),
            width: Some(100),
            height: Some(100),
            caption: "Evidence".into(),
            poster: None,
            state: media::State::Ready,
            created_at: Utc::now(),
            ready_at: Some(Utc::now()),
            object: object.map(make_ref),
            preview_object: preview.map(make_ref),
        };

        let orig_bytes = decode_sha256(&orig_sha).unwrap();
        let preview_bytes = decode_sha256(&preview_sha).unwrap();
        images::remember((install, orig_bytes), "F_ORIG");
        images::remember((install, preview_bytes), "F_PREVIEW");

        // PNG uses original object.
        let png = make_item(
            media::MediaType::Png,
            1024,
            Some(&orig_sha),
            Some(&preview_sha),
        );
        let resolved_png = media::direct_slack_image_object(&png).expect("png object");
        assert_eq!(resolved_png.media_type, media::MediaType::Png);
        assert_eq!(
            cached_slack_image(install, &resolved_png).as_deref(),
            Some("F_ORIG")
        );

        // WebP with preview uses preview_object (JPEG) even when original size > IMAGE_BYTES.
        let webp = make_item(
            media::MediaType::Webp,
            (IMAGE_BYTES + 1024) as i64,
            Some(&orig_sha),
            Some(&preview_sha),
        );
        let resolved_webp = media::direct_slack_image_object(&webp).expect("webp preview");
        assert_eq!(resolved_webp.media_type, media::MediaType::Jpeg);
        assert_eq!(
            cached_slack_image(install, &resolved_webp).as_deref(),
            Some("F_PREVIEW")
        );

        // HTML with preview_object uses preview_object (JPEG) even when original size > IMAGE_BYTES.
        let html = make_item(
            media::MediaType::Html,
            (IMAGE_BYTES + 1024) as i64,
            Some(&orig_sha),
            Some(&preview_sha),
        );
        let resolved_html = media::direct_slack_image_object(&html).expect("html preview");
        assert_eq!(resolved_html.media_type, media::MediaType::Jpeg);
        assert_eq!(
            cached_slack_image(install, &resolved_html).as_deref(),
            Some("F_PREVIEW")
        );

        // Video is skipped.
        let video = make_item(
            media::MediaType::Mp4,
            1024,
            Some(&orig_sha),
            Some(&preview_sha),
        );
        assert!(media::direct_slack_image_object(&video).is_none());

        images::forget(install);
        assert!(cached_slack_image(install, &resolved_png).is_none());
        assert!(cached_slack_image(install, &resolved_webp).is_none());
    }

    #[tokio::test]
    async fn skipped_evidence_does_not_use_up_the_limit() {
        // Newest first: an HTML page and an oversized image Slack can't show, then a PNG.
        let items = vec!["html", "huge", "png", "older"];
        let shown = first_usable(items, 1, |item| async move {
            (item == "png" || item == "older").then_some(item)
        })
        .await;
        assert_eq!(shown, vec!["png"]);
        let none = first_usable(vec!["html"], 1, |_| async { None::<&str> }).await;
        assert!(none.is_empty());
    }

    #[test]
    fn a_change_and_its_submission_are_one_target() {
        let thread = Uuid::new_v4();
        let change = || TargetRef::Change("submission:1".into());
        let kept = unique(vec![
            TargetRef::Thread(thread),
            change(),
            TargetRef::Change("submission:2".into()),
            change(),
        ]);
        assert_eq!(
            kept,
            vec![
                TargetRef::Thread(thread),
                change(),
                TargetRef::Change("submission:2".into())
            ]
        );
    }

    #[test]
    fn a_decision_body_drops_its_title_heading() {
        let body = "# Ship it\n\nWhy we ship.\n\n## Consequences\nFaster.";
        assert_eq!(
            decision_text(body, "Ship it"),
            "Why we ship.\n\n*Consequences*\nFaster."
        );
    }

    #[test]
    fn the_modal_ends_in_open_in_hamster_and_offers_no_decision() {
        let view = modal(
            "Review",
            vec![json!({"type":"section","text":plain("x")})],
            "https://h.test/t/1",
        );
        let text = view.to_string();
        let last = view["blocks"].as_array().unwrap().last().unwrap();
        assert_eq!(last["elements"][0]["text"]["text"], "Open in Hamster");
        assert_eq!(last["elements"][0]["url"], "https://h.test/t/1");
        assert!(view.get("submit").is_none());
        // Only a divider comes between the item and its link.
        assert_eq!(view["blocks"][1]["type"], "divider");
        assert_eq!(&view["blocks"][2], last);
        for word in ["Approve", "Reject", "Accept"] {
            assert!(!text.contains(&format!("\"{word}")), "{word}");
        }
    }
}
