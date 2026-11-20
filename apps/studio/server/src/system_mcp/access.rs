//! `read /`'s `access`: the person this connection acts for, and what is next for them here.
//! Built from stored state only, with the permission checks the refusals themselves use.
//! The person's own step (linking their GitHub account) is theirs to take. Each thing only an
//! admin of this instance can do is the admin's to do, and what the assistant can start is
//! asking one of the admins a teammate message reaches to do it.
use super::{people, setup, source, tools};
use crate::{
    AppState,
    agent_access::Grant,
    authz::MEMBER_ACCESS,
    error::AppResult,
    source::readiness::{NOT_LINKED, github_pending_step},
};
use serde_json::{Value, json};
use uuid::Uuid;

#[cfg(test)]
#[path = "access_tests.rs"]
mod tests;

/// Most admins named; they are whom the person can ask.
const ADMINS_SHOWN: i64 = 10;

/// Something only an admin of this instance can do, and the sentence `read /` says it with.
struct AdminOnly {
    what: &'static str,
    /// The operation an admin runs for it, as the route names it.
    action: &'static str,
    /// Checked as `people::can_invite`, the invitation refusal's check; `source.select` as
    /// the member's own Merge Git on the project; otherwise as `source::is_admin`, the
    /// member's own `manage_org`.
    invite: bool,
    /// Only a project whose code is on GitHub has it.
    github: bool,
    /// Next only while this installation's GitHub App is not connected.
    connects_app: bool,
}

/// In order, the refusals they come from: `server::ADMIN_INVITES`; `source::changes`, which
/// shows a pull request only with `manage_org` and checks it again to approve one; and
/// `tools::refusal` for `setup::PROJECT_CREATE`, `ontology.md`'s `## github` and the `source`
/// refusal. The tests pin each sentence to its refusal's words. The pull request sentence is
/// this module's own: no refusal says it.
const ADMIN_ONLY: [AdminOnly; 5] = [
    AdminOnly {
        what: "Only an admin of this instance can invite people.",
        action: people::INVITE,
        invite: true,
        github: false,
        connects_app: false,
    },
    AdminOnly {
        what: PULL_REQUESTS,
        action: tools::CHANGES_APPROVE,
        invite: false,
        github: true,
        connects_app: false,
    },
    AdminOnly {
        what: "Only an admin of this instance can create a project.",
        action: setup::PROJECT_CREATE,
        invite: false,
        github: false,
        connects_app: false,
    },
    AdminOnly {
        what: "Connecting the GitHub App is a step for an admin of this instance.",
        action: setup::GITHUB_CONNECT,
        invite: false,
        github: true,
        connects_app: true,
    },
    AdminOnly {
        what: "Only an admin of this instance, or a member who can merge Git changes in this project, may change the project's source or repository choices.",
        action: source::SELECT_OPERATION,
        invite: false,
        github: false,
        connects_app: false,
    },
];

const PULL_REQUESTS: &str =
    "Only an admin of this instance can see, approve and merge GitHub pull requests in Supabuild.";

/// The person's name, role on this instance, the instance's other admins and their GitHub
/// link state, and `blocked`: one `{what, next}` per thing they cannot do here, `next` in the
/// step shape `read source` uses. Entries an admin of this instance does carry `adminOnly`;
/// with them comes `ask` when a teammate message reaches one of the admins: the message that
/// asks them. `source` is `read source` for this grant, when it could be read; without it
/// nothing about GitHub is said.
pub(super) async fn situation(
    state: &AppState,
    grant: &Grant,
    source: Option<&Value>,
) -> AppResult<Value> {
    let (org, actor) = (grant.org_id, grant.actor_id);
    let (name, access): (String, Value) = sqlx::query_as(&format!(
        "SELECT u.name,{MEMBER_ACCESS} FROM users u WHERE u.id=$2"
    ))
    .bind(org)
    .bind(actor)
    .fetch_one(&state.pool)
    .await?;
    let admins = admins(state, grant).await?;
    let mut you = json!({"memberId": actor, "name": name, "role": access["tier"]["name"]});
    let github = source.filter(|source| source["provider"] == "github");
    if let Some(source) = github {
        you["githubMemberAuthorized"] = source["githubMemberAuthorized"].clone();
        you["mustConnectGitHub"] = source["mustConnectGitHub"].clone();
    }
    // `manages`: the member's own `manage_org`. `read source`'s `canConfigure` is the
    // project's Merge Git instead, which is `chooses`.
    let manages = source::is_admin(state, grant).await?;
    let chooses = match source {
        Some(source) => source["canConfigure"] == true,
        None => source::manages_source(state, grant).await?,
    };
    let mut blocked = Vec::new();
    if let Some(link) = github
        .filter(|source| source["mustConnectGitHub"] == true)
        .and_then(|source| link_entry(source, manages))
    {
        blocked.push(link);
    }
    // Without an identity service this installation holds no invitations, so nobody here
    // invites (`server::InvitationOffer::Unavailable`): that is not this person's gap.
    let invitations = crate::auth::identity::IdentityConfig::from_env()?.is_some();
    let invites = invitations && people::can_invite(state, grant).await?;
    let unconnected = github.is_some_and(|source| source["githubConnected"] != true);
    let applies = |entry: &&AdminOnly| {
        (github.is_some() || !entry.github)
            && (invitations || !entry.invite)
            && (unconnected || !entry.connects_app)
    };
    let allowed = |entry: &AdminOnly| {
        if entry.invite {
            invites
        } else if entry.action == source::SELECT_OPERATION {
            chooses
        } else {
            manages
        }
    };
    let missing: Vec<&AdminOnly> = ADMIN_ONLY
        .iter()
        .filter(applies)
        .filter(|entry| !allowed(entry))
        .collect();
    let ask = match missing.is_empty() {
        true => None,
        false => ask(state, grant, &admins).await?,
    };
    let admins: Vec<Value> = admins
        .into_iter()
        .map(|(id, name)| json!({"memberId": id, "name": name}))
        .collect();
    let mut situation = json!({"you": you, "admins": admins});
    if let Some(ask) = ask {
        situation["ask"] = ask;
    }
    blocked.extend(missing.iter().map(|entry| admin_entry(entry)));
    situation["blocked"] = json!(blocked);
    Ok(situation)
}

/// The member's own GitHub link, when `read source`'s step for it is the reader's to take:
/// a member's own link, or an admin's own install step. Another actor's step (the operator's
/// or an installation admin's, while the App is not configured) stays in `read /`'s setup
/// section for whoever must act. Where the step names no page or call, its instruction.
fn link_entry(source: &Value, admin: bool) -> Option<Value> {
    let next = &source["githubNextStep"];
    let own = if admin {
        next["actor"] == "organization_admin"
    } else {
        next["action"] == "link_own_github_identity"
    };
    if !own {
        return None;
    }
    let mut entry = json!({"what": NOT_LINKED, "next": next});
    if next.get("page").is_none() && next.get("tool").is_none() {
        let link = github_pending_step(source, admin, "member_not_authorized");
        entry["instruction"] = json!(link.instruction);
    }
    Some(entry)
}

/// What an admin of this instance does for the person: that entry's own operation.
fn admin_entry(entry: &AdminOnly) -> Value {
    json!({
        "what": entry.what, "adminOnly": true,
        "next": {
            "actor": "organization_admin", "action": entry.action,
            "toolAvailable": false, "readAfter": "/",
        },
    })
}

/// The teammate message that asks one of `admins` to do what the person needs
/// (`message teammates/<memberId>`), to the admins it can reach: those who can read the
/// project this connection works in (`team_messages::teammates_among`, the send's own
/// check). None when it reaches nobody.
async fn ask(
    state: &AppState,
    grant: &Grant,
    admins: &[(Uuid, String)],
) -> AppResult<Option<Value>> {
    let ids: Vec<Uuid> = admins.iter().map(|(id, _)| *id).collect();
    if ids.is_empty() {
        return Ok(None);
    }
    let mut conn = state.pool.acquire().await?;
    let reachable =
        crate::team_messages::teammates_among(&mut conn, grant.org_id, grant.project_id, &ids)
            .await?;
    // In the order `admins` names them.
    let to: Vec<Uuid> = ids
        .into_iter()
        .filter(|id| reachable.contains(id))
        .collect();
    if to.is_empty() {
        return Ok(None);
    }
    Ok(Some(json!({
        "actor": "agent", "tool": "message", "path": "teammates/<memberId>?key=<key>",
        "to": to, "toolAvailable": true, "readAfter": "/",
    })))
}

/// The instance's admins other than this member, by name: members who manage the
/// organization. Candidates come from the grants at the organization whose role holds
/// `manage_org`, so the policy check runs only for them, not for every member.
async fn admins(state: &AppState, grant: &Grant) -> AppResult<Vec<(Uuid, String)>> {
    Ok(sqlx::query_as(
        "WITH holders AS (
           SELECT authz_grants.subject_id AS user_id FROM authz_grants
           JOIN authz_roles ON authz_roles.org_id=authz_grants.org_id
             AND authz_roles.id=authz_grants.role_id
           WHERE authz_grants.org_id=$1 AND authz_grants.resource_id=$1
             AND authz_grants.subject_type='user' AND authz_grants.effect='allow'
             AND 'manage_org'=ANY(authz_roles.actions)
           UNION
           SELECT authz_group_members.user_id FROM authz_grants
           JOIN authz_roles ON authz_roles.org_id=authz_grants.org_id
             AND authz_roles.id=authz_grants.role_id
           JOIN authz_group_members ON authz_group_members.org_id=authz_grants.org_id
             AND authz_group_members.group_id=authz_grants.subject_id
           WHERE authz_grants.org_id=$1 AND authz_grants.resource_id=$1
             AND authz_grants.subject_type='group' AND authz_grants.effect='allow'
             AND 'manage_org'=ANY(authz_roles.actions)
         )
         SELECT users.id,users.name FROM holders
         JOIN users ON users.id=holders.user_id
         JOIN memberships ON memberships.org_id=$1 AND memberships.user_id=users.id
         WHERE users.id<>$2 AND memberships.active AND users.active
           AND authz_permission_valid($1,users.id,$1,'manage_org',false,ARRAY[]::uuid[])
         ORDER BY users.name,users.id LIMIT $3",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(ADMINS_SHOWN)
    .fetch_all(&state.pool)
    .await?)
}
