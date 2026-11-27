//! `/hamster` commands (features/slack-and-teams-team-bots.md, section 7):
//!
//! - `/hamster ambient off|shadow|on`: the channel's ambient mode. An organization admin runs it:
//!   a chat user linked to a member who may manage the organization. That includes the person
//!   who connected the app.
//! - `/hamster mute [thread <message link>|channel] [for 1d|forever]` and
//!   `/hamster unmute [thread <message link>|channel]`: the bot stops unprompted posts in the
//!   channel or one thread. Anyone in the channel may run them. A mute lasts one day unless it
//!   says otherwise.
//!
//! - `/hamster quiet on|off`: the person's own messages stay out of ambient engagement. Mentions and
//!   direct messages still work. It affects only the person who runs it.
//! - `/hamster dm off|on`: whether the app sends this person questions and messages that wait
//!   for them in a direct message (`prompts`). It works anywhere, a direct message included.
//! - `/hamster updates`: the person chooses Slack for all their Supabuild updates (decision
//!   "Where should updates reach you?"): questions, decisions and teammates' messages, and a short
//!   line for progress and results. An unlinked person gets the link first. It works anywhere.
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
    • `/hamster mute [channel|thread <message link>] [for 1d|forever]` stops unasked posts. The default is one day.\n\
    • `/hamster unmute [channel|thread <message link>]` ends a mute.\n\
    • `/hamster quiet on|off` keeps your own messages out of my unasked notes. Mentions and direct messages still work.\n\
    • `/hamster dm off|on` stops or restarts questions I send you in a direct message.\n\
    • `/hamster pending` shows what waits for you.\n\
    • `/hamster updates` sends all your ",
    studio_core::product_name!(),
    " updates to you here, in direct messages."
);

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
    /// `/hamster updates`: all of the person's updates as direct messages.
    Updates,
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
        // `/hamster ambient` with no mode is how a person asks what this channel does now.
        Err(_) if ambient_query(text) && !provider.private_conversation(conversation) => {
            let mode = channels::mode(&state.pool, install, conversation).await?;
            return Ok(ambient_status(mode));
        }
        Err(sentence) => return Ok(sentence),
    };
    if let Command::Dm(on) = command {
        return Ok(
            match super::prompts::set_dm(&state.pool, install, user, on).await? {
                None => "Link your account first: send me a direct message, and I will send you the link.".into(),
                Some(()) if on => dm_on_reply(super::prompts::dm_enabled(&state.pool, install).await?).into(),
                Some(()) => concat!("I will not send you questions in a direct message. Find them in ", studio_core::product_name!(), ". Run `/hamster dm on` to start again.").into(),
            },
        );
    }
    if command == Command::Pending {
        return pending(state, provider, install, user).await;
    }
    if command == Command::Updates {
        return updates(state, install, org, user).await;
    }
    if provider.private_conversation(conversation) {
        return Ok("Commands work in channels. In a direct message I answer every message.".into());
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
                None => "until you run `/hamster unmute`".to_owned(),
                Some(d) => format!("for {}", describe(d)),
            };
            Ok(format!(
                "Muted {what} {until}. I will not post there, and a mention gets a private note on how to unmute. I still answer direct messages."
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
        Command::Dm(_) | Command::Pending | Command::Updates => {
            unreachable!("dm, pending and updates are handled before the channel check")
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

/// `/hamster pending`: what waits for the person, read as the member they are linked to.
async fn pending(
    state: &AppState,
    provider: Provider,
    install: Uuid,
    user: &str,
) -> AppResult<String> {
    const LINK_FIRST: &str =
        "Link your account first: send me a direct message, and I will send you the link.";
    let connection: Option<Uuid> = sqlx::query_scalar(
        "SELECT connection_id FROM chat_links WHERE install_id=$1 AND external_user_id=$2 AND revoked_at IS NULL",
    )
    .bind(install)
    .bind(user)
    .fetch_optional(&state.pool)
    .await?;
    let Some(connection) = connection else {
        return Ok(LINK_FIRST.into());
    };
    let Ok(grant) = crate::agent_access::home_grant(state, connection).await else {
        return Ok(LINK_FIRST.into());
    };
    let super::prompts::Waiting {
        text,
        total,
        messages,
    } = super::prompts::waiting(state, install, user, &grant).await?;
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

/// The `/hamster dm on` reply. With the app's setting off, the person's own switch is saved but
/// questions still stay in Supabuild, so the reply says so instead of promising DMs.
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
    " updates now come to you here, in direct messages: questions, decisions and teammates' messages, plus a short line when work progresses, finishes or fails. Reply under one to answer it. Run `/hamster dm off` to stop."
);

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

fn dm_on_reply(install_enabled: bool) -> &'static str {
    if install_enabled {
        "I will send you questions and messages that wait for you here, in a direct message. Reply under one to answer it. Run `/hamster dm off` to stop."
    } else {
        concat!(
            "Your direct messages are on. Questions still stay in ",
            studio_core::product_name!(),
            " until an admin turns on Questions in direct messages in Slack settings. Run `/hamster dm off` to turn your own direct messages off."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dm_on_reply_says_when_the_app_setting_is_off() {
        assert_eq!(
            dm_on_reply(true),
            "I will send you questions and messages that wait for you here, in a direct message. Reply under one to answer it. Run `/hamster dm off` to stop."
        );
        let off = dm_on_reply(false);
        assert_eq!(
            off,
            concat!(
                "Your direct messages are on. Questions still stay in ",
                studio_core::product_name!(),
                " until an admin turns on Questions in direct messages in Slack settings. Run `/hamster dm off` to turn your own direct messages off."
            )
        );
        assert!(!off.contains("here, in a direct message"));
        println!("install on:  {}\ninstall off: {off}", dm_on_reply(true));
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
}
