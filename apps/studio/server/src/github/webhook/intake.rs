//! Only the fields below leave the authenticated webhook handler. In
//! particular, neither a comment nor a review supplies its body to Studio.
use super::{GitHub, is_valid_head_sha};
use crate::signal_discovery::github::{Delivery, Details, Event, Failure};
use serde_json::Value;

fn line(value: &str, limit: usize) -> String {
    value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

fn own_app(login: &str) -> bool {
    let Some(name) = login.strip_suffix("[bot]") else {
        return false;
    };
    GitHub::get()
        .ok()
        .and_then(|app| app.held())
        .is_some_and(|app| app.slug.eq_ignore_ascii_case(name))
        || studio_core::env::var("STUDIO_GITHUB_APP_SLUG")
            .is_ok_and(|slug| slug.eq_ignore_ascii_case(name))
        || ["hamster", "hamster-oss"]
            .iter()
            .any(|slug| name.eq_ignore_ascii_case(slug))
}

fn web_url(value: &str) -> bool {
    let web = GitHub::get()
        .ok()
        .and_then(|app| app.held())
        .map(|app| app.web().to_owned())
        .unwrap_or_else(|| crate::github::app::DEFAULT_WEB.to_owned());
    value.len() <= 512
        && value
            .strip_prefix(web.trim_end_matches('/'))
            .is_some_and(|tail| {
                tail.starts_with('/')
                    && !tail.contains(['?', '\\'])
                    && !tail.contains(char::is_whitespace)
                    && !tail.contains(char::is_control)
            })
}

/// Both transports pass through this final allow-list. Hosted metadata is
/// signed inside the event token and never taken from an HTTP header.
pub(super) fn bounded(mut delivery: Delivery) -> Option<Delivery> {
    let d = &mut delivery.details;
    if delivery.installation <= 0
        || delivery.repository <= 0
        || delivery.number == Some(0)
        || delivery.id.is_empty()
        || delivery.id.len() > 128
        || !delivery
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || own_app(&d.author)
        || !web_url(&d.url)
    {
        return None;
    }
    d.author = line(&d.author, 80);
    d.title = line(&d.title, 200);
    d.state = line(&d.state, 32);
    if d.author.is_empty() || d.title.is_empty() || d.state.is_empty() {
        return None;
    }
    match (delivery.event, &mut d.ci) {
        (Event::Check | Event::Workflow, Some(ci)) => {
            ci.check = line(&ci.check, 100);
            if ci.check.is_empty()
                || !is_valid_head_sha(&ci.head_sha)
                || !web_url(&ci.run_url)
                || !matches!(
                    ci.conclusion.as_str(),
                    "failure" | "timed_out" | "startup_failure" | "action_required"
                )
            {
                return None;
            }
        }
        (Event::Check | Event::Workflow, None) | (_, Some(_)) => return None,
        _ => {
            delivery.number?;
        }
    }
    Some(delivery)
}

pub(super) fn raw(kind: &str, id: &str, body: &[u8]) -> Option<Delivery> {
    let payload: Value = serde_json::from_slice(body).ok()?;
    let event = Event::parse(kind, payload["action"].as_str()?)?;
    let repository = payload["repository"]["id"].as_i64()?;
    let installation = payload["installation"]["id"].as_i64()?;
    let item = match event {
        Event::Issue | Event::Comment => &payload["issue"],
        Event::Pull | Event::Review => &payload["pull_request"],
        Event::Workflow | Event::Check => &payload[kind],
    };
    // A fork may contribute to this repository, never to a different base.
    if let Some(base) = item.pointer("/base/repo/id")
        && base.as_i64() != Some(repository)
    {
        return None;
    }
    let activity = match event {
        Event::Comment => &payload["comment"],
        Event::Review => &payload["review"],
        _ => item,
    };
    let sender = payload.pointer("/sender/login").and_then(Value::as_str);
    let author = activity
        .pointer("/user/login")
        .and_then(Value::as_str)
        .or_else(|| activity.pointer("/actor/login").and_then(Value::as_str))
        .or(sender)?;
    if sender.is_some_and(own_app) {
        return None;
    }
    let url = activity["html_url"]
        .as_str()
        .or_else(|| item["html_url"].as_str())?;
    // Check runs can link to a check-suite view with a query string.
    let url = url.split_once('?').map_or(url, |(path, _)| path);
    let (number, title, state, ci) = if matches!(event, Event::Check | Event::Workflow) {
        let check = item["name"].as_str()?;
        let conclusion = item["conclusion"].as_str()?;
        let head_sha = item["head_sha"].as_str()?;
        let number = item["pull_requests"]
            .as_array()
            .and_then(|prs| {
                prs.iter().find(|pr| {
                    pr.pointer("/base/repo/id")
                        .is_none_or(|id| id.as_i64() == Some(repository))
                })
            })
            .and_then(|pr| pr["number"].as_u64());
        (
            number,
            check,
            conclusion,
            Some(Failure {
                check: check.into(),
                conclusion: conclusion.into(),
                head_sha: head_sha.into(),
                run_url: url.into(),
            }),
        )
    } else {
        let state = activity["state"]
            .as_str()
            .or_else(|| item["state"].as_str())?;
        (
            Some(item["number"].as_u64()?),
            item["title"].as_str()?,
            state,
            None,
        )
    };
    let bug = item["labels"].as_array().is_some_and(|labels| {
        labels.iter().any(|l| {
            l["name"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("bug"))
        })
    });
    bounded(Delivery {
        event,
        repository,
        installation,
        number,
        id: id.into(),
        details: Details {
            author: author.into(),
            title: title.into(),
            state: state.into(),
            url: url.into(),
            ci,
            bug,
        },
    })
}
