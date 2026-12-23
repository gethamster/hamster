//! Slack notice when a production Signals incident opens (decision 741342c7, Option D).
//!
//! Who is told is a per-project setting: the instance admins and the people who added a
//! production application by DM (`telemetry_incident_destinations`; no row means both on), and an
//! optional private channel (`chat_project_channels`, purpose [`CHANNEL_PURPOSE`]).
//! DMs are `chat_prompts` rows of kind `notice` (target: the project). A second incident within
//! [`STORM_MINUTES`] joins the person's open notice and updates it in place with every name, so a
//! bad deploy does not use up their hourly prompt limit. Channel posts use the same bucket
//! (`channel.rs`). Nothing is sent on recovery: only `signal.incident.opened.v1` calls [`notify`].
//!
//! A route (`routes.rs`) replaces these destinations for one service. An edit notifies nobody in
//! Slack, so a routed person's notice takes only repeats of the failure it names: any other
//! failure is a new DM. Past the hourly limit a notice waits in the person's summary ([`unsent`]).

use crate::{
    AppState,
    chat::media::escape,
    error::AppResult,
    platform_telemetry::sanitize_error,
    system_mcp::links::{self, ProjectSettingsPage},
};
use serde_json::{Value, json};
use sqlx::{PgExecutor, PgPool, Row};
use std::collections::HashMap;
use uuid::Uuid;

mod channel;
pub(crate) mod routes;
pub(crate) use channel::{post_channel_next, prune};

/// One DM, and one channel post, per project per this many minutes; later incidents in the
/// window update it with the count. The one place to change the storm bucket.
pub(crate) const STORM_MINUTES: i32 = 10;
/// The `chat_project_channels` purpose for incident posts.
pub(crate) const CHANNEL_PURPOSE: &str = "incidents";
/// How long an unsent notice is still tried, and how long channel posts are kept.
pub(crate) const KEEP_DAYS: i32 = 30;
/// The failures a shared message names; it counts the others.
const NAMES_MAX: usize = 10;
/// The services with their own alerts that the setup guide names; it counts the others.
const ROUTES_NAMED: usize = 5;
/// How long a person's summary counts a notice the hourly limit held back.
const UNSENT_HOURS: i32 = 24;
/// Customer-written values (service, route, error type) are cleaned and cut to this length.
const VALUE_MAX: usize = 80;

/// The one production rule: a product incident whose environment is `production` or `prod`.
pub(crate) fn is_production(scope: &str, environment: &str) -> bool {
    scope == "product" && production_environment(environment)
}

pub(crate) fn production_environment(environment: &str) -> bool {
    matches!(
        environment.trim().to_ascii_lowercase().as_str(),
        "production" | "prod"
    )
}

fn cleaned(value: Option<&str>) -> Option<String> {
    let value = value.map(str::trim).filter(|v| !v.is_empty())?;
    let clean = sanitize_error(value, VALUE_MAX * 4);
    let cut: String = clean.chars().take(VALUE_MAX).collect();
    (!cut.trim().is_empty()).then(|| code(&cut))
}

/// A name as a Slack code span, where Slack makes no mention, channel, link or formatting of it.
pub(crate) fn code(name: &str) -> String {
    format!("`{}`", name.trim().replace('`', "ˋ"))
}

/// `workspace_setup_failed` as "Workspace setup failed"; `None` for a name of any other form.
fn in_words(error_type: &str) -> Option<String> {
    let name = error_type.trim();
    let plain = name.contains('_')
        && name.len() <= VALUE_MAX
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && sanitize_error(name, VALUE_MAX * 4) == name;
    plain.then(|| {
        let words = name.split('_').filter(|word| !word.is_empty());
        let words = words.collect::<Vec<_>>().join(" ");
        words[..1].to_ascii_uppercase() + &words[1..]
    })
}

/// What failed, from the incident's own evidence: `HTTP 5xx on <route>` or the first error type,
/// each customer-written value in a code span. For a service with a route, an error type such as
/// `workspace_setup_failed` reads "Workspace setup failed".
/// Never the error message, stack trace, log body or trace id.
pub(crate) fn what_failed(routed: bool, incident: &Value) -> String {
    let service = cleaned(incident["service"].as_str()).unwrap_or_else(|| "a service".into());
    let product = &incident["evidence"]["product"];
    let route = cleaned(product["route"].as_str());
    let error_type = product["errors"].as_array().and_then(|errors| {
        errors
            .iter()
            .filter_map(|e| e["error_type"].as_str())
            .find_map(|name| {
                let words = routed.then(|| in_words(name)).flatten();
                words.or_else(|| cleaned(Some(name)))
            })
    });
    let what = match (incident["kind"].as_str(), route, error_type) {
        (Some("service.http_5xx"), Some(route), _) => format!("HTTP 5xx on {route}"),
        (_, _, Some(error_type)) => error_type,
        (_, Some(route), None) => format!("Errors on {route}"),
        _ => "Errors".into(),
    };
    format!("{what} in {service} (production)")
}

/// The DM choices. No row means both on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DmChoices {
    pub admins: bool,
    pub adders: bool,
}

pub(crate) async fn dm_choices(pool: &PgPool, project: Uuid) -> AppResult<DmChoices> {
    let row: Option<(bool, bool)> = sqlx::query_as(
        "SELECT notify_admins,notify_adders FROM telemetry_incident_destinations WHERE project_id=$1",
    )
    .bind(project)
    .fetch_optional(pool)
    .await?;
    let (admins, adders) = row.unwrap_or((true, true));
    Ok(DmChoices { admins, adders })
}

/// The project's incident channel, when one is chosen in a live Slack install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Channel {
    pub install: Uuid,
    pub id: String,
    pub name: Option<String>,
    pub stopped: bool,
}

pub(crate) struct ChosenChannel(pub Option<Channel>);

impl ChosenChannel {
    /// The channel that gets posts: chosen and not stopped.
    pub(crate) fn live(self) -> Option<(Uuid, Channel)> {
        self.0.filter(|c| !c.stopped).map(|c| (c.install, c))
    }
}

pub(crate) async fn channel(pool: &PgPool, project: Uuid) -> AppResult<ChosenChannel> {
    let row = sqlx::query(
        "SELECT c.install_id,c.channel_id,c.channel_name,c.stopped_at IS NOT NULL AS stopped \
         FROM chat_project_channels c JOIN chat_installs i ON i.id=c.install_id AND i.revoked_at IS NULL \
         WHERE c.project_id=$1 AND c.purpose=$2 AND c.channel_id IS NOT NULL \
         ORDER BY c.updated_at DESC LIMIT 1",
    )
    .bind(project)
    .bind(CHANNEL_PURPOSE)
    .fetch_optional(pool)
    .await?;
    Ok(ChosenChannel(row.map(|row| Channel {
        install: row.get("install_id"),
        id: row.get("channel_id"),
        name: row.get("channel_name"),
        stopped: row.get("stopped"),
    })))
}

/// Who gets a DM now, one Slack user per member (their newest live link): still an active
/// reader of the live project, with a live link and agent connection, DMs not turned off, and
/// for one of `{REASON}`. `$3`/`$4` narrow it to one Slack user at post time; `$5` is the
/// services [`ROUTED`] looks up.
const RECIPIENTS: &str = "SELECT DISTINCT ON (l.actor_id) l.install_id,l.external_user_id,l.actor_id \
     FROM chat_installs i \
     JOIN chat_links l ON l.install_id=i.id AND l.revoked_at IS NULL \
     JOIN agent_connections c ON c.id=l.connection_id AND c.actor_id=l.actor_id AND c.org_id=i.org_id \
       AND c.revoked_at IS NULL AND c.expires_at>now() \
     JOIN projects p ON p.id=$2 AND p.org_id=i.org_id AND p.archived_at IS NULL \
     LEFT JOIN telemetry_incident_destinations d ON d.project_id=p.id \
     WHERE i.org_id=$1 AND i.provider='slack' \
       AND ($3::uuid IS NULL OR (l.install_id=$3 AND l.external_user_id=$4)) \
       AND {REACHES} AND {OPTED_IN} \
       AND authz_permission_valid(i.org_id,l.actor_id,p.id,'read',false,ARRAY[]::uuid[]) \
       AND ({REASON}) \
     ORDER BY l.actor_id, l.created_at DESC";

/// Told about an incident: an admin or the creator of a live production application, while that
/// box is on.
const CHOSEN: &str = "(COALESCE(d.notify_admins,true) AND {ADMIN}) \
     OR (COALESCE(d.notify_adders,true) AND EXISTS(SELECT 1 FROM telemetry_applications a \
       WHERE a.project_id=p.id AND a.created_by=l.actor_id AND a.revoked_at IS NULL \
         AND lower(btrim(a.environment)) IN ('production','prod')))";

/// Told about an incident that a route sent: named in the route of one of the services `$5`.
const ROUTED: &str = "EXISTS(SELECT 1 FROM jsonb_array_elements(COALESCE(d.routes,'[]'::jsonb)) r \
     WHERE r->>'service'=ANY($5::text[]) AND r->'people' ? l.actor_id::text)";

/// Told that the incident channel stopped, whatever the boxes say.
const ADMIN: &str =
    "authz_permission_valid(i.org_id,l.actor_id,i.org_id,'manage_org',false,ARRAY[]::uuid[])";

fn recipients_sql(reason: &str) -> String {
    RECIPIENTS
        .replace("{REASON}", reason)
        .replace("{ADMIN}", ADMIN)
        .replace("{REACHES}", super::prompts::REACHES)
        .replace("{OPTED_IN}", super::prompts::SLACK_OPTED_IN)
}

pub(crate) async fn recipients(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<Vec<(Uuid, String, Uuid)>> {
    people(pool, org, project, CHOSEN, &[]).await
}

/// The admins who may read the project: whom to tell that its incident channel stopped.
async fn reading_admins(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<Vec<(Uuid, String, Uuid)>> {
    people(pool, org, project, ADMIN, &[]).await
}

async fn people(
    db: impl PgExecutor<'_>,
    org: Uuid,
    project: Uuid,
    reason: &str,
    services: &[String],
) -> AppResult<Vec<(Uuid, String, Uuid)>> {
    Ok(sqlx::query_as(&recipients_sql(reason))
        .bind(org)
        .bind(project)
        .bind(None::<Uuid>)
        .bind(None::<String>)
        .bind(services)
        .fetch_all(db)
        .await?)
}

/// Re-checked just before a notice DM of this module is posted or edited. Other notices pass.
pub(crate) async fn still_told(
    pool: &PgPool,
    install: Uuid,
    user: &str,
    project: Uuid,
    detail: &Value,
) -> AppResult<bool> {
    let services = routed(detail);
    let reason = if services.is_some() {
        ROUTED
    } else if detail.get("incidents").is_some() {
        CHOSEN
    } else if detail["channelStopped"] == true {
        ADMIN
    } else {
        return Ok(true);
    };
    let told = reaches(
        pool,
        install,
        user,
        project,
        reason,
        services.as_deref().unwrap_or_default(),
    )
    .await?;
    if let Some(services) = services.filter(|_| !told) {
        tracing::warn!(%project, slack_user = user, ?services,
            "an incident route skipped a person: they left the route, lost access or turned messages off before it was sent");
    }
    Ok(told)
}

/// Whether `reason` still tells this person about the project's incidents.
async fn reaches(
    pool: &PgPool,
    install: Uuid,
    user: &str,
    project: Uuid,
    reason: &str,
    services: &[String],
) -> AppResult<bool> {
    let org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1")
        .bind(install)
        .fetch_optional(pool)
        .await?;
    let Some(org) = org else { return Ok(false) };
    Ok(sqlx::query(&recipients_sql(reason))
        .bind(org)
        .bind(project)
        .bind(Some(install))
        .bind(Some(user))
        .bind(services)
        .fetch_optional(pool)
        .await?
        .is_some())
}

/// The notices the hourly limit held back, newest first, which this person may still see. They get
/// no message of their own, so the person's summary counts and names them for [`UNSENT_HOURS`].
pub(crate) async fn unsent(
    pool: &PgPool,
    install: Uuid,
    user: &str,
) -> AppResult<Vec<(Uuid, Value)>> {
    let held: Vec<(Uuid, Value)> = sqlx::query_as(
        "SELECT target_id,detail FROM chat_prompts \
         WHERE install_id=$1 AND external_user_id=$2 AND kind='notice' AND state='open' \
           AND message_ts IS NULL AND detail ? 'quiet' AND detail ? 'incidents' \
           AND created_at>now()-make_interval(hours=>$3) \
         ORDER BY created_at DESC",
    )
    .bind(install)
    .bind(user)
    .bind(UNSENT_HOURS)
    .fetch_all(pool)
    .await?;
    // A burst holds back many notices of few routes: each rule is read once.
    let mut rules: HashMap<(Uuid, Option<Vec<String>>), bool> = HashMap::new();
    let mut unsent = Vec::with_capacity(held.len());
    for (project, detail) in held {
        let rule = (project, routed(&detail));
        let told = match rules.get(&rule) {
            Some(told) => *told,
            None => {
                let reason = if rule.1.is_some() { ROUTED } else { CHOSEN };
                let services = rule.1.as_deref().unwrap_or_default();
                let told = reaches(pool, install, user, project, reason, services).await?;
                rules.insert(rule, told);
                told
            }
        };
        if told {
            unsent.push((project, detail));
        }
    }
    Ok(unsent)
}

/// The services whose routes sent this notice; `None` for a notice no route sent.
fn routed(detail: &Value) -> Option<Vec<String>> {
    detail["routed"]
        .is_array()
        .then(|| strings(&detail["routed"]))
}

/// A `thread.updated` "started" event for the hand-off thread of an incident this person already
/// has a DM about. The All profile's generic notice for it repeats that DM, so it is skipped.
pub(crate) async fn already_told(
    pool: &PgPool,
    install: Uuid,
    user: &str,
    event: &Value,
) -> AppResult<bool> {
    let data = &event["data"];
    if event["name"] != "thread.updated" || data["change"] != "started" {
        return Ok(false);
    }
    let Some(thread) = data["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM signals_discovery_jobs j JOIN chat_prompts p \
           ON p.install_id=$2 AND p.external_user_id=$3 AND p.kind='notice' AND p.target_id=j.project_id \
             AND p.detail->'incidents' ? j.incident_id::text \
             AND (p.message_ts IS NOT NULL OR (p.state='open' AND NOT p.detail ? 'quiet')) \
         WHERE j.kind='incident' AND j.thread_id=$1)",
    )
    .bind(thread)
    .bind(install)
    .bind(user)
    .fetch_one(pool)
    .await?)
}

/// Names of the people a DM would reach now, for the setup guide.
pub(crate) async fn recipient_names(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<Vec<String>> {
    let actors: Vec<Uuid> = recipients(pool, org, project)
        .await?
        .into_iter()
        .map(|(_, _, actor)| actor)
        .collect();
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(btrim(name),''),'a teammate') FROM users WHERE id=ANY($1) ORDER BY name",
    )
    .bind(&actors)
    .fetch_all(pool)
    .await?)
}

/// Who hears about a production incident now: the people a DM reaches, the incident channel that
/// gets posts, and whom the services with their own alerts tell instead.
#[derive(Clone, Debug, Default)]
pub(crate) struct Told {
    pub names: Vec<String>,
    pub channel: Option<String>,
    pub routes: Vec<routes::Reached>,
}

pub(crate) async fn told(pool: &PgPool, org: Uuid, project: Uuid) -> AppResult<Told> {
    Ok(Told {
        names: recipient_names(pool, org, project).await?,
        channel: channel(pool, project)
            .await?
            .live()
            .map(|(_, c)| c.name.unwrap_or(c.id)),
        routes: routes::reached(pool, org, project).await?,
    })
}

impl Told {
    /// What Hamster does when an incident opens, for every text that says it. `named` is only for
    /// a text the asker alone reads: any other gives no person's name and no private channel's
    /// name. `None` when nobody is told.
    pub(crate) fn phrase(&self, named: bool) -> Option<String> {
        let names: Vec<String> = self.names.iter().map(|name| escape(name)).collect();
        let people = match (names.as_slice(), named) {
            ([], _) => None,
            ([one], true) => Some(format!("DM {one}")),
            ([rest @ .., last], true) => Some(format!("DM {} and {last}", rest.join(", "))),
            ([_], false) => Some("send a direct message to 1 person".into()),
            (all, false) => Some(format!("send a direct message to {} people", all.len())),
        };
        let post = self.channel.as_ref().map(|channel| match named {
            true => format!("post in #{}", escape(channel)),
            false => "post in the project's incident channel".into(),
        });
        let does: Vec<String> = people.into_iter().chain(post).collect();
        (!does.is_empty()).then(|| does.join(" and "))
    }

    /// Whom one service's own alerts tell, so its words follow the same rule as the usual ones.
    fn of(&self, route: &routes::Reached) -> Told {
        Told {
            names: route.people.clone(),
            // A post needs the channel, so `channel` holds its name whenever a route posts.
            channel: self.channel.clone().filter(|_| route.channel),
            routes: vec![],
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Facts {
    incident: Uuid,
    /// The service as its telemetry names it, to find its route. Never shown.
    service: String,
    project_name: String,
    what: String,
    opened_at: Option<i64>,
}

fn opened_at(incident: &Value) -> Option<i64> {
    incident["opened_at"]
        .as_str()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.timestamp())
}

/// Every failure of a shared message, newest first, one line each: at most [`NAMES_MAX`], then how
/// many of the `count` incidents are not named. A failure that repeats is one line with its count,
/// so it hides no other.
fn named<'a>(newest_first: impl IntoIterator<Item = &'a str>, count: usize) -> String {
    let kinds = newest_first
        .into_iter()
        .fold(Vec::<(&str, usize)>::new(), |mut kinds, name| {
            match kinds.iter_mut().find(|(known, _)| *known == name) {
                Some((_, times)) => *times += 1,
                None => kinds.push((name, 1)),
            }
            kinds
        });
    let shown = &kinds[..kinds.len().min(NAMES_MAX)];
    let others = count.saturating_sub(shown.iter().map(|(_, times)| times).sum());
    let lines = shown.iter().map(|(name, times)| match times {
        1 => format!("• {name}"),
        _ => format!("• {name}: {times} incidents"),
    });
    let rest = match others {
        0 => None,
        1 => Some("and 1 other".to_owned()),
        _ => Some(format!("and {others} others")),
    };
    lines.chain(rest).collect::<Vec<_>>().join("\n")
}

/// The `what` of each incident a notice holds, oldest first. A notice of an older version has none.
fn whats(detail: &Value) -> Vec<String> {
    strings(&detail["whats"])
}

fn strings(list: &Value) -> Vec<String> {
    let list = list.as_array().into_iter().flatten();
    list.filter_map(|v| v.as_str().map(str::to_owned)).collect()
}

/// The DM card. One incident links to it; several are named and link to the project's incident
/// list. `incidents` and `whats` are oldest first and end with this one.
fn dm_detail(
    origin: &str,
    project: Uuid,
    facts: &Facts,
    incidents: &[String],
    whats: &[String],
) -> Value {
    let count = incidents.len();
    let list = (count > 1).then(|| named(whats.iter().rev().map(String::as_str), count));
    let (title, link, open) = if list.is_none() {
        (
            facts.what.clone(),
            links::incident(origin, project, &facts.incident.to_string()),
            "Open incident",
        )
    } else {
        (
            format!("{count} production incidents opened"),
            links::signals_incidents(origin, project),
            "Open incidents",
        )
    };
    let settings = links::project_settings(origin, project, ProjectSettingsPage::Telemetry);
    let mut card = json!({
        "kind": "notice",
        "context": format!("New incident · {}", facts.project_name),
        "title": title,
        "verbatim": true,
        "open": open,
        "footer": {
            "text": "You get this because of the incident alerts in",
            "label": "Settings → Telemetry",
            "url": settings,
        },
    });
    if let Some(at) = facts.opened_at {
        card["at"] = json!(at);
    }
    let mut text = format!("New incident in {}: {title}", code(&facts.project_name));
    if let Some(list) = list {
        text = format!("{text}\n{list}");
        card["quote"] = json!(list);
    }
    json!({
        "notice": true,
        "incidents": incidents,
        "whats": whats,
        "card": card,
        "text": text,
        "link": link,
    })
}

/// How many incidents an incident notice holds; `None` for any other prompt.
pub(crate) fn held(detail: &Value) -> Option<i64> {
    detail["incidents"].as_array().map(|ids| ids.len() as i64)
}

/// Tells each chosen destination about one opened production incident, once. The route of the
/// incident's service decides when there is one; without one the project's usual destinations do.
pub(crate) async fn notify(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    incident: &Value,
) -> AppResult<()> {
    let scope = incident["scope"].as_str().unwrap_or_default();
    let environment = incident["environment"].as_str().unwrap_or_default();
    if !is_production(scope, environment) {
        return Ok(());
    }
    let service = incident["service"].as_str().unwrap_or_default().trim();
    let route = routes::load(&state.pool, project)
        .await?
        .into_iter()
        .find(|route| route.service == service);
    let Some(incident_id) = incident["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(());
    };
    let project_name: Option<String> = sqlx::query_scalar(
        "SELECT name FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    let Some(project_name) = project_name else {
        return Ok(());
    };
    let facts = Facts {
        incident: incident_id,
        service: service.to_owned(),
        project_name,
        what: what_failed(route.is_some(), incident),
        opened_at: opened_at(incident),
    };
    let origin = state.config.origin().trim_end_matches('/').to_owned();
    let mut queued = false;
    let told = match &route {
        Some(route) => {
            let services = [route.service.clone()];
            let told = people(&state.pool, org, project, ROUTED, &services).await?;
            let reached = told.iter().map(|(_, _, member)| *member).collect();
            routes::log_skipped(&state.pool, org, project, route, &reached).await?;
            told
        }
        None => recipients(&state.pool, org, project).await?,
    };
    let routed = route.as_ref().map(|route| route.service.as_str());
    for (install, user, _) in told {
        queued |= dm(
            &state.pool,
            &origin,
            install,
            &user,
            project,
            &facts,
            routed,
        )
        .await?;
    }
    if route.as_ref().is_none_or(|route| route.channel) {
        if let Some((install, channel)) = channel(&state.pool, project).await?.live() {
            queued |= channel::queue(&state.pool, install, &channel.id, project, &facts).await?;
        } else if let Some(route) = &route {
            tracing::warn!(%project, service = %route.service,
                "an incident route has no incident channel to post in");
        }
    }
    if queued {
        super::worker::wake_prompts();
    }
    Ok(())
}

/// Queues or updates one person's DM. True when something new waits to be posted or refreshed.
/// Routed incidents and the others never share a message: each is checked again by its own rule
/// before it is sent. A routed one joins only a message that already names the same failure.
async fn dm(
    pool: &PgPool,
    origin: &str,
    install: Uuid,
    user: &str,
    project: Uuid,
    facts: &Facts,
    route: Option<&str>,
) -> AppResult<bool> {
    let id = facts.incident.to_string();
    let mut tx = pool.begin().await?;
    // One reader runs at a time, but lock the person's notices so a retry never races itself.
    sqlx::query(
        "SELECT id FROM chat_prompts \
         WHERE install_id=$1 AND external_user_id=$2 AND kind='notice' AND target_id=$3 AND detail ? 'incidents' \
         ORDER BY created_at DESC LIMIT 20 FOR UPDATE",
    )
    .bind(install)
    .bind(user)
    .bind(project)
    .execute(&mut *tx)
    .await?;
    let told: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_prompts \
         WHERE install_id=$1 AND external_user_id=$2 AND kind='notice' AND target_id=$3 AND detail->'incidents' ? $4)",
    )
    .bind(install)
    .bind(user)
    .bind(project)
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;
    if told {
        return Ok(false);
    }
    // A notice Slack has not taken yet holds every incident until it is posted.
    let open: Option<(Uuid, Value)> = sqlx::query_as(
        "SELECT id,detail FROM chat_prompts \
         WHERE install_id=$1 AND external_user_id=$2 AND kind='notice' AND target_id=$3 AND detail ? 'incidents' \
           AND state='open' AND NOT detail ? 'quiet' AND (detail ? 'routed')=$5 \
           AND (NOT $5 OR (detail->'whats' ? $6 AND detail->'routed' ? $7)) \
           AND (message_ts IS NULL OR COALESCE((detail->>'postedAt')::timestamptz,created_at)>now()-make_interval(mins=>$4)) \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(install)
    .bind(user)
    .bind(project)
    .bind(STORM_MINUTES)
    .bind(route.is_some())
    .bind(&facts.what)
    .bind(route.unwrap_or_default())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((prompt, detail)) = open {
        let mut incidents = strings(&detail["incidents"]);
        incidents.push(id);
        let mut whats = whats(&detail);
        whats.push(facts.what.clone());
        let next = dm_detail(origin, project, facts, &incidents, &whats);
        // More incidents than `detail.count` make a posted notice due for an edit. `attempts` and
        // `updated_at` stay: they time the next try, and hold off a second server during an edit.
        sqlx::query(
            "UPDATE chat_prompts SET detail=(detail - 'card' - 'text' - 'link' - 'incidents') || $2 WHERE id=$1",
        )
        .bind(prompt)
        .bind(&next)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(true);
    }
    tx.commit().await?;
    let (incidents, whats) = (std::slice::from_ref(&id), std::slice::from_ref(&facts.what));
    let mut detail = dm_detail(origin, project, facts, incidents, whats);
    if let Some(service) = route {
        detail["routed"] = json!([service]);
    }
    let item = super::prompts::Item {
        kind: "notice",
        target: project,
        request: format!("incident:{id}"),
        detail,
    };
    super::prompts::insert(pool, install, user, &item).await?;
    Ok(true)
}

/// One line for the setup guide saying who is told, by name when `named` ([`Told::phrase`]): the
/// project's usual destinations, and those of each service with its own route. `settings` is a
/// Markdown link.
pub(crate) fn guide_line(told: &Told, named: bool, settings: &str, signals: &str) -> String {
    let opens = "Hamster opens an incident when errors repeat, in any environment. Only production incidents send alerts";
    let usual = told.phrase(named);
    if told.routes.is_empty() {
        return match usual {
            Some(told) => {
                format!("{opens}. When one opens, I will {told}. Change this in {settings}.")
            }
            None => format!(
                "{opens}, and nobody gets them now. You see incidents on {signals}. Change this in {settings}."
            ),
        };
    }
    let usual = usual.map_or_else(
        || format!("nobody gets an alert, and you see it on {signals}"),
        |told| format!("I will {told}"),
    );
    let own: Vec<String> = told
        .routes
        .iter()
        .take(ROUTES_NAMED)
        .map(|route| {
            let service = cleaned(Some(&route.service)).unwrap_or_else(|| "a service".into());
            match told.of(route).phrase(named) {
                Some(told) => format!("for {service} I will {told}"),
                None => format!("for {service} nobody gets an alert now"),
            }
        })
        .collect();
    let more = match told.routes.len().saturating_sub(ROUTES_NAMED) {
        0 => String::new(),
        1 => ", and 1 more service has its own".into(),
        more => format!(", and {more} more services have their own"),
    };
    format!(
        "{opens}. When one opens, {usual}. Some services have their own alerts instead: {}{more}. Change the usual alerts in {settings}, which also lists the services with their own.",
        own.join("; ")
    )
}

#[cfg(test)]
mod tests;
