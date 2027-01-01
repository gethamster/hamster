//! Identity administration guarded by the same organization policy as Studio resources.
use super::identity::{IdentityConfig, ZitadelClient, member_profile, segment};
use super::*;
use crate::settings::{
    Authority, Caller, Definition, Entries, InputValue, Resolution, SafeValue, Scope, Target,
    ValueKind,
};
use axum::extract::Path;
use axum::routing::patch;
use reqwest::Method as HttpMethod;
use std::collections::HashMap;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/identity/{org}/invitations/{id}",
            axum::routing::delete(revoke_invitation).patch(edit_invitation),
        )
        .route(
            "/api/v1/identity/{org}/users/{user}/recovery",
            post(recovery_link),
        )
        .route("/api/v1/identity/{org}", get(overview))
        .route("/api/v1/identity/{org}/users", post(create_user))
        .route("/api/v1/identity/{org}/invitations", post(invite))
        .route(
            "/api/v1/identity/{org}/users/{user}/active",
            post(set_active),
        )
        .route("/api/v1/identity/{org}/providers", post(create_provider))
        .route("/api/v1/identity/me/welcome", get(welcome))
        .route(
            "/api/v1/identity/me/passkeys",
            get(list_passkeys).post(register_passkey),
        )
        .route("/api/v1/identity/me/passkeys/{id}", post(verify_passkey))
        .route(
            "/api/v1/identity/me/password",
            get(password_status).post(change_password),
        )
        .route("/api/v1/identity/me/password-policy", get(password_policy))
        .route("/api/v1/identity/me/account", get(own_account))
        .route("/api/v1/identity/me/profile", patch(update_profile))
        .route(
            "/api/v1/identity/me/totp",
            get(totp_status).post(register_totp),
        )
        .route("/api/v1/identity/me/totp/verify", post(verify_totp))
}
async fn authorize(s: &AppState, u: &CurrentUser, org: Uuid) -> AppResult<ZitadelClient> {
    authorize_actor(s, u.user_id, org).await
}
/// An organization admin (`manage_org`) of an installation whose identity service is
/// configured. Unlike `authorize_identity`, it needs no browser session.
async fn authorize_actor(s: &AppState, actor: Uuid, org: Uuid) -> AppResult<ZitadelClient> {
    s.authz.check(actor, org, org, "manage_org").await?;
    ZitadelClient::for_state(s)
}
/// Whether `actor` administers access in the organization: the workspace Admin, who sends
/// emailed invitations and join links. Installation administration is separate.
async fn can_invite(s: &AppState, actor: Uuid, org: Uuid) -> AppResult<bool> {
    match s.authz.check(actor, org, org, "manage_access").await {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden) => Ok(false),
        Err(error) => Err(error),
    }
}
async fn manages_identity(s: &AppState, u: &CurrentUser, z: &ZitadelClient) -> AppResult<bool> {
    super::identity::installation_admin(&s.pool, u, &z.config.issuer).await
}
pub(super) async fn authorize_identity(
    s: &AppState,
    u: &CurrentUser,
    org: Uuid,
) -> AppResult<ZitadelClient> {
    let z = authorize(s, u, org).await?;
    if !manages_identity(s, u, &z).await? {
        return Err(AppError::Forbidden);
    }
    super::identity::require_recent_authentication(&s.pool, u).await?;
    Ok(z)
}
async fn record(
    s: &AppState,
    u: &CurrentUser,
    org: Uuid,
    action: &str,
    mut data: Value,
) -> AppResult<()> {
    if let Some(fields) = data.as_object_mut() {
        fields.insert("outcome".into(), json!("success"));
        fields.insert("correlationId".into(), json!(Uuid::new_v4()));
        fields.insert("actingOnBehalfOf".into(), Value::Null);
    }
    let mut tx = s.pool.begin().await?;
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    crate::authz::Authorization::bump_in_tx(&mut tx, org, u.user_id, org, action, data).await?;
    tx.commit().await?;
    Ok(())
}
/// The People page's notice when the identity service's sign-in policy or mail cannot be read.
const INVITATION_POLICY_UNAVAILABLE: &str = "Studio could not check the identity provider's \
    sign-in policy. Restore provider access and refresh this page.";
async fn overview(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let z = authorize(&s, &u, org).await?;
    let manage_identity = manages_identity(&s, &u, &z).await?;
    let can_invite = can_invite(&s, u.user_id, org).await?;
    let invitation_check = if can_invite || manage_identity {
        invitation_capabilities(&z).await.inspect_err(|error| {
            tracing::warn!(organization = %org, %error, "Identity invitation policy check failed");
        })
    } else {
        Ok(InvitationCapabilities::default())
    };

    let invitation_policy_error = invitation_check
        .is_err()
        .then_some(INVITATION_POLICY_UNAVAILABLE);
    let invitations_offered = invitation_check.unwrap_or_default();

    let rows=sqlx::query("SELECT u.id,u.name,u.email,m.active,e.issuer,e.subject,e.recovery FROM memberships m JOIN users u ON u.id=m.user_id LEFT JOIN external_identities e ON e.user_id=u.id WHERE m.org_id=$1 ORDER BY u.name").bind(org).fetch_all(&s.pool).await?;
    let users=rows.iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"email":r.get::<Option<String>,_>("email"),"active":r.get::<bool,_>("active"),"issuer":r.get::<Option<String>,_>("issuer"),"subject":r.get::<Option<String>,_>("subject"),"recovery":r.get::<Option<bool>,_>("recovery").unwrap_or(false)})).collect::<Vec<_>>();
    let rows = sqlx::query("SELECT id,name FROM identity_providers WHERE org_id=$1 ORDER BY name")
        .bind(org)
        .fetch_all(&s.pool)
        .await?;
    let invitations = pending_invitations(&s, &z, org).await?;
    let providers = rows
        .iter()
        .map(|r| json!({"id":r.get::<String,_>("id"),"name":r.get::<String,_>("name")}))
        .collect::<Vec<_>>();
    // A workspace admin invites by email; only the installation administrator makes a private
    // link for a new account where the instance sends no email.
    let capabilities = json!({
        "manageIdentity": manage_identity,
        "inviteMembers": can_invite,
        "inviteNewIdentity": invitations_offered.new_identity
            && (manage_identity || invitations_offered.emailed && can_invite),
        "emailInvitations": invitations_offered.emailed && can_invite,
    });
    let mode = if z.config.hosted { "hosted" } else { "local" };
    Ok(Json(json!({
        "issuer": z.config.issuer,
        "mode": mode,
        "users": users,
        "providers": providers,
        "invitations": invitations,
        "invitationPolicyError": invitation_policy_error,
        "capabilities": capabilities,
    })))
}
/// Pending invitations with the Studio user each identity already belongs to, if any.
const PENDING_INVITATIONS: &str = "SELECT i.id,i.issuer,i.subject,i.expires_at,(CASE WHEN ((i.projects IS NOT NULL OR i.tier IS NOT NULL) AND i.proof_required AND i.join_token_hash IS NULL) THEN i.scope_join_token_hash IS NOT NULL ELSE i.proof_required END) AS proof_required,i.projects,i.tier,i.note,u.name,u.email \
    FROM identity_invitations i \
    LEFT JOIN external_identities e ON e.issuer=i.issuer AND e.subject=i.subject \
    LEFT JOIN users u ON u.id=e.user_id \
    WHERE i.org_id=$1 AND i.revoked_at IS NULL AND (i.expires_at IS NULL OR i.expires_at>now()) \
    ORDER BY i.expires_at,i.id";

/// Pending invitations, each naming its person as Members does: from the Studio user the
/// identity already belongs to, otherwise from the identity service's profile, the fields
/// admission copies into that user. A subject the service cannot name stays as it is.
async fn pending_invitations(s: &AppState, z: &ZitadelClient, org: Uuid) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(PENDING_INVITATIONS)
        .bind(org)
        .fetch_all(&s.pool)
        .await?;

    let unnamed: Vec<String> = rows
        .iter()
        .filter(|r| r.get::<Option<String>, _>("name").is_none())
        .filter(|r| r.get::<String, _>("issuer") == z.config.issuer)
        .map(|r| r.get("subject"))
        .collect();
    let profiles = identity_profiles(z, &unnamed)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(organization = %org, %error, "Pending invitation profiles unavailable");
            HashMap::new()
        });

    let mut conn = s.pool.acquire().await?;
    let mut pending = Vec::with_capacity(rows.len());
    for r in &rows {
        let access = crate::authz::InvitedAccess::stored(r.get("projects"), r.get("tier"));
        let mut row = pending_row(r, &profiles);
        row["access"] = access.describe(&mut conn, org).await?;
        row["note"] = json!(r.get::<Option<String>, _>("note"));
        pending.push(row);
    }
    Ok(pending)
}
/// One pending invitation as People lists it, before its access.
fn pending_row(
    r: &sqlx::postgres::PgRow,
    profiles: &HashMap<String, (Option<String>, Option<String>)>,
) -> Value {
    let subject: String = r.get("subject");
    let stored = (
        r.get::<Option<String>, _>("name"),
        r.get::<Option<String>, _>("email"),
    );
    let (name, email) = match stored {
        (Some(name), email) => (Some(name), email),
        (None, _) => profiles.get(&subject).cloned().unwrap_or_default(),
    };
    let id: Uuid = r.get("id");
    let expires_at = r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("expires_at");
    let existing_account: bool = r.get("proof_required");
    json!({
        "id": id, "subject": subject, "name": name, "email": email, "expiresAt": expires_at,
        "existingAccount": existing_account,
    })
}
/// The pending invitations People lists, for the agent of `actor`, an organization admin
/// (`manage_org`, People's own check). An installation without an identity service holds none.
pub async fn pending_invitations_as(s: &AppState, actor: Uuid, org: Uuid) -> AppResult<Vec<Value>> {
    s.authz.check(actor, org, org, "manage_org").await?;
    match super::identity::IdentityConfig::from_env()? {
        Some(config) => pending_invitations(s, &ZitadelClient::new(config)?, org).await,
        None => Ok(Vec::new()),
    }
}
/// Display name and email of each identity in `subjects`, in one identity service request.
async fn identity_profiles(
    z: &ZitadelClient,
    subjects: &[String],
) -> AppResult<HashMap<String, (Option<String>, Option<String>)>> {
    if subjects.is_empty() {
        return Ok(HashMap::new());
    }
    let query = json!({"queries": [{"inUserIdsQuery": {"userIds": subjects}}]});
    let found = z
        .request(HttpMethod::POST, "/v2/users", Some(query))
        .await?;
    let rows = found["result"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    Ok(rows
        .iter()
        .filter_map(|row| {
            let subject = row["userId"].as_str()?.to_owned();
            let name = row
                .pointer("/human/profile/displayName")
                .and_then(Value::as_str);
            let email = row.pointer("/human/email/email").and_then(Value::as_str);
            Some((subject, (name.map(str::to_owned), email.map(str::to_owned))))
        })
        .collect())
}
#[derive(Default)]
pub struct InvitationCapabilities {
    pub new_identity: bool,
    pub emailed: bool,
}
/// A new identity is invited wherever the identity service allows a local password: by email
/// where it can send mail, otherwise by a private link the admin shares. People and the
/// assistant both decide by it.
pub async fn invitation_capabilities(z: &ZitadelClient) -> AppResult<InvitationCapabilities> {
    if !z.local_passwords_allowed().await? {
        return Ok(InvitationCapabilities::default());
    }
    Ok(InvitationCapabilities {
        new_identity: true,
        emailed: z.email_delivery().await?,
    })
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateUser {
    name: String,
    email: String,
    password: String,
    #[serde(default)]
    recovery: bool,
}
impl CreateUser {
    fn validate(&self) -> AppResult<()> {
        if self.name.trim().is_empty()
            || self.name.chars().count() > 200
            || self.email.len() > 200
            || !self.email.contains('@')
            || self.password.len() > 1024
        {
            return Err(AppError::Invalid(
                "Enter a name, email and initial password.".into(),
            ));
        }
        Ok(())
    }
}
async fn create_user(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(i): Json<CreateUser>,
) -> AppResult<Json<Value>> {
    let z = authorize_identity(&s, &u, org).await?;
    i.validate()?;
    if z.config.hosted && !i.recovery {
        return Err(AppError::Invalid("Hosted members sign in through SSO. Create only designated local recovery accounts here.".into()));
    }
    let v=z.request(HttpMethod::POST,"/v2/users/human",Some(json!({"username":i.email,"organization":{"orgId":z.config.org_id},"profile":member_profile(&i.name),"email":{"email":i.email,"isVerified":true},"password":{"password":i.password,"changeRequired":false}}))).await?;
    let subject = v["userId"].as_str().ok_or(AppError::Unauthorized)?;
    let mut tx = s.pool.begin().await?;
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let user = super::identity::ensure_identity(
        &mut tx,
        &z.config.issuer,
        subject,
        &i.name,
        Some(&i.email),
        i.recovery,
    )
    .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(org)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        u.user_id,
        org,
        "identity.user.create",
        json!({"userId":user,"subject":subject,"recovery":i.recovery}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"userId":user,"subject":subject})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Invite {
    name: Option<String>,
    email: Option<String>,
    /// Project IDs or names the person joins; none for every project.
    #[serde(default)]
    projects: Vec<String>,
    /// Admin, Contributor or Read only; Contributor when absent.
    role: Option<String>,
    /// A personal note shown in the invitation email.
    note: Option<String>,
}
/// `POST /api/v1/identity/{org}/invitations`: People invites a teammate by email, with their
/// name if given (`member_name`). An address whose account can already sign in gets a join
/// link: mailed where the identity service sends mail, otherwise returned once to the
/// administrator. A new identity is mailed an invite code where the service sends mail,
/// otherwise the administrator gets a private link.
async fn invite(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(i): Json<Invite>,
) -> AppResult<Json<Value>> {
    studio_core::onboarding::record_actor(Some(u.user_id), Some(org));
    let result = async {
        // A join link admits only the invited account, so it is authorized as
        // `invite_by_email_as` authorizes it, with no recent sign-in. A private link carries a
        // password code, so it needs the installation admin's own recent sign-in.
        let z = authorize_actor(&s, u.user_id, org).await?;
        let email = invited_address(i.email.as_deref())?;
        let name = super::identity::member_name(i.name.as_deref(), email);
        let terms =
            InviteTerms::resolve(&s, org, &i.projects, i.role.as_deref(), i.note.as_deref())
                .await?;
        match invite_by_email_as(&s, u.user_id, org, email, name, &terms).await? {
            Invitation::Created(mut invited) => {
                let mut conn = s.pool.acquire().await?;
                invited["access"] = terms.access.describe(&mut conn, org).await?;
                Ok(Json(invited))
            }
            Invitation::NeedsLocalPasswords => Err(AppError::Invalid(
                super::identity::password_invitations_disabled_message(z.config.hosted).into(),
            )),
            Invitation::NeedsPrivateLink if !manages_identity(&s, &u, &z).await? => Err(
                AppError::Invalid(NEW_ACCOUNT_NEEDS_INSTALLATION_ADMIN.into()),
            ),
            Invitation::NeedsPrivateLink => private_link(&s, &u, org, email, name, &terms).await,
        }
    }
    .await;
    match &result {
        Ok(_) => {
            tracing::info!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.invite",
                channel = "browser",
                action = "created",
                org_id = %org,
                inviter_id = %u.user_id,
                user_id = %u.user_id,
                outcome = "ok",
                "teammate invitation created"
            );
        }
        Err(error) => {
            let (outcome, error_code) = studio_core::onboarding::classify_error(error);
            if outcome == "error" {
                tracing::error!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.invite",
                    channel = "browser",
                    action = "created",
                    org_id = %org,
                    inviter_id = %u.user_id,
                    user_id = %u.user_id,
                    outcome,
                    error_code,
                    "teammate invitation failed"
                );
            } else {
                tracing::warn!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.invite",
                    channel = "browser",
                    action = "created",
                    org_id = %org,
                    inviter_id = %u.user_id,
                    user_id = %u.user_id,
                    outcome,
                    error_code,
                    "teammate invitation rejected"
                );
            }
        }
    }
    result
}
/// What a workspace admin who is not the installation administrator reads when the instance
/// sends no email and the address has no account.
pub const NEW_ACCOUNT_NEEDS_INSTALLATION_ADMIN: &str = "This instance sends no email. Ask an installation administrator to invite a new person, or invite an address that already has an account.";
/// An identity for `email` with a link that sets its password, for an installation that
/// sends no mail. The link goes to the administrator, who shares it privately. Each link
/// carries a fresh reset code, so a lost or withdrawn link can be issued again.
async fn private_link(
    s: &AppState,
    u: &CurrentUser,
    org: Uuid,
    email: &str,
    name: &str,
    terms: &InviteTerms,
) -> AppResult<Json<Value>> {
    let z = authorize_identity(s, u, org).await?;
    // An address with an account is refused first. An earlier invitation's unfinished
    // identity is reused, since the identity service refuses a second user with its username.
    // Its link has no email code: `verify_recovered_email` issues one on acceptance.
    let (subject, email_code) = match unfinished_identity(&z, email).await? {
        Some(unfinished) => (unfinished, None),
        None => {
            let user = json!({
                "username": email,
                "organization": {"orgId": z.config.org_id},
                "profile": member_profile(name),
                "email": {"email": email, "returnCode": {}},
            });
            let created = z
                .request(HttpMethod::POST, "/v2/users/human", Some(user))
                .await?;
            let subject = created["userId"]
                .as_str()
                .ok_or(AppError::Unauthorized)?
                .to_owned();
            (subject, created["emailCode"].as_str().map(str::to_owned))
        }
    };
    let id = store_invitation(
        s,
        u.user_id,
        org,
        &z.config.issuer,
        &subject,
        name,
        Some(email),
        INVITATION_LIFETIME,
        None,
        terms,
    )
    .await?;
    let sign_in = {
        let reset = z
            .request(
                HttpMethod::POST,
                &format!("/v2/users/{subject}/password_reset"),
                Some(json!({"returnCode":{}})),
            )
            .await?;
        let payload =
            json!({"subject":subject,"code":reset["verificationCode"],"emailCode":email_code});
        format!(
            "{}/#invite={}",
            s.config.public_origin,
            URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&payload).map_err(|_| AppError::Unauthorized)?)
        )
    };
    Ok(Json(json!({"invitationId":id,"signInUrl":sign_in})))
}
/// The address an invitation goes to, as the page's form checks it.
fn invited_address(email: Option<&str>) -> AppResult<&str> {
    email
        .filter(|v| v.contains('@') && v.len() <= 200)
        .ok_or_else(|| AppError::Invalid("Enter an email address.".into()))
}
/// What an invitation by email came to.
pub enum Invitation {
    /// Recorded, with its result: mailed, or for an existing account without mail, the
    /// one-time join link for the administrator to share.
    Created(Value),
    /// The address has no account that can sign in and the installation sends no mail: only a
    /// private link, which needs the administrator's own recent sign-in, invites it.
    NeedsPrivateLink,
    /// The address has no account that can sign in and the identity service allows no local
    /// password, so no new identity can be made for it.
    NeedsLocalPasswords,
}
/// An invitation by email, as `actor`, a workspace admin (`manage_access`): People and the
/// actor's agent both use it. It needs no recent
/// sign-in: an invite code goes only to the invitee's mailbox, and a join link admits only the
/// account that already holds the address. Nothing is recorded for `NeedsPrivateLink` or
/// `NeedsLocalPasswords`.
pub async fn invite_by_email_as(
    s: &AppState,
    actor: Uuid,
    org: Uuid,
    email: &str,
    name: &str,
    terms: &InviteTerms,
) -> AppResult<Invitation> {
    let z = authorize_actor(s, actor, org).await?;
    s.authz.check(actor, org, org, "manage_access").await?;
    let email = invited_address(Some(email))?;
    let holder = match address_holder(&z, email).await? {
        Holder::Ready(subject) => {
            let invited =
                invite_ready_identity(s, &z, actor, org, &subject, email, name, terms).await?;
            return Ok(Invitation::Created(invited));
        }
        Holder::Unfinished(subject) => Some(subject),
        Holder::Nobody => None,
    };
    if !z.local_passwords_allowed().await? {
        return Ok(Invitation::NeedsLocalPasswords);
    }
    if !z.email_delivery().await? {
        return Ok(Invitation::NeedsPrivateLink);
    }
    let invited = invite_by_email(s, &z, actor, org, email, name, holder, terms).await?;
    Ok(Invitation::Created(invited))
}
/// The emailed invitation of an identity that cannot sign in yet: the identity service sends
/// the code and Studio never sees it. The invitee is the identity whose email is the address,
/// never one whose login name merely equals it. The invitation is recorded before the code is
/// sent; a failed send leaves it pending, and the next attempt renews it and sends a fresh code.
///
/// Whoever holds the code sets the password and is admitted. An identity that already can
/// sign in (a password, passkey or provider link) is invited by `invite_ready_identity`
/// instead. When the address is someone else's login name, creating the user is refused by
/// the identity service, whose usernames are unique.
#[allow(clippy::too_many_arguments)]
async fn invite_by_email(
    s: &AppState,
    z: &ZitadelClient,
    actor: Uuid,
    org: Uuid,
    email: &str,
    name: &str,
    unfinished: Option<String>,
    terms: &InviteTerms,
) -> AppResult<Value> {
    // The invitation expires when its code does, at most seven days; with no answer nothing
    // is created.
    let lifetime = z.invite_code_lifetime().await?.min(INVITATION_LIFETIME);
    let subject = match unfinished {
        Some(unfinished) => unfinished,
        None => {
            // `isVerified: false` asks for no email-verification code, so the identity service
            // sends no mail of its own; verifying the invite code is the mailbox proof.
            let user = json!({
                "username": email,
                "organization": {"orgId": z.config.org_id},
                "profile": member_profile(name),
                "email": {"email": email, "isVerified": false},
            });
            let created = z
                .request(HttpMethod::POST, "/v2/users/human", Some(user))
                .await?;
            created["userId"]
                .as_str()
                .ok_or(AppError::Unauthorized)?
                .to_owned()
        }
    };
    let id = store_invitation(
        s,
        actor,
        org,
        &z.config.issuer,
        &subject,
        name,
        Some(email),
        lifetime,
        None,
        terms,
    )
    .await?;
    z.email_invite_code(&subject, &s.config.public_origin)
        .await?;
    Ok(json!({"invitationId": id, "sent": true, "email": email}))
}
/// The invitation of `subject`, an identity that can already sign in and holds `email`. Its
/// invitation is `proof_required`: holding an address proves nothing about its mailbox (open
/// sign-up never checks it), so it admits only a sign-in as that identity carrying the link's
/// token (`identity_join`). Studio mints the token and keeps only its hash. Where the identity
/// service sends mail, it mails the address a link to this instance's join page. Otherwise the
/// result carries the link (`joinUrl`) once, for the administrator to share; it is never
/// stored or shown again. A renewal mints a new token, so an earlier link stops working.
#[allow(clippy::too_many_arguments)]
async fn invite_ready_identity(
    s: &AppState,
    z: &ZitadelClient,
    actor: Uuid,
    org: Uuid,
    subject: &str,
    email: &str,
    name: &str,
    terms: &InviteTerms,
) -> AppResult<Value> {
    let mailed = z.email_delivery().await?;
    let token = random()?;
    let token_hash = hash(&token);
    let id = store_invitation(
        s,
        actor,
        org,
        &z.config.issuer,
        subject,
        name,
        Some(email),
        INVITATION_LIFETIME,
        Some(&token_hash),
        terms,
    )
    .await?;
    if mailed {
        z.email_join_link(subject, &s.config.public_origin, &token)
            .await?;
        return Ok(
            json!({"invitationId": id, "sent": true, "email": email, "existingAccount": true}),
        );
    }
    let join_url = format!("{}/#join={subject}:{token}", s.config.public_origin);
    Ok(
        json!({"invitationId": id, "sent": false, "email": email, "existingAccount": true,
        "joinUrl": join_url}),
    )
}
/// Who holds an address in this installation's identity organization.
enum Holder {
    Nobody,
    /// An identity with no password, passkey or provider link yet.
    Unfinished(String),
    /// An identity that can sign in on its own.
    Ready(String),
}
async fn address_holder(z: &ZitadelClient, email: &str) -> AppResult<Holder> {
    Ok(match z.find_by_email(email).await? {
        None => Holder::Nobody,
        Some(found) if z.has_primary_sign_in_method(&found).await? => Holder::Ready(found),
        Some(found) => Holder::Unfinished(found),
    })
}
/// The identity holding `email` that cannot sign in yet, if any. An identity that already
/// can is refused as [`AppError::ExistingAccount`]: a private link creates a new identity and
/// must not reach it.
async fn unfinished_identity(z: &ZitadelClient, email: &str) -> AppResult<Option<String>> {
    match address_holder(z, email).await? {
        Holder::Nobody => Ok(None),
        Holder::Unfinished(found) => Ok(Some(found)),
        Holder::Ready(_) => Err(AppError::ExistingAccount),
    }
}
/// What an invitation grants and says: the access the person joins with and the inviter's
/// optional note for the invitation email.
#[derive(Clone, Debug, Default)]
pub struct InviteTerms {
    pub access: crate::authz::InvitedAccess,
    pub note: Option<String>,
}
/// Longest note an invitation carries.
const NOTE_MAX_CHARS: usize = 1000;
impl InviteTerms {
    /// The validated terms of an invitation to `org`: its projects (IDs or names), role and
    /// note, as People and the invite path take them.
    pub async fn resolve(
        s: &AppState,
        org: Uuid,
        projects: &[String],
        role: Option<&str>,
        note: Option<&str>,
    ) -> AppResult<Self> {
        let role = role.map(str::trim).filter(|role| !role.is_empty());
        let mut conn = s.pool.acquire().await?;
        let access = crate::authz::InvitedAccess::resolve(&mut conn, org, projects, role).await?;
        let note = note.map(str::trim).filter(|note| !note.is_empty());
        if note.is_some_and(|note| note.chars().count() > NOTE_MAX_CHARS) {
            return Err(AppError::Invalid(format!(
                "The note is at most {NOTE_MAX_CHARS} characters. Shorten it."
            )));
        }
        Ok(Self {
            access,
            note: note.map(str::to_owned),
        })
    }
}
/// Seven days, in seconds: how long an invitation without an emailed code stays pending.
const INVITATION_LIFETIME: i64 = 7 * 24 * 60 * 60;
/// Record an invitation, or renew the pending one for the same identity, for `lifetime`
/// seconds. A renewal takes the new invitation's terms whole: whether it needs a mailed link
/// (`proof_required`, with the hash of its join token), the address it went to and when it
/// was issued.
#[allow(clippy::too_many_arguments)]
async fn store_invitation(
    s: &AppState,
    actor: Uuid,
    org: Uuid,
    issuer: &str,
    subject: &str,
    name: &str,
    email: Option<&str>,
    lifetime: i64,
    join_token_hash: Option<&str>,
    terms: &InviteTerms,
) -> AppResult<Uuid> {
    // Projects or a role other than the default: guarded from an older Studio.
    let scoped = terms.access.guarded();
    let mut tx = s.pool.begin().await?;
    s.authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let store = "INSERT INTO identity_invitations\
        (id,org_id,issuer,subject,invited_by,expires_at,proof_required,email,join_token_hash,\
        projects,tier,note,scope_join_token_hash) \
        VALUES($1,$2,$3,$4,$5,now()+make_interval(secs=>$6),$7,$8,$9,$10,$11,$12,$13) \
        ON CONFLICT(org_id,issuer,subject) DO UPDATE SET invited_by=excluded.invited_by,\
        expires_at=excluded.expires_at,revoked_at=NULL,proof_required=excluded.proof_required,\
        email=excluded.email,join_token_hash=excluded.join_token_hash,issued_at=now(),\
        projects=excluded.projects,tier=excluded.tier,note=excluded.note,\
        scope_join_token_hash=excluded.scope_join_token_hash \
        RETURNING id";
    let id: Uuid = sqlx::query_scalar(store)
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(issuer)
        .bind(subject)
        .bind(actor)
        .bind(lifetime as f64)
        // A project invitation reads as "admits nobody" to a Studio that would not apply its
        // projects; its own proof goes to `scope_join_token_hash` (as `ADMITTING` reads it).
        .bind(scoped || join_token_hash.is_some())
        .bind(email)
        .bind(join_token_hash.filter(|_| !scoped))
        .bind(terms.access.stored_projects())
        .bind(terms.access.tier)
        .bind(terms.note.as_deref())
        .bind(join_token_hash.filter(|_| scoped))
        .fetch_one(&mut *tx)
        .await?;
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        org,
        "identity.invitation.create",
        json!({"subject":subject,"name":name,"email":email,
            "projects":terms.access.stored_projects(),"role":terms.access.role_name()}),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Active {
    active: bool,
}
async fn set_active(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, user)): Path<(Uuid, Uuid)>,
    Json(i): Json<Active>,
) -> AppResult<Json<Value>> {
    authorize(&s, &u, org).await?;
    if user == u.user_id && !i.active {
        return Err(AppError::Invalid(
            "Use another administrator to suspend your membership.".into(),
        ));
    }
    let mut tx = s.pool.begin().await?;
    if !i.active {
        crate::chat_links::lock_member(&mut tx, org, user).await?;
    }
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let changed = sqlx::query(crate::authz::SET_MEMBERSHIP_ACTIVE)
        .bind(org)
        .bind(user)
        .bind(i.active)
        .execute(&mut *tx)
        .await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::NotFound);
    }
    if !i.active {
        crate::chat_links::end_suspended(&mut tx, org, user).await?;
    }
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        u.user_id,
        org,
        "identity.membership.active",
        json!({"userId":user,"active":i.active}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Provider {
    name: String,
    issuer: String,
    client_id: String,
    client_secret: String,
}
impl Provider {
    fn validate(&self) -> AppResult<()> {
        if self.name.trim().is_empty()
            || self.name.chars().count() > 200
            || self.client_id.is_empty()
            || self.client_secret.is_empty()
        {
            return Err(AppError::Invalid(
                "Enter the provider name, issuer and client credentials.".into(),
            ));
        }
        Ok(())
    }
}
async fn create_provider(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(i): Json<Provider>,
) -> AppResult<Json<Value>> {
    let z = authorize_identity(&s, &u, org).await?;
    super::identity::validate_origin(&i.issuer, false)?;
    i.validate()?;
    let inherited = z
        .request(HttpMethod::GET, "/management/v1/policies/login", None)
        .await?;
    if inherited["isDefault"].as_bool().unwrap_or(false)
        || inherited["policy"]["isDefault"].as_bool().unwrap_or(false)
    {
        let mut policy = inherited["policy"].clone();
        if let Some(fields) = policy.as_object_mut() {
            fields.remove("details");
            fields.remove("isDefault");
        }
        z.request(
            HttpMethod::POST,
            "/management/v1/policies/login",
            Some(policy),
        )
        .await?;
    }
    let v=z.request(HttpMethod::POST,"/management/v1/idps/generic_oidc",Some(json!({"name":i.name,"issuer":i.issuer,"clientId":i.client_id,"clientSecret":i.client_secret,"scopes":["openid","profile","email"],"providerOptions":{"isLinkingAllowed":false,"isCreationAllowed":true,"isAutoCreation":true,"isAutoUpdate":false}}))).await?;
    let id = v["id"].as_str().ok_or(AppError::Unauthorized)?;
    z.request(
        HttpMethod::POST,
        "/management/v1/policies/login/idps",
        Some(json!({"idpId":id,"ownerType":"IDP_OWNER_TYPE_ORG"})),
    )
    .await?;
    sqlx::query("INSERT INTO identity_providers(id,org_id,name) VALUES($1,$2,$3)")
        .bind(id)
        .bind(org)
        .bind(&i.name)
        .execute(&s.pool)
        .await?;
    record(
        &s,
        &u,
        org,
        "identity.provider.create",
        json!({"id":id,"name":i.name,"issuer":i.issuer}),
    )
    .await?;
    Ok(Json(json!({"id":id})))
}
pub(super) async fn own_subject_read(
    s: &AppState,
    u: &CurrentUser,
) -> AppResult<(ZitadelClient, String)> {
    let z = ZitadelClient::for_state(s)?;
    let sub: Option<String> = sqlx::query_scalar("SELECT e.subject FROM external_identities e JOIN browser_sessions b ON b.identity_id=e.id WHERE e.user_id=$1 AND e.issuer=$2 AND b.id=$3 AND b.login_kind IN ('oidc','recovery')").bind(u.user_id).bind(&z.config.issuer).bind(u.session_id).fetch_optional(&s.pool).await?;
    Ok((z, sub.ok_or(AppError::ReauthenticationRequired)?))
}
pub(super) async fn own_subject(
    s: &AppState,
    u: &CurrentUser,
) -> AppResult<(ZitadelClient, String)> {
    let identity = own_subject_read(s, u).await?;
    super::identity::require_recent_authentication(&s.pool, u).await?;
    Ok(identity)
}
async fn security_result(
    s: &AppState,
    u: &CurrentUser,
    action: &str,
    result: AppResult<Value>,
) -> AppResult<Json<Value>> {
    super::identity::audit_identity(
        s,
        u.user_id,
        action,
        json!({"outcome":if result.is_ok(){"success"}else{"failure"}}),
    )
    .await?;
    result.map(Json)
}
pub(super) async fn enroll_flow(
    s: &AppState,
    u: &CurrentUser,
    sub: &str,
    kind: &str,
    provider_id: Option<&str>,
) -> AppResult<String> {
    let flow = random()?;
    sqlx::query("DELETE FROM identity_enrollment_flows WHERE expires_at<=now() OR (session_id=$1 AND kind=$2)").bind(u.session_id).bind(kind).execute(&s.pool).await?;
    sqlx::query("INSERT INTO identity_enrollment_flows(id_hash,session_id,subject,kind,provider_id) VALUES($1,$2,$3,$4,$5)").bind(hash(&flow)).bind(u.session_id).bind(sub).bind(kind).bind(provider_id).execute(&s.pool).await?;
    Ok(flow)
}
pub(super) async fn consume_enrollment(
    s: &AppState,
    u: &CurrentUser,
    sub: &str,
    kind: &str,
    flow: &str,
    provider_id: Option<&str>,
) -> AppResult<()> {
    let deleted = sqlx::query("DELETE FROM identity_enrollment_flows WHERE id_hash=$1 AND session_id=$2 AND subject=$3 AND kind=$4 AND provider_id IS NOT DISTINCT FROM $5 AND expires_at>now()").bind(hash(flow)).bind(u.session_id).bind(sub).bind(kind).bind(provider_id).execute(&s.pool).await?;
    if deleted.rows_affected() != 1 {
        return Err(AppError::LoginExpired);
    }
    Ok(())
}
async fn register_passkey(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let (z, sub) = own_subject(&s, &u).await?;
    let domain = url::Url::parse(&s.config.public_origin)
        .map_err(|_| AppError::Unauthorized)?
        .host_str()
        .ok_or(AppError::Unauthorized)?
        .to_owned();
    let result = z
        .request(
            HttpMethod::POST,
            &format!("/v2/users/{}/passkeys", segment(&sub)?),
            Some(json!({"domain":domain})),
        )
        .await;
    let mut value = result?;
    let provider_id = value["passkeyId"]
        .as_str()
        .ok_or(AppError::Unauthorized)?
        .to_owned();
    let flow = enroll_flow(&s, &u, &sub, "passkey", Some(&provider_id)).await?;
    value["flowId"] = json!(flow);
    value["expiresIn"] = json!(300);
    security_result(&s, &u, "identity.passkey.begin", Ok(value)).await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerifyPasskey {
    flow_id: String,
    public_key_credential: Value,
    passkey_name: String,
}
async fn verify_passkey(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(id): Path<String>,
    Json(i): Json<VerifyPasskey>,
) -> AppResult<Json<Value>> {
    let (z, sub) = own_subject(&s, &u).await?;
    consume_enrollment(&s, &u, &sub, "passkey", &i.flow_id, Some(&id)).await?;
    let result = z
        .request(
            HttpMethod::POST,
            &format!("/v2/users/{}/passkeys/{}", segment(&sub)?, segment(&id)?),
            Some(
                json!({"publicKeyCredential":i.public_key_credential,"passkeyName":i.passkey_name}),
            ),
        )
        .await;
    security_result(&s, &u, "identity.passkey.register", result).await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Password {
    current_password: Option<String>,
    new_password: String,
}
async fn password_status(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let (z, sub) = own_subject_read(&s, &u).await?;
    Ok(Json(
        json!({"configured":z.password_configured(&sub).await?}),
    ))
}
async fn list_passkeys(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let (z, sub) = own_subject_read(&s, &u).await?;
    Ok(Json(json!({"passkeys":z.passkeys(&sub).await?})))
}
async fn totp_status(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let (z, sub) = own_subject_read(&s, &u).await?;
    Ok(Json(json!({"configured":z.totp_configured(&sub).await?})))
}
/// The signed-in person's own identity account ID, which an administrator needs to invite an
/// account that already exists (an address alone is no proof of its mailbox).
async fn own_account(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let (_, sub) = own_subject_read(&s, &u).await?;
    Ok(Json(json!({ "accountId": sub })))
}
const MAX_DISPLAY_NAME_CHARS: usize = 200;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateProfile {
    name: String,
}

pub(crate) fn validate_display_name(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::Invalid("Enter a display name.".into()));
    }
    if trimmed.chars().count() > MAX_DISPLAY_NAME_CHARS {
        return Err(AppError::Invalid(
            "Display name must be 200 characters or fewer.".into(),
        ));
    }
    if raw.chars().any(|c| c.is_control() || c == '<' || c == '>') {
        return Err(AppError::Invalid(
            "Display name cannot include control characters or angle brackets (< or >).".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Builds the ZITADEL v2 `SetHumanProfile` payload for a display name update.
/// Splits `name` on the first whitespace into `givenName` and `familyName` (matching
/// `dashboard-auth::zitadel::human_profile`), falling back to `(name, name)` for mononyms,
/// so ZITADEL emails using `{{.FirstName}} {{.LastName}}` stay in sync with `displayName`.
pub(crate) fn zitadel_profile_for_update(name: &str) -> Value {
    let name = name.trim();
    let (given, family) = name
        .split_once(char::is_whitespace)
        .map(|(given, family)| (given, family.trim()))
        .filter(|(_, family)| !family.is_empty())
        .unwrap_or((name, name));
    json!({"givenName": given, "familyName": family, "displayName": name})
}

pub const SETTINGS: &[Definition] = &[
    Definition {
        key: "profile/display-name",
        scope: Scope::Personal,
        page: "profile",
        label: "Display name",
        search_words: &["my name", "profile name"],
        entries: Entries::One {
            kind: ValueKind::Text {
                max_chars: Some(MAX_DISPLAY_NAME_CHARS),
            },
            resolve: |state, caller| {
                Box::pin(async move {
                    let (name, _) = match super::profile(&state.pool, caller.actor(), false).await {
                        Ok(profile) => profile,
                        Err(AppError::Unauthorized) => return Ok(Resolution::Refused),
                        Err(error) => return Err(error),
                    };
                    let value = SafeValue::Text(name);
                    Ok(if caller.is_browser() {
                        Resolution::Changeable { value }
                    } else {
                        Resolution::Readable { value }
                    })
                })
            },
            change: Some(|state, caller, value, expected| {
                Box::pin(async move {
                    let (InputValue::Text(value), InputValue::Text(expected)) = (value, expected)
                    else {
                        return Err(AppError::Invalid("Enter a display name as text.".into()));
                    };
                    let name = change_display_name(state, caller, &value, Some(&expected)).await?;
                    Ok(SafeValue::Text(name))
                })
            }),
        },
    },
    Definition {
        key: "profile/email",
        scope: Scope::Personal,
        page: "profile",
        label: "Email",
        search_words: &["email address"],
        entries: Entries::One {
            kind: ValueKind::Text { max_chars: None },
            resolve: |state, caller| {
                Box::pin(async move {
                    let (_, email) = match super::profile(&state.pool, caller.actor(), false).await
                    {
                        Ok(profile) => profile,
                        Err(AppError::Unauthorized) => return Ok(Resolution::Refused),
                        Err(error) => return Err(error),
                    };
                    Ok(Resolution::Readable {
                        value: email.map_or(SafeValue::Absent, SafeValue::Text),
                    })
                })
            },
            change: None,
        },
    },
];

/// Self-service display name update for the signed-in member.
/// Works for both ZITADEL-backed and local/dev sessions with no re-authentication required.
/// When ZITADEL is configured and the member has a linked `external_identities` row for the
/// configured issuer, ZITADEL is updated first so a provider failure leaves Postgres and ZITADEL
/// consistent.
async fn update_profile(
    State(s): State<AppState>,
    u: CurrentUser,
    Json(i): Json<UpdateProfile>,
) -> AppResult<Json<Value>> {
    let caller = Caller {
        authority: Authority::Browser(u),
        target: Target::Personal,
    };
    let name = change_display_name(&s, caller, &i.name, None).await?;
    Ok(Json(json!({ "name": name })))
}

async fn change_display_name(
    state: &AppState,
    caller: Caller<'_>,
    raw: &str,
    expected: Option<&str>,
) -> AppResult<String> {
    let name = validate_display_name(raw)?;
    let Authority::Browser(user) = caller.authority else {
        return Err(AppError::Forbidden);
    };
    let actor = user.user_id;
    let mut tx = state.pool.begin().await?;
    let (current, _) = super::profile(&mut *tx, actor, true).await?;
    if expected.is_some_and(|expected| expected != current) {
        return Err(AppError::Conflict(
            "Your display name changed. Read it again before saving.".into(),
        ));
    }
    if let Some(config) = IdentityConfig::from_env()? {
        let z = ZitadelClient::new(config)?;
        let sub: Option<String> = sqlx::query_scalar(
            "SELECT subject FROM external_identities WHERE user_id = $1 AND issuer = $2 LIMIT 1",
        )
        .bind(actor)
        .bind(&z.config.issuer)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(sub) = sub {
            let profile = zitadel_profile_for_update(&name);
            z.request(
                HttpMethod::PUT,
                &format!("/v2/users/human/{}", segment(&sub)?),
                Some(json!({ "profile": profile })),
            )
            .await?;
        }
    }
    let updated = sqlx::query("UPDATE users SET name = $2 WHERE id = $1 AND active")
        .bind(actor)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() != 1 {
        return Err(AppError::Unauthorized);
    }
    tx.commit().await?;
    super::identity::audit_identity(
        state,
        actor,
        "identity.profile.update",
        json!({ "outcome": "success" }),
    )
    .await?;
    Ok(name)
}
async fn password_policy(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let (z, _) = own_subject_read(&s, &u).await?;
    z.password_policy().await.map(Json)
}
async fn change_password(
    State(s): State<AppState>,
    u: CurrentUser,
    Json(i): Json<Password>,
) -> AppResult<Json<Value>> {
    let (z, sub) = own_subject(&s, &u).await?;
    if i.new_password.is_empty()
        || i.new_password.len() > 1024
        || i.current_password.as_ref().is_some_and(|p| p.len() > 1024)
    {
        return Err(AppError::Invalid(
            "The password is too long. Enter a shorter password.".into(),
        ));
    }
    // Serialize this principal's password changes before checking whether an
    // initial credential exists. Only the current authenticated subject is used.
    let mut tx = s.pool.begin().await?;
    sqlx::query("SELECT id FROM external_identities WHERE user_id=$1 AND issuer=$2 AND subject=$3 FOR UPDATE")
        .bind(u.user_id).bind(&z.config.issuer).bind(&sub).fetch_one(&mut *tx).await?;
    let result = z
        .change_password(&sub, i.current_password.as_deref(), &i.new_password)
        .await;
    tx.commit().await?;
    security_result(&s, &u, "identity.password.change", result).await
}

async fn register_totp(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let (z, sub) = own_subject(&s, &u).await?;
    let result = z
        .request(
            HttpMethod::POST,
            &format!("/v2/users/{}/totp", segment(&sub)?),
            Some(json!({})),
        )
        .await;
    let mut value = result?;
    value["flowId"] = json!(enroll_flow(&s, &u, &sub, "totp", None).await?);
    value["expiresIn"] = json!(300);
    security_result(&s, &u, "identity.totp.begin", Ok(value)).await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TotpCode {
    flow_id: String,
    code: String,
}
async fn verify_totp(
    State(s): State<AppState>,
    u: CurrentUser,
    Json(i): Json<TotpCode>,
) -> AppResult<Json<Value>> {
    let (z, sub) = own_subject(&s, &u).await?;
    consume_enrollment(&s, &u, &sub, "totp", &i.flow_id, None).await?;
    let result = z
        .request(
            HttpMethod::POST,
            &format!("/v2/users/{}/totp/verify", segment(&sub)?),
            Some(json!({"code":i.code})),
        )
        .await;
    security_result(&s, &u, "identity.totp.verify", result).await
}

async fn recovery_link(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, user)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let z = authorize_identity(&s, &u, org).await?;
    let sub:Option<String>=sqlx::query_scalar("SELECT e.subject FROM external_identities e JOIN memberships m ON m.user_id=e.user_id WHERE e.issuer=$1 AND e.user_id=$2 AND m.org_id=$3 AND m.active").bind(&z.config.issuer).bind(user).bind(org).fetch_optional(&s.pool).await?;
    let sub = sub.ok_or(AppError::NotFound)?;
    let reset = z
        .request(
            HttpMethod::POST,
            &format!("/v2/users/{}/password_reset", segment(&sub)?),
            Some(json!({"returnCode":{}})),
        )
        .await?;
    let code = reset["verificationCode"]
        .as_str()
        .ok_or(AppError::Unauthorized)?;
    record(
        &s,
        &u,
        org,
        "identity.recovery.issue",
        json!({"userId":user}),
    )
    .await?;
    Ok(Json(
        json!({"recoveryUrl":format!("{}/#reset={}:{}",s.config.public_origin,sub,code)}),
    ))
}

async fn revoke_invitation(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    revoke_invitation_as(&s, u.user_id, org, id).await?;
    Ok(Json(json!({"ok":true})))
}
/// `GET /api/v1/identity/me/welcome`: the note from the invitation the signed-in person
/// accepted most recently, in the last seven days, with who sent it and where; `null` without
/// one. Only the person who joined reads it.
async fn welcome(State(s): State<AppState>, u: CurrentUser) -> AppResult<Json<Value>> {
    let welcome: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('note',a.data->>'note','inviter',inviter.name,\
         'workspace',o.name,'organizationId',a.org_id,'acceptedAt',a.created_at) \
         FROM audit_events a JOIN organizations o ON o.id=a.org_id \
         JOIN memberships m ON m.org_id=a.org_id AND m.user_id=a.actor_id AND m.active \
         LEFT JOIN users inviter ON inviter.id=(a.data->>'invitedBy')::uuid \
         WHERE a.actor_id=$1 AND a.action='identity.invitation.accepted' \
         AND COALESCE(a.data->>'note','')<>'' AND a.created_at>now()-interval '7 days' \
         ORDER BY a.created_at DESC LIMIT 1",
    )
    .bind(u.user_id)
    .fetch_optional(&s.pool)
    .await?;
    Ok(Json(json!({"welcome": welcome})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InvitationEdit {
    /// Project IDs or names the person joins; empty for every project.
    #[serde(default)]
    projects: Vec<String>,
    role: Option<String>,
    note: Option<String>,
}
/// `PATCH /api/v1/identity/{org}/invitations/{id}`: People changes what a pending
/// invitation grants before the person accepts.
async fn edit_invitation(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(i): Json<InvitationEdit>,
) -> AppResult<Json<Value>> {
    let terms =
        InviteTerms::resolve(&s, org, &i.projects, i.role.as_deref(), i.note.as_deref()).await?;
    edit_invitation_as(&s, u.user_id, org, id, &terms)
        .await
        .map(Json)
}
/// Change what a pending invitation grants, as `actor`, an organization admin: its projects,
/// role and note. People and the actor's agent both use it. The invitation keeps its link and
/// expiry. Moving between workspace and project access moves its mailed-link proof to where
/// that kind of invitation keeps it (as `ADMITTING` reads it), so an older Studio still admits
/// nobody with a project invitation. Returns the access as People lists it.
pub async fn edit_invitation_as(
    s: &AppState,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
    terms: &InviteTerms,
) -> AppResult<Value> {
    authorize_actor(s, actor, org).await?;
    let mut tx = s.pool.begin().await?;
    s.authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let projects = terms.access.stored_projects();
    let edit = "UPDATE identity_invitations SET projects=$3,tier=$4,note=$5,\
        proof_required=CASE WHEN $3::uuid[] IS NOT NULL OR $4::smallint IS NOT NULL THEN true ELSE (CASE WHEN ((projects IS NOT NULL OR tier IS NOT NULL) AND proof_required AND join_token_hash IS NULL) THEN scope_join_token_hash IS NOT NULL ELSE proof_required END) END,\
        join_token_hash=CASE WHEN $3::uuid[] IS NOT NULL OR $4::smallint IS NOT NULL THEN NULL ELSE (CASE WHEN ((projects IS NOT NULL OR tier IS NOT NULL) AND proof_required AND join_token_hash IS NULL) THEN scope_join_token_hash ELSE join_token_hash END) END,\
        scope_join_token_hash=CASE WHEN $3::uuid[] IS NOT NULL OR $4::smallint IS NOT NULL THEN (CASE WHEN ((projects IS NOT NULL OR tier IS NOT NULL) AND proof_required AND join_token_hash IS NULL) THEN scope_join_token_hash ELSE join_token_hash END) END \
        WHERE id=$1 AND org_id=$2 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())";
    let updated = sqlx::query(edit)
        .bind(id)
        .bind(org)
        .bind(projects)
        .bind(terms.access.tier)
        .bind(terms.note.as_deref())
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        org,
        "identity.invitation.edit",
        json!({"invitationId":id,"projects":projects,"role":terms.access.role_name()}),
    )
    .await?;
    let access = terms.access.describe(&mut tx, org).await?;
    tx.commit().await?;
    Ok(json!({"invitationId": id, "access": access, "note": terms.note}))
}
/// Revoke a pending invitation as `actor`, an organization admin. People settings and the
/// actor's agent both use it.
pub async fn revoke_invitation_as(s: &AppState, actor: Uuid, org: Uuid, id: Uuid) -> AppResult<()> {
    authorize_actor(s, actor, org).await?;
    let mut tx = s.pool.begin().await?;
    s.authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let updated=sqlx::query("UPDATE identity_invitations SET revoked_at=now() WHERE id=$1 AND org_id=$2 AND revoked_at IS NULL").bind(id).bind(org).execute(&mut *tx).await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        org,
        "identity.invitation.revoke",
        json!({"invitationId":id}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_members_name_is_measured_in_characters() {
        let validate = |length| {
            CreateUser {
                name: "名".repeat(length),
                email: "ana@example.com".into(),
                password: "fixture".into(),
                recovery: false,
            }
            .validate()
        };
        assert!(validate(41).is_ok());
        assert!(validate(200).is_ok());
        let Err(AppError::Invalid(message)) = validate(201) else {
            panic!("a name of 201 characters is refused");
        };
        assert_eq!(message, "Enter a name, email and initial password.");
    }

    #[test]
    fn a_sign_in_providers_name_is_measured_in_characters() {
        let validate = |length| {
            Provider {
                name: "名".repeat(length),
                issuer: "https://login.example.com".into(),
                client_id: "fixture".into(),
                client_secret: "fixture".into(),
            }
            .validate()
        };
        assert!(validate(41).is_ok());
        assert!(validate(200).is_ok());
        let Err(AppError::Invalid(message)) = validate(201) else {
            panic!("a name of 201 characters is refused");
        };
        assert_eq!(
            message,
            "Enter the provider name, issuer and client credentials."
        );
    }
}
