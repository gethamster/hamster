//! `/hamster` commands (features/slack-and-teams-team-bots.md, section 7):
//!
//! - `/hamster ambient off|shadow|on`: the channel's ambient mode. An organization admin runs it:
//!   a chat user linked to a member who may manage the organization. That includes the person
//!   who connected the app.
//! - `/hamster mute [thread <message link>|channel] [for 1d|forever]` and
//!   `/hamster unmute [thread <message link>|channel]`: the bot stops its unasked replies and its
//!   answers to mentions in the channel or one thread. Delivery updates still post. Anyone in the
//!   channel may run them. A mute lasts one day unless it says otherwise.
//!
//! - `/hamster quiet on|off`: the person's own messages stay out of ambient engagement. Mentions and
//!   direct messages still work. It affects only the person who runs it.
//! - `/hamster dm off|on`: whether the app sends this person updates in a direct message
//!   (`prompts`). It works anywhere, a direct message included.
//! - `/hamster updates`: the person chooses Slack for their Supabuild updates (decision
//!   "Where should updates reach you?"). A saved All stays; anything else becomes Balanced, which
//!   sends no progress or results. An unlinked person gets the link first. It works anywhere.
//! - `/hamster project [<name>]`: shows or sets the person's default direct-message project
//!   (`agent_connections.project_id` via `chat_links.connection_id`). It works anywhere.
//!
//! Slack cannot run a slash command inside a thread and sends no thread id, so a thread is named
//! by a link to any message in it.
//!
//! The reply goes back to the person who ran the command, and only to them.
use super::{
    Provider,
    channels::{self, Mode},
};
use crate::{AppState, error::AppResult};
use chrono::{Duration, Utc};
use sqlx::Row;
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

const DEFAULT_MUTE: Duration = Duration::days(1);
const LONGEST_MUTE: Duration = Duration::days(365);

pub(crate) const USAGE: &str = concat!(
    "Commands:\n\
    • `/hamster ambient off|shadow|on` sets how this channel takes part without being asked (organization admins).\n\
    • `/hamster mute [channel|thread <message link>]` stops unasked replies and answers to mentions, for one day by default. Delivery updates still post. Add a length at the end, as in `/hamster mute for 1d` or `/hamster mute forever`.\n\
    • `/hamster unmute [channel|thread <message link>]` ends a mute.\n\
    • `/hamster quiet on|off` keeps your own messages out of my unasked notes. Mentions and direct messages still work.\n\
    • `/hamster dm off|on` sets whether I send you updates in a direct message.\n\
    • `/hamster pending` shows what waits for you.\n\
    • `/hamster project [<name>]` shows or sets your default direct-message project.\n\
    • `/hamster updates` sends your ",
    studio_core::product_name!(),
    " updates to you in direct messages."
);

const CHANNELS_ONLY: &str =
    "That command works in channels. In a direct message I answer every message.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Channel,
    /// The thread's id: the `ts` of its first message.
    Thread(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Ambient(Mode),
    /// `None` is forever.
    Mute(Scope, Option<Duration>),
    Unmute(Scope),
    /// `/hamster quiet on|off`: the person's own messages stay out of ambient engagement.
    Quiet(bool),
    /// Direct-message prompts on or off for the person who ran it.
    Dm(bool),
    /// What waits for the person who ran it.
    Pending,
    /// `/hamster updates`: the person's updates as direct messages.
    Updates,
    /// `/hamster project [<name>]`: show or change the default direct-message project.
    Project(Option<String>),
}

/// Reads the text after `/hamster`. The error is the sentence to show the person.
pub(crate) fn parse(text: &str, channel: &str) -> Result<Command, String> {
    let mut words = text.split_whitespace();
    match words.next().map(str::to_lowercase).as_deref() {
        Some("ambient") => match (
            words.next().and_then(|w| Mode::parse(&w.to_lowercase())),
            words.next(),
        ) {
            (Some(mode), None) => Ok(Command::Ambient(mode)),
            _ => Err("Say `/hamster ambient off`, `shadow` or `on`.".into()),
        },
        Some("quiet") => match (words.next().map(str::to_lowercase).as_deref(), words.next()) {
            (Some("on"), None) => Ok(Command::Quiet(true)),
            (Some("off"), None) => Ok(Command::Quiet(false)),
            _ => Err("Say `/hamster quiet on` or `/hamster quiet off`.".into()),
        },
        Some("updates") => match words.next() {
            None => Ok(Command::Updates),
            Some(_) => Err("Say `/hamster updates`.".into()),
        },
        Some("dm") => match (words.next().map(str::to_lowercase).as_deref(), words.next()) {
            (Some("on"), None) => Ok(Command::Dm(true)),
            (Some("off"), None) => Ok(Command::Dm(false)),
            _ => Err("Say `/hamster dm off` or `/hamster dm on`.".into()),
        },
        Some("pending") if words.next().is_none() => Ok(Command::Pending),
        Some("project") => {
            let name: Vec<&str> = words.collect();
            if name.is_empty() {
                Ok(Command::Project(None))
            } else {
                Ok(Command::Project(Some(name.join(" "))))
            }
        }
        Some(verb @ ("mute" | "unmute")) => {
            let mute = verb == "mute";
            let mut scope = Scope::Channel;
            let mut length = Some(DEFAULT_MUTE);
            while let Some(word) = words.next() {
                match word.to_lowercase().as_str() {
                    "channel" => scope = Scope::Channel,
                    "thread" => {
                        let link = words.next().ok_or(
                            "Slack cannot run a command inside a thread. Add a link to a message in the thread: `/hamster mute thread <message link>`.",
                        )?;
                        scope = Scope::Thread(thread_of_link(link, channel)?);
                    }
                    "for" if mute => length = Some(duration(words.next().unwrap_or_default())?),
                    "forever" if mute => length = None,
                    _ => return Err(format!("I did not understand \"{word}\".\n{USAGE}")),
                }
            }
            Ok(if mute {
                Command::Mute(scope, length)
            } else {
                Command::Unmute(scope)
            })
        }
        _ => Err(USAGE.into()),
    }
}

/// `30m`, `12h` or `7d`, at most a year.
fn duration(word: &str) -> Result<Duration, String> {
    let unit = word.chars().last();
    let amount: Option<i64> = unit
        .and_then(|u| word.strip_suffix(u))
        .and_then(|n| n.parse().ok())
        .filter(|n| *n > 0);
    let length = match (amount, unit) {
        (Some(n), Some('m')) => Duration::try_minutes(n),
        (Some(n), Some('h')) => Duration::try_hours(n),
        (Some(n), Some('d')) => Duration::try_days(n),
        _ => None,
    };
    match length {
        Some(length) if length <= LONGEST_MUTE => Ok(length),
        Some(_) => Err("A mute can last at most 365d. Use `forever` for no end.".into()),
        None => Err("Give the length as 30m, 12h or 7d, or say `forever`.".into()),
    }
}

/// The thread a Slack message link names: the link's own `thread_ts` for a reply, else the
/// message's own `ts` (`p1700000000123456` is `1700000000.123456`). The link must be in this channel.
fn thread_of_link(link: &str, channel: &str) -> Result<String, String> {
    let bad = || {
        "That is not a link to a message in this channel. In Slack, choose Copy link on the message.".to_owned()
    };
    // Slack wraps a pasted link as <https://…|label>.
    let link = link
        .trim_matches(|c| c == '<' || c == '>')
        .split('|')
        .next()
        .unwrap_or_default();
    let (path, query) = link.split_once('?').unwrap_or((link, ""));
    let mut parts = path.rsplit('/');
    let (message, linked_channel) = (parts.next().ok_or_else(bad)?, parts.next().ok_or_else(bad)?);
    if parts.next() != Some("archives") || linked_channel != channel {
        return Err(bad());
    }
    let valid = |ts: &str| {
        ts.split_once('.').is_some_and(|(s, f)| {
            !s.is_empty() && !f.is_empty() && ts.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        })
    };
    if let Some(ts) = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("thread_ts="))
        .filter(|ts| valid(ts))
    {
        return Ok(ts.to_owned());
    }
    let digits = message
        .strip_prefix('p')
        .filter(|d| d.len() > 6 && d.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(bad)?;
    let (seconds, micros) = digits.split_at(digits.len() - 6);
    Ok(format!("{seconds}.{micros}"))
}

/// Runs one command for `user` in `conversation` and returns the reply for that person.
pub(crate) async fn run(
    state: &AppState,
    provider: Provider,
    install: Uuid,
    org: Uuid,
    conversation: &str,
    user: &str,
    text: &str,
) -> AppResult<String> {
    let command = match parse(text, conversation) {
        Ok(command) => command,
        // No advice for a command that a direct message then refuses.
        Err(_) if provider.private_conversation(conversation) && channel_verb(text) => {
            return Ok(CHANNELS_ONLY.into());
        }
        // `/hamster ambient` with no mode is how a person asks what this channel does now.
        Err(_) if ambient_query(text) => {
            let mode = channels::mode(&state.pool, install, conversation).await?;
            return Ok(ambient_status(mode));
        }
        Err(sentence) => return Ok(sentence),
    };
    if let Command::Dm(on) = command {
        return Ok(
            match super::prompts::set_dm(&state.pool, install, user, on).await? {
                None => "Link your account first: send me a direct message, and I will send you the link.".into(),
                Some(()) if on => dm_on_reply().into(),
                Some(()) => {
                    let version = sqlx::query_scalar::<_, Option<i64>>("SELECT app_version FROM chat_installs WHERE id=$1").bind(install).fetch_one(&state.pool).await;
                    let home = matches!(version, Ok(Some(version)) if version >= super::slack::MANIFEST_VERSION_HOME);
                    let find = if home { "Find what needs you in Slack Home and" } else { "Find what needs you" };
                    let find = super::prompts::in_supabuild(find, state.config.origin().trim_end_matches('/'));
                    provider.markup(&format!("I will not send you updates in a direct message. {find} Run `/hamster dm on` to start again."))
                }
            },
        );
    }
    if command == Command::Pending {
        return pending(state, provider, install, user).await;
    }
    if command == Command::Updates {
        return updates(state, install, org, user).await;
    }
    if let Command::Project(name) = command {
        return project(state, install, user, name.as_deref()).await;
    }
    if provider.private_conversation(conversation) {
        return Ok(CHANNELS_ONLY.into());
    }
    match command {
        Command::Ambient(mode) => {
            if !is_admin(state, install, org, user).await? {
                let linked = is_linked(state, install, user).await?;
                return Ok(format!(
                    "Only an organization admin can change this. Ask one to run `/hamster ambient {}`.{}",
                    mode.as_str(),
                    if linked {
                        ""
                    } else {
                        " If you are one, message me directly to link your account, then run the command again."
                    }
                ));
            }
            channels::set_mode(&state.pool, install, conversation, mode).await?;
            Ok(match mode {
                Mode::On => "Ambient engagement is on in this channel. I may add a short note or a reaction when something relevant comes up.",
                Mode::Shadow => "Ambient engagement is in shadow mode in this channel. I judge messages and record each decision, but I post nothing.",
                Mode::Off => "Ambient engagement is off in this channel. I answer mentions and direct messages only.",
            }
            .into())
        }
        Command::Mute(scope, length) => {
            let thread = thread_of(&scope);
            let expires = length.map(|d| Utc::now() + d);
            channels::mute(&state.pool, install, conversation, thread, expires, user).await?;
            let what = if thread.is_some() {
                "this thread"
            } else {
                "this channel"
            };
            let until = match length {
                None if thread.is_some() => {
                    "until you run `/hamster unmute thread <message link>`".to_owned()
                }
                None => "until you run `/hamster unmute`".to_owned(),
                Some(d) => format!("for {}", describe(d)),
            };
            Ok(format!(
                "Muted {what} {until}. I will not reply there. The first time each person mentions me, I tell them privately how to unmute. Delivery updates still post there, and I still answer direct messages."
            ))
        }
        Command::Quiet(quiet) => {
            channels::set_quiet(&state.pool, install, user, quiet).await?;
            Ok(if quiet {
                "Quiet is on. I will not reply unasked to your messages. Mentions and direct messages still work. Run `/hamster quiet off` to end it.".into()
            } else {
                "Quiet is off. I may reply unasked to your messages again.".into()
            })
        }
        // Answered before the channel check above.
        Command::Dm(_) | Command::Pending | Command::Updates | Command::Project(_) => {
            unreachable!("dm, pending, updates and project are handled before the channel check")
        }
        Command::Unmute(scope) => {
            let thread = thread_of(&scope);
            let was = channels::unmute(&state.pool, install, conversation, thread).await?;
            let what = if thread.is_some() {
                "thread"
            } else {
                "channel"
            };
            Ok(if was {
                format!("Unmuted this {what}.")
            } else {
                format!("This {what} had no mute.")
            })
        }
    }
}

/// `/hamster project [<name>]`: show or change the linked member's default direct-message project.
async fn project(
    state: &AppState,
    install: Uuid,
    user: &str,
    query: Option<&str>,
) -> AppResult<String> {
    const LINK_FIRST: &str =
        "Link your account first: send me a direct message, and I will send you the link.";
    let row = sqlx::query(
        "SELECT l.actor_id, l.connection_id, c.org_id, l.dm_project_id, \
                (c.revoked_at IS NULL AND c.expires_at > now()) AS live \
         FROM chat_links l \
         LEFT JOIN agent_connections c ON c.id = l.connection_id \
         WHERE l.install_id = $1 AND l.external_user_id = $2 AND l.revoked_at IS NULL",
    )
    .bind(install)
    .bind(user)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row.filter(|r| r.get::<Option<bool>, _>("live") == Some(true)) else {
        return Ok(LINK_FIRST.into());
    };
    let actor_id: Uuid = row.get("actor_id");
    let connection_id: Uuid = row.get("connection_id");
    let org_id: Uuid = row.get("org_id");
    // Only the member's own choice: a Slack link has no default project until they set one.
    let current_project_id: Option<Uuid> = row.get("dm_project_id");
    let projects = super::project_routing::readable_rows(state, actor_id, org_id, None).await?;
    if projects.is_empty() {
        return Ok(
            "You don't have read access to any active projects in this organization.".into(),
        );
    }
    let Some(query) = query.map(str::trim).filter(|q| !q.is_empty()) else {
        return Ok(format_project_list(&projects, current_project_id));
    };
    match resolve_project(&projects, query) {
        Ok(target) => {
            if Some(target.id) == current_project_id {
                return Ok(format!(
                    "*{}* is already your default direct-message project.",
                    target.name
                ));
            }
            if !set_default_project(&state.pool, connection_id, org_id, actor_id, target.id).await?
            {
                return Ok(LINK_FIRST.into());
            }
            Ok(format!(
                "Your default direct-message project is now *{}*. New direct messages without a named project will use it.",
                target.name
            ))
        }
        Err(ProjectMatchError::NotFound) => Ok(format!(
            "I couldn't find a project matching \"{query}\".\n\n{}\n\nRun `/hamster project <name>` to switch.",
            bullet_projects(&projects, current_project_id)
        )),
        Err(ProjectMatchError::Ambiguous(matches)) => {
            let names: Vec<&str> = matches.iter().map(|p| p.name.as_str()).collect();
            Ok(format!(
                "\"{query}\" matches more than one project: {}. Use a more specific name, e.g. `/hamster project {}`.",
                names.join(", "),
                names[0]
            ))
        }
    }
}

/// The migration that added `chat_links.dm_project_id`.
const DM_PROJECT_MIGRATION: i64 = 20261218180511;

/// Carries each member's earlier `/hamster project` choice into `chat_links.dm_project_id`, once
/// per link; Studio runs it at start. Before that column, linking set the member's grant project
/// to the install's project and `/hamster project` moved it, so a live link whose grant project
/// differs from its install's project holds a real choice. A grant still on the install's
/// project was the old default, not a choice, and stays NULL; so does a link on an install with
/// no project. Only links made before the column existed count: a later link's grant project is
/// not a choice. Safe to run again: a link already carried over is left alone.
pub async fn carry_over_dm_projects(pool: &sqlx::PgPool) -> AppResult<u64> {
    Ok(sqlx::query(
        "UPDATE chat_links l SET dm_project_id = c.project_id \
         FROM agent_connections c, chat_installs i, _sqlx_migrations m \
         WHERE c.id = l.connection_id AND i.id = l.install_id AND m.version = $1 \
           AND l.revoked_at IS NULL AND l.dm_project_id IS NULL \
           AND l.created_at < m.installed_on \
           AND i.project_id IS NOT NULL AND c.project_id <> i.project_id",
    )
    .bind(DM_PROJECT_MIGRATION)
    .execute(pool)
    .await?
    .rows_affected())
}

/// Persists the member's own default DM project on their Slack link (`chat_links.dm_project_id`,
/// what routing reads) and moves their chat connection's home there, preserving
/// `agent_connection_projects` coverage for the previous home project so existing threads keep
/// working seamlessly.
pub(crate) async fn set_default_project(
    pool: &sqlx::PgPool,
    connection_id: Uuid,
    org_id: Uuid,
    actor_id: Uuid,
    project_id: Uuid,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id, org_id, project_id) \
         SELECT id, org_id, project_id FROM agent_connections \
         WHERE id = $1 AND org_id = $2 AND actor_id = $3 \
           AND revoked_at IS NULL AND expires_at > now() AND project_id <> $4 \
         ON CONFLICT DO NOTHING",
    )
    .bind(connection_id)
    .bind(org_id)
    .bind(actor_id)
    .bind(project_id)
    .execute(&mut *tx)
    .await?;
    let updated = sqlx::query(
        "UPDATE agent_connections SET project_id = $4 \
         WHERE id = $1 AND org_id = $2 AND actor_id = $3 \
           AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(connection_id)
    .bind(org_id)
    .bind(actor_id)
    .bind(project_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // The member's choice is recorded on their live link even when the grant could not move:
    // routing reads the link, and checks read access on every message.
    let chosen = sqlx::query(
        "UPDATE chat_links SET dm_project_id = $2 WHERE connection_id = $1 AND revoked_at IS NULL",
    )
    .bind(connection_id)
    .bind(project_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(updated == 1 || chosen > 0)
}

#[derive(Debug, PartialEq, Eq)]
enum ProjectMatchError<'a> {
    NotFound,
    Ambiguous(Vec<&'a super::project_routing::ProjectCandidate>),
}

/// Resolves `<name>` by case-insensitive exact match (name or slug), then unambiguous prefix match.
fn resolve_project<'a>(
    projects: &'a [super::project_routing::ProjectCandidate],
    query: &str,
) -> Result<&'a super::project_routing::ProjectCandidate, ProjectMatchError<'a>> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Err(ProjectMatchError::NotFound);
    }
    let exact: Vec<_> = projects
        .iter()
        .filter(|p| p.name.to_lowercase() == needle || p.slug.to_lowercase() == needle)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    if exact.len() > 1 {
        return Err(ProjectMatchError::Ambiguous(exact));
    }
    let prefix: Vec<_> = projects
        .iter()
        .filter(|p| {
            p.name.to_lowercase().starts_with(&needle) || p.slug.to_lowercase().starts_with(&needle)
        })
        .collect();
    match prefix.len() {
        0 => Err(ProjectMatchError::NotFound),
        1 => Ok(prefix[0]),
        _ => Err(ProjectMatchError::Ambiguous(prefix)),
    }
}

fn bullet_projects(
    projects: &[super::project_routing::ProjectCandidate],
    current: Option<Uuid>,
) -> String {
    let lines: Vec<String> = projects
        .iter()
        .map(|p| {
            if Some(p.id) == current {
                format!("• {} (default)", p.name)
            } else {
                format!("• {}", p.name)
            }
        })
        .collect();
    format!("Projects you can read:\n{}", lines.join("\n"))
}

fn format_project_list(
    projects: &[super::project_routing::ProjectCandidate],
    current: Option<Uuid>,
) -> String {
    let heading = match current.map(|id| projects.iter().find(|p| p.id == id)) {
        Some(Some(p)) => format!("Your default direct-message project is *{}*.", p.name),
        Some(None) => {
            "Your default direct-message project is no longer available. When a direct message names no project and you can read several, I ask which one.".to_owned()
        }
        None => {
            "You have no default direct-message project. When a direct message names no project and you can read several, I ask which one.".to_owned()
        }
    };
    format!(
        "{heading}\n\n{}\n\nRun `/hamster project <name>` to set one.",
        bullet_projects(projects, current)
    )
}

/// `/hamster pending`: what waits for the person, read as the member they are linked to.
async fn pending(
    state: &AppState,
    provider: Provider,
    install: Uuid,
    user: &str,
) -> AppResult<String> {
    const LINK_FIRST: &str =
        "Link your account first: send me a direct message, and I will send you the link.";
    let binding: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id,connection_id FROM chat_links WHERE install_id=$1 AND external_user_id=$2 AND revoked_at IS NULL",
    )
    .bind(install)
    .bind(user)
    .fetch_optional(&state.pool)
    .await?;
    let Some((link, connection)) = binding else {
        return Ok(LINK_FIRST.into());
    };
    let Ok(grant) = crate::agent_access::home_grant(state, connection).await else {
        return Ok(LINK_FIRST.into());
    };
    let super::prompts::Waiting {
        text,
        total,
        messages,
    } = super::prompts::manual_waiting(state, install, user, link, &grant).await?;
    let open_at = super::prompts::summary_open(state.config.origin(), &messages);
    let open = if total > 0 && !open_at.is_empty() {
        format!("\n{}", super::prompts::in_supabuild("Open them", &open_at))
    } else {
        String::new()
    };
    Ok(provider.markup(&format!("{text}{open}")))
}

fn thread_of(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::Channel => None,
        Scope::Thread(ts) => Some(ts),
    }
}

fn describe(length: Duration) -> String {
    match (length.num_days(), length.num_hours(), length.num_minutes()) {
        (d, _, _) if d > 0 && length == Duration::days(d) => format!("{d}d"),
        (_, h, _) if h > 0 && length == Duration::hours(h) => format!("{h}h"),
        (_, _, m) => format!("{m}m"),
    }
}

/// The member a chat user is linked to, if any.
async fn linked_member(state: &AppState, install: Uuid, user: &str) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query(
        "SELECT actor_id FROM chat_links WHERE install_id=$1 AND external_user_id=$2 AND revoked_at IS NULL",
    )
    .bind(install)
    .bind(user)
    .fetch_optional(&state.pool)
    .await?
    .map(|row| row.get("actor_id")))
}

async fn is_linked(state: &AppState, install: Uuid, user: &str) -> AppResult<bool> {
    Ok(linked_member(state, install, user).await?.is_some())
}

/// Whether the chat user is linked to a member who may manage the organization.
async fn is_admin(state: &AppState, install: Uuid, org: Uuid, user: &str) -> AppResult<bool> {
    let Some(actor) = linked_member(state, install, user).await? else {
        return Ok(false);
    };
    Ok(state
        .authz
        .check(actor, org, org, "manage_org")
        .await
        .is_ok())
}

/// `/hamster updates`: a linked member's updates now come as direct messages; an unlinked chat
/// user gets the one-time link first.
async fn updates(state: &AppState, install: Uuid, org: Uuid, user: &str) -> AppResult<String> {
    let Some(member) = linked_member(state, install, user).await? else {
        return Ok(
            match super::link::offer(state, install, user, None).await? {
                Some(url) => format!(
                    "First link your Slack account to {PRODUCT_NAME}: open this link while signed in to {PRODUCT_NAME}. It works once, for 15 minutes: {url}\nThen run `/hamster updates` again."
                ),
                None => concat!(
                    "I sent you a link a moment ago. Open it while signed in to ",
                    studio_core::product_name!(),
                    ", then run `/hamster updates` again."
                )
                .into(),
            },
        );
    };
    crate::system_mcp::events::updates::choose(&state.pool, org, member, "slack").await?;
    super::prompts::set_dm(&state.pool, install, user, true).await?;
    Ok(UPDATES_ON.into())
}

/// What `/hamster updates` says once the member's updates come here.
pub(crate) const UPDATES_ON: &str = concat!(
    "Your ",
    studio_core::product_name!(),
    " updates now come to you in direct messages, such as questions, decisions, reviews and teammates' messages. Run `/hamster dm off` to stop."
);

fn channel_verb(text: &str) -> bool {
    let verb = text.split_whitespace().next().map(str::to_lowercase);
    verb.is_some_and(|verb| ["ambient", "mute", "unmute", "quiet"].contains(&verb.as_str()))
}

/// `/hamster ambient` and nothing else: the person wants the channel's current mode.
fn ambient_query(text: &str) -> bool {
    let mut words = text.split_whitespace();
    matches!(
        (
            words
                .next()
                .map(|word| word.eq_ignore_ascii_case("ambient")),
            words.next(),
        ),
        (Some(true), None)
    )
}

fn ambient_status(mode: Mode) -> String {
    let now = match mode {
        Mode::On => {
            "Ambient engagement is on in this channel. I may add a short note or a reaction when something relevant comes up."
        }
        Mode::Shadow => {
            "Ambient engagement is in shadow mode in this channel. I judge messages and record each decision, but I post nothing."
        }
        Mode::Off => {
            "Ambient engagement is off in this channel. I answer mentions and direct messages only."
        }
    };
    format!("{now} An organization admin changes it with `/hamster ambient off`, `shadow` or `on`.")
}

fn dm_on_reply() -> &'static str {
    "I will send you updates in a direct message. To answer one, reply under it. Run `/hamster dm off` to stop."
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_only_an_earlier_choice_becomes_the_dm_project() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_dm_project_carry", |pool| async move {
            // One active install per organization: the install with no project is in another.
            let (org, other_org) = (Uuid::new_v4(), Uuid::new_v4());
            for (id, slug) in [(org, "acme"), (other_org, "other")] {
                sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,$2,$2)")
                    .bind(id)
                    .bind(slug)
                    .execute(&pool)
                    .await?;
            }
            let (install_project, chosen, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            for (id, in_org, name) in [
                (install_project, org, "Platform"),
                (chosen, org, "System"),
                (other, other_org, "Other"),
            ] {
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,lower($3))")
                    .bind(id)
                    .bind(in_org)
                    .bind(name)
                    .execute(&pool)
                    .await?;
            }
            let (install, orphan) = (Uuid::new_v4(), Uuid::new_v4());
            for (id, in_org, project) in [(install, org, Some(install_project)), (orphan, other_org, None)] {
                sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,project_id) VALUES($1,$2,'slack',$3,'UAPP','ref',$4)")
                    .bind(id)
                    .bind(in_org)
                    .bind(id.to_string())
                    .bind(project)
                    .execute(&pool)
                    .await?;
            }
            // (Slack user, install, its org, grant project, revoked, linked before the column)
            let links = [
                ("UCHOSE", install, org, chosen, false, true),
                ("UDEFAULT", install, org, install_project, false, true),
                ("UGONE", install, org, chosen, true, true),
                ("UORPHAN", orphan, other_org, other, false, true),
                ("ULATER", install, org, chosen, false, false),
            ];
            for (user, install, org, project, revoked, earlier) in links {
                let (actor, connection) = (Uuid::new_v4(), Uuid::new_v4());
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(actor)
                    .bind(user)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',now()+interval '1 day')")
                    .bind(connection)
                    .bind(actor)
                    .bind(org)
                    .bind(project)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id,revoked_at,created_at) SELECT $1,$2,$3,$4,$5,CASE WHEN $6 THEN now() END,CASE WHEN $7 THEN m.installed_on - interval '1 day' ELSE now() END FROM _sqlx_migrations m WHERE m.version=$8")
                    .bind(Uuid::new_v4())
                    .bind(install)
                    .bind(user)
                    .bind(actor)
                    .bind(connection)
                    .bind(revoked)
                    .bind(earlier)
                    .bind(DM_PROJECT_MIGRATION)
                    .execute(&pool)
                    .await?;
            }
            assert_eq!(carry_over_dm_projects(&pool).await?, 1);
            // A second start changes nothing.
            assert_eq!(carry_over_dm_projects(&pool).await?, 0);
            let rows: Vec<(String, Option<Uuid>)> = sqlx::query_as(
                "SELECT external_user_id, dm_project_id FROM chat_links ORDER BY external_user_id",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(
                rows,
                vec![
                    ("UCHOSE".to_owned(), Some(chosen)),
                    ("UDEFAULT".to_owned(), None),
                    ("UGONE".to_owned(), None),
                    ("ULATER".to_owned(), None),
                    ("UORPHAN".to_owned(), None),
                ]
            );
            Ok(())
        })
        .await
    }

    #[test]
    fn dm_on_reply_confirms_direct_messages_are_on() {
        let reply = dm_on_reply();
        assert_eq!(
            reply,
            "I will send you updates in a direct message. To answer one, reply under it. Run `/hamster dm off` to stop."
        );
        assert!(!reply.contains("admin"));
    }

    /// Balanced, which the command saves, sends no progress or results.
    #[test]
    fn updates_reply_and_help_promise_only_what_balanced_sends() {
        assert_eq!(
            UPDATES_ON,
            format!(
                "Your {PRODUCT_NAME} updates now come to you in direct messages, such as questions, decisions, reviews and teammates' messages. Run `/hamster dm off` to stop."
            )
        );
        assert!(USAGE.ends_with(&format!(
            "`/hamster updates` sends your {PRODUCT_NAME} updates to you in direct messages."
        )));
    }

    #[test]
    fn ambient_takes_one_mode() {
        for (word, mode) in [
            ("off", Mode::Off),
            ("shadow", Mode::Shadow),
            ("on", Mode::On),
        ] {
            assert_eq!(
                parse(&format!("ambient {word}"), "C1"),
                Ok(Command::Ambient(mode))
            );
        }
        assert_eq!(
            parse(" AMBIENT  Off ", "C1"),
            Ok(Command::Ambient(Mode::Off))
        );
        for bad in ["ambient", "ambient maybe", "ambient on now"] {
            assert!(
                parse(bad, "C1").unwrap_err().contains("/hamster ambient"),
                "{bad}"
            );
        }
    }

    #[test]
    fn mute_defaults_to_the_channel_for_a_day() {
        let day = Some(Duration::days(1));
        assert_eq!(parse("mute", "C1"), Ok(Command::Mute(Scope::Channel, day)));
        assert_eq!(
            parse("mute channel", "C1"),
            Ok(Command::Mute(Scope::Channel, day))
        );
        assert_eq!(
            parse("mute for 1d", "C1"),
            Ok(Command::Mute(Scope::Channel, day))
        );
        assert_eq!(
            parse("mute for 7d", "C1"),
            Ok(Command::Mute(Scope::Channel, Some(Duration::days(7))))
        );
        assert_eq!(
            parse("mute channel for 12h", "C1"),
            Ok(Command::Mute(Scope::Channel, Some(Duration::hours(12))))
        );
        assert_eq!(
            parse("mute for 30m", "C1"),
            Ok(Command::Mute(Scope::Channel, Some(Duration::minutes(30))))
        );
        assert_eq!(
            parse("mute forever", "C1"),
            Ok(Command::Mute(Scope::Channel, None))
        );
        assert_eq!(parse("unmute", "C1"), Ok(Command::Unmute(Scope::Channel)));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_the_mute_reply_says_what_a_mute_leaves_on() -> anyhow::Result<()> {
        use crate::system_mcp::events::tests as events;
        studio_db::test_util::isolated("chat_mute_reply", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let (org, install) = super::super::worker::tests::install(&pool).await?;
            let reply = run(&state, Provider::Slack, install, org, "C1", "U1", "mute").await?;
            assert!(channels::muted(&pool, install, "C1", "1.1").await?);
            for kept in [
                "Delivery updates still post",
                "The first time each person mentions me",
            ] {
                assert!(reply.contains(kept), "{reply}");
            }
            assert!(USAGE.contains("Delivery updates still post"));
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_the_command_a_lasting_mute_names_ends_that_mute() -> anyhow::Result<()> {
        use crate::system_mcp::events::tests as events;
        studio_db::test_util::isolated("chat_mute_ends", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let (org, install) = super::super::worker::tests::install(&pool).await?;
            let link = "https://acme.slack.com/archives/C1/p1700000000123456";
            for mute in [
                "mute forever".to_owned(),
                format!("mute thread {link} forever"),
            ] {
                let reply = run(&state, Provider::Slack, install, org, "C1", "U1", &mute).await?;
                assert!(channels::muted(&pool, install, "C1", "1700000000.123456").await?);
                let named = reply
                    .split('`')
                    .find_map(|part| part.strip_prefix("/hamster "))
                    .expect("the reply names a command")
                    .replace("<message link>", link);
                run(&state, Provider::Slack, install, org, "C1", "U1", &named).await?;
                assert!(
                    !channels::muted(&pool, install, "C1", "1700000000.123456").await?,
                    "{mute}: {reply}"
                );
            }
            Ok(())
        })
        .await
    }

    #[test]
    fn mute_refuses_bad_lengths_and_unknown_words() {
        for bad in [
            "mute for",
            "mute for 0d",
            "mute for -1d",
            "mute for d",
            "mute for 1w",
            "mute for 400d",
            "mute for 99999999999999999999d",
        ] {
            assert!(parse(bad, "C1").is_err(), "{bad}");
        }
        assert!(
            parse("mute soon", "C1")
                .unwrap_err()
                .contains("did not understand")
        );
        // `for` and `forever` end nothing, so unmute does not take them.
        assert!(parse("unmute forever", "C1").is_err());
        assert!(parse("", "C1").unwrap_err().starts_with("Commands:"));
        assert!(parse("dance", "C1").unwrap_err().starts_with("Commands:"));
    }

    #[test]
    fn quiet_takes_on_or_off_only() {
        assert_eq!(parse("quiet on", "C1"), Ok(Command::Quiet(true)));
        assert_eq!(parse("QUIET Off", "C1"), Ok(Command::Quiet(false)));
        for bad in ["quiet", "quiet maybe", "quiet on now"] {
            assert!(parse(bad, "C1").unwrap_err().contains("quiet"), "{bad}");
        }
    }

    #[test]
    fn a_thread_is_named_by_a_message_link_in_this_channel() {
        let link = "https://t.slack.com/archives/C1/p1700000000123456";
        let thread = Scope::Thread("1700000000.123456".into());
        assert_eq!(
            parse(&format!("mute thread {link}"), "C1"),
            Ok(Command::Mute(thread, Some(Duration::days(1))))
        );
        assert_eq!(
            parse(&format!("mute thread {link} forever"), "C1"),
            Ok(Command::Mute(
                Scope::Thread("1700000000.123456".into()),
                None
            ))
        );
        // A reply's link names its thread through thread_ts; Slack wraps pasted links.
        let reply = "<https://t.slack.com/archives/C1/p1700000999000001?thread_ts=1700000000.123456&cid=C1|link>";
        assert_eq!(
            parse(&format!("unmute thread {reply}"), "C1"),
            Ok(Command::Unmute(Scope::Thread("1700000000.123456".into())))
        );
        assert!(
            parse("mute thread", "C1")
                .unwrap_err()
                .contains("inside a thread")
        );
        assert!(
            parse(&format!("mute thread {link}"), "C2")
                .unwrap_err()
                .contains("this channel")
        );
        for bad in [
            "nonsense",
            "https://t.slack.com/archives/C1/x123",
            "https://t.slack.com/archives/C1/p123",
        ] {
            assert!(parse(&format!("mute thread {bad}"), "C1").is_err(), "{bad}");
        }
    }

    #[test]
    fn a_length_reads_back_as_it_was_given() {
        for text in ["30m", "12h", "7d"] {
            assert_eq!(describe(duration(text).unwrap()), text);
        }
    }

    #[test]
    fn project_command_parses_no_args_and_multiword_names() {
        assert_eq!(parse("project", "C1"), Ok(Command::Project(None)));
        assert_eq!(parse("  PROJECT  ", "D1"), Ok(Command::Project(None)));
        assert_eq!(
            parse("project Platform", "D1"),
            Ok(Command::Project(Some("Platform".into())))
        );
        assert_eq!(
            parse("project  Hamster   OSS ", "C1"),
            Ok(Command::Project(Some("Hamster OSS".into())))
        );
        assert!(USAGE.contains("/hamster project [<name>]"));
    }

    #[test]
    fn resolve_project_matches_exact_and_unambiguous_prefix() {
        use super::super::project_routing::ProjectCandidate;
        let mk = |name: &str, slug: &str| ProjectCandidate {
            id: Uuid::new_v4(),
            name: name.into(),
            slug: slug.into(),
            description: None,
            repositories: vec![],
            recent_threads: vec![],
        };
        let projects = vec![
            mk("Hamster OSS", "hamster-oss"),
            mk("Platform Core", "platform-core"),
            mk("Platform Edge", "platform-edge"),
        ];
        // Case-insensitive exact match on name or slug
        assert_eq!(
            resolve_project(&projects, "hamster oss").unwrap().id,
            projects[0].id
        );
        assert_eq!(
            resolve_project(&projects, "PLATFORM-CORE").unwrap().id,
            projects[1].id
        );
        // Unambiguous prefix match
        assert_eq!(
            resolve_project(&projects, "ham").unwrap().id,
            projects[0].id
        );
        assert_eq!(
            resolve_project(&projects, "platform e").unwrap().id,
            projects[2].id
        );
        // Ambiguous prefix
        match resolve_project(&projects, "plat") {
            Err(ProjectMatchError::Ambiguous(found)) => assert_eq!(found.len(), 2),
            other => panic!("expected Ambiguous, got {other:?}"),
        }
        // Not found
        assert_eq!(
            resolve_project(&projects, "nonexistent"),
            Err(ProjectMatchError::NotFound)
        );
        // List formatting marks the default
        let list = format_project_list(&projects, Some(projects[0].id));
        assert!(list.contains("Your default direct-message project is *Hamster OSS*."));
        assert!(list.contains("• Hamster OSS (default)"));
        assert!(list.contains("• Platform Core"));
        assert!(list.contains("/hamster project <name>"));
        let none = format_project_list(&projects, None);
        assert!(none.starts_with("You have no default direct-message project."));
        assert!(!none.contains("(default)"));
    }
}
