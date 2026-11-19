//! Identity administration guarded by the same organization policy as Studio resources.
use super::identity::{ZitadelClient, member_profile, segment};
use super::*;
use axum::extract::Path;
use reqwest::Method as HttpMethod;
use std::collections::HashMap;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/identity/{org}/invitations/{id}",
            axum::routing::delete(revoke_invitation),
        )
        .route(
            "/api/v1/identity/{org}/users/{user}/recovery",
            post(recovery_link),
        )
        .route("/api/v1/identity/{org}", get(overview))
        .route("/api/v1/identity/{org}/users", post(create_user))
        .route("/api/v1/identity/{org}/invitations", post(invite_subject))
        .route(
            "/api/v1/identity/{org}/users/{user}/active",
            post(set_active),
        )
        .route("/api/v1/identity/{org}/providers", post(create_provider))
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
    let invitation_check = if manage_identity {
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
    let capabilities = json!({
        "manageIdentity": manage_identity,
        "inviteNewIdentity": invitations_offered.new_identity,
        "emailInvitations": invitations_offered.emailed,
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
const PENDING_INVITATIONS: &str = "SELECT i.id,i.issuer,i.subject,i.expires_at,i.proof_required,u.name,u.email \
    FROM identity_invitations i \
    LEFT JOIN external_identities e ON e.issuer=i.issuer AND e.subject=i.subject \
    LEFT JOIN users u ON u.id=e.user_id \
    WHERE i.org_id=$1 AND i.revoked_at IS NULL AND (i.expires_at IS NULL OR i.expires_at>now()) \
    ORDER BY i.expires_at";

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

    let pending = rows.iter().map(|r| {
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
    });
    Ok(pending.collect())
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
async fn create_user(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(i): Json<CreateUser>,
) -> AppResult<Json<Value>> {
    let z = authorize_identity(&s, &u, org).await?;
    if i.name.trim().is_empty()
        || i.name.len() > 200
        || i.email.len() > 200
        || !i.email.contains('@')
        || i.password.len() > 1024
    {
        return Err(AppError::Invalid(
            "Enter a name, email and initial password.".into(),
        ));
    }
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
struct InviteSubject {
    subject: Option<String>,
    name: String,
    email: Option<String>,
}
async fn invite_subject(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(i): Json<InviteSubject>,
) -> AppResult<Json<Value>> {
    if let Some(subject) = &i.subject {
        return Ok(Json(
            invite_existing_as(&s, u.user_id, org, subject, &i.name).await?,
        ));
    }
    // An emailed invitation hands the administrator no credential, so it is authorized as
    // `invite_by_email_as` authorizes it, with no recent sign-in. A private link carries a
    // password code, so it needs the installation admin's own recent sign-in.
    let z = authorize_actor(&s, u.user_id, org).await?;
    if !manages_identity(&s, &u, &z).await? {
        return Err(AppError::Forbidden);
    }
    if z.email_delivery().await? {
        let email = i.email.as_deref().unwrap_or_default();
        let invited = invite_by_email_as(&s, u.user_id, org, email, &i.name).await?;
        return Ok(Json(invited));
    }
    let z = authorize_identity(&s, &u, org).await?;
    if !z.local_passwords_allowed().await? {
        return Err(AppError::Invalid(
            super::identity::PRIVATE_PASSWORD_INVITATIONS_DISABLED.into(),
        ));
    }
    let email = invited_address(i.email.as_deref())?;
    // The private link creates a new identity; an address with an account is refused first.
    unfinished_identity(&z, email).await?;
    let v=z.request(HttpMethod::POST,"/v2/users/human",Some(json!({"username":email,"organization":{"orgId":z.config.org_id},"profile":member_profile(&i.name),"email":{"email":email,"returnCode":{}}}))).await?;
    let email_code = v["emailCode"].as_str().map(str::to_owned);
    let subject = v["userId"]
        .as_str()
        .ok_or(AppError::Unauthorized)?
        .to_owned();
    let id = store_invitation(
        &s,
        u.user_id,
        org,
        &z.config.issuer,
        &subject,
        &i.name,
        i.email.as_deref(),
        INVITATION_LIFETIME,
        None,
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
/// The address a new-identity invitation goes to, as the page's form checks it.
fn invited_address(email: Option<&str>) -> AppResult<&str> {
    email
        .filter(|v| v.contains('@') && v.len() <= 200)
        .ok_or_else(|| AppError::Invalid("Enter an email address.".into()))
}
/// An invitation the instance's identity service emails, as `actor`, an organization admin
/// who is the installation's identity administrator: People and the actor's agent both use it.
/// It needs no recent sign-in, because the invite code goes to the invitee's mailbox and never
/// to the caller. Call it only where the identity service sends mail (`email_delivery`).
pub async fn invite_by_email_as(
    s: &AppState,
    actor: Uuid,
    org: Uuid,
    email: &str,
    name: &str,
) -> AppResult<Value> {
    let z = authorize_actor(s, actor, org).await?;
    if !super::identity::installation_administrator(&s.pool, actor).await? {
        return Err(AppError::Forbidden);
    }
    if !z.local_passwords_allowed().await? {
        return Err(AppError::Invalid(
            super::identity::PRIVATE_PASSWORD_INVITATIONS_DISABLED.into(),
        ));
    }
    let email = invited_address(Some(email))?;
    invite_by_email(s, &z, actor, org, email, name).await
}
/// The emailed invitation itself: the identity service sends the code and Studio never sees
/// it. The invitee is the identity whose email is the address, never one whose login name
/// merely equals it. The invitation is recorded before the code is sent; a failed send leaves
/// it pending, and the next attempt renews it and sends a fresh code.
///
/// An identity that cannot sign in yet gets an invite code, and whoever holds it sets the
/// password and is admitted. An identity that already can (a password, passkey or provider
/// link) gets a join link instead, and its invitation is `proof_required`: holding an address
/// proves nothing about its mailbox (open sign-up never checks it), so it admits only a
/// sign-in as that identity carrying the link's token (`identity::join`). When the
/// address is someone else's login name, creating the user is refused by the identity
/// service, whose usernames are unique.
async fn invite_by_email(
    s: &AppState,
    z: &ZitadelClient,
    actor: Uuid,
    org: Uuid,
    email: &str,
    name: &str,
) -> AppResult<Value> {
    let holder = match address_holder(z, email).await? {
        Holder::Ready(subject) => {
            return invite_ready_identity(s, z, actor, org, &subject, email, name).await;
        }
        Holder::Unfinished(subject) => Some(subject),
        Holder::Nobody => None,
    };
    // The invitation expires when its code does, at most seven days; with no answer nothing
    // is created.
    let lifetime = z.invite_code_lifetime().await?.min(INVITATION_LIFETIME);
    let subject = match holder {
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
    )
    .await?;
    z.email_invite_code(&subject, &s.config.public_origin)
        .await?;
    Ok(json!({"invitationId": id, "sent": true, "email": email}))
}
/// An emailed invitation to `subject`, an identity that can already sign in and holds `email`.
/// Studio mints a join token for this invitation and keeps only its hash; the identity service
/// mails the address a link to this instance's join page that carries the token. A renewal
/// mints a new token, so an earlier link stops working.
async fn invite_ready_identity(
    s: &AppState,
    z: &ZitadelClient,
    actor: Uuid,
    org: Uuid,
    subject: &str,
    email: &str,
    name: &str,
) -> AppResult<Value> {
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
    )
    .await?;
    z.email_join_link(subject, &s.config.public_origin, &token)
        .await?;
    Ok(json!({"invitationId": id, "sent": true, "email": email, "existingAccount": true}))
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
/// Invite an existing identity account of this installation's identity service, as `actor`,
/// an organization admin. It needs no recent sign-in: the account already exists, so no
/// password or recovery code is issued, and the teammate signs in at Studio's origin. People
/// settings and the actor's agent both use it.
pub async fn invite_existing_as(
    s: &AppState,
    actor: Uuid,
    org: Uuid,
    subject: &str,
    name: &str,
) -> AppResult<Value> {
    let z = authorize_actor(s, actor, org).await?;
    let subject = segment(subject).map_err(|_| AppError::NotFound)?;
    let remote = z
        .request(HttpMethod::GET, &format!("/v2/users/{subject}"), None)
        .await
        .map_err(|error| match error {
            AppError::Forbidden | AppError::Invalid(_) => AppError::NotFound,
            error => error,
        })?;
    if remote["user"]["details"]["resourceOwner"].as_str() != Some(z.config.org_id.as_str()) {
        return Err(AppError::NotFound);
    }
    let id = store_invitation(
        s,
        actor,
        org,
        &z.config.issuer,
        &subject,
        name,
        None,
        INVITATION_LIFETIME,
        None,
    )
    .await?;
    Ok(json!({"invitationId":id,"signInUrl":s.config.public_origin}))
}
/// Seven days, in seconds: how long an invitation without an emailed code stays pending.
const INVITATION_LIFETIME: i64 = 7 * 24 * 60 * 60;
/// Record an invitation, or renew the pending one for the same identity, for `lifetime`
/// seconds. A renewal takes the new invitation's terms whole: whether it needs a mailed link
/// (`proof_required`, with the hash of its join token) and the address it went to.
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
) -> AppResult<Uuid> {
    let mut tx = s.pool.begin().await?;
    s.authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let store = "INSERT INTO identity_invitations\
        (id,org_id,issuer,subject,invited_by,expires_at,proof_required,email,join_token_hash) \
        VALUES($1,$2,$3,$4,$5,now()+make_interval(secs=>$6),$7,$8,$9) \
        ON CONFLICT(org_id,issuer,subject) DO UPDATE SET invited_by=excluded.invited_by,\
        expires_at=excluded.expires_at,revoked_at=NULL,proof_required=excluded.proof_required,\
        email=excluded.email,join_token_hash=excluded.join_token_hash RETURNING id";
    let id: Uuid = sqlx::query_scalar(store)
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(issuer)
        .bind(subject)
        .bind(actor)
        .bind(lifetime as f64)
        .bind(join_token_hash.is_some())
        .bind(email)
        .bind(join_token_hash)
        .fetch_one(&mut *tx)
        .await?;
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        org,
        "identity.invitation.create",
        json!({"subject":subject,"name":name,"email":email}),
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
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let changed = sqlx::query("UPDATE memberships SET active=$3 WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(user)
        .bind(i.active)
        .execute(&mut *tx)
        .await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::NotFound);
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
async fn create_provider(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
    Json(i): Json<Provider>,
) -> AppResult<Json<Value>> {
    let z = authorize_identity(&s, &u, org).await?;
    super::identity::validate_origin(&i.issuer, false)?;
    if i.name.trim().is_empty()
        || i.name.len() > 200
        || i.client_id.is_empty()
        || i.client_secret.is_empty()
    {
        return Err(AppError::Invalid(
            "Enter the provider name, issuer and client credentials.".into(),
        ));
    }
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
    use std::io::Write;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema and loopback mock"]
    async fn postgres_reinvite_returns_stored_id() -> anyhow::Result<()> {
        const CHILD: &str = "STUDIO_TEST_REINVITE_CHILD";
        const TEST: &str = "auth::identity_admin::tests::postgres_reinvite_returns_stored_id";

        if std::env::var_os(CHILD).is_none() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let origin = format!("http://{}", listener.local_addr()?);
            let app = Router::new().route(
                "/v2/users/existing-invitee",
                get(|| async {
                    Json(json!({"user":{"details":{"resourceOwner":"reinvite-org"}}}))
                }),
            );
            let mut credential = tempfile::NamedTempFile::new()?;
            writeln!(credential, "disposable-reinvite-fixture-token")?;
            let executable = std::env::current_exe()?;
            let server = tokio::spawn(async move { axum::serve(listener, app).await });

            // Keep the loopback provider live without mutating this process's environment.
            let result = tokio::process::Command::new(executable)
                .args(["--exact", TEST, "--ignored", "--nocapture"])
                .env(CHILD, "1")
                .env("STUDIO_OIDC_ISSUER", &origin)
                .env("STUDIO_ZITADEL_API_URL", &origin)
                .env("STUDIO_OIDC_CLIENT_ID", "reinvite-fixture")
                .env("STUDIO_ZITADEL_ORG_ID", "reinvite-org")
                .env("STUDIO_IDENTITY_MODE", "local")
                .env("STUDIO_ZITADEL_SERVICE_TOKEN_FILE", credential.path())
                .env_remove("STUDIO_ZITADEL_SERVICE_KEY_FILE")
                .status()
                .await;
            server.abort();
            let _ = server.await;
            anyhow::ensure!(
                result?.success(),
                "reinvitation handler regression failed in the isolated child process"
            );
            return Ok(());
        }

        let issuer = super::super::identity::IdentityConfig::from_env()?
            .expect("child process has a fixture identity configuration")
            .issuer;
        studio_db::test_util::isolated("reinvite_stored_id", |pool| async move {
            let state = super::super::identity_tests::state(pool.clone()).await?;
            let owner = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Reinvite owner')")
                .bind(owner)
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(owner).await?;
            let user = CurrentUser {
                user_id: owner,
                session_id: Uuid::new_v4(),
            };
            let invitation = || {
                Json(InviteSubject {
                    subject: Some("existing-invitee".into()),
                    name: "Existing invitee".into(),
                    email: None,
                })
            };

            let Json(first) =
                invite_subject(State(state.clone()), user, Path(org), invitation()).await?;
            let Json(second) =
                invite_subject(State(state.clone()), user, Path(org), invitation()).await?;
            let first_id: Uuid = serde_json::from_value(first["invitationId"].clone())?;
            let second_id: Uuid = serde_json::from_value(second["invitationId"].clone())?;

            let revoked = revoke_invitation(State(state), user, Path((org, second_id))).await;
            assert!(
                revoked.is_ok(),
                "second response invitation ID {second_id} cannot be revoked: {revoked:?}"
            );
            let Json(revoked) = revoked?;
            assert_eq!(revoked["ok"], json!(true));

            let rows: Vec<(Uuid, bool)> = sqlx::query_as(
                "SELECT id,revoked_at IS NOT NULL FROM identity_invitations WHERE org_id=$1 AND issuer=$2 AND subject=$3",
            )
            .bind(org)
            .bind(&issuer)
            .bind("existing-invitee")
            .fetch_all(&pool)
            .await?;
            assert_eq!(rows.len(), 1, "reinviting must retain exactly one invitation");
            let (stored_id, revoked) = rows[0];
            assert!(revoked, "revocation must update the stored invitation");
            assert_eq!(second_id, stored_id, "reinvite must return the stored ID");
            assert_eq!(first_id, stored_id, "the first response ID must remain valid");
            Ok(())
        })
        .await
    }
}
