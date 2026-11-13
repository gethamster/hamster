//! `submit_feedback`: an agent's report of a problem with Studio's own tools, recorded for the
//! people who run this Studio installation; on a self-hosted install, that is its own
//! operators, not the vendor. The agent calls it itself when a tool fails, misleads it or lacks
//! what the task needs, or when the person asks to send feedback. Each report is a
//! `mcp_feedback` row naming the grant that sent it; an optional screenshot goes to knowledge
//! object storage. When an operator names a maintenance project, the report is also queued for
//! Discovery there. The image arrives as base64 with its MIME type, the shape of an MCP image
//! content block, since tool arguments are JSON and hosts cannot attach files to them.
use super::{mcp_apps, tools};
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    intelligence::events::{Envelope, enqueue_in_tx},
    knowledge_files::Storage,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rmcp::model::{Implementation, Tool, ToolAnnotations};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::sync::LazyLock;
use uuid::Uuid;

mod project;

pub(super) use project::record as record_project;
pub(super) const PROJECT_OPERATION: &str = "feedback.project.submit";
/// `create feedback/tools`: the same report as `submit_feedback`, by path. `submit_feedback`
/// is no longer listed; a client that still calls it is served for now.
pub(super) const TOOLS_OPERATION: &str = "feedback.tools.submit";
const INTAKE_PRODUCER: &str = "studio:signals.feedback";
const INTAKE_KIND: &str = "signals.feedback.received";
const MAINTENANCE_PROJECT_ENV: &str = "STUDIO_FEEDBACK_MAINTENANCE_PROJECT_ID";

pub const NAME: &str = "submit_feedback";
/// The `agent.operation` audit label of a report, outside the `external_agents` catalogue.
pub const AUDIT: &str = "feedback.send";
/// The largest screenshot, decoded. Its base64 stays well inside the request body limit.
pub const IMAGE_MAX_BYTES: usize = 512 * 1024;
/// Reports one person may send in an hour, across their connections.
pub const PER_HOUR: i64 = 20;
const TEXT_MAX: usize = 4000;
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

const DESCRIPTION: &str = "Records feedback about Supabuild's own tools for the people who run this Supabuild installation: an error you could not resolve, a result that was wrong or confusing, a description that misled you, or something the task needed that the tools lack. Use this when a Supabuild tool problem blocks the task, or when the person asks to send feedback about Supabuild or to tell the Supabuild team about a problem. A report describes the tool call: what you sent, what came back and what you expected, with an optional screenshot in image as base64 with its mimeType. Keep the person's own conversation and any secrets out of the report. One report covers one problem.";

fn input_schema() -> Value {
    let text =
        |description: &str| json!({"type":"string","maxLength":TEXT_MAX,"description":description});
    let types: Vec<&str> = IMAGE_TYPES.iter().map(|(mime, _)| *mime).collect();
    json!({
        "type": "object",
        "properties": {
            "kind": {"type":"string","enum":KINDS,"description":"broken: a tool failed or returned something wrong. confusing: a result or a tool's description misled you. missing: Supabuild lacks something the task needs. idea: anything else the person or you would improve."},
            "body": {"type":"string","minLength":1,"maxLength":TEXT_MAX,"pattern":"\\S","description":"What happened, in plain words: what you called it with, what it did, and why that blocked or misled you."},
            "tool": {"type":"string","maxLength":200,"description":"The Supabuild tool the report is about, with its path if any, for example read threads/<threadId>. Omit it for a missing capability."},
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

/// The tool as `tools/list` returns it: every connection gets it.
pub fn definition() -> Tool {
    let Value::Object(schema) = input_schema() else {
        unreachable!("the feedback input schema is an object")
    };
    let title = "Send feedback about Supabuild";
    let mut tool = Tool::new(NAME, DESCRIPTION, schema)
        .with_title(title)
        // An identical report is recorded once, so a retry changes nothing.
        .with_annotations(
            ToolAnnotations::with_title(title)
                .read_only(false)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        );
    // Loaded with the session like the path tools: it is needed exactly when they misbehave.
    tool.meta = serde_json::from_value(json!({"anthropic/alwaysLoad": true})).ok();
    tool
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

/// Record the report as the grant's: the earlier row for an identical report from the same
/// person and project in the last day, a refusal past `PER_HOUR`, or a new row with its image
/// stored first. The same problem reported again a day later is a new report.
pub async fn record(
    state: &AppState,
    grant: &Grant,
    client: Option<&Implementation>,
    report: Report,
) -> AppResult<Value> {
    let maintenance = match studio_core::env::var(MAINTENANCE_PROJECT_ENV) {
        Ok(value) => match Uuid::parse_str(value.trim()) {
            Ok(id) => Some(id),
            Err(_) => {
                tracing::warn!("Invalid Studio feedback maintenance project ID");
                None
            }
        },
        Err(_) => None,
    };
    record_tool_report(state, grant, client, report, maintenance).await
}

async fn record_tool_report(
    state: &AppState,
    grant: &Grant,
    client: Option<&Implementation>,
    report: Report,
    maintenance: Option<Uuid>,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    lock_reporter(&mut tx, grant.actor_id).await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM mcp_feedback WHERE actor_id=$1 AND project_id=$2 AND digest=$3 AND created_at > now() - interval '1 day' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(grant.actor_id)
    .bind(grant.project_id)
    .bind(&report.digest)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = existing {
        tx.commit().await?;
        return Ok(receipt(id, true));
    }
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_feedback WHERE actor_id=$1 AND created_at > now() - interval '1 hour'",
    )
    .bind(grant.actor_id)
    .fetch_one(&mut *tx)
    .await?;
    if recent >= PER_HOUR {
        return Err(AppError::TooMany(format!(
            "You have sent {PER_HOUR} feedback reports in the last hour."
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
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO mcp_feedback(org_id,project_id,actor_id,grant_id,client_id,client_name,client_version,kind,tool,body,expected,error,image_ref,image_type,digest)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) RETURNING id",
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
    .fetch_one(&mut *tx)
    .await?;
    if let Some(project) = maintenance {
        enqueue_tool_report(&mut tx, project, id, &report).await?;
    }
    tx.commit().await?;
    tracing::info!(feedback_id = %id, kind = %report.kind, tool = ?report.tool, client_id = %grant.client_id, "System MCP feedback recorded");
    Ok(receipt(id, false))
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

async fn enqueue_tool_report(
    conn: &mut PgConnection,
    project: Uuid,
    id: Uuid,
    report: &Report,
) -> AppResult<()> {
    let organization: Option<Uuid> = sqlx::query_scalar(
        "SELECT p.org_id FROM projects p
         JOIN resources r ON r.id=p.id AND r.org_id=p.org_id AND r.kind='project'
         WHERE p.id=$1 FOR KEY SHARE OF p, r",
    )
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(organization) = organization else {
        tracing::warn!("Studio feedback maintenance project is unavailable");
        return Ok(());
    };

    // Keep the reporter's project, client, tool arguments, and screenshot in the original
    // report. Discovery in the maintenance project receives the description for its audience.
    enqueue_in_tx(
        conn,
        organization,
        &Envelope {
            resource_id: project,
            producer: INTAKE_PRODUCER.into(),
            operation_id: format!("studio-feedback:{id}"),
            direction: "inbox".into(),
            kind: INTAKE_KIND.into(),
            payload: json!({
                "title": "Supabuild tool feedback",
                "summary": "A report about a Supabuild tool.",
                "evidence": {"feedbackId": id, "body": report.body, "kind": report.kind}
            }),
            connection_id: None,
            provider_message_id: None,
            thread_key: None,
            body_digest: None,
        },
    )
    .await?;
    Ok(())
}

fn receipt(id: Uuid, replayed: bool) -> Value {
    json!({
        "feedbackId": id,
        "replayed": replayed,
        "message": "Recorded for the people who run this Supabuild installation: one report covers this problem. Carry on with the task.",
    })
}

/// A recorded report, or its refusal with the codes, statuses and masking the path tools use.
pub fn outcome(outcome: AppResult<Value>) -> Value {
    let error = match outcome {
        Ok(receipt) => return tools::result(receipt, false),
        Err(error) => error,
    };
    let (status, message) = tools::failure(error);
    let code = tools::code(status);
    let recovery = match code {
        "rate_limited" => "Carry on with the task without sending more feedback for now.",
        "unavailable" | "internal" => {
            "The report may not have been recorded. Call submit_feedback again with the same input: an identical report is recorded once."
        }
        "unauthorized" => "Reconnect the System connector to sign in again.",
        _ => "Correct the input as the message describes and call again.",
    };
    tools::result(tools::error(code, status, &message, recovery), true)
}

#[cfg(test)]
pub(super) mod tests;
