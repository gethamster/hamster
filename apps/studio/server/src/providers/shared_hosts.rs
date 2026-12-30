//! Refuses a save after which a sandbox could not start, because two of its rules name one
//! host and disagree. Connections that are already stored are only read. The check covers the
//! connections of the instance and of people, not those of an organization, which can no
//! longer be created.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use system_provider_library::{built_in_host, conflicting_host, entry};

/// The connection that is about to be saved or chosen.
pub(super) struct Candidate<'a> {
    pub(super) library: &'a str,
    pub(super) slot: &'a str,
    pub(super) scope: &'a str,
    pub(super) profile: &'a Value,
}

/// A connection in use. `owner` is the person it belongs to, or `None` for the instance.
#[derive(Debug, PartialEq)]
struct Held {
    owner: Option<Uuid>,
    slot: String,
    library: String,
    label: String,
    profile: Value,
}

#[derive(Debug, PartialEq)]
enum Refusal<'a> {
    /// The host has a built-in provider of this name, which the person uses instead.
    BuiltIn {
        host: &'static str,
        provider: &'static str,
    },
    /// The instance or the person saving already uses the host through this connection.
    Used { host: &'a str, by: &'a Held },
    /// Another person's own connection uses the host. The person saving may not see it.
    UsedByOther { host: &'a str },
}

pub(super) async fn refuse(
    state: &AppState,
    user: &CurrentUser,
    candidate: Candidate<'_>,
) -> AppResult<()> {
    let held = held(&state.pool).await?;
    let Some(refusal) = conflict(&candidate, &held, user.user_id) else {
        return Ok(());
    };
    let can_disconnect = match &refusal {
        Refusal::Used { by, .. } => by.owner.is_some() || instance_admin(state, user).await?,
        _ => true,
    };
    Err(invalid(message(&refusal, &candidate, can_disconnect)))
}

async fn held(pool: &sqlx::PgPool) -> AppResult<Vec<Held>> {
    let rows = sqlx::query("SELECT id,library_id,method,slot,owner_user_id,label,public_config FROM provider_connections WHERE tenant_id=$1 AND state='active' AND selected AND library_id NOT IN ('our-git','tailcat','dagger') AND (scope='instance' OR (scope='personal' AND EXISTS(SELECT 1 FROM users WHERE id=owner_user_id AND active))) ORDER BY label,id")
        .bind(tenant()?)
        .fetch_all(pool)
        .await?;
    // A legacy row can lack a recipe of this library; it then has no rule to compare.
    Ok(rows
        .iter()
        .filter_map(|row| {
            Some(Held {
                owner: row.get("owner_user_id"),
                slot: row.get("slot"),
                library: row.get("library_id"),
                label: row.get("label"),
                profile: mutations::stored_recipe(row).ok()?.profile,
            })
        })
        .collect())
}

/// Looks at each sandbox the candidate would be in: the shared ones, which hold only the
/// instance's connections, and those of each person, whose own connection replaces the
/// instance's of the same slot.
fn conflict<'a>(candidate: &Candidate<'a>, held: &'a [Held], actor: Uuid) -> Option<Refusal<'a>> {
    if let Some((host, library)) = built_in_host(candidate.profile) {
        let provider = entry(library)?.name;
        return Some(Refusal::BuiltIn { host, provider });
    }
    let own = [Some(actor)];
    let others: BTreeSet<_> = held.iter().map(|item| item.owner).collect();
    // The person saving comes first: a conflict of their own can be named.
    let people = own.into_iter().chain(
        others
            .into_iter()
            .chain([None])
            .filter(|owner| candidate.scope == "instance" && *owner != Some(actor)),
    );
    for person in people {
        let mut sandbox: BTreeMap<&str, &Held> = BTreeMap::new();
        for owner in BTreeSet::from([None, person]) {
            let items = held.iter().filter(|item| item.owner == owner);
            sandbox.extend(items.map(|item| (item.slot.as_str(), item)));
        }
        let replaced = sandbox.remove(candidate.slot);
        if candidate.scope == "instance" && replaced.is_some_and(|item| item.owner.is_some()) {
            continue;
        }
        for by in sandbox.into_values() {
            let Some(host) = conflicting_host(candidate.profile, &by.profile) else {
                continue;
            };
            if by.owner.is_none() || by.owner == Some(actor) {
                return Some(Refusal::Used { host, by });
            }
            // That person's connection already stops their threads without this save.
            if built_in_host(&by.profile).is_none() {
                return Some(Refusal::UsedByOther { host });
            }
        }
    }
    None
}

fn message(refusal: &Refusal, candidate: &Candidate, can_disconnect: bool) -> String {
    let name = |library: &str| entry(library).map_or("the provider", |entry| entry.name);
    match refusal {
        Refusal::BuiltIn { host, provider } => format!(
            "{host} has its own provider. Choose {provider} in the provider library instead."
        ),
        Refusal::Used { host, by } if candidate.library == "openai-compatible" => format!(
            "\u{201c}{}\u{201d} ({}) in your provider list already uses {host}. Use that connection instead.",
            by.label,
            name(&by.library)
        ),
        Refusal::Used { host, by } if can_disconnect => format!(
            "\u{201c}{}\u{201d} in your provider list already uses {host}. Disconnect it, then connect {}.",
            by.label,
            name(candidate.library)
        ),
        Refusal::Used { host, by } => format!(
            "\u{201c}{}\u{201d} in your provider list already uses {host}. Ask an administrator to disconnect it, then connect {}.",
            by.label,
            name(candidate.library)
        ),
        Refusal::UsedByOther { host } => format!(
            "A member\u{2019}s own connection already uses {host}. Ask the members of this instance to disconnect it first."
        ),
    }
}

#[cfg(test)]
#[path = "shared_hosts_tests.rs"]
mod tests;
