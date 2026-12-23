//! Whether each application sends telemetry now. The setup guide, and so Slack, the web app and
//! `read signals`, all say it from here.
use super::setups::{Reading, reading};
use crate::chat::incident_notice::{code, production_environment};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

/// Without a batch for this long, an application has stopped. The setup watcher waits as long.
const STOPPED_AFTER: TimeDelta = TimeDelta::hours(24);
/// Up to this many applications are all named. Past it, every production one is, up to
/// [`NAMED_MAX`], and the rest are counted.
const NAMED: usize = 3;
const NAMED_MAX: usize = 10;
const NAME_MAX: usize = 80;

/// In the order people hear them: what needs a person first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Sending {
    NeverSent,
    Stopped,
    Sending,
}

impl Sending {
    fn as_str(self) -> &'static str {
        match self {
            Self::NeverSent => "never_sent",
            Self::Stopped => "stopped",
            Self::Sending => "sending",
        }
    }
}

/// One application in one environment. Live keys with the same name and environment are the same
/// application: a new key next to the old one is how a token is replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Application {
    name: String,
    environment: String,
    last_received: Option<DateTime<Utc>>,
    pub state: Sending,
}

impl Application {
    pub(crate) fn json(&self) -> Value {
        json!({
            "name": self.name,
            "environment": self.environment,
            "state": self.state.as_str(),
            "lastReceivedAt": self.last_received,
        })
    }

    fn production(&self) -> bool {
        production_environment(&self.environment)
    }

    fn sentence(&self) -> String {
        let name: String = self.name.split_whitespace().collect::<Vec<_>>().join(" ");
        let name = match name.chars().take(NAME_MAX).collect::<String>() {
            name if name.is_empty() => "an unnamed application".into(),
            name => code(&name),
        };
        let environment: String = self
            .environment
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "._:-".contains(*c))
            .take(NAME_MAX)
            .collect();
        let app = if environment.is_empty() {
            name
        } else {
            format!("{name} ({environment})")
        };
        let at = self
            .last_received
            .map(|at| at.format("%-d %b %Y, %H:%M UTC").to_string())
            .unwrap_or_default();
        match self.state {
            Sending::NeverSent if self.production() => format!(
                "{app} has not sent any telemetry yet, so Hamster cannot open production incidents for it."
            ),
            Sending::NeverSent => format!("{app} has not sent any telemetry yet."),
            Sending::Stopped => format!(
                "{app} has sent nothing since {at}. If that app still runs, check that its token and endpoint are still set."
            ),
            Sending::Sending => format!("{app} is sending telemetry, last received {at}."),
        }
    }
}

/// The live applications in Signals' credential records: production first, then what is silent.
pub(crate) fn applications(items: &[Value], now: DateTime<Utc>) -> Vec<Application> {
    let mut found: Vec<Application> = Vec::new();
    for item in items {
        let last_received = match reading(item) {
            Reading::Revoked => continue,
            Reading::Waiting => None,
            Reading::Received(at) => at.parse().ok(),
        };
        let text = |field: &str| item[field].as_str().unwrap_or_default().trim().to_owned();
        let (name, environment) = (text("name"), text("environment"));
        match found
            .iter_mut()
            .find(|app| !name.is_empty() && app.name == name && app.environment == environment)
        {
            Some(app) => app.last_received = app.last_received.max(last_received),
            None => found.push(Application {
                name,
                environment,
                last_received,
                state: Sending::NeverSent,
            }),
        }
    }
    for app in &mut found {
        app.state = match app.last_received {
            None => Sending::NeverSent,
            Some(at) if now - at >= STOPPED_AFTER => Sending::Stopped,
            Some(_) => Sending::Sending,
        };
    }
    found.sort_by_key(|app| (!app.production(), app.state));
    found
}

/// The production applications' state: the one that most needs a person, or `no_application`.
pub(crate) fn production_state(apps: &[Application]) -> &'static str {
    apps.first()
        .filter(|app| app.production())
        .map_or("no_application", |app| app.state.as_str())
}

/// What each application sends, in plain sentences. `telemetry` is the page's Markdown link.
pub(crate) fn summary(project: &str, apps: &[Application], telemetry: &str) -> String {
    let production = apps.iter().filter(|app| app.production()).count();
    let named = production.clamp(NAMED, NAMED_MAX);
    let mut sentences: Vec<String> = apps.iter().take(named).map(Application::sentence).collect();
    match apps.len().saturating_sub(named) {
        0 => {}
        1 => sentences.push(format!("{telemetry} shows 1 more application.")),
        more => sentences.push(format!("{telemetry} shows {more} more applications.")),
    }
    if production == 0 {
        sentences.push(
            "None of them is a production application, and Hamster messages people about production incidents only."
                .into(),
        );
    }
    format!("In {project}, {}", sentences.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TELEMETRY: &str = "[Settings → Telemetry](https://hamster.example/t)";

    fn now() -> DateTime<Utc> {
        "2026-12-23T15:00:00Z".parse().unwrap()
    }

    fn app(name: &str, environment: &str, at: &str) -> Value {
        json!({"name": name, "environment": environment, "revoked_at": "", "last_received_at": at})
    }

    #[test]
    fn an_application_stops_after_24_hours_without_a_batch() {
        let state = |at: &str| applications(&[app("shop", "production", at)], now())[0].state;
        assert_eq!(state(""), Sending::NeverSent);
        assert_eq!(state("2026-12-22T15:00:01Z"), Sending::Sending);
        assert_eq!(state("2026-12-22T15:00:00Z"), Sending::Stopped);
        // A clock a little ahead of this one.
        assert_eq!(state("2026-12-23T15:00:09Z"), Sending::Sending);
        let stopped = applications(&[app("shop", "prod", "2026-12-19T09:12:00Z")], now());
        assert_eq!(
            summary("Checkout", &stopped, TELEMETRY),
            "In Checkout, `shop` (prod) has sent nothing since 19 Dec 2026, 09:12 UTC. If that app still runs, check that its token and endpoint are still set."
        );
        assert_eq!(production_state(&stopped), "stopped");
    }

    #[test]
    fn a_replaced_key_is_one_application_and_a_revoked_one_is_none() {
        let mut revoked = app("old", "production", "2026-12-23T14:00:00Z");
        revoked["revoked_at"] = json!("2026-12-23T14:30:00Z");
        let apps = applications(
            &[
                app("shop", "production", ""),
                app("shop", "production", "2026-12-23T14:00:00Z"),
                app("shop", "staging", ""),
                revoked,
            ],
            now(),
        );
        let states: Vec<_> = apps
            .iter()
            .map(|app| (app.environment.as_str(), app.state))
            .collect();
        assert_eq!(
            states,
            [
                ("production", Sending::Sending),
                ("staging", Sending::NeverSent)
            ]
        );
    }

    #[test]
    fn many_applications_name_the_production_ones_and_count_the_rest() {
        let mut items: Vec<Value> = (0..4)
            .map(|n| app(&format!("dev-{n}"), "development", "2026-12-23T14:00:00Z"))
            .collect();
        let development = summary("Shop", &applications(&items, now()), TELEMETRY);
        assert!(development.ends_with(&format!("{TELEMETRY} shows 1 more application. None of them is a production application, and Hamster messages people about production incidents only.")), "{development}");
        items.extend((0..4).map(|n| app(&format!("live-{n}"), "production", "")));
        let apps = applications(&items, now());
        let text = summary("Shop", &apps, TELEMETRY);
        for n in 0..4 {
            assert!(
                text.contains(&format!("`live-{n}` (production) has not sent")),
                "{text}"
            );
        }
        assert!(!text.contains("dev-"), "{text}");
        assert!(
            text.ends_with(&format!("{TELEMETRY} shows 4 more applications.")),
            "{text}"
        );
        assert_eq!(production_state(&apps), "never_sent");
        assert_eq!(production_state(&[]), "no_application");
    }

    #[test]
    fn a_name_cannot_format_link_or_mention() {
        let odd = applications(&[app("a`\n<!here> [x](http://e)", "pro](x)", "")], now());
        assert_eq!(
            odd[0].sentence(),
            "`aˋ <!here> [x](http://e)` (prox) has not sent any telemetry yet."
        );
    }
}
