//! `members`, `invitations` and `grants`: what Settings > People and Settings > Access show and
//! change, for an organization admin's agent, through the same Studio code those pages use and
//! under the member's own live permissions. A new identity account is created only where the
//! installation's identity service mails the invitation, so no password code reaches the agent;
//! elsewhere that step stays with the person (`SystemMcp::people`). An address whose account can
//! already sign in is invited without mail too: the result then carries its one-time join link,
//! which admits only that account, for the person to share.
use crate::{
    AppState,
    agent_access::Grant,
    authz::GrantInput,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const MEMBERS: &str = "members.list";
pub const INVITE: &str = "invitations.create";
pub const REVOKE_INVITATION: &str = "invitations.revoke";
pub const EDIT_INVITATION: &str = "invitations.update";
pub const GRANT: &str = "grants.create";
pub const REMOVE_GRANT: &str = "grants.remove";
pub const SUSPEND: &str = "members.suspend";
pub const RESTORE: &str = "members.restore";
pub const ADD_TO_GROUP: &str = "members.groups.add";
pub const REMOVE_FROM_GROUP: &str = "members.groups.remove";
pub const OPERATIONS: [&str; 10] = [
    MEMBERS,
    INVITE,
    REVOKE_INVITATION,
    EDIT_INVITATION,
    GRANT,
    REMOVE_GRANT,
    SUSPEND,
    RESTORE,
    ADD_TO_GROUP,
    REMOVE_FROM_GROUP,
];

/// The operations that also refuse an organization admin who cannot delegate a role they
/// would hand out: for such an admin, the members refusal's admin-only step is false.
pub const DELEGATING: [&str; 3] = [RESTORE, ADD_TO_GROUP, REMOVE_FROM_GROUP];

/// Most members one read lists, as Settings > People does.
const MEMBERS_MAX: i64 = 500;

/// A member's `active` as `read members` reports it: their membership and their account.
macro_rules! member_active {
    () => {
        "m.active AND u.active"
    };
}

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    if matches!(
        operation,
        SUSPEND | RESTORE | ADD_TO_GROUP | REMOVE_FROM_GROUP
    ) {
        whole_organization(state, grant).await?;
    }
    match operation {
        MEMBERS => members(state, grant)
            .await
            .map_err(crate::authz::listing_failure),
        REVOKE_INVITATION => {
            let id = id(args, "invitationId")?;
            identity_admin(state, grant).await?;
            crate::auth::identity_admin::revoke_invitation_as(
                state,
                grant.actor_id,
                grant.org_id,
                id,
            )
            .await?;
            Ok(json!({"invitationId": id, "revoked": true}))
        }
        EDIT_INVITATION => {
            let id = id(args, "invitationId")?;
            identity_admin(state, grant).await?;
            let (actor, org) = (grant.actor_id, grant.org_id);
            let terms = crate::auth::identity_admin::InviteTerms::resolve(
                state,
                org,
                &projects(args),
                args["role"].as_str(),
                args["note"].as_str(),
            )
            .await?;
            crate::auth::identity_admin::edit_invitation_as(state, actor, org, id, &terms).await
        }
        GRANT => create_grant(state, grant, args).await,
        REMOVE_GRANT => {
            let id = id(args, "grantId")?;
            let target: Option<(String, Uuid, Uuid)> = sqlx::query_as(
                "SELECT subject_type,subject_id,resource_id FROM authz_grants WHERE org_id=$1 AND id=$2",
            )
            .bind(grant.org_id)
            .bind(id)
            .fetch_optional(&state.pool)
            .await?;
            if let Some((subject_type, subject_id, resource)) = target {
                within_reach(state, grant, resource).await?;
                if subject_type == "user" {
                    not_own(grant, subject_id)?;
                }
            }
            crate::authz::remove_grant_as(state, grant.actor_id, grant.org_id, id).await?;
            Ok(json!({"grantId": id, "removed": true}))
        }
        SUSPEND | RESTORE => {
            let member = id(args, "memberId")?;
            let restore = operation == RESTORE;
            // People offers no Suspend on one's own row; the identity API's sentence for it.
            if member == grant.actor_id && !restore {
                return Err(AppError::Invalid(
                    "Use another administrator to suspend your membership in this instance.".into(),
                ));
            }
            not_own(grant, member)?;
            let org = grant.org_id;
            crate::authz::change_membership_as(state, grant.actor_id, org, member, restore).await?;
            let listed = concat!(
                "SELECT ",
                member_active!(),
                " FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.user_id=$2"
            );
            let active: bool = sqlx::query_scalar(listed)
                .bind(org)
                .bind(member)
                .fetch_one(&state.pool)
                .await?;
            Ok(json!({"memberId": member, "active": active}))
        }
        ADD_TO_GROUP | REMOVE_FROM_GROUP => {
            let (member, group) = (id(args, "memberId")?, id(args, "groupId")?);
            not_own(grant, member)?;
            let remove = operation == REMOVE_FROM_GROUP;
            let (actor, org) = (grant.actor_id, grant.org_id);
            crate::authz::change_group_membership_as(state, actor, org, group, member, remove)
                .await?;

            let in_group = "SELECT EXISTS(SELECT 1 FROM authz_group_members \
                            WHERE org_id=$1 AND group_id=$2 AND user_id=$3)";
            let in_group: bool = sqlx::query_scalar(in_group)
                .bind(org)
                .bind(group)
                .bind(member)
                .fetch_one(&state.pool)
                .await?;
            Ok(json!({"memberId": member, "groupId": group, "inGroup": in_group}))
        }
        _ => Err(AppError::Invalid("Unsupported people operation.".into())),
    }
}

/// Refuses a change whose direct subject is the connection's own person, as the Settings rows
/// do. Groups the person belongs to are left alone.
fn not_own(grant: &Grant, member: Uuid) -> AppResult<()> {
    if member == grant.actor_id {
        Err(AppError::Invalid(crate::settings::OWN_ACCESS.into()))
    } else {
        Ok(())
    }
}

/// Why a connection limited to some projects is refused People's changes and organization-wide
/// grants.
pub const NARROW: &str = "This connection doesn't cover every project in the organization, so this stays with the person in Studio.";

/// People's changes span the organization, so only a connection covering every project may
/// make them, as Settings > People asks.
async fn whole_organization(state: &AppState, grant: &Grant) -> AppResult<()> {
    if crate::settings::covers_organization(state, grant).await? {
        Ok(())
    } else {
        Err(AppError::ForbiddenBecause(NARROW.into()))
    }
}

/// A grant on a project the connection covers stays within its reach; a grant anywhere else
/// needs a connection covering every project.
async fn within_reach(state: &AppState, grant: &Grant, resource: Uuid) -> AppResult<()> {
    if crate::agent_access::covers(&state.pool, grant.id, resource).await? {
        Ok(())
    } else {
        whole_organization(state, grant).await
    }
}

/// What the agent tells the person when the result carries a join link: no email went out.
const JOIN_LINK_GUIDANCE: &str = concat!(
    studio_core::product_name!(),
    " sent no email. Give the person joinUrl. \
    Tell them to send it privately to the teammate. \
    It works once, only for the teammate's existing account, for 7 days. \
    Do not open the link."
);

/// Most addresses one `create invitations` takes.
const MAX_EMAILS: usize = 50;

/// `create invitations?email=`: People's invitation by email (`invite_by_email_as`), with the
/// teammate's name if given (`member_name`). Only an invitation that needs the person's own
/// step comes back as more than `Created`. Several addresses, separated by commas, are each
/// invited with the same access; the result lists each, and one refused address does not stop
/// the others.
pub(super) async fn invite(
    state: &AppState,
    grant: &Grant,
    args: &Value,
) -> AppResult<crate::auth::identity_admin::Invitation> {
    use crate::auth::identity_admin::Invitation;
    let emails = addresses(text(args, "email")?)?;
    if !can_invite(state, grant).await? {
        return Err(AppError::Forbidden);
    }
    identity_service()?;
    let given = args["name"].as_str().map(str::trim);
    if given.is_some_and(|name| name.chars().count() > 200) {
        return Err(AppError::Invalid(
            "The teammate's name is at most 200 characters. Give a shorter one as body, or no body."
                .into(),
        ));
    }
    let org = grant.org_id;
    let terms = crate::auth::identity_admin::InviteTerms::resolve(
        state,
        org,
        &projects(args),
        args["role"].as_str(),
        args["note"].as_str(),
    )
    .await?;
    let access = {
        let mut conn = state.pool.acquire().await?;
        terms.access.describe(&mut conn, org).await?
    };
    if let [email] = emails.as_slice() {
        let name = crate::auth::identity::member_name(given, email);
        return Ok(match invite_one(state, grant, email, name, &terms).await? {
            Invitation::Created(mut result) => {
                result["access"] = access;
                Invitation::Created(result)
            }
            other => other,
        });
    }
    let people_url = super::links::settings(
        state.config.origin(),
        Some(super::links::SettingsPage::OrganizationPeople),
    );
    // A name names one person: several addresses are each named from their address.
    let mut listed = Vec::with_capacity(emails.len());
    let mut invited = 0;
    for email in &emails {
        let name = crate::auth::identity::member_name(None, email);
        let entry = match invite_one(state, grant, email, name, &terms).await {
            Ok(Invitation::Created(result)) => {
                invited += 1;
                result
            }
            Ok(Invitation::NeedsPrivateLink | Invitation::NeedsLocalPasswords) => json!({
                "email": email,
                "sent": false,
                "error": "This address has no account, and this instance cannot email a new one. An admin invites it from Settings > People with a private link.",
                "peopleUrl": people_url,
            }),
            Err(
                error @ (AppError::Database(_) | AppError::Internal(_) | AppError::Unavailable(_)),
            ) => {
                tracing::error!(org = %grant.org_id, %error, "An invitation among several failed");
                json!({
                    "email": email,
                    "sent": false,
                    "error": "We couldn't confirm the invitation. Check this address in Settings > People. If it isn't listed, invite it again.",
                    "peopleUrl": people_url,
                })
            }
            Err(error) => json!({"email": email, "sent": false, "error": error.to_string()}),
        };
        listed.push(entry);
    }
    Ok(Invitation::Created(json!({
        "invitations": listed,
        "invited": invited,
        "access": access,
        "guidance": "Each address is listed with its own result. Tell the person which were invited and which were not, and why.",
    })))
}

/// One invitation by email, with the join link guidance when the result carries one.
async fn invite_one(
    state: &AppState,
    grant: &Grant,
    email: &str,
    name: &str,
    terms: &crate::auth::identity_admin::InviteTerms,
) -> AppResult<crate::auth::identity_admin::Invitation> {
    use crate::auth::identity_admin::Invitation;
    let (actor, org) = (grant.actor_id, grant.org_id);
    let invited =
        crate::auth::identity_admin::invite_by_email_as(state, actor, org, email, name, terms)
            .await?;
    Ok(match invited {
        Invitation::Created(mut result) if result.get("joinUrl").is_some() => {
            result["guidance"] = json!(JOIN_LINK_GUIDANCE);
            Invitation::Created(result)
        }
        other => other,
    })
}

/// The addresses in `value`, separated by commas, semicolons or white space, each once.
pub(super) fn addresses(value: &str) -> AppResult<Vec<String>> {
    let mut emails: Vec<String> = Vec::new();
    for email in value
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|email| !email.is_empty())
    {
        if !emails.iter().any(|known| known.eq_ignore_ascii_case(email)) {
            emails.push(email.to_owned());
        }
    }
    if emails.is_empty() {
        return Err(AppError::Invalid("Give ?email=.".into()));
    }
    if emails.len() > MAX_EMAILS {
        return Err(AppError::Invalid(format!(
            "One call invites at most {MAX_EMAILS} addresses. Split the list."
        )));
    }
    Ok(emails)
}

/// Whether this caller can create an invitation by email here: an admin of this instance, with
/// Manage organization and Manage access, as `invite_by_email_as` checks them. The write and
/// the invitation guide both ask this.
pub(super) async fn can_invite(state: &AppState, grant: &Grant) -> AppResult<bool> {
    let (actor, org) = (grant.actor_id, grant.org_id);
    for action in ["manage_org", "manage_access"] {
        match state.authz.check(actor, org, org, action).await {
            Ok(()) => {}
            Err(AppError::Forbidden) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// An organization admin on an installation with its own identity service, which is where
/// Studio's invitations live. The People page's calls then check both again.
async fn identity_admin(state: &AppState, grant: &Grant) -> AppResult<()> {
    state
        .authz
        .check(grant.actor_id, grant.org_id, grant.org_id, "manage_org")
        .await?;
    identity_service()
}

/// Studio's invitations live in the installation's own identity service.
fn identity_service() -> AppResult<()> {
    if crate::auth::identity::IdentityConfig::from_env()?.is_none() {
        return Err(AppError::NotConfigured(
            concat!(
                "This installation has no identity service, so ",
                studio_core::product_name!(),
                " holds no invitations. Members sign in with the installation's own sign-in."
            )
            .into(),
        ));
    }
    Ok(())
}

/// The `projects` an invitation names: project names or IDs.
fn projects(args: &Value) -> Vec<String> {
    args["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|project| project.as_str().map(str::to_owned))
        .collect()
}

fn text<'a>(args: &'a Value, name: &str) -> AppResult<&'a str> {
    args[name]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::Invalid(format!("Give ?{name}=.")))
}

fn id(args: &Value, name: &str) -> AppResult<Uuid> {
    args[name]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| AppError::Invalid(format!("{name} must be an ID from read members.")))
}

/// `read members`: the organization's members as Settings > People lists them, each with the
/// groups they belong to and the grants that reach them on resources whose access the reader
/// manages. Only automatic grants from owning conversations and threads are counted separately.
async fn members(state: &AppState, grant: &Grant) -> AppResult<Value> {
    let org = grant.org_id;
    // A read-only snapshot with a time limit, and no lock on the organization row: a slow
    // listing must not hold back sign-in, MCP calls or model admission.
    let mut tx = crate::authz::listing_snapshot(&state.pool).await?;
    state
        .authz
        .check_read_in_tx(&mut tx, grant.actor_id, org, org, "manage_org")
        .await?;
    let crate::authz::MemberListing { members, groups } =
        crate::authz::member_listing(&mut tx, org, grant.actor_id, MEMBERS_MAX).await?;
    let roles: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('roleId',id,'name',name,'actions',actions) FROM authz_roles WHERE org_id=$1 AND tier IS NULL AND name NOT LIKE 'Owner: %' ORDER BY name,id",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    let tiers: Vec<Value> = crate::authz::tier_role_list(&mut tx, org)
        .await?
        .into_iter()
        .map(|tier| json!({"roleId": tier["id"], "name": tier["name"], "tier": tier["tier"], "actions": tier["actions"]}))
        .collect();
    tx.commit().await?;
    let invitations =
        crate::auth::identity_admin::pending_invitations_as(state, grant.actor_id, org).await?;
    let invitations: Vec<Value> = invitations.into_iter().map(invitation_id_named).collect();
    Ok(json!({
        "organizationId": org,
        "projectId": grant.project_id,
        "members": members,
        "tiers": tiers,
        "roles": roles,
        "groups": groups,
        "invitations": invitations,
    }))
}

/// People's invitation row, its `id` named `invitationId` as this server's paths name it.
fn invitation_id_named(mut invitation: Value) -> Value {
    if let Some(id) = invitation.as_object_mut().and_then(|row| row.remove("id")) {
        invitation["invitationId"] = id;
    }
    invitation
}

/// `create grants`: one role on one resource (this project unless `resource` names another)
/// for one member or group, as Settings > Access grants it, under the member's own delegation
/// (`authz::create_grant_as`). The same allow grant again returns the one that exists.
async fn create_grant(state: &AppState, grant: &Grant, args: &Value) -> AppResult<Value> {
    let (subject_type, subject_id) = match (args.get("memberId"), args.get("groupId")) {
        (Some(_), None) => ("user", id(args, "memberId")?),
        (None, Some(_)) => ("group", id(args, "groupId")?),
        _ => {
            return Err(AppError::Invalid(
                "Give exactly one of ?member= or ?group=.".into(),
            ));
        }
    };
    let role = id(args, "roleId")?;
    let resource = match args.get("resourceId") {
        Some(_) => id(args, "resourceId")?,
        None => grant.project_id,
    };
    within_reach(state, grant, resource).await?;
    if subject_type == "user" {
        not_own(grant, subject_id)?;
    }
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_type=$3 AND subject_id=$4 AND role_id=$5 AND effect='allow' AND (expires_at IS NULL OR expires_at>now()) ORDER BY id LIMIT 1",
    )
    .bind(grant.org_id)
    .bind(resource)
    .bind(subject_type)
    .bind(subject_id)
    .bind(role)
    .fetch_optional(&state.pool)
    .await?;
    // A grant that exists is shown only to someone who could have made it.
    let (id, created) = match existing {
        Some(id) => {
            let mut conn = state.pool.acquire().await?;
            let (actions, tier): (Vec<String>, Option<i16>) =
                sqlx::query_as("SELECT actions,tier FROM authz_roles WHERE org_id=$1 AND id=$2")
                    .bind(grant.org_id)
                    .bind(role)
                    .fetch_optional(&mut *conn)
                    .await?
                    .ok_or(AppError::NotFound)?;
            // As when the grant was made: a tier below the organization does not ask for
            // manage_org.
            let actions = crate::authz::delegated_actions(actions, tier, resource == grant.org_id);
            state
                .authz
                .require_delegation_in_tx(
                    &mut conn,
                    grant.actor_id,
                    grant.org_id,
                    resource,
                    &actions,
                )
                .await?;
            (id, false)
        }
        None => {
            let made = crate::authz::create_grant_as(
                state,
                grant.actor_id,
                grant.org_id,
                GrantInput {
                    resource_id: resource,
                    subject_type: subject_type.into(),
                    subject_id,
                    role_id: role,
                    effect: "allow".into(),
                    delegable: false,
                    expires_at: None,
                },
            )
            .await?;
            (id_of(&made)?, true)
        }
    };
    let mut receipt = json!({
        "grantId": id,
        "created": created,
        "resourceId": resource,
        "roleId": role,
    });
    let subject = if subject_type == "user" {
        "memberId"
    } else {
        "groupId"
    };
    receipt[subject] = json!(subject_id);
    Ok(receipt)
}

fn id_of(made: &Value) -> AppResult<Uuid> {
    serde_json::from_value(made["id"].clone())
        .map_err(|_| AppError::Internal(anyhow::anyhow!("created grant has no id")))
}
