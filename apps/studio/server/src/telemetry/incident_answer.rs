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
use uuid::Uuid;

/// Incidents one answer names.
const SHOWN: usize = 5;
/// Silent production applications one answer names.
const SILENT: usize = 3;
const PROJECT_NAME_MAX: usize = 80;
const ANALYSIS_MAX: usize = 300;

const NO_ACCESS: &str = "You cannot read this project. Ask an admin of this instance for access.";
const NOT_HERE: &str = "I cannot show this here, because not everyone in this channel can read the project. Ask me in a direct message.";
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

/// The answer with the records it names, for the reply's source links.
fn told(answer: String, project: Uuid, incidents: &[Value]) -> Value {
    let named: Vec<Value> = incidents
        .iter()
        .map(|incident| {
            json!({"incidentId": incident["id"], "projectId": project, "title": what(incident)})
        })
        .collect();
    json!({"answer": answer, "incidents": named})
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
    let allowed = AllowedProjects::load(state, context).await?;
    let Some(found) = allowed.get(project).cloned() else {
        let theirs = audience::actor_reads_project(state, actor, org, project).await?;
        let refusal = match readers {
            Readers::Channel(..) | Readers::Unknown if theirs => NOT_HERE,
            _ => NO_ACCESS,
        };
        return Ok(Err(refusal.into()));
    };
    if readers == Readers::Others && context.project_id != Some(project) {
        return Ok(Err(NOT_WITH_OTHERS.into()));
    }
    if let Some(refusal) = channel_refusal(state, org, project, &readers).await? {
        return Ok(Err(refusal.into()));
    }
    let state = allowed.state_for(state, project)?;
    let (tenant, backend) = match scope(&state, actor, org, project, false).await {
        Ok(scope) => scope,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Err(NO_ACCESS.into())),
        Err(_) => return Ok(Err(not_configured_message(&state, project))),
    };
    let clients = Clients::configured(org).map(|clients| clients.within_signals_project(project));
    let connected = clients.as_ref().is_ok_and(|clients| {
        clients
            .signals_read_enabled(&backend, &tenant)
            .unwrap_or(false)
    });
    if !connected {
        return Ok(Err(not_configured_message(&state, project)));
    }
    if clients?.uses_private_signals(&backend, &tenant)?
        && !audience::execution_context_allows_platform(&state, context).await
    {
        return Ok(Err(NOT_HERE.into()));
    }
    Ok(Ok(Open {
        state,
        allowed,
        project: found,
    }))
}

/// The incident card's rule for a channel: every person there, linked to Hamster or not.
async fn channel_refusal(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    readers: &Readers,
) -> AppResult<Option<&'static str>> {
    let (install, channel) = match readers {
        Readers::Asker | Readers::Others => return Ok(None),
        Readers::Unknown => return Ok(Some(UNCHECKED)),
        Readers::Channel(install, channel) => (*install, channel),
    };
    let verdict = match crate::chat::install(state, install).await {
        Ok(Some(install)) => check_post_audience(state, &install, org, project, channel).await,
        Ok(None) => return Ok(Some(UNCHECKED)),
        Err(error) => Err(error),
    };
    Ok(match verdict {
        Ok(AudienceVerdict::Allow) => None,
        Ok(AudienceVerdict::Stopped(_) | AudienceVerdict::Refused(_)) => Some(NOT_HERE),
        Err(error) => {
            tracing::warn!(%error, %project, "could not check who reads an incident answer");
            Some(UNCHECKED)
        }
    })
}

async fn list(
    state: &AppState,
    context: &ExecutionContext,
    project: Option<Uuid>,
) -> AppResult<Value> {
    let Some(project) = project.or(context.project_id) else {
        return Ok(said(NO_PROJECT));
    };
    let open = match open(state, context, project).await? {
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
    let (mut incidents, limited) = match newest(&open, context).await {
        Ok(read) => read,
        Err(AppError::Unavailable(error)) => {
            tracing::warn!(error, %project, "Signals did not answer an incident question");
            return Ok(said(with_guess(unreachable(origin, project, name), guess)));
        }
        Err(error) => return Err(error),
    };
    incidents.retain(is_open);
    let silent = if incidents.is_empty() && !limited {
        silent(&open, context).await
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
    let open = match open(state, context, project).await? {
        Ok(open) => open,
        Err(refusal) => return Ok(said(refusal)),
    };
    let origin = state.config.origin();
    let mut incidents = Vec::new();
    let (actor, org) = (context.actor_id, context.organization_id);
    for id in about.incidents.iter().rev().take(SHOWN) {
        match read_incident(&open.state, actor, org, project, *id).await {
            Ok(incident) => incidents.push(incident),
            // Not this project's, or Signals no longer has it.
            Err(AppError::NotFound) => {}
            Err(AppError::Unavailable(error)) => {
                tracing::warn!(error, %project, "Signals did not answer an incident question");
                return Ok(said(unreachable(origin, project, &open.project.name)));
            }
            Err(error) => return Err(error),
        }
    }
    if incidents.is_empty() {
        return Ok(said(WHICH));
    }
    sort(&mut incidents);
    let mut lines = Vec::new();
    for incident in &incidents {
        let more = more(&open, context, incident).await?;
        lines.push(incident_line(origin, project, incident, &more, Utc::now()));
    }
    let answer = get_answer(origin, project, about.incidents.len(), &lines);
    Ok(told(answer, project, &incidents))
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
    let failed = what_failed(incident);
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
