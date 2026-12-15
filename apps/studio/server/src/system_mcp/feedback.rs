//! Tool feedback and a person's words about Supabuild itself, both from `create feedback/hamster`, and tool feedback from the unlisted `submit_feedback` call.
//! Each report is recorded under the sending grant in `mcp_feedback`. An optional screenshot
//! goes to knowledge object storage. An active maintenance project receives the report locally;
//! otherwise, a managed installation can queue a bounded copy of its description for its operator.
use super::{
    hosted_feedback::{About, TEXT_CHARS, TEXT_JSON_BYTES},
    mcp_apps, tools,
};
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    intelligence::events::{Envelope, enqueue_in_tx},
    knowledge_files::Storage,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rmcp::model::Implementation;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::sync::LazyLock;
use uuid::Uuid;

pub(crate) mod maintenance;
mod project;

pub(super) use project::{
    append as append_project, read as read_project, record as record_project,
};
pub(super) const LIST_OPERATION: &str = "feedback.project.list";
pub(super) const GET_OPERATION: &str = "feedback.project.get";
pub(super) const ENTRY_OPERATION: &str = "feedback.project.entry";
pub(super) const PROJECT_OPERATION: &str = "feedback.project.submit";
/// `create feedback/hamster`: a tool report (as `submit_feedback` makes, by path) or a person's
/// words about Supabuild itself, as `select` decides. `submit_feedback` is no longer listed; a
/// client that still calls it is served for now.
pub(super) const REPORT_OPERATION: &str = "feedback.tools.submit";
const INTAKE_PRODUCER: &str = "studio:signals.feedback";
const INTAKE_KIND: &str = "signals.feedback.received";

pub const NAME: &str = "submit_feedback";
/// The `agent.operation` audit label of a report, outside the `external_agents` catalogue.
pub const AUDIT: &str = "feedback.send";
/// The largest screenshot, decoded. Its base64 stays well inside the request body limit.
pub const IMAGE_MAX_BYTES: usize = 512 * 1024;
/// Reports one person may send in an hour, across their connections.
pub const PER_HOUR: i64 = 20;
const TEXT_MAX: usize = 4000;
const KEPT_HERE: &str = "This report is saved on this installation only. Nobody else has it.";
const CLIENT_MAX: usize = 128;
/// What kind of problem a report is, as Clerk's and Sentry's feedback tools classify them.
const KINDS: [&str; 4] = ["broken", "confusing", "missing", "idea"];
/// Accepted image types, each with its file extension.
const IMAGE_TYPES: [(&str, &str); 4] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

fn input_schema() -> Value {
    let text =
        |description: &str| json!({"type":"string","maxLength":TEXT_MAX,"description":description});
    let types: Vec<&str> = IMAGE_TYPES.iter().map(|(mime, _)| *mime).collect();
    json!({
        "type": "object",
        "properties": {
            "kind": {"type":"string","enum":KINDS,"description":concat!("broken: a tool failed or returned something wrong. confusing: a result or a tool's description misled you. missing: ", studio_core::product_name!(), " lacks something the task needs. idea: anything else the person or you would improve.")},
            "body": {"type":"string","minLength":1,"maxLength":TEXT_MAX,"pattern":"\\S","description":"What happened, in plain words: what you called it with, what it did, and why that blocked or misled you."},
            "tool": {"type":"string","maxLength":200,"description":concat!("The ", studio_core::product_name!(), " tool the report is about, with its path if any, for example read threads/<threadId>. Omit it for a missing capability.")},
            "expected": text("What you expected the tool to do instead."),
            "error": text("The error the tool returned, word for word, if any."),
            "image": {
                "type": "object",
                "description": format!("An optional screenshot of the problem, at most {} KiB decoded.", IMAGE_MAX_BYTES / 1024),
                "properties": {
                    "data": {"type":"string","description":"The image's bytes as standard base64; a data: URL of the same type also works."},
                    "mimeType": {"type":"string","enum":types},
                },
                "required": ["data", "mimeType"],
                "additionalProperties": false,
            },
        },
        "required": ["kind", "body"],
        "additionalProperties": false,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    kind: String,
    body: String,
    tool: Option<String>,
    expected: Option<String>,
    error: Option<String>,
    image: Option<ImageInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupabuildInput {
    kind: String,
    body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ImageInput {
    data: String,
    mime_type: String,
}

struct Image {
    bytes: Vec<u8>,
    mime_type: &'static str,
    extension: &'static str,
}

/// One checked report, before it is recorded.
pub struct Report {
    about: About,
    kind: String,
    body: String,
    tool: Option<String>,
    expected: Option<String>,
    error: Option<String>,
    image: Option<Image>,
    digest: String,
}

/// The report the arguments describe, or the refusal: invalid fields, an image that isn't
/// valid base64, over `IMAGE_MAX_BYTES`, or whose bytes aren't the type it names.
pub fn request(arguments: &Value) -> Result<Report, Value> {
    static INPUT: LazyLock<Option<jsonschema::Validator>> =
        LazyLock::new(|| mcp_apps::compile(NAME, &input_schema()));
    let refused = |issue: &str| mcp_apps::invalid(NAME, issue);
    // The schema's own refusal of a blank body doesn't name the field.
    if arguments["body"]
        .as_str()
        .is_some_and(|body| body.trim().is_empty())
    {
        return Err(refused("body is empty. Say what happened."));
    }
    let input: Input = mcp_apps::checked(NAME, INPUT.as_ref(), arguments)?;
    let image = match input.image {
        None => None,
        Some(image) => {
            let (mime_type, extension) = IMAGE_TYPES
                .into_iter()
                .find(|(mime, _)| *mime == image.mime_type)
                .ok_or_else(|| {
                    refused(
                        "image.mimeType must be image/png, image/jpeg, image/webp or image/gif.",
                    )
                })?;
            // Models often send a data URL; its prefix must name the same type.
            let data = match image.data.trim().strip_prefix("data:") {
                Some(url) => url
                    .strip_prefix(mime_type)
                    .and_then(|rest| rest.strip_prefix(";base64,"))
                    .ok_or_else(|| refused(&format!("image.data's data: URL must be base64 of a {mime_type} image, as mimeType names.")))?,
                None => image.data.trim(),
            };
            // Base64 is 4 characters per 3 bytes: refuse an oversized image before decoding it.
            if data.len() / 4 * 3 > IMAGE_MAX_BYTES + 2 {
                return Err(too_large());
            }
            let bytes = STANDARD.decode(data).map_err(|_| {
                refused("image.data is not standard base64. Send the image's bytes as base64.")
            })?;
            if bytes.len() > IMAGE_MAX_BYTES {
                return Err(too_large());
            }
            if !starts_as(mime_type, &bytes) {
                return Err(refused(&format!(
                    "image.data's bytes are not {mime_type}. Name the image's actual type in mimeType."
                )));
            }
            Some(Image {
                bytes,
                mime_type,
                extension,
            })
        }
    };
    // Postgres text can't hold NUL, so a report with one could never be recorded.
    let texts = [
        Some(&input.body),
        input.tool.as_ref(),
        input.expected.as_ref(),
        input.error.as_ref(),
    ];
    if texts.into_iter().flatten().any(|text| text.contains('\0')) {
        return Err(refused("Text fields can't contain NUL characters."));
    }
    let optional = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
    let mut report = Report {
        about: About::Tool,
        kind: input.kind,
        body: input.body,
        tool: optional(input.tool),
        expected: optional(input.expected),
        error: optional(input.error),
        image,
        digest: String::new(),
    };
    report.digest = report.fingerprint();
    Ok(report)
}

/// A person's words about Supabuild itself: kind and body only. The body must reach the people
/// who run this installation as written, so it takes the hosted receiver's limits up front and is
/// refused, never cut, when it is longer or holds characters the relay would drop.
pub fn request_supabuild(arguments: &Value) -> Result<Report, Value> {
    const CALL: &str = "create feedback/hamster";
    static INPUT: LazyLock<Option<jsonschema::Validator>> = LazyLock::new(|| {
        mcp_apps::compile(
            CALL,
            &json!({
                "type": "object",
                "properties": {
                    "kind": {"type":"string","enum":KINDS},
                    "body": {"type":"string","minLength":1,"maxLength":TEXT_CHARS,"pattern":"\\S"}
                },
                "required": ["kind", "body"],
                "additionalProperties": false
            }),
        )
    });
    if arguments["body"]
        .as_str()
        .is_some_and(|body| body.trim().is_empty())
    {
        return Err(mcp_apps::invalid(
            CALL,
            concat!(
                "body is empty. Say what the person said about ",
                studio_core::product_name!(),
                "."
            ),
        ));
    }
    let input: SupabuildInput = mcp_apps::checked(CALL, INPUT.as_ref(), arguments)?;
    if input.body.contains('\0') {
        return Err(mcp_apps::invalid(
            CALL,
            "Text fields can't contain NUL characters.",
        ));
    }
    if input
        .body
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(mcp_apps::invalid(
            CALL,
            "body can't contain control characters other than line feeds (LF) and tabs. A CRLF line break is refused: send LF. Send the person's words as plain text.",
        ));
    }
    if serde_json::to_vec(&input.body).map_or(true, |text| text.len() > TEXT_JSON_BYTES) {
        return Err(mcp_apps::invalid(
            CALL,
            "body is too long to send as written: at most 5,000 bytes as a JSON string, counting quotes and escapes. Ask the person for a shorter report, or send the most important part.",
        ));
    }
    let mut report = Report {
        about: About::Product,
        kind: input.kind,
        body: input.body,
        tool: None,
        expected: None,
        error: None,
        image: None,
        digest: String::new(),
    };
    report.digest = report.fingerprint();
    Ok(report)
}

/// Which report a `create feedback/hamster` call makes, with the arguments that report's checks
/// take: a tool name or `about=tool` makes a tool report, and anything else a product report.
pub(super) fn select(arguments: &Value) -> Result<(EntryPoint, Value), Value> {
    const CALL: &str = "create feedback/hamster";
    let mut fields = arguments.clone();
    let about = fields
        .as_object_mut()
        .and_then(|fields| fields.remove("about"));
    let tool = fields["tool"].as_str();
    if tool.is_some_and(|tool| tool.trim().is_empty()) {
        return Err(mcp_apps::invalid(
            CALL,
            "tool is blank. Name the call the report is about, for example read threads/<threadId>, or leave out tool and pass about=tool.",
        ));
    }
    match (about.as_ref().and_then(Value::as_str), tool) {
        (Some("product"), Some(_)) => Err(mcp_apps::invalid(
            CALL,
            "tool and about=product don't go together. Leave out tool for a person's words about the product, or leave out about=product for your own trouble with that call.",
        )),
        (Some("tool"), _) | (None, Some(_)) => Ok((EntryPoint::Tool, fields)),
        _ => Ok((EntryPoint::Product, fields)),
    }
}

fn too_large() -> Value {
    mcp_apps::invalid(
        NAME,
        &format!(
            "image is over {} KiB. Send a smaller screenshot, or the report without one.",
            IMAGE_MAX_BYTES / 1024
        ),
    )
}

/// Whether `bytes` start as a file of `mime_type` does.
fn starts_as(mime_type: &str, bytes: &[u8]) -> bool {
    match mime_type {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

impl Report {
    /// Every field the sender wrote, with the image's own digest: equal for a retried report.
    /// `about` is not part of it, so a tool report keeps the digest it had before `about` existed;
    /// replay and the hourly count compare `about` as a column instead.
    fn fingerprint(&self) -> String {
        let image = self
            .image
            .as_ref()
            .map(|image| (image.mime_type, hex::encode(Sha256::digest(&image.bytes))));
        let fields = json!([
            self.kind,
            self.tool,
            self.body,
            self.expected,
            self.error,
            image
        ]);
        hex::encode(Sha256::digest(fields.to_string().as_bytes()))
    }
}

pub(super) enum EntryPoint {
    Tool,
    Legacy,
    Product,
}

/// Record the report as the grant's: the earlier row for an identical report from the same
/// person and project in the last day, a refusal past `PER_HOUR`, or a new row with its image
/// stored first. The same problem reported again a day later is a new report.
pub(super) async fn record(
    state: &AppState,
    grant: &Grant,
    client: Option<&Implementation>,
    report: Report,
) -> AppResult<Value> {
    record_report(state, grant, client, report, maintenance_project_id()).await
}

/// Records thumbs-up or thumbs-down feedback clicked on a Chief answer in Slack through the same
/// `mcp_feedback` path (deduplicated per actor/project/message within 24 hours, rate-limited by
/// `PER_HOUR`, and forwarded to the maintenance project or hosted feedback outbox when configured).
pub(crate) async fn record_slack_answer_feedback(
    state: &AppState,
    grant: &Grant,
    invocation_id: Uuid,
    helpful: bool,
    conversation: &str,
    message_ts: &str,
) -> AppResult<Value> {
    let (kind, verdict) = if helpful {
        ("idea", "helpful (thumbs up)")
    } else {
        ("confusing", "not helpful (thumbs down)")
    };
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect()
    };
    let body = format!(
        "Slack feedback on Chief answer: marked {verdict} (conversation {invocation_id}, Slack channel {}, message {}).",
        clean(conversation),
        clean(message_ts),
    );
    let mut report = Report {
        about: About::Product,
        kind: kind.to_owned(),
        body,
        tool: None,
        expected: None,
        error: None,
        image: None,
        digest: String::new(),
    };
    report.digest = report.fingerprint();
    let client = Implementation::new("Slack", "feedback_buttons");
    record(state, grant, Some(&client), report).await
}

#[cfg(test)]
tokio::task_local! { pub(super) static TEST_MAINTENANCE_PROJECT: Option<Uuid>; }

pub(super) fn maintenance_project_id() -> Option<Uuid> {
    #[cfg(test)]
    if let Ok(project) = TEST_MAINTENANCE_PROJECT.try_with(|project| *project) {
        return project;
    }
    crate::config::feedback_maintenance_project()
}

async fn record_report(
    state: &AppState,
    grant: &Grant,
    client: Option<&Implementation>,
    report: Report,
    maintenance: Option<Uuid>,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    lock_reporter(&mut tx, grant.actor_id).await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM mcp_feedback WHERE actor_id=$1 AND project_id=$2 AND digest=$3 AND about=$4 AND created_at > now() - interval '1 day' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(grant.actor_id)
    .bind(grant.project_id)
    .bind(&report.digest)
    .bind(report.about.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = existing {
        let delivery = recorded_delivery(&mut *tx, grant, id).await?;
        tx.commit().await?;
        return Ok(create_receipt(delivery.receipt(id), report.about, true));
    }
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_feedback WHERE actor_id=$1 AND about=$2 AND created_at > now() - interval '1 hour'",
    )
    .bind(grant.actor_id)
    .bind(report.about.as_str())
    .fetch_one(&mut *tx)
    .await?;
    if recent >= PER_HOUR {
        let subject = match report.about {
            About::Tool => "these tools",
            About::Product => studio_core::PRODUCT_NAME,
        };
        return Err(AppError::TooMany(format!(
            "You have sent {PER_HOUR} reports about {subject} in the last hour."
        )));
    }
    let image_type = report.image.as_ref().map(|image| image.mime_type);
    let image_ref = match &report.image {
        None => None,
        Some(image) => {
            let key = format!(
                "mcp-feedback/{}/{}.{}",
                grant.org_id, report.digest, image.extension
            );
            let stored = Storage::configured()?
                .put(&key, image.bytes.clone())
                .await?;
            Some(serde_json::to_value(stored).map_err(anyhow::Error::from)?)
        }
    };
    let clipped = |text: &str| text.chars().take(CLIENT_MAX).collect::<String>();
    let (id, recorded_at): (Uuid, chrono::DateTime<chrono::Utc>) = sqlx::query_as(
        "INSERT INTO mcp_feedback(org_id,project_id,actor_id,grant_id,client_id,client_name,client_version,kind,tool,body,expected,error,image_ref,image_type,digest,about)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) RETURNING id, created_at",
    )
    .bind(grant.org_id)
    .bind(grant.project_id)
    .bind(grant.actor_id)
    .bind(grant.id)
    .bind(&grant.client_id)
    .bind(client.map(|client| clipped(&client.name)))
    .bind(client.map(|client| clipped(&client.version)))
    .bind(&report.kind)
    .bind(&report.tool)
    .bind(&report.body)
    .bind(&report.expected)
    .bind(&report.error)
    .bind(&image_ref)
    .bind(image_type)
    .bind(&report.digest)
    .bind(report.about.as_str())
    .fetch_one(&mut *tx)
    .await?;
    let local = if let Some(project) = maintenance {
        enqueue_maintenance_report(&mut tx, project, id, &report).await?
    } else {
        false
    };
    let delivery = if local {
        maintenance_receipt(id, false)
    } else {
        let queued = if crate::tenant_activity::hosted_feedback::configured()
            && let Some(wire) = hosted_report(
                id,
                recorded_at,
                &report,
                crate::platform_telemetry::source_revision(),
            )? {
            crate::tenant_activity::hosted_feedback::enqueue(
                &mut tx,
                grant.org_id,
                grant.project_id,
                &wire,
            )
            .await?
        } else {
            false
        };
        transport_receipt(id, queued.then_some("queued"))
    };
    tx.commit().await?;
    tracing::info!(feedback_id = %id, kind = %report.kind, tool = ?report.tool, client_id = %grant.client_id, "System MCP feedback recorded");
    Ok(create_receipt(delivery, report.about, false))
}

fn hosted_report(
    id: Uuid,
    recorded_at: chrono::DateTime<chrono::Utc>,
    report: &Report,
    source_revision: Option<String>,
) -> AppResult<Option<super::hosted_feedback::WireReport>> {
    use super::hosted_feedback::{ReportKind, WireReport};
    let outbound = [
        Some(report.body.as_str()),
        report.tool.as_deref(),
        source_revision.as_deref(),
    ];
    if outbound
        .into_iter()
        .flatten()
        .any(|text| text.contains('\0'))
    {
        return Ok(None);
    }
    let kind = match report.kind.as_str() {
        "broken" => ReportKind::Broken,
        "confusing" => ReportKind::Confusing,
        "missing" => ReportKind::Missing,
        "idea" => ReportKind::Idea,
        _ => return Err(AppError::Invalid("Unknown feedback kind.".into())),
    };
    let mut text: String = report
        .body
        .chars()
        .filter(|ch| matches!(ch, '\n' | '\t') || !ch.is_control())
        .take(TEXT_CHARS)
        .collect();
    let mut bytes = 2;
    for (at, ch) in text.char_indices() {
        // JSON escapes these four as two bytes each.
        bytes += ch.len_utf8() + usize::from(matches!(ch, '\"' | '\\' | '\n' | '\t'));
        if bytes > TEXT_JSON_BYTES {
            text.truncate(at);
            break;
        }
    }
    Ok(Some(WireReport {
        version: 1,
        report_id: id,
        recorded_at,
        source_revision,
        operation: report.tool.as_deref().and_then(tools::reported_template),
        kind,
        reported_text: text,
        about: match report.about {
            About::Product => Some(About::Product),
            About::Tool => None,
        },
    }))
}

async fn lock_reporter(conn: &mut PgConnection, actor: Uuid) -> AppResult<()> {
    // Calls may share a grant guard, and the reporter may have several connections.
    // Serialize their report writes to enforce deduplication and the hourly limit.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("mcp-feedback:{actor}"))
        .execute(conn)
        .await?;
    Ok(())
}

pub(super) async fn active_maintenance_org(
    conn: &mut PgConnection,
    project: Uuid,
) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT p.org_id FROM projects p JOIN resources r
         ON r.id=p.id AND r.org_id=p.org_id AND r.kind='project'
         WHERE p.id=$1 AND p.archived_at IS NULL FOR SHARE OF p FOR KEY SHARE OF r",
    )
    .bind(project)
    .fetch_optional(conn)
    .await?)
}

pub(crate) async fn is_active_maintenance(
    conn: &mut PgConnection,
    org: Uuid,
    project: Uuid,
) -> AppResult<bool> {
    Ok(maintenance_project_id() == Some(project)
        && active_maintenance_org(conn, project).await? == Some(org))
}

async fn enqueue_maintenance_report(
    conn: &mut PgConnection,
    project: Uuid,
    id: Uuid,
    report: &Report,
) -> AppResult<bool> {
    let Some(organization) = active_maintenance_org(conn, project).await? else {
        tracing::warn!("Studio feedback maintenance project is unavailable");
        return Ok(false);
    };

    // Keep original source context out of the maintenance project's report.
    let operation = format!("studio-feedback:{id}");
    let evidence = json!({
        "feedbackId": id,
        "body": report.body,
        "kind": report.kind,
        "about": report.about.as_str(),
        "operation": report.tool.as_deref().and_then(tools::reported_template),
        "sourceRevision": crate::platform_telemetry::source_revision(),
    });
    enqueue_in_tx(
        conn,
        organization,
        &Envelope {
            resource_id: project,
            producer: maintenance::PRODUCER.into(),
            operation_id: operation.clone(),
            direction: "observe".into(),
            kind: maintenance::KIND.into(),
            payload: json!({
                "title": report.about.title(),
                "summary": report.about.summary(),
                "evidence": evidence,
            }),
            connection_id: None,
            provider_message_id: None,
            thread_key: None,
            body_digest: None,
        },
    )
    .await?;
    enqueue_in_tx(
        conn,
        organization,
        &discovery_intake(project, operation, report.about, evidence),
    )
    .await?;
    Ok(true)
}

/// The same report for the maintenance project's Discovery queue, beside its Feedback list
/// entry. Discovery only suggests a thread from it; a person still starts the work.
pub(super) fn discovery_intake(
    project: Uuid,
    operation_id: String,
    about: About,
    evidence: Value,
) -> Envelope {
    Envelope {
        resource_id: project,
        producer: INTAKE_PRODUCER.into(),
        operation_id,
        direction: "inbox".into(),
        kind: INTAKE_KIND.into(),
        payload: json!({
            "title": about.title(),
            "summary": about.summary(),
            "evidence": evidence,
        }),
        connection_id: None,
        provider_message_id: None,
        thread_key: None,
        body_digest: None,
    }
}

/// What the assistant tells about a report. A tool report was the assistant's own, so it
/// carries on; a product report was the person's, so the assistant tells them where it went.
/// Only a status that can still change points to `read feedback/<feedbackId>`.
fn create_receipt(mut receipt: Value, about: About, replayed: bool) -> Value {
    let (place, changing) = match (receipt["destination"].as_str(), receipt["status"].as_str()) {
        (Some("maintenance"), Some("started")) => (
            concat!(
                "The people who run this ",
                studio_core::product_name!(),
                " installation have this report in their maintenance project, and have started work on it."
            ),
            false,
        ),
        (Some("maintenance"), _) => (
            concat!(
                "The people who run this ",
                studio_core::product_name!(),
                " installation have this report in their maintenance project. They decide whether to start work."
            ),
            false,
        ),
        (Some("hosted_operators"), Some("queued")) => (
            concat!(
                "This report is waiting to be sent to the people who run this ",
                studio_core::product_name!(),
                " installation. Delivery is not confirmed."
            ),
            true,
        ),
        (Some("hosted_operators"), Some("delivered")) => (
            concat!(
                "The people who run this ",
                studio_core::product_name!(),
                " installation have this report."
            ),
            false,
        ),
        (Some("hosted_operators"), Some("not_confirmed")) => (
            concat!(
                studio_core::product_name!(),
                " cannot confirm that the people who run this ",
                studio_core::product_name!(),
                " installation have this report."
            ),
            true,
        ),
        _ => (KEPT_HERE, false),
    };
    let next = match about {
        About::Tool => " Carry on with the task.",
        About::Product => " Tell the person where it went, and that a report gets no reply.",
    };
    let status = if changing {
        " Read feedback/<feedbackId> in the same project for its status."
    } else {
        ""
    };
    let help = local_help(&receipt, about).map_or(String::new(), |help| format!(" {help}"));
    receipt["replayed"] = json!(replayed);
    receipt["message"] = json!(format!("{place}{next}{help}{status}"));
    receipt
}

/// What the person needs when their own report about Supabuild stays on this installation and
/// nobody else has it: where to ask for help. `read feedback/<feedbackId>` gives the same
/// sentence, so a hosted report the relay refused for good says it too.
fn local_help(receipt: &Value, about: About) -> Option<&'static str> {
    (about == About::Product && receipt["destination"] == "installation").then_some(concat!(
        "Also tell them: \"For help, contact the people who run this ",
        studio_core::product_name!(),
        " installation.\""
    ))
}

fn transport_receipt(id: Uuid, transport: Option<&str>) -> Value {
    let (destination, status) = match transport {
        Some("queued" | "leased") => ("hosted_operators", "queued"),
        Some("complete") => ("hosted_operators", "delivered"),
        Some("unknown") => ("hosted_operators", "not_confirmed"),
        _ => ("installation", "saved"),
    };
    json!({"feedbackId":id,"destination":destination,"status":status})
}

fn maintenance_receipt(id: Uuid, started: bool) -> Value {
    let status = if started { "started" } else { "available" };
    json!({"feedbackId":id,"destination":"maintenance","status":status})
}

#[derive(sqlx::FromRow)]
struct RecordedDelivery {
    project: Option<Uuid>,
    organization: Option<Uuid>,
    thread: Option<Uuid>,
    transport: Option<String>,
    about: String,
}

impl RecordedDelivery {
    fn receipt(&self, id: Uuid) -> Value {
        if self.project.is_some() {
            maintenance_receipt(id, self.thread.is_some())
        } else {
            transport_receipt(id, self.transport.as_deref())
        }
    }

    fn about(&self) -> About {
        if self.about == About::Product.as_str() {
            About::Product
        } else {
            About::Tool
        }
    }
}

pub(super) async fn read_report(state: &AppState, grant: &Grant, args: &Value) -> AppResult<Value> {
    match read_project(state, grant, args).await {
        Err(AppError::NotFound) => {}
        outcome => return outcome,
    }
    let id = args["feedbackId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or(AppError::NotFound)?;
    let delivery = recorded_delivery(&state.pool, grant, id).await?;
    let mut receipt = delivery.receipt(id);
    if let Some(help) = local_help(&receipt, delivery.about()) {
        receipt["message"] = json!(format!("{KEPT_HERE} {help}"));
    }
    if let (Some(project), Some(org), Some(thread)) =
        (delivery.project, delivery.organization, delivery.thread)
    {
        match crate::agent_access::grant_in(state, grant, &project.to_string()).await {
            Ok((_, covered)) if covered.id == project => {
                if crate::signal_discovery::visible_thread(state, grant.actor_id, org, Some(thread))
                    .await?
                    .is_some()
                {
                    receipt["threadId"] = json!(thread);
                }
            }
            Ok(_) | Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(receipt)
}

async fn recorded_delivery<'conn>(
    db: impl sqlx::PgExecutor<'conn>,
    grant: &Grant,
    id: Uuid,
) -> AppResult<RecordedDelivery> {
    use crate::tenant_activity::hosted_feedback::{KIND, OUTBOX_PRODUCER};
    sqlx::query_as(
        "SELECT e.resource_id AS project,e.org_id AS organization,
                (e.receipt->>'threadId')::uuid AS thread,o.state AS transport,f.about
         FROM mcp_feedback f LEFT JOIN intelligence_events e
           ON e.operation_id=$5 AND e.producer=$6 AND e.kind=$7 AND e.direction='observe'
         LEFT JOIN intelligence_events o ON o.org_id=f.org_id AND o.resource_id=f.project_id
           AND o.operation_id=f.id::text AND o.producer=$8 AND o.kind=$9 AND o.direction='outbox'
         WHERE f.id=$1 AND f.actor_id=$2 AND f.org_id=$3 AND f.project_id=$4",
    )
    .bind(id)
    .bind(grant.actor_id)
    .bind(grant.org_id)
    .bind(grant.project_id)
    .bind(format!("studio-feedback:{id}"))
    .bind(maintenance::PRODUCER)
    .bind(maintenance::KIND)
    .bind(OUTBOX_PRODUCER)
    .bind(KIND)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)
}

/// A recorded report, or its refusal with the codes, statuses and masking the path tools use.
pub(super) fn outcome(outcome: AppResult<Value>, entry_point: EntryPoint) -> Value {
    let error = match outcome {
        Ok(receipt) => return tools::result(receipt, false),
        Err(error) => error,
    };
    let (status, message) = tools::failure(error);
    let code = tools::code(status);
    let recovery = match code {
        "rate_limited" => match entry_point {
            EntryPoint::Product => {
                "Tell the person this report was not recorded. They can send it again later."
            }
            EntryPoint::Tool | EntryPoint::Legacy => {
                "Carry on with the task without sending more feedback for now."
            }
        },
        "unavailable" | "internal" => match entry_point {
            EntryPoint::Tool | EntryPoint::Product => {
                "The report may not have been recorded. Call create feedback/hamster again with the same input: an identical report is recorded once."
            }
            EntryPoint::Legacy => {
                "The report may not have been recorded. Call submit_feedback again with the same input: an identical report is recorded once."
            }
        },
        "unauthorized" => "Reconnect the System connector to sign in again.",
        _ => "Correct the input as the message describes and call again.",
    };
    tools::result(tools::error(code, status, &message, recovery), true)
}

#[cfg(test)]
pub(super) mod tests;
