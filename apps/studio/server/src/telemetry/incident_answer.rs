//! The answers to "what is broken now?" and "what happened here?" (`incidents.list` and
//! `incidents.get`), written here so the agent sends them word for word. Reads only. A refusal or
//! an outage is an answer too: it never reads as "nothing is broken".
use super::{
    AppError, AppResult, AppState, Clients, incident_error_mute, not_configured_message,
    read_incident, records, scope,
    sending::{Application, Status, applications, plain_environment},
};
use crate::{
    chat::{
        alignment::{AudienceVerdict, check_post_audience},
        audience,
        incident_notice::{production_environment, what_failed},
        incident_thread::{self, Readers, Told},
        media::escape,
        project_routing::WRONG_PROJECT,
        slack::{UnfurlChannel, classify_answer_channel},
    },
    integrations::{clients::signals_scope::LIST_LIMIT, conversations::host_context},
    intelligence::{
        ExecutionContext,
        projects::{AllowedProject, AllowedProjects},
    },
    system_mcp::links,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

/// Incidents one answer names.
const SHOWN: usize = 5;
/// Silent production applications one answer names.
const SILENT: usize = 3;
const PROJECT_NAME_MAX: usize = 80;
const ANALYSIS_MAX: usize = 300;
/// The time one answer may take, with all its reads.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);

const NO_ACCESS: &str = "You cannot read this project. Ask an admin of this instance for access.";
const NOT_HERE: &str = "I cannot show this here, because not everyone in this channel can read the project. Ask me in a direct message.";
const RESTRICTED: &str = "This project has restricted access, so I cannot show this in a public channel. Ask me in a direct message.";
const NOT_THIS_CHANNEL: &str = "I cannot show this in a channel that is archived or shared with another company. Ask me in a direct message.";
const DIRECT_ONLY: &str = "I cannot show this here. Ask me in a direct message.";
const SLOW: &str = "I cannot answer this now. Try again in a few minutes.";
const NOT_WITH_OTHERS: &str = "I cannot show another project here, because other people can open this conversation. Ask me in a new conversation.";
const UNCHECKED: &str = "I cannot check who reads this channel now, so I cannot show this here. Try again in a few minutes, or ask me in a direct message.";
const WHICH: &str =
    "I do not know which incident you mean. Paste its link, or ask what is broken now.";
const NO_PROJECT: &str = "I do not know which project you mean. Name it.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListInput {
    project_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetInput {
    /// An incident's ID or its link in Hamster. Without it, the incident the thread is about.
    incident: Option<String>,
}

pub(crate) async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    capability: &str,
    args: Value,
) -> AppResult<Value> {
    match capability {
        "incidents.list" => {
            let input: ListInput = serde_json::from_value(args)
                .map_err(|_| AppError::Invalid("Provide a projectId, or nothing.".into()))?;
            list(state, context, input.project_id).await
        }
        "incidents.get" => {
            let input: GetInput = serde_json::from_value(args).map_err(|_| {
                AppError::Invalid("Provide an incident ID or link as incident, or nothing.".into())
            })?;
            get(state, context, input.incident.as_deref()).await
        }
        _ => Err(AppError::Invalid("Unknown intelligence capability.".into())),
    }
}

fn said(answer: impl Into<String>) -> Value {
    json!({"answer": answer.into(), "incidents": []})
}

/// The answer with the records it names, for the reply's source links. `sourceId` keeps the
/// project with the conversation (`intelligence::sources`), so a teammate who joins later and
/// cannot read the project cannot open it.
fn told(answer: String, project: Uuid, incidents: &[Value]) -> Value {
    let named: Vec<Value> = incidents
        .iter()
        .map(|incident| {
            json!({"incidentId": incident["id"], "projectId": project, "title": what(incident)})
        })
        .collect();
    json!({"answer": answer, "sourceId": project, "incidents": named})
}

/// A project whose incidents everyone who reads the answer may see.
struct Open {
    state: AppState,
    allowed: AllowedProjects,
    project: AllowedProject,
}

/// Checks the project for every reader, then that Signals is set up for it. `Err` is what to say
/// instead.
async fn open(
    state: &AppState,
    context: &ExecutionContext,
    project: Uuid,
) -> AppResult<Result<Open, String>> {
    let (actor, org) = (context.actor_id, context.organization_id);
    let readers = incident_thread::readers(&state.pool, context).await?;
    let mut allowed = AllowedProjects::load(state, context).await?;
    if !allowed.contains(project) {
        let channel = matches!(readers, Readers::Channel(..) | Readers::Unknown);
        if !channel || !audience::actor_reads_project(state, actor, org, project).await? {
            return Ok(Err(NO_ACCESS.into()));
        }
    }
    if readers == Readers::Others && context.project_id != Some(project) {
        return Ok(Err(NOT_WITH_OTHERS.into()));
    }
    let public = match channel_rule(state, org, project, &readers).await? {
        Ok(public) => public,
        Err(refusal) => return Ok(Err(refusal.into())),
    };
    // A guest in the organization keeps every project but the conversation's own out of `allowed`
    // in a public channel. Its rule counts full members only, and they and the asker read this one.
    if !allowed.contains(project) && !(public && allowed.admit(&state.pool, project).await?) {
        return Ok(Err(NOT_HERE.into()));
    }
    let Some(found) = allowed.get(project).cloned() else {
        return Ok(Err(NOT_HERE.into()));
    };
    let state = allowed.state_for(state, project)?;
    let (tenant, backend) = match scope(&state, actor, org, project, false).await {
        Ok(scope) => scope,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Err(NO_ACCESS.into())),
        // The project has no telemetry scope. Any other error is not that.
        Err(AppError::Invalid(_)) => return Ok(Err(not_configured_message(&state, project))),
        Err(error) => return Err(error),
    };
    let clients = Clients::configured(org)?.within_signals_project(project);
    let connected = match clients.signals_read_enabled(&backend, &tenant) {
        Ok(connected) => connected,
        // No connection covers the project.
        Err(AppError::Forbidden) => false,
        Err(error) => return Err(error),
    };
    if !connected {
        return Ok(Err(not_configured_message(&state, project)));
    }
    if clients.uses_private_signals(&backend, &tenant)?
        && !audience::execution_context_allows_platform(&state, context).await
    {
        return Ok(Err(DIRECT_ONLY.into()));
    }
    Ok(Ok(Open {
        state,
        allowed,
        project: found,
    }))
}

/// Whether a public channel of this workspace may see the project's incidents (`true`) or other
/// readers may (`false`), or what to say instead. A public channel may when every active full
/// member of the organization reads the project. A private channel has the incident card's rule:
/// everyone there is linked and reads the project, or, for a project that every active member
/// reads, one person there does. So a person who is not linked to Hamster can see such a project's
/// answer in a private channel, as they see its card.
async fn channel_rule(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    readers: &Readers,
) -> AppResult<Result<bool, &'static str>> {
    let (install, channel) = match readers {
        Readers::Asker | Readers::Others => return Ok(Ok(false)),
        Readers::Unknown => return Ok(Err(UNCHECKED)),
        Readers::Channel(install, channel) => (*install, channel),
    };
    let checked = async {
        let Some(install) = crate::chat::install(state, install).await? else {
            return Ok(Err(UNCHECKED));
        };
        // Asked each time, so a channel that was made public is not still read as private.
        Ok(
            match classify_answer_channel(&install.token, channel).await? {
                UnfurlChannel::OrgPublic => {
                    audience::resource_permission_for_all_full_members(state, org, project, "read")
                        .await?
                        .then_some(true)
                        .ok_or(RESTRICTED)
                }
                UnfurlChannel::ClosedPrivate => {
                    match check_post_audience(state, &install, org, project, channel).await? {
                        AudienceVerdict::Allow => Ok(false),
                        AudienceVerdict::Refused(_) => Err(NOT_HERE),
                        AudienceVerdict::Stopped(_) => Err(UNCHECKED),
                    }
                }
                UnfurlChannel::Ineligible | UnfurlChannel::DirectIm => Err(NOT_THIS_CHANNEL),
            },
        )
    };
    checked.await.or_else(|error: AppError| {
        tracing::warn!(%error, %project, "could not check who reads an incident answer");
        Ok(Err(UNCHECKED))
    })
}

/// [`open`] within the answer's time.
async fn open_by(
    deadline: Instant,
    state: &AppState,
    context: &ExecutionContext,
    project: Uuid,
) -> AppResult<Result<Open, String>> {
    match timeout_at(deadline, open(state, context, project)).await {
        Ok(opened) => opened,
        Err(_) => {
            tracing::warn!(%project, "an incident question took too long before it read Signals");
            Ok(Err(SLOW.into()))
        }
    }
}

/// What `read` found, or `None` when Signals did not answer in the answer's time.
async fn read_by<T>(
    deadline: Instant,
    project: Uuid,
    read: impl Future<Output = AppResult<T>>,
) -> AppResult<Option<T>> {
    let error = match timeout_at(deadline, read).await {
        Ok(Ok(found)) => return Ok(Some(found)),
        Ok(Err(AppError::Unavailable(error))) => error.to_string(),
        Ok(Err(error)) => return Err(error),
        Err(_) => "too slow".to_owned(),
    };
    tracing::warn!(error, %project, "Signals did not answer an incident question");
    Ok(None)
}

async fn list(
    state: &AppState,
    context: &ExecutionContext,
    project: Option<Uuid>,
) -> AppResult<Value> {
    let Some(project) = project.or(context.project_id) else {
        return Ok(said(NO_PROJECT));
    };
    let deadline = Instant::now() + ANSWER_WITHIN;
    let open = match open_by(deadline, state, context, project).await? {
        Ok(open) => open,
        Err(refusal) => return Ok(said(refusal)),
    };
    let origin = state.config.origin();
    let name = &open.project.name;
    let guess = match context.conversation_id {
        Some(conversation) if context.project_id == Some(project) => {
            host_context::conversation_project_guess(
                &state.pool,
                context.organization_id,
                conversation,
                None,
            )
            .await?
        }
        _ => false,
    };
    let read = read_by(deadline, project, newest(&open, context)).await?;
    let Some((mut incidents, limited)) = read else {
        let answer = with_guess(unreachable(origin, project, name), guess);
        return Ok(told(answer, project, &[]));
    };
    incidents.retain(is_open);
    let silent = if incidents.is_empty() && !limited {
        // Too slow is as unknown as a failed read: the answer stands without it.
        timeout_at(deadline, silent(&open, context))
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    sort(&mut incidents);
    let answer = list_answer(origin, project, name, &incidents, limited, &silent);
    incidents.truncate(SHOWN);
    Ok(told(with_guess(answer, guess), project, &incidents))
}

/// The project's newest incidents of any state, and whether Signals left older ones out.
async fn newest(open: &Open, context: &ExecutionContext) -> AppResult<(Vec<Value>, bool)> {
    let project = open.project.id;
    let (actor, org) = (context.actor_id, context.organization_id);
    let (tenant, backend) = scope(&open.state, actor, org, project, false).await?;
    let data = Clients::configured(org)?
        .within_signals_project(project)
        .signals_read(&backend, &tenant, &["v1", "incidents"])
        .await?;
    let items = data["items"].as_array().ok_or_else(|| {
        AppError::Unavailable("Signals sent an incident list Studio cannot read.".into())
    })?;
    let limited = data["limited"] == true || items.len() >= LIST_LIMIT;
    let own = |item: &&Value| item["project_id"] == backend && item["tenant_id"] == tenant;
    Ok((items.iter().filter(own).cloned().collect(), limited))
}

/// The production applications that send nothing now. Without this read the answer still stands.
async fn silent(open: &Open, context: &ExecutionContext) -> Vec<Application> {
    let project = open.project.id;
    let (actor, org) = (context.actor_id, context.organization_id);
    match records(&open.state, actor, org, project, None).await {
        Ok(credentials) => applications(&credentials, Utc::now())
            .into_iter()
            .filter(|app| app.production() && app.state != Status::Sending)
            .take(SILENT)
            .collect(),
        Err(error) => {
            tracing::warn!(%error, %project, "could not read which applications send telemetry");
            Vec::new()
        }
    }
}

async fn get(
    state: &AppState,
    context: &ExecutionContext,
    asked: Option<&str>,
) -> AppResult<Value> {
    let here = incident_thread::here(&state.pool, context).await?;
    let Some(about) = which(state.config.origin(), context.project_id, asked, here) else {
        return Ok(said(WHICH));
    };
    let project = about.project;
    let deadline = Instant::now() + ANSWER_WITHIN;
    let open = match open_by(deadline, state, context, project).await? {
        Ok(open) => open,
        Err(refusal) => return Ok(said(refusal)),
    };
    let origin = state.config.origin();
    let read = read_by(deadline, project, details(&open, context, &about)).await?;
    let Some(found) = read else {
        let answer = unreachable(origin, project, &open.project.name);
        return Ok(told(answer, project, &[]));
    };
    if found.is_empty() {
        return Ok(said(WHICH));
    }
    let lines: Vec<String> = found
        .iter()
        .map(|(incident, more)| incident_line(origin, project, incident, more, Utc::now()))
        .collect();
    let incidents: Vec<Value> = found.into_iter().map(|(incident, _)| incident).collect();
    let answer = get_answer(origin, project, about.incidents.len(), &lines);
    Ok(told(answer, project, &incidents))
}

/// The newest incidents the question is about, with what Studio knows of each.
async fn details(
    open: &Open,
    context: &ExecutionContext,
    about: &Told,
) -> AppResult<Vec<(Value, More)>> {
    let mut incidents = Vec::new();
    let (actor, org) = (context.actor_id, context.organization_id);
    for id in about.incidents.iter().rev().take(SHOWN) {
        match read_incident(&open.state, actor, org, about.project, *id).await {
            Ok(incident) => incidents.push(incident),
            // Not this project's, or Signals no longer has it.
            Err(AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    sort(&mut incidents);
    let mut found = Vec::new();
    for incident in incidents {
        let more = more(open, context, &incident).await?;
        found.push((incident, more));
    }
    Ok(found)
}

/// The incidents a question is about: the one it names by link or ID, else the thread's. A bare
/// ID is one of the thread's incidents or one of the conversation's project.
fn which(
    origin: &str,
    home: Option<Uuid>,
    asked: Option<&str>,
    here: Option<Told>,
) -> Option<Told> {
    let Some(asked) = asked.map(str::trim).filter(|asked| !asked.is_empty()) else {
        return here;
    };
    let one = |project, incident| Told {
        project,
        incidents: vec![incident],
    };
    if let Ok(id) = asked.parse::<Uuid>() {
        return match here.filter(|here| here.incidents.contains(&id)) {
            Some(here) => Some(one(here.project, id)),
            None => home.map(|home| one(home, id)),
        };
    }
    let (link, origin) = (url::Url::parse(asked).ok()?, url::Url::parse(origin).ok()?);
    if link.origin() != origin.origin() {
        return None;
    }
    let path: Vec<&str> = link.path().trim_matches('/').split('/').collect();
    let ["projects", project, "incidents", incident] = path[..] else {
        return None;
    };
    Some(one(project.parse().ok()?, incident.parse().ok()?))
}

/// What Studio itself knows about an incident.
#[derive(Default)]
struct More {
    muted_until: Option<DateTime<Utc>>,
    /// The thread working on it, when every reader may open it.
    thread: Option<Uuid>,
    analysis: Option<String>,
}

async fn more(open: &Open, context: &ExecutionContext, incident: &Value) -> AppResult<More> {
    let project = open.project.id;
    let (actor, org) = (context.actor_id, context.organization_id);
    let Some(id) = id(incident) else {
        return Ok(More::default());
    };
    let (mute, _) = incident_error_mute(&open.state, actor, org, project, incident).await?;
    let link = crate::signal_discovery::incident_link(&open.state, actor, org, project, id).await?;
    let thread = match link.thread_id {
        Some(thread) => {
            let readers: Vec<Uuid> = context.audience.iter().copied().chain([actor]).collect();
            open.allowed
                .filter_permitted(&open.state.pool, &readers, &[thread], "read")
                .await?
                .contains(&thread)
                .then_some(thread)
        }
        None => None,
    };
    Ok(More {
        muted_until: time(&mute["muted_until"]),
        thread,
        analysis: link.analysis_summary,
    })
}

fn id(incident: &Value) -> Option<Uuid> {
    incident["id"].as_str()?.parse().ok()
}

fn time(value: &Value) -> Option<DateTime<Utc>> {
    value.as_str()?.parse().ok()
}

fn say_time(at: DateTime<Utc>) -> String {
    at.format("%-d %b %Y, %H:%M UTC").to_string()
}

fn is_open(incident: &Value) -> bool {
    id(incident).is_some() && incident["status"] == "open" && time(&incident["closed_at"]).is_none()
}

/// Production first, then the newest.
fn sort(incidents: &mut [Value]) {
    incidents.sort_by_key(|incident| {
        let environment = incident["environment"].as_str().unwrap_or_default();
        (
            !production_environment(environment),
            std::cmp::Reverse(time(&incident["opened_at"])),
        )
    });
}

/// What failed, with its real environment: the incident alert is about production only.
fn what(incident: &Value) -> String {
    let failed = what_failed(false, incident);
    let failed = failed.strip_suffix(" (production)").unwrap_or(&failed);
    match plain_environment(incident["environment"].as_str().unwrap_or_default()) {
        environment if environment.is_empty() => failed.to_owned(),
        environment => format!("{failed} ({environment})"),
    }
}

/// A project's name on one line, with nothing Markdown reads as formatting.
fn plain_name(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    escape(&name.chars().take(PROJECT_NAME_MAX).collect::<String>())
}

fn open_link(origin: &str, project: Uuid, incident: &Value) -> String {
    let id = incident["id"].as_str().unwrap_or_default();
    format!("[Open incident]({})", links::incident(origin, project, id))
}

fn see_all(origin: &str, project: Uuid) -> String {
    let link = links::signals_incidents(origin, project);
    format!("[See all incidents]({link})")
}

fn unreachable(origin: &str, project: Uuid, name: &str) -> String {
    format!(
        "I cannot reach Signals now, so I do not know what is broken in {}. Try again in a few minutes, or open [Incidents]({}).",
        plain_name(name),
        links::signals_incidents(origin, project)
    )
}

fn with_guess(answer: String, guess: bool) -> String {
    if guess {
        format!("{answer}\n\n{WRONG_PROJECT}")
    } else {
        answer
    }
}

/// `incidents` are the open ones, in the order [`sort`] gives them.
fn list_answer(
    origin: &str,
    project: Uuid,
    name: &str,
    incidents: &[Value],
    limited: bool,
    silent: &[Application],
) -> String {
    let name = plain_name(name);
    let all = see_all(origin, project);
    let older = format!(
        "Signals gives me the newest {LIST_LIMIT} incidents only, so older ones may be missing. {all}"
    );
    let head = match incidents.len() {
        0 if limited => {
            return format!(
                "I found no open incident in {name}, but I cannot see all of them. {older}"
            );
        }
        0 => {
            let mut said = vec![format!("No open incidents in {name}.")];
            said.extend(silent.iter().map(Application::sentence));
            return said.join(" ");
        }
        1 => format!("1 open incident in {name}:"),
        count if count > SHOWN => {
            format!("{count} open incidents in {name}. The {SHOWN} newest, production first:")
        }
        count => format!("{count} open incidents in {name}:"),
    };
    let lines: Vec<String> = incidents
        .iter()
        .take(SHOWN)
        .map(|incident| {
            let opened = time(&incident["opened_at"])
                .map(|at| format!(", opened {}", say_time(at)))
                .unwrap_or_default();
            let link = open_link(origin, project, incident);
            format!("- {}{opened}. {link}", what(incident))
        })
        .collect();
    let answer = format!("{head}\n\n{}", lines.join("\n"));
    if limited {
        format!("{answer}\n\n{older}")
    } else if incidents.len() > SHOWN {
        format!("{answer}\n\n{all}")
    } else {
        answer
    }
}

/// `count` incidents are meant and `lines` tells of at most [`SHOWN`] of them.
fn get_answer(origin: &str, project: Uuid, count: usize, lines: &[String]) -> String {
    if count == 1 {
        return lines.concat();
    }
    let list: Vec<String> = lines.iter().map(|line| format!("- {line}")).collect();
    let mut answer = format!(
        "This message is about {count} incidents:\n\n{}",
        list.join("\n")
    );
    if count > lines.len() {
        answer.push_str(&format!("\n\n{}", see_all(origin, project)));
    }
    answer.push_str("\n\nWhich one do you mean?");
    answer
}

/// How many errors Signals saw in the minute it opened a product incident. The record keeps that
/// number; only the time of the last failure moves.
fn first_errors(incident: &Value) -> Option<u64> {
    let value = incident["evidence"]["value"].as_f64()?;
    let requests = incident["evidence"]["product"]["requests"].as_f64();
    let errors = match (incident["scope"].as_str()?, incident["kind"].as_str()?) {
        ("product", "service.error_log") => value,
        // Its value is the failed share of the route's requests.
        ("product", "service.http_5xx") => value * requests?,
        _ => return None,
    };
    (errors >= 0.5).then_some(errors.round() as u64)
}

fn incident_line(
    origin: &str,
    project: Uuid,
    incident: &Value,
    more: &More,
    now: DateTime<Utc>,
) -> String {
    let opened = time(&incident["opened_at"]);
    let mut said = vec![format!("{}.", what(incident))];
    let since = if is_open(incident) {
        "Open since"
    } else {
        "Opened"
    };
    said.extend(opened.map(|at| format!("{since} {}.", say_time(at))));
    let seen = time(&incident["last_failure_at"]).map(|at| {
        if opened.is_some_and(|opened| opened.date_naive() == at.date_naive()) {
            at.format("%H:%M UTC").to_string()
        } else {
            say_time(at)
        }
    });
    said.extend(match (first_errors(incident), seen) {
        (Some(count), seen) => {
            let errors = if count == 1 { "error" } else { "errors" };
            let seen = seen
                .map(|at| format!(", last seen {at}"))
                .unwrap_or_default();
            Some(format!("{count} {errors} in the minute it opened{seen}."))
        }
        (None, Some(at)) => Some(format!("Last seen {at}.")),
        (None, None) => None,
    });
    if !is_open(incident)
        && let Some(at) = time(&incident["recovered_at"])
    {
        said.push(format!("Recovered {}.", say_time(at)));
    }
    match time(&incident["closed_at"]) {
        Some(at) => said.push(format!("Closed {}.", say_time(at))),
        None if incident["status"] == "closed" => said.push("Closed.".into()),
        None => {}
    }
    if let Some(until) = more.muted_until.filter(|until| *until > now) {
        said.push(format!("Muted until {}.", say_time(until)));
    }
    if let Some(analysis) = more.analysis.as_deref().and_then(plain_analysis) {
        said.push(format!(
            "Analysis by {}: {analysis}",
            studio_core::product_name!()
        ));
    }
    if let Some(thread) = more.thread {
        let link = links::thread(origin, &thread.to_string());
        said.push(format!("Work: [Open thread]({link})."));
    }
    said.push(open_link(origin, project, incident));
    said.join(" ")
}

/// The saved analysis is a model's text about untrusted telemetry: one line, cut, no formatting.
fn plain_analysis(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = host_context::neutralize(&text);
    let cut: String = text.chars().take(ANALYSIS_MAX).collect();
    let end = match cut.chars().last()? {
        _ if cut.len() < text.len() => "…",
        '.' | '!' | '?' => "",
        _ => ".",
    };
    Some(format!("{}{end}", escape(cut.trim_end())))
}

#[cfg(test)]
mod tests;
