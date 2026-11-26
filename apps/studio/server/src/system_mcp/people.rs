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
pub const GRANT: &str = "grants.create";
pub const REMOVE_GRANT: &str = "grants.remove";
pub const SUSPEND: &str = "members.suspend";
pub const RESTORE: &str = "members.restore";
pub const ADD_TO_GROUP: &str = "members.groups.add";
pub const REMOVE_FROM_GROUP: &str = "members.groups.remove";
pub const OPERATIONS: [&str; 9] = [
    MEMBERS,
    INVITE,
    REVOKE_INVITATION,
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

/// The grants `read members` lists for the subjects `$subjects` selects (`g` is the grant):
/// live ones, on resources whose access the reader (`$2`) manages, in organization `$1`.
macro_rules! visible_grants {
    ($($subjects:expr),+) => {
        concat!(
            "COALESCE((SELECT jsonb_agg(jsonb_build_object(",
            "'grantId',g.id,'roleId',r.id,'role',r.name,'effect',g.effect,",
            "'expiresAt',g.expires_at,'via',grp.name,'resource',jsonb_build_object(",
            "'id',res.id,'kind',res.kind,",
            "'name',COALESCE(p.name,b.name,o.name,initcap(replace(res.kind,'_',' ')))",
            ")) ORDER BY r.name,g.id) FROM authz_grants g ",
            "JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id ",
            "JOIN resources res ON res.org_id=g.org_id AND res.id=g.resource_id ",
            "LEFT JOIN projects p ON p.id=res.id ",
            "LEFT JOIN business_units b ON b.id=res.id ",
            "LEFT JOIN organizations o ON o.id=res.id ",
            "LEFT JOIN authz_groups grp ",
            "ON g.subject_type='group' AND grp.org_id=g.org_id AND grp.id=g.subject_id ",
            "WHERE g.org_id=$1 AND (g.expires_at IS NULL OR g.expires_at>now()) AND (",
            $($subjects),+,
            ") AND authz_permission_valid($1,$2,res.id,'manage_access',false,ARRAY[]::uuid[])",
            "),'[]'::jsonb)"
        )
    };
}

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        MEMBERS => members(state, grant).await,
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
        GRANT => create_grant(state, grant, args).await,
        REMOVE_GRANT => {
            let id = id(args, "grantId")?;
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

/// What the agent tells the person when the result carries a join link: no email went out.
const JOIN_LINK_GUIDANCE: &str = concat!(
    studio_core::product_name!(),
    " sent no email. Give the person joinUrl. \
    Tell them to send it privately to the teammate. \
    It works once, only for the teammate's existing account, for 7 days. \
    Do not open the link."
);

/// `create invitations?email=`: People's invitation by email (`invite_by_email_as`), with the
/// teammate's name if given (`member_name`). Only an invitation that needs the person's own
/// step comes back as more than `Created`.
pub(super) async fn invite(
    state: &AppState,
    grant: &Grant,
    args: &Value,
) -> AppResult<crate::auth::identity_admin::Invitation> {
    use crate::auth::identity_admin::Invitation;
    let email = text(args, "email")?;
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
    let name = crate::auth::identity::member_name(given, email);
    let (actor, org) = (grant.actor_id, grant.org_id);
    let invited =
        crate::auth::identity_admin::invite_by_email_as(state, actor, org, email, name).await?;
    Ok(match invited {
        Invitation::Created(mut result) if result.get("joinUrl").is_some() => {
            result["guidance"] = json!(JOIN_LINK_GUIDANCE);
            Invitation::Created(result)
        }
        other => other,
    })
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
/// manages, with the roles and groups a grant can name and People's pending invitations.
async fn members(state: &AppState, grant: &Grant) -> AppResult<Value> {
    let org = grant.org_id;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, grant.actor_id, org, org, "manage_org")
        .await?;
    let members_sql = format!(
        "{}{}",
        concat!(
            "SELECT jsonb_build_object('memberId',u.id,'name',u.name,'email',u.email,'kind',m.kind,'active',",
            member_active!(),
            ",'access',"
        ),
        crate::authz::MEMBER_ACCESS
    );
    let members_sql = format!(
        "{members_sql}{}",
        concat!(
            ",\
         'groups',COALESCE((SELECT jsonb_agg(jsonb_build_object('groupId',g.id,'name',g.name) ORDER BY g.name,g.id) FROM authz_group_members gm JOIN authz_groups g ON g.org_id=gm.org_id AND g.id=gm.group_id WHERE gm.org_id=$1 AND gm.user_id=u.id),'[]'::jsonb),\
         'grants',",
            visible_grants!(
                "g.subject_type='user' AND g.subject_id=u.id OR g.subject_type='group' AND EXISTS(",
                "SELECT 1 FROM authz_group_members x ",
                "WHERE x.org_id=$1 AND x.user_id=u.id AND x.group_id=g.subject_id)"
            ),
            ") \
         FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.org_id=$1 ORDER BY u.name,u.id LIMIT $3",
        )
    );
    let members: Vec<Value> = sqlx::query_scalar(&members_sql)
        .bind(org)
        .bind(grant.actor_id)
        .bind(MEMBERS_MAX)
        .fetch_all(&mut *tx)
        .await?;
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
    let groups: Vec<Value> = sqlx::query_scalar(concat!(
        "SELECT jsonb_build_object('groupId',ag.id,'name',ag.name,'grants',",
        visible_grants!("g.subject_type='group' AND g.subject_id=ag.id"),
        ") FROM authz_groups ag WHERE ag.org_id=$1 ORDER BY ag.name,ag.id"
    ))
    .bind(org)
    .bind(grant.actor_id)
    .fetch_all(&mut *tx)
    .await?;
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
