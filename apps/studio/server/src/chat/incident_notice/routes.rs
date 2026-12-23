//! Alert routes: for one service's incidents, the people to message and whether the project's
//! incident channel gets a post (`telemetry_incident_destinations.routes`). A matching route
//! decides alone; without one the project's usual destinations apply.

use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool, types::Json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const ROUTES_MAX: usize = 50;
const PEOPLE_MAX: usize = 50;
const SERVICE_MAX: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Route {
    /// The service name as its telemetry sends it.
    pub service: String,
    /// Members to message.
    pub people: Vec<Uuid>,
    /// Also post in the project's incident channel.
    pub channel: bool,
}

pub(crate) async fn load(pool: &PgPool, project: Uuid) -> AppResult<Vec<Route>> {
    let routes: Option<Json<Vec<Route>>> = sqlx::query_scalar(
        "SELECT routes FROM telemetry_incident_destinations WHERE project_id=$1",
    )
    .bind(project)
    .fetch_optional(pool)
    .await?;
    Ok(routes.map(|Json(routes)| routes).unwrap_or_default())
}

/// Routes as they are stored: trimmed names, each person once. A route that tells nobody is
/// refused, so a mistake never silences a service.
pub(crate) fn checked(routes: Vec<Route>) -> AppResult<Vec<Route>> {
    if routes.len() > ROUTES_MAX {
        return Err(invalid("Use at most 50 routes."));
    }
    let mut services = HashSet::new();
    routes
        .into_iter()
        .map(|route| {
            let service = route.service.trim().to_owned();
            if service.is_empty() || service.chars().count() > SERVICE_MAX {
                return Err(invalid(
                    "Each route needs a service name of at most 128 characters.",
                ));
            }
            if !services.insert(service.clone()) {
                return Err(invalid("Use one route for each service."));
            }
            let mut seen = HashSet::new();
            let people: Vec<Uuid> = route
                .people
                .into_iter()
                .filter(|person| seen.insert(*person))
                .collect();
            if people.len() > PEOPLE_MAX {
                return Err(invalid("Choose at most 50 people for a route."));
            }
            if people.is_empty() && !route.channel {
                return Err(invalid(
                    "Each route needs at least one person or the incident channel.",
                ));
            }
            Ok(Route {
                service,
                people,
                channel: route.channel,
            })
        })
        .collect()
}

/// Everyone in a route must be able to read the project when it is saved.
pub(crate) async fn check_people(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    routes: &[Route],
) -> AppResult<()> {
    let people: Vec<Uuid> = routes.iter().flat_map(|r| r.people.clone()).collect();
    let all_read: bool = sqlx::query_scalar(
        "SELECT COALESCE(bool_and(authz_permission_valid($1,person,$2,'read',false,ARRAY[]::uuid[])),true) \
         FROM unnest($3::uuid[]) AS person",
    )
    .bind(org)
    .bind(project)
    .bind(&people)
    .fetch_one(pool)
    .await?;
    if all_read {
        Ok(())
    } else {
        Err(invalid(
            "Choose people who can read this project. One of them cannot, or is no longer a member.",
        ))
    }
}

/// Refuses a save after which a route reaches nobody, whatever the save changed: it may only have
/// taken the channel away. Call it in the save's transaction, after the write, so it judges what is
/// stored by the same rule that sends a message. `channel`: the project has an incident channel.
pub(crate) async fn check_reached(
    tx: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    routes: &[Route],
    channel: bool,
) -> AppResult<()> {
    let services: Vec<String> = routes.iter().map(|r| r.service.clone()).collect();
    if services.is_empty() {
        return Ok(());
    }
    let told: HashSet<Uuid> = super::people(tx, org, project, super::ROUTED, &services)
        .await?
        .into_iter()
        .map(|(_, _, member)| member)
        .collect();
    match silenced(routes, channel, &told) {
        Some(message) => Err(AppError::Invalid(message)),
        None => Ok(()),
    }
}

/// Why these routes may not be saved, naming each service that nobody would hear about. `told`:
/// everyone a message reaches now.
fn silenced(routes: &[Route], channel: bool, told: &HashSet<Uuid>) -> Option<String> {
    let (post, message): (Vec<&Route>, Vec<&Route>) = routes
        .iter()
        .filter(|route| !(route.channel && channel))
        .filter(|route| !route.people.iter().any(|person| told.contains(person)))
        .partition(|route| route.channel);
    let services = |routes: &[&Route]| {
        let names: Vec<String> = routes.iter().map(|r| r.service.clone()).collect();
        joined(&names)
    };
    let post = services(&post).map(|names| {
        format!("Nobody would hear when {names} fails. Choose an incident channel, because its alerts go there.")
    });
    let message = services(&message).map(|names| {
        format!("Nobody would hear when {names} fails, because no one chosen for it gets Slack messages from Hamster. They must connect Slack, keep direct messages on and be able to read this project.")
    });
    let reasons: Vec<String> = post.into_iter().chain(message).collect();
    (!reasons.is_empty()).then(|| reasons.join(" "))
}

/// `a`, `a or b` or `a, b or c`; `None` for an empty list.
fn joined(names: &[String]) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(one.clone()),
        [rest @ .., last] => Some(format!("{} or {last}", rest.join(", "))),
    }
}

/// Whom one service's incidents reach now, for the setup guide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reached {
    pub service: String,
    /// Names of the people a DM reaches.
    pub people: Vec<String>,
    /// The incident channel gets a post.
    pub channel: bool,
}

/// Each route with whom it reaches now, by the same rule that sends a message.
pub(crate) async fn reached(pool: &PgPool, org: Uuid, project: Uuid) -> AppResult<Vec<Reached>> {
    let routes = load(pool, project).await?;
    if routes.is_empty() {
        return Ok(Vec::new());
    }
    let services: Vec<String> = routes.iter().map(|r| r.service.clone()).collect();
    let told: Vec<Uuid> = super::people(pool, org, project, super::ROUTED, &services)
        .await?
        .into_iter()
        .map(|(_, _, member)| member)
        .collect();
    let names: HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id,COALESCE(NULLIF(btrim(name),''),'a teammate') FROM users WHERE id=ANY($1)",
    )
    .bind(&told)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let channel = super::channel(pool, project).await?.live().is_some();
    Ok(routes
        .into_iter()
        .map(|route| Reached {
            people: route
                .people
                .iter()
                .filter_map(|person| names.get(person).cloned())
                .collect(),
            channel: route.channel && channel,
            service: route.service,
        })
        .collect())
}

/// Logs each routed person who gets no message, with the reason. The others still get theirs.
pub(super) async fn log_skipped(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    route: &Route,
    told: &HashSet<Uuid>,
) -> AppResult<()> {
    let missing: Vec<Uuid> = route
        .people
        .iter()
        .copied()
        .filter(|person| !told.contains(person))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let reasons: Vec<(Uuid, bool, bool)> = sqlx::query_as(
        "SELECT person,authz_permission_valid($1,person,$2,'read',false,ARRAY[]::uuid[]), \
           EXISTS(SELECT 1 FROM chat_links l \
             JOIN chat_installs i ON i.id=l.install_id AND i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL \
             JOIN agent_connections c ON c.id=l.connection_id AND c.actor_id=l.actor_id \
               AND c.revoked_at IS NULL AND c.expires_at>now() \
             WHERE l.actor_id=person AND l.revoked_at IS NULL) \
         FROM unnest($3::uuid[]) AS person",
    )
    .bind(org)
    .bind(project)
    .bind(&missing)
    .fetch_all(pool)
    .await?;
    for (member, reads, linked) in reasons {
        let reason = match (reads, linked) {
            (false, _) => "they cannot read the project",
            (true, false) => "they have no linked Slack account",
            (true, true) => "they turned Slack direct messages off",
        };
        tracing::warn!(%project, %member, service = %route.service, reason,
            "an incident route skipped a person");
    }
    Ok(())
}

fn invalid(message: &str) -> AppError {
    AppError::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(service: &str, people: &[u128], channel: bool) -> Route {
        Route {
            service: service.into(),
            people: people.iter().map(|id| Uuid::from_u128(*id)).collect(),
            channel,
        }
    }

    #[test]
    fn a_refused_save_names_each_service_nobody_would_hear_about() {
        let told = |people: &[u128]| people.iter().map(|id| Uuid::from_u128(*id)).collect();
        let jobs = || route("jobs", &[], true);
        let routes = [
            jobs(),
            route("setup", &[], true),
            route("search", &[1], true),
        ];
        // "No channel" silences the services that only post. A person still hears about search.
        assert_eq!(silenced(&routes, true, &told(&[])), None);
        assert_eq!(
            silenced(&routes, false, &told(&[1])).unwrap(),
            "Nobody would hear when jobs or setup fails. Choose an incident channel, because its alerts go there."
        );
        // One of two people is enough; nobody Slack reaches is not.
        let billing = [route("billing", &[1, 2], false)];
        assert_eq!(silenced(&billing, false, &told(&[2])), None);
        assert!(
            silenced(&billing, true, &told(&[3]))
                .unwrap()
                .contains("when billing fails")
        );
        assert_eq!(silenced(&[], false, &told(&[])), None);
        let both = silenced(&[route("billing", &[1], false), jobs()], false, &told(&[])).unwrap();
        assert!(
            both.starts_with("Nobody would hear when jobs fails. Choose an incident channel"),
            "{both}"
        );
        assert!(both.contains("Nobody would hear when billing fails, because no one chosen for it gets Slack messages"), "{both}");
    }

    #[test]
    fn routes_are_stored_clean_and_never_tell_nobody() {
        let saved = checked(vec![
            route(" billing ", &[1, 2, 1], false),
            route("setup", &[], true),
        ])
        .unwrap();
        assert_eq!(
            saved,
            [route("billing", &[1, 2], false), route("setup", &[], true)]
        );
        for refused in [
            vec![route("billing", &[], false)],
            vec![route(" ", &[1], true)],
            vec![route(&"x".repeat(129), &[1], true)],
            vec![route("billing", &[1], false), route("billing ", &[2], true)],
        ] {
            assert!(matches!(checked(refused), Err(AppError::Invalid(_))));
        }
    }
}
