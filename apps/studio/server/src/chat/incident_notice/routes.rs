//! Alert routes: for one service's incidents, the people to message and whether the project's
//! incident channel gets a post (`telemetry_incident_destinations.routes`). A matching route
//! decides alone; without one the project's usual destinations apply.

use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, types::Json};
use std::collections::HashSet;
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
