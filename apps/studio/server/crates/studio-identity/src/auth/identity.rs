//! Headless identity-provider transport and provider-independent session authority.
use super::*;
#[path = "identity_join.rs"]
mod join;
#[path = "identity_signin.rs"]
mod signin;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use reqwest::Method as HttpMethod;
use std::{env, path::PathBuf, sync::LazyLock, time::Duration};

// Requests carry the current installation's credentials; the shared transport
// only retains connections and TLS configuration.
static HTTP: LazyLock<Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
});

/// What a person signing in is told when Zitadel could not complete it for now.
const SIGN_IN_TRY_AGAIN: &str = "Sign-in did not finish. Try again in a few minutes.";
/// The identity service refused a request, or Studio refused one it cannot answer safely.
const IDENTITY_REQUEST_REJECTED: &str =
    "Identity request was rejected. Check the supplied information.";
/// The profile of an identity Studio creates for a person. The identity service needs a
/// family name, and without a display name it joins given and family name; the display
/// name is set to the name as typed, so "Member" never shows after it.
pub(super) fn member_profile(name: &str) -> Value {
    json!({"givenName": name, "familyName": "Member", "displayName": name})
}
/// The name of a person Studio creates an identity for: the name given, without surrounding
/// spaces, or else the part of their email address before the `@`. Sign-up and invitations
/// both name a person by it.
pub fn member_name<'a>(name: Option<&'a str>, email: &'a str) -> &'a str {
    name.map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| email.split('@').next().unwrap_or(email))
}
/// The methods that let a person sign in on their own: the identity service's own rule for
/// whether a user may still be invited (`UserV2InviteWriteModel.CreationAllowed` counts only
/// password, passkey and provider link). Second factors (TOTP, U2F, one-time SMS or email
/// codes, recovery codes) are listed beside them but cannot start a sign-in.
const PRIMARY_SIGN_IN_METHODS: [&str; 3] = [
    "AUTHENTICATION_METHOD_TYPE_PASSWORD",
    "AUTHENTICATION_METHOD_TYPE_PASSKEY",
    "AUTHENTICATION_METHOD_TYPE_IDP",
];

#[derive(Clone)]
pub struct IdentityConfig {
    pub api_url: String,
    pub issuer: String,
    pub service_token_file: PathBuf,
    pub service_key_file: Option<PathBuf>,
    pub client_id: String,
    pub client_secret_file: Option<PathBuf>,
    pub org_id: String,
    pub project_id: String,
    pub hosted: bool,
    pub bootstrap_subject: Option<String>,
    pub setup_token_file: Option<PathBuf>,
}
impl IdentityConfig {
    pub fn from_env() -> AppResult<Option<Self>> {
        let Some(issuer) = env::var("STUDIO_OIDC_ISSUER").ok() else {
            return Ok(None);
        };
        fn required(name: &str) -> AppResult<String> {
            env::var(name)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| AppError::Unavailable(format!("{name} is not configured.")))
        }
        let api_url = required("STUDIO_ZITADEL_API_URL")?;
        validate_origin(&issuer, false)?;
        validate_origin(&api_url, true)?;
        let mode = env::var("STUDIO_IDENTITY_MODE").unwrap_or_else(|_| "local".into());
        if !["local", "hosted"].contains(&mode.as_str()) {
            return Err(AppError::Invalid("Unsupported identity mode.".into()));
        }
        Ok(Some(Self {
            api_url: api_url.trim_end_matches('/').into(),
            issuer: issuer.trim_end_matches('/').into(),
            service_token_file: env::var_os("STUDIO_ZITADEL_SERVICE_TOKEN_FILE")
                .map(PathBuf::from)
                .unwrap_or_default(),
            service_key_file: env::var_os("STUDIO_ZITADEL_SERVICE_KEY_FILE").map(Into::into),
            client_id: required("STUDIO_OIDC_CLIENT_ID")?,
            client_secret_file: env::var_os("STUDIO_OIDC_CLIENT_SECRET_FILE").map(Into::into),
            org_id: required("STUDIO_ZITADEL_ORG_ID")?,
            project_id: env::var("STUDIO_ZITADEL_PROJECT_ID").unwrap_or_default(),
            hosted: mode == "hosted",
            bootstrap_subject: env::var("STUDIO_IDENTITY_BOOTSTRAP_SUBJECT").ok(),
            setup_token_file: env::var_os("STUDIO_IDENTITY_SETUP_TOKEN_FILE").map(Into::into),
        }))
    }

    fn permits_owner_setup(&self) -> bool {
        !self.hosted || (self.bootstrap_subject.is_none() && self.setup_token_file.is_some())
    }
}

pub const PRIVATE_PASSWORD_INVITATIONS_DISABLED: &str = concat!(
    "Local password sign-in is disabled in this installation's identity provider, so ",
    studio_core::product_name!(),
    " cannot create a new account. Invite the email address of an existing account, or enable local authentication."
);

pub const HOSTED_PASSWORD_INVITATIONS_DISABLED: &str = concat!(
    "Local password sign-in is disabled on this hosted instance, so ",
    studio_core::product_name!(),
    " cannot create a new account here. Invite teammates from tryhamster.dev, or invite the email address of an existing account."
);

pub fn password_invitations_disabled_message(hosted: bool) -> &'static str {
    if hosted {
        HOSTED_PASSWORD_INVITATIONS_DISABLED
    } else {
        PRIVATE_PASSWORD_INVITATIONS_DISABLED
    }
}

fn local_authentication_allowed(policy: &Value) -> bool {
    policy["allowLocalAuthentication"]
        .as_bool()
        .or_else(|| policy["allowUsernamePassword"].as_bool())
        .unwrap_or(false)
}
/// What `retire_former_owners` removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetiredOwners {
    /// Installation authority rows (`identity_administrators`).
    pub installation_authority: i64,
    /// Grants with source `bootstrap`.
    pub bootstrap_grants: i64,
}
/// Centrally provisioned hosted instances retain only their bootstrap owner's
/// installation authority. Operator-commissioned recovery administrators remain
/// authoritative while setup is configured and no bootstrap owner is configured.
/// Where the account site sets roles (`role_sync`), the same people also lose every
/// grant with source `bootstrap`, in every organization of the instance.
pub async fn retire_former_owners(
    pool: &sqlx::PgPool,
    config: &IdentityConfig,
    role_sync: bool,
) -> AppResult<RetiredOwners> {
    if !config.hosted {
        return Ok(RetiredOwners::default());
    }
    let retire = "WITH former AS (SELECT id,user_id FROM external_identities \
            WHERE issuer=$1 AND subject IS DISTINCT FROM $2 AND NOT ($3 AND recovery)), \
        bootstrap AS (DELETE FROM authz_grants g USING former f \
            WHERE $4 AND g.subject_type='user' AND g.subject_id=f.user_id \
            AND g.source='bootstrap' RETURNING g.org_id), \
        changed AS (UPDATE organizations SET auth_revision=auth_revision+1 \
            WHERE id IN (SELECT org_id FROM bootstrap) RETURNING id,auth_revision), \
        invalidated AS (INSERT INTO authz_invalidation_outbox(org_id,revision) \
            SELECT id,auth_revision FROM changed), \
        authority AS (DELETE FROM identity_administrators a USING former f \
            WHERE a.identity_id=f.id RETURNING a.identity_id) \
        SELECT (SELECT count(*) FROM authority),(SELECT count(*) FROM bootstrap)";
    let (installation_authority, bootstrap_grants) = sqlx::query_as(retire)
        .bind(&config.issuer)
        .bind(config.bootstrap_subject.as_deref())
        .bind(config.permits_owner_setup())
        .bind(role_sync)
        .fetch_one(pool)
        .await?;
    Ok(RetiredOwners {
        installation_authority,
        bootstrap_grants,
    })
}
/// An installation administrator holds the configured issuer's administrator binding
/// and signed in to this session through that identity.
pub async fn installation_admin(
    pool: &sqlx::PgPool,
    user: &CurrentUser,
    issuer: &str,
) -> AppResult<bool> {
    installation_admin_on(
        &mut *pool.acquire().await?,
        user.user_id,
        Administrator::Browser(user.session_id),
        issuer,
        AdministratorCheck::Read,
    )
    .await
}
/// Whether `actor`, an active user, holds the installation's identity administrator binding,
/// without the browser session `installation_admin` checks: an agent connection acts as its
/// person with none.
pub async fn installation_administrator(pool: &sqlx::PgPool, actor: Uuid) -> AppResult<bool> {
    let Some(config) = IdentityConfig::from_env()? else {
        return Ok(false);
    };
    installation_admin_on(
        &mut *pool.acquire().await?,
        actor,
        Administrator::Agent,
        &config.issuer,
        AdministratorCheck::Read,
    )
    .await
}

pub enum Administrator {
    Browser(Uuid),
    Agent,
}

#[derive(Clone, Copy)]
pub enum AdministratorCheck {
    Read,
    Write,
}

pub async fn installation_admin_on(
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    administrator: Administrator,
    issuer: &str,
    check: AdministratorCheck,
) -> AppResult<bool> {
    const SQL: &str = "SELECT a.identity_id FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id JOIN users u ON u.id=e.user_id WHERE e.user_id=$1 AND e.issuer=$2 AND (CASE WHEN $3::uuid IS NULL THEN u.active ELSE EXISTS (SELECT 1 FROM browser_sessions b WHERE b.identity_id=e.id AND b.id=$3 AND b.user_id=u.id AND b.login_kind IN ('oidc','recovery')) END) LIMIT 1";
    let sql = match check {
        AdministratorCheck::Read => std::borrow::Cow::Borrowed(SQL),
        AdministratorCheck::Write => format!("{SQL} FOR SHARE OF a,e,u").into(),
    };
    let session = match administrator {
        Administrator::Browser(session) if !session.is_nil() => Some(session),
        Administrator::Browser(_) | Administrator::Agent => None,
    };
    let identity: Option<Uuid> = sqlx::query_scalar(&sql)
        .bind(actor)
        .bind(issuer)
        .bind(session)
        .fetch_optional(conn)
        .await?;
    Ok(identity.is_some())
}
/// Refuse a session that did not sign in within the last five minutes, as
/// changing identity security or the installation's GitHub App requires.
pub async fn require_recent_authentication(
    pool: &sqlx::PgPool,
    user: &CurrentUser,
) -> AppResult<()> {
    let recent: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM browser_sessions WHERE id=$1 AND user_id=$2 AND authentication_time>now()-interval '5 minutes')").bind(user.session_id).bind(user.user_id).fetch_one(pool).await?;
    if !recent {
        return Err(AppError::ReauthenticationRequired);
    }
    Ok(())
}
pub(super) fn validate_origin(value: &str, private: bool) -> AppResult<()> {
    let u =
        url::Url::parse(value).map_err(|_| AppError::Invalid("Invalid identity origin.".into()))?;
    let loopback = u.host_str().is_some_and(|s| {
        s == "localhost" || s.parse::<std::net::IpAddr>().is_ok_and(|v| v.is_loopback())
    });
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || !(u.scheme() == "https" || u.scheme() == "http" && (private || loopback))
    {
        return Err(AppError::Invalid(
            "Identity origin must be HTTPS or private HTTP.".into(),
        ));
    }
    Ok(())
}
#[derive(Clone)]
pub struct ZitadelClient {
    pub config: IdentityConfig,
    client: reqwest::Client,
}
#[derive(Clone, Copy)]
enum IdentityRequestKind {
    General,
    PasswordChange,
    PasswordLogin,
    PasswordSignup,
    ExternalCreation,
    EmailProvider,
    /// A password set with a reset link's code.
    PasswordReset,
    /// An emailed invitation's code being verified.
    InviteCode,
    /// The password write that follows a verified, and so spent, invitation code.
    InvitePassword,
}

/// The identity service's answer when no email provider is active. A caller without
/// permission also gets a 404, so only this detail id means "no mail".
const NO_ACTIVE_EMAIL_PROVIDER: &str = "QUERY-fwofw";
const ACTIVE_EMAIL_PROVIDER: &str = "EMAIL_PROVIDER_ACTIVE";

fn has_error_detail(bytes: &[u8], matches_id: impl FnMut(&str) -> bool) -> bool {
    let Ok(error) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    error["details"].as_array().is_some_and(|details| {
        details
            .iter()
            .filter_map(|detail| detail["id"].as_str())
            .any(matches_id)
    })
}

fn names_existing_account(bytes: &[u8]) -> bool {
    let error: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let message = error["message"].as_str().unwrap_or_default();
    message.to_lowercase().contains("already exists")
}

/// The identity service's ids for a reset code it will not take: wrong (`CODE-woT0xc`),
/// expired (`CODE-QvUQ4P`), or spent or never issued (`COMMAND-2M9fs`).
const DEAD_RESET_CODE: [&str; 3] = ["CODE-woT0xc", "CODE-QvUQ4P", "COMMAND-2M9fs"];

fn names_dead_reset_code(bytes: &[u8]) -> bool {
    has_error_detail(bytes, |id| DEAD_RESET_CODE.contains(&id))
}

/// The identity service's one id for an invitation code it will not take, whether wrong, used
/// or expired (`VerifyInviteCodeSetPassword`).
const DEAD_INVITE_CODE: &str = "COMMAND-Wgn4q";

fn signup_rejection(bytes: &[u8]) -> String {
    let reason = password_rejection(bytes);
    if reason.starts_with("The new password ") {
        return reason;
    }
    "Could not create this account. Check your email and the password requirements.".into()
}

/// What the identity service says while it cannot answer: transport failure, 429 or 5xx.
const SIGN_IN_UNAVAILABLE: &str = "Sign-in is unavailable. Try again in a few minutes.";

/// Only the identity service's "no active provider" answer means no mail. While it cannot
/// answer, the check is an outage, as the sign-in policy read reports one; any other refusal,
/// such as a caller without permission, is the request refused.
fn email_provider_failure(status: u16, bytes: &[u8]) -> AppError {
    if status == StatusCode::NOT_FOUND.as_u16()
        && has_error_detail(bytes, |id| id == NO_ACTIVE_EMAIL_PROVIDER)
    {
        return AppError::NotFound;
    }
    let (classification, error) = match status {
        429 | 500.. => (
            "unavailable",
            AppError::Unavailable(SIGN_IN_UNAVAILABLE.into()),
        ),
        _ => (
            "refused",
            AppError::Invalid(IDENTITY_REQUEST_REJECTED.into()),
        ),
    };
    tracing::warn!(
        status,
        classification,
        "Identity email provider check failed"
    );
    error
}

/// Once its code is spent, an invitation's link is dead whatever stopped the password write.
/// The warning tells a refusal (a misconfigured service account, a policy) from an outage;
/// `status` is absent when no answer came back.
fn invite_password_failure(status: Option<u16>) -> AppError {
    let classification = match status {
        Some(429 | 500..) | None => "unavailable",
        Some(_) => "refused",
    };
    tracing::warn!(
        status,
        classification,
        "Invitation password write failed after its code was spent"
    );
    AppError::InvitationLinkDead
}

/// What the identity service's refusal of a `kind` request means for its caller.
fn zitadel_rejection_code(bytes: &[u8]) -> Option<&'static str> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.contains("COMMAND-3nJ4t") || text.contains("has not set a password") {
        Some("no_password_set")
    } else if text.contains("COMMAND-eeR2e") || text.contains("User ID missing") {
        Some("user_not_found")
    } else if text.contains("EMAIL_NOT_VERIFIED") || text.contains("email is not verified") {
        Some("unverified_email")
    } else if text.contains("WebAuthN") || text.contains("passkey") {
        Some("passkey_failed")
    } else if text.contains("CredentialsCheckError") {
        Some("invalid_credentials")
    } else {
        None
    }
}

fn log_auth_event<T>(method: &'static str, result: &AppResult<T>) {
    match result {
        Ok(_) => {
            tracing::info!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.auth_login",
                channel = "browser",
                method,
                outcome = "ok",
                "auth step succeeded"
            );
        }
        Err(error) => {
            let (outcome, base_code) = studio_core::onboarding::classify_error(error);
            let error_code = match (method, error) {
                ("password", AppError::Invalid(msg)) if msg.contains("incorrect") => {
                    "invalid_credentials"
                }
                ("passkey_begin" | "passkey_finish", AppError::Invalid(_)) => "passkey_failed",
                _ => base_code,
            };
            if outcome == "error" {
                tracing::error!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.auth_login",
                    channel = "browser",
                    method,
                    outcome,
                    error_code,
                    "auth step failed"
                );
            } else {
                tracing::warn!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.auth_login",
                    channel = "browser",
                    method,
                    outcome,
                    error_code,
                    "auth step rejected"
                );
            }
        }
    }
}

/// A failed identity request, and whether the identity service gave no answer at all.
pub(super) struct Failed {
    pub(super) error: AppError,
    pub(super) unanswered: bool,
}

impl Failed {
    fn answered(error: AppError) -> Self {
        Self {
            error,
            unanswered: false,
        }
    }
    fn unanswered() -> Self {
        Self {
            error: AppError::Unavailable(
                "Sign-in is unavailable. Try again in a few minutes.".into(),
            ),
            unanswered: true,
        }
    }
}

fn identity_failure(kind: IdentityRequestKind, status: u16, bytes: &[u8]) -> AppError {
    use IdentityRequestKind as Kind;
    match (kind, status) {
        (Kind::InvitePassword, _) => invite_password_failure(Some(status)),
        (Kind::EmailProvider, _) => email_provider_failure(status, bytes),
        (Kind::PasswordReset, 400 | 409) if names_dead_reset_code(bytes) => AppError::ResetCodeDead,
        (Kind::InviteCode, 400 | 409) if has_error_detail(bytes, |id| id == DEAD_INVITE_CODE) => {
            AppError::InvitationLinkDead
        }
        (Kind::ExternalCreation, 400 | 409) if names_existing_account(bytes) => {
            AppError::Conflict("Sign in to your existing account to connect this provider.".into())
        }
        (Kind::PasswordLogin, 400 | 403 | 404 | 409 | 412) => {
            AppError::Invalid("The email or password is incorrect.".into())
        }
        (Kind::PasswordLogin, _) => AppError::Unavailable(SIGN_IN_TRY_AGAIN.into()),
        (_, 401) => AppError::Unauthorized,
        (_, 403) => AppError::Forbidden,
        (_, 404) => AppError::NotFound,
        (Kind::PasswordChange, 400 | 409) => AppError::Invalid(password_rejection(bytes)),
        (Kind::PasswordSignup, 400 | 409) => AppError::Invalid(signup_rejection(bytes)),
        (_, 400 | 409) => AppError::Invalid(IDENTITY_REQUEST_REJECTED.into()),
        _ => AppError::Unavailable(SIGN_IN_UNAVAILABLE.into()),
    }
}

const PASSWORD_TOO_SHORT: &str =
    "The new password is too short. Follow the password requirements below.";
const PASSWORD_NEEDS_LOWERCASE: &str = "The new password must contain a lowercase letter.";
const PASSWORD_NEEDS_UPPERCASE: &str = "The new password must contain an uppercase letter.";
const PASSWORD_NEEDS_NUMBER: &str = "The new password must contain a number.";
const PASSWORD_NEEDS_SYMBOL: &str = "The new password must contain a symbol.";

fn password_rejection(bytes: &[u8]) -> String {
    let error: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let details = error["details"].as_array();
    if details.is_some_and(|items| {
        items
            .iter()
            .any(|item| item["@type"] == "type.googleapis.com/zitadel.v1.CredentialsCheckError")
    }) {
        return "Your current password is incorrect.".into();
    }
    let message = error["message"].as_str().unwrap_or("");
    let safe = [
        ("Password is too short", PASSWORD_TOO_SHORT),
        ("Password must contain upper case", PASSWORD_NEEDS_UPPERCASE),
        ("Password must contain lower case", PASSWORD_NEEDS_LOWERCASE),
        ("Password must contain number", PASSWORD_NEEDS_NUMBER),
        ("Password must contain symbol", PASSWORD_NEEDS_SYMBOL),
    ];
    safe.iter().find(|(prefix, _)| message.starts_with(prefix))
        .map(|(_, display)| (*display).to_owned())
        .unwrap_or_else(|| "The password could not be changed. Check your current password and the password requirements below.".into())
}

fn password_complexity_rejection(bytes: &[u8]) -> Option<&'static str> {
    let error: Value = serde_json::from_slice(bytes).ok()?;
    let message = error["message"].as_str()?;
    let (_, id) = message.rsplit_once('(')?;
    match id.strip_suffix(')')? {
        "DOMAIN-HuJf6" | "COMMA-HuJf6" => Some(PASSWORD_TOO_SHORT),
        "DOMAIN-co3Xw" | "COMMA-co3Xw" => Some(PASSWORD_NEEDS_LOWERCASE),
        "DOMAIN-VoaRj" | "COMMA-VoaRj" => Some(PASSWORD_NEEDS_UPPERCASE),
        "DOMAIN-ZBv4H" | "COMMA-ZBv4H" => Some(PASSWORD_NEEDS_NUMBER),
        "DOMAIN-ZDLwA" | "COMMA-ZDLwA" => Some(PASSWORD_NEEDS_SYMBOL),
        _ => None,
    }
}

fn authenticator_code_rejection(bytes: &[u8]) -> bool {
    let Ok(error) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    error["message"]
        .as_str()
        .is_some_and(|message| message.ends_with("(EVENT-8isk2)"))
}

impl ZitadelClient {
    pub fn for_state(_state: &AppState) -> AppResult<Self> {
        Self::new(
            IdentityConfig::from_env()?.ok_or_else(|| {
                AppError::Unavailable("Identity service is not configured.".into())
            })?,
        )
    }
    pub fn new(config: IdentityConfig) -> AppResult<Self> {
        Ok(Self {
            config,
            client: HTTP
                .as_ref()
                .map_err(|_| {
                    AppError::Unavailable(
                        "Sign-in is unavailable. Try again in a few minutes.".into(),
                    )
                })?
                .clone(),
        })
    }

    async fn login_policy(&self) -> AppResult<Value> {
        self.request(
            HttpMethod::GET,
            &format!(
                "/v2/settings/login?ctx.orgId={}",
                segment(&self.config.org_id)?
            ),
            None,
        )
        .await
    }

    /// Whether the identity service lets an invited person set a local password.
    pub async fn local_passwords_allowed(&self) -> AppResult<bool> {
        let policy = self.login_policy().await?;
        Ok(local_authentication_allowed(&policy["settings"]))
    }

    /// How long the identity service's invite codes live, in seconds: a mailed invitation
    /// expires when its code does. A failed or unreadable answer is the request's failure.
    pub async fn invite_code_lifetime(&self) -> AppResult<i64> {
        let path = "/admin/v1/secretgenerators/SECRET_GENERATOR_TYPE_INVITE_CODE";
        let generator = self.request(HttpMethod::GET, path, None).await?;
        generator["secretGenerator"]["expiry"]
            .as_str()
            .and_then(|expiry| expiry.strip_suffix('s'))
            .and_then(|seconds| seconds.parse::<f64>().ok())
            .filter(|seconds| *seconds > 0.0)
            .map(|seconds| seconds as i64)
            .ok_or_else(|| AppError::Invalid(IDENTITY_REQUEST_REJECTED.into()))
    }

    /// Whether the identity service has an active email provider, so an invite code it sends
    /// reaches the invitee. Without one it still accepts the send and drops the mail, so this
    /// is asked first. Only its "no active provider" answer means no mail; any other failure
    /// is an error, so nothing is created on a guess.
    pub async fn email_delivery(&self) -> AppResult<bool> {
        let provider = match self
            .send_typed(
                HttpMethod::GET,
                "/admin/v1/email",
                None,
                true,
                IdentityRequestKind::EmailProvider,
            )
            .await
        {
            Ok(provider) => provider,
            Err(AppError::NotFound) => return Ok(false),
            Err(error) => return Err(error),
        };
        let config = &provider["config"];
        let configured = config["smtp"].is_object() || config["http"].is_object();
        if config["state"] == ACTIVE_EMAIL_PROVIDER && configured {
            return Ok(true);
        }
        Err(AppError::Invalid(IDENTITY_REQUEST_REJECTED.into()))
    }
    pub async fn service_token(&self) -> AppResult<String> {
        self.service_token_for(None).await
    }

    async fn service_token_for(&self, audience: Option<&str>) -> AppResult<String> {
        if let Some(path) = &self.config.service_key_file {
            use std::{collections::HashMap, sync::OnceLock};
            static TOKENS: OnceLock<tokio::sync::RwLock<HashMap<String, (String, i64)>>> =
                OnceLock::new();
            let key = tokio::fs::read_to_string(path)
                .await
                .map_err(|_| AppError::Unavailable("Sign-in is not set up correctly. Ask an administrator to check the identity service.".into()))?;
            let key: Value = serde_json::from_str(&key).map_err(|_| {
                AppError::Unavailable("Sign-in is not set up correctly. Ask an administrator to check the identity service.".into())
            })?;
            let user = value_string(&key, "/userId")?;
            let kid = value_string(&key, "/keyId")?;
            let cache_key = format!(
                "{}:{}:{}:{}",
                self.config.issuer,
                user,
                kid,
                audience.unwrap_or_default()
            );
            let now = chrono::Utc::now().timestamp();
            let cache = TOKENS.get_or_init(Default::default);
            if let Some((token, expires)) = cache.read().await.get(&cache_key)
                && *expires > now + 60
            {
                return Ok(token.clone());
            }
            let mut header = jsonwebtoken::Header::new(Algorithm::RS256);
            header.kid = Some(kid.into());
            let assertion = jsonwebtoken::encode(
                &header,
                &json!({"iss":user,"sub":user,"aud":self.config.issuer,"iat":now,"exp":now+60}),
                &jsonwebtoken::EncodingKey::from_rsa_pem(value_string(&key, "/key")?.as_bytes())
                    .map_err(|_| {
                        AppError::Unavailable(
                            "Sign-in is unavailable. Try again in a few minutes.".into(),
                        )
                    })?,
            )
            .map_err(|_| AppError::Unavailable("Sign-in is not set up correctly. Ask an administrator to check the identity service.".into()))?;
            let issuer =
                url::Url::parse(&self.config.issuer).map_err(|_| AppError::Unauthorized)?;
            let scope = match audience {
                Some(audience) => format!(
                    "openid urn:zitadel:iam:org:project:id:zitadel:aud urn:zitadel:iam:org:project:id:{audience}:aud"
                ),
                None => "openid urn:zitadel:iam:org:project:id:zitadel:aud".into(),
            };
            // Only the agent exchange asks for another audience (`agent_token`).
            let token_for = if audience.is_some() {
                TokenFor::Agent
            } else {
                TokenFor::Studio
            };
            let r = self
                .client
                .post(format!("{}/oauth/v2/token", self.config.api_url))
                .header(
                    "Host",
                    issuer[url::Position::BeforeHost..url::Position::AfterPort].to_owned(),
                )
                .form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    ("assertion", assertion.as_str()),
                    ("scope", scope.as_str()),
                ])
                .send()
                .await
                .map_err(|error| {
                    token_transport_failure(
                        error,
                        AppError::Unauthorized,
                        token_for,
                        "Identity token service unavailable.",
                    )
                })?;
            if !r.status().is_success() {
                return Err(token_failure(
                    system_identity::Error::from_status(r.status()),
                    AppError::Unauthorized,
                    token_for,
                    "Identity token service unavailable.",
                ));
            }
            let response: Value = r.json().await.map_err(|error| {
                token_transport_failure(
                    error,
                    AppError::Unauthorized,
                    token_for,
                    "Identity token service unavailable.",
                )
            })?;
            let token = value_string(&response, "/access_token")
                .map_err(|_| {
                    token_failure(
                        system_identity::Error::Failed,
                        AppError::Unauthorized,
                        token_for,
                        "Identity token service unavailable.",
                    )
                })?
                .to_owned();
            let expires = now + response["expires_in"].as_i64().unwrap_or(300);
            cache
                .write()
                .await
                .insert(cache_key, (token.clone(), expires));
            return Ok(token);
        }
        if audience.is_some() {
            return Err(AppError::Unavailable(
                "Agent exchange requires the installation service key.".into(),
            ));
        }
        let t = tokio::fs::read_to_string(&self.config.service_token_file)
            .await
            .map_err(|_| AppError::Unavailable("Sign-in is not set up correctly. Ask an administrator to check the identity service.".into()))?;
        let t = t.trim();
        if t.len() < 20 || t.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(AppError::Unavailable(
                "Sign-in is unavailable. Try again in a few minutes.".into(),
            ));
        }
        Ok(t.into())
    }
    pub async fn request(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<Value>,
    ) -> AppResult<Value> {
        self.send(method, path, body, true).await
    }
    pub async fn change_password(
        &self,
        subject: &str,
        current: Option<&str>,
        new: &str,
    ) -> AppResult<Value> {
        if self.password_configured(subject).await? && current.is_none_or(str::is_empty) {
            return Err(AppError::Invalid("Enter your current password.".into()));
        }
        let mut body = json!({"newPassword":{"password":new,"changeRequired":false}});
        if let Some(current) = current {
            body["currentPassword"] = json!(current);
        }
        self.send_typed(
            HttpMethod::POST,
            &format!("/v2/users/{}/password", segment(subject)?),
            Some(body),
            true,
            IdentityRequestKind::PasswordChange,
        )
        .await
    }
    /// Sets `subject`'s password with a reset link's code; a dead code is
    /// [`AppError::ResetCodeDead`].
    async fn reset_password(&self, subject: &str, code: &str, password: &str) -> AppResult<Value> {
        let new = json!({"password": password, "changeRequired": false});
        self.send_typed(
            HttpMethod::POST,
            &format!("/v2/users/{subject}/password"),
            Some(json!({"newPassword": new, "verificationCode": code})),
            true,
            IdentityRequestKind::PasswordReset,
        )
        .await
    }
    pub async fn password_configured(&self, subject: &str) -> AppResult<bool> {
        self.authentication_method_configured(
            subject,
            "AUTHENTICATION_METHOD_TYPE_PASSWORD",
            "Password settings are unavailable.",
        )
        .await
    }
    pub async fn totp_configured(&self, subject: &str) -> AppResult<bool> {
        self.authentication_method_configured(
            subject,
            "AUTHENTICATION_METHOD_TYPE_TOTP",
            "Authenticator settings are unavailable.",
        )
        .await
    }
    async fn authentication_method_configured(
        &self,
        subject: &str,
        method: &str,
        unavailable: &str,
    ) -> AppResult<bool> {
        let methods = self.authentication_methods(subject, unavailable).await?;
        Ok(methods.iter().any(|m| m.as_str() == Some(method)))
    }
    /// Whether `subject` can sign in on their own yet: a password, passkey or provider link.
    /// An identity without one, even with second factors, is an invitation not yet accepted.
    pub async fn has_primary_sign_in_method(&self, subject: &str) -> AppResult<bool> {
        let unavailable = "Sign-in is unavailable. Try again in a few minutes.";
        let methods = self.authentication_methods(subject, unavailable).await?;
        Ok(methods.iter().any(|method| {
            method
                .as_str()
                .is_some_and(|method| PRIMARY_SIGN_IN_METHODS.contains(&method))
        }))
    }
    async fn authentication_methods(
        &self,
        subject: &str,
        unavailable: &str,
    ) -> AppResult<Vec<Value>> {
        let mut methods = self
            .request(
                HttpMethod::GET,
                &format!("/v2/users/{}/authentication_methods", segment(subject)?),
                None,
            )
            .await?;
        match methods.get_mut("authMethodTypes").map(Value::take) {
            None => Ok(Vec::new()),
            Some(Value::Array(methods)) => Ok(methods),
            _ => Err(AppError::Unavailable(unavailable.into())),
        }
    }
    /// The subject's registered passkeys as `{id, name}`; the provider lists ready ones only.
    pub async fn passkeys(&self, subject: &str) -> AppResult<Vec<Value>> {
        let unavailable = || AppError::Unavailable("Passkeys are unavailable.".into());
        let value = self
            .request(
                HttpMethod::POST,
                &format!("/v2/users/{}/passkeys/_search", segment(subject)?),
                Some(json!({})),
            )
            .await?;
        match value.get("result") {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    let id = item["id"].as_str().ok_or_else(unavailable)?;
                    Ok(json!({"id":id,"name":item["name"].as_str().unwrap_or_default()}))
                })
                .collect(),
            _ => Err(unavailable()),
        }
    }
    // The session API only treats loginName as a username, so resolve email first.
    pub async fn authenticate_password(&self, login: &str, password: &str) -> AppResult<Value> {
        let subject = self
            .resolve_login(login)
            .await?
            .ok_or_else(|| AppError::Invalid("The email or password is incorrect.".into()))?;
        self.send_typed(
            HttpMethod::POST,
            "/v2/sessions",
            Some(json!({"checks":{"user":{"userId":subject},"password":{"password":password}},"lifetime":super::identity_sessions::LIFETIME})),
            true,
            IdentityRequestKind::PasswordLogin,
        ).await
    }
    async fn resolve_login(&self, login: &str) -> AppResult<Option<String>> {
        let users = self
            .request(
                HttpMethod::POST,
                "/v2/users",
                Some(json!({
                    "queries": [
                        {"orQuery": {"queries": [
                            {"userNameQuery": {"userName": login, "method": "TEXT_QUERY_METHOD_EQUALS_IGNORE_CASE"}},
                            {"emailQuery": {"emailAddress": login, "method": "TEXT_QUERY_METHOD_EQUALS_IGNORE_CASE"}}
                        ]}},
                        {"organizationIdQuery": {"organizationId": self.config.org_id}}
                    ],
                    "query": {"limit": 2}
                })),
            )
            .await?;
        let rows = users["result"].as_array().cloned().unwrap_or_default();
        if rows.len() != 1 {
            return Ok(None);
        }
        rows[0]["userId"]
            .as_str()
            .or(rows[0]["id"].as_str())
            .map(segment)
            .transpose()
    }
    /// The identity in this organization whose email is `email`, matched on the email field
    /// alone: a username equal to the address is someone else's login, not this mailbox. More
    /// than one holder is refused rather than guessed between.
    pub(super) async fn find_by_email(&self, email: &str) -> AppResult<Option<String>> {
        let by_email = json!({
            "emailAddress": email,
            "method": "TEXT_QUERY_METHOD_EQUALS_IGNORE_CASE",
        });
        let search = json!({
            "queries": [
                {"emailQuery": by_email},
                {"organizationIdQuery": {"organizationId": self.config.org_id}}
            ],
            "query": {"limit": 2}
        });
        let users = self
            .request(HttpMethod::POST, "/v2/users", Some(search))
            .await?;
        let rows = users["result"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let row = match rows {
            [] => return Ok(None),
            [row] => row,
            _ => return Err(AppError::Invalid(IDENTITY_REQUEST_REJECTED.into())),
        };
        let stored = row.pointer("/human/email/email").and_then(Value::as_str);
        if !stored.is_some_and(|stored| stored.eq_ignore_ascii_case(email)) {
            return Err(AppError::Invalid(IDENTITY_REQUEST_REJECTED.into()));
        }
        row["userId"]
            .as_str()
            .or(row["id"].as_str())
            .map(segment)
            .transpose()
    }
    async fn request_password_reset(&self, login: &str, public_origin: &str) -> AppResult<()> {
        if let Some(id) = self.resolve_login(login).await? {
            self.request(
                HttpMethod::POST,
                &format!("/v2/users/{id}/password_reset"),
                Some(json!({"sendLink": {"urlTemplate": format!("{public_origin}/#reset={{{{.UserID}}}}:{{{{.Code}}}}")}})),
            )
            .await?;
        }
        Ok(())
    }
    /// Have the identity service email `subject` its invite code, linked on this instance's own
    /// address in the shape `/auth/recovery/finish` accepts. The code never reaches Studio.
    pub async fn email_invite_code(&self, subject: &str, public_origin: &str) -> AppResult<()> {
        let link = format!("{public_origin}/#invite={{{{.UserID}}}}:{{{{.Code}}}}");
        let send = json!({"urlTemplate": link, "applicationName": instance_name()});
        self.request(
            HttpMethod::POST,
            &format!("/v2/users/{}/invite_code", segment(subject)?),
            Some(json!({ "sendCode": send })),
        )
        .await?;
        Ok(())
    }
    /// Have the identity service email `subject`, at the address it holds, a link to this
    /// instance's join page that carries `token`: `/#join=<user>:<token>`. The identity service
    /// sends it as a passkey registration link whose text reads as the invitation (see
    /// `invitation_mail`); its own registration code is not part of the link and Studio never
    /// uses it. The address's verified status is not touched. Only the mailbox receives the
    /// token.
    pub async fn email_join_link(
        &self,
        subject: &str,
        public_origin: &str,
        token: &str,
    ) -> AppResult<()> {
        super::invitation_mail::ensure_text(self, &instance_name()).await?;
        let link = format!("{public_origin}/#join={{{{.UserID}}}}:{token}");
        self.request(
            HttpMethod::POST,
            &format!("/v2/users/{}/passkeys/registration_link", segment(subject)?),
            Some(json!({"sendLink": {"urlTemplate": link}})),
        )
        .await?;
        Ok(())
    }
    pub async fn password_policy(&self) -> AppResult<Value> {
        let value = self
            .send_typed(
                HttpMethod::GET,
                "/management/v1/policies/password/complexity",
                None,
                true,
                IdentityRequestKind::General,
            )
            .await?;
        let policy = &value["policy"];
        let min_length = policy["minLength"]
            .as_u64()
            .or_else(|| policy["minLength"].as_str()?.parse().ok())
            .ok_or_else(|| {
                AppError::Unavailable("Password requirements are unavailable.".into())
            })?;
        let mut result = json!({"minLength":min_length});
        for field in ["hasUppercase", "hasLowercase", "hasNumber", "hasSymbol"] {
            // Protobuf JSON omits boolean fields when they are false.
            result[field] = json!(match policy.get(field) {
                None => false,
                Some(Value::Bool(required)) => *required,
                _ =>
                    return Err(AppError::Unavailable(
                        "Password requirements are unavailable.".into()
                    )),
            });
        }
        Ok(result)
    }
    /// Create a verified password account in this installation's identity organization and
    /// return its subject. Local fixtures seed their members with it; sign-up keeps its own
    /// first-owner and policy checks.
    pub async fn create_local_account(
        &self,
        email: &str,
        name: &str,
        password: &str,
    ) -> AppResult<String> {
        let created = self
            .create_password_account(json!({
                "username": email,
                "organization": {"orgId": self.config.org_id},
                "profile": member_profile(name),
                "email": {"email": email, "isVerified": true},
                "password": {"password": password, "changeRequired": false},
            }))
            .await?;
        value_string(&created, "/userId").map(str::to_owned)
    }
    async fn create_password_account(&self, body: Value) -> AppResult<Value> {
        self.send_typed(
            HttpMethod::POST,
            "/v2/users/human",
            Some(body),
            true,
            IdentityRequestKind::PasswordSignup,
        )
        .await
    }
    async fn create_external_account(&self, path: &str, body: Value) -> AppResult<Value> {
        self.send_typed(
            HttpMethod::POST,
            path,
            Some(body),
            true,
            IdentityRequestKind::ExternalCreation,
        )
        .await
    }
    async fn send(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<Value>,
        authorized: bool,
    ) -> AppResult<Value> {
        self.send_typed(method, path, body, authorized, IdentityRequestKind::General)
            .await
    }
    async fn send_typed(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<Value>,
        authorized: bool,
        kind: IdentityRequestKind,
    ) -> AppResult<Value> {
        self.send_classified(method, path, body, authorized, kind)
            .await
            .map_err(|failed| failed.error)
    }
    /// As [`Self::send_typed`], saying whether the identity service gave no answer: no
    /// connection, a reply cut off, or a 502-504. Any other failure is an answer.
    async fn send_classified(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<Value>,
        authorized: bool,
        kind: IdentityRequestKind,
    ) -> Result<Value, Failed> {
        if !path.starts_with('/') || path.starts_with("//") || path.contains("..") {
            return Err(Failed::answered(AppError::Invalid(
                "Studio cannot read this sign-in request. Start sign-in again.".into(),
            )));
        }
        let issuer = url::Url::parse(&self.config.issuer)
            .map_err(|_| Failed::answered(AppError::Unauthorized))?;
        let mut req = self
            .client
            .request(method, format!("{}{}", self.config.api_url, path))
            .header(
                "Host",
                issuer[url::Position::BeforeHost..url::Position::AfterPort].to_owned(),
            );
        if authorized {
            req = req
                .bearer_auth(self.service_token().await.map_err(Failed::answered)?)
                .header("x-zitadel-orgid", &self.config.org_id);
        }
        if let Some(ctx) = studio_core::onboarding::current() {
            req = req
                .header("x-request-id", &ctx.request_id)
                .header("traceparent", &ctx.traceparent);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let mut r = req.send().await.map_err(|_| Failed::unanswered())?;
        let status = r.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(|_| Failed::unanswered())? {
            if bytes.len() + chunk.len() > 524288 {
                return Err(Failed::unanswered());
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            use IdentityRequestKind as Kind;
            if let Some(code) = zitadel_rejection_code(&bytes) {
                tracing::warn!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.auth_login",
                    channel = "browser",
                    stage = "identity_provider",
                    status = status.as_u16(),
                    outcome = "rejected",
                    error_code = code,
                    "identity provider rejected auth request"
                );
            }
            if status == StatusCode::BAD_REQUEST && authenticator_code_rejection(&bytes) {
                return Err(Failed::answered(AppError::AuthenticatorCode));
            }
            if matches!(status.as_u16(), 400 | 409)
                && !matches!(kind, Kind::PasswordLogin | Kind::InvitePassword)
                && let Some(message) = password_complexity_rejection(&bytes)
            {
                return Err(Failed::answered(AppError::PasswordPolicy(message.into())));
            }
            return Err(Failed {
                error: identity_failure(kind, status.as_u16(), &bytes),
                unanswered: matches!(status.as_u16(), 502..=504),
            });
        }
        if bytes.is_empty() {
            Ok(json!({}))
        } else {
            // A reply Studio cannot read says nothing: it counts as no answer.
            serde_json::from_slice(&bytes).map_err(|_| Failed::unanswered())
        }
    }
    pub async fn verify_jwt(&self, token: &str, audience: &str) -> AppResult<Value> {
        let header = decode_header(token).map_err(|_| AppError::Unauthorized)?;
        if !matches!(
            header.alg,
            Algorithm::RS256
                | Algorithm::RS384
                | Algorithm::RS512
                | Algorithm::ES256
                | Algorithm::ES384
                | Algorithm::EdDSA
        ) {
            return Err(AppError::Unauthorized);
        }
        let jwks = self.verification_keys().await?;
        let key = verification_key(
            &jwks,
            header.kid.as_deref().ok_or(AppError::Unauthorized)?,
            header.alg,
        )?;
        let mut validation = Validation::new(header.alg);
        validation.set_audience(&[audience]);
        validation.set_issuer(&[&self.config.issuer]);
        validation.validate_nbf = true;
        validation.leeway = 30;
        let claims = decode::<Value>(token, &key, &validation)
            .map_err(|_| AppError::Unauthorized)?
            .claims;
        if claims["sub"].as_str().is_none_or(str::is_empty) {
            return Err(AppError::Unauthorized);
        }
        Ok(claims)
    }
    async fn verification_keys(&self) -> AppResult<JwkSet> {
        let discovery = self
            .send(
                HttpMethod::GET,
                "/.well-known/openid-configuration",
                None,
                false,
            )
            .await?;
        if discovery["issuer"].as_str() != Some(self.config.issuer.as_str()) {
            return Err(AppError::Unauthorized);
        }
        let jwks_url = discovery["jwks_uri"]
            .as_str()
            .ok_or(AppError::Unauthorized)?;
        let path = jwks_url
            .strip_prefix(&self.config.issuer)
            .filter(|v| v.starts_with('/'))
            .ok_or(AppError::Unauthorized)?;
        let jwks: JwkSet =
            serde_json::from_value(self.send(HttpMethod::GET, path, None, false).await?)
                .map_err(|_| AppError::Unauthorized)?;
        Ok(jwks)
    }

    /// Obtain a short-lived token for a registered agent without exporting its credentials.
    pub async fn agent_token(
        &self,
        principal: &system_identity::Principal,
        audience: &str,
    ) -> AppResult<(String, u64)> {
        if principal.issuer() != self.config.issuer || audience.is_empty() {
            return Err(AppError::Forbidden);
        }
        let client = env::var("SYSTEM_TOKEN_EXCHANGE_CLIENT_ID").map_err(|_| {
            AppError::Unavailable("Token exchange client is not configured.".into())
        })?;
        let secret_path = env::var("SYSTEM_TOKEN_EXCHANGE_CLIENT_SECRET_FILE").map_err(|_| {
            AppError::Unavailable("Token exchange client is not configured.".into())
        })?;
        let secret = system_identity::read_private_secret(std::path::Path::new(&secret_path))
            .map_err(|_| {
                AppError::Unavailable("Token exchange credential is unavailable.".into())
            })?;
        let actor = self.service_token_for(Some(audience)).await?;
        self.exchange(&actor, &client, secret.trim(), principal, audience)
            .await
    }

    /// Exchanges `actor`'s token for one acting as `principal` toward `audience`.
    async fn exchange(
        &self,
        actor: &str,
        client: &str,
        secret: &str,
        principal: &system_identity::Principal,
        audience: &str,
    ) -> AppResult<(String, u64)> {
        let issuer = url::Url::parse(&self.config.issuer).map_err(|_| AppError::Unauthorized)?;
        let mut req = self
            .client
            .post(format!("{}/oauth/v2/token", self.config.api_url))
            .header(
                "Host",
                &issuer[url::Position::BeforeHost..url::Position::AfterPort],
            )
            .basic_auth(client, Some(secret));
        if let Some(ctx) = studio_core::onboarding::current() {
            req = req
                .header("x-request-id", &ctx.request_id)
                .header("traceparent", &ctx.traceparent);
        }
        let response = req
            .form(&[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("subject_token", principal.subject()),
                (
                    "subject_token_type",
                    "urn:zitadel:params:oauth:token-type:user_id",
                ),
                ("actor_token", actor),
                (
                    "actor_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
                (
                    "requested_token_type",
                    "urn:ietf:params:oauth:token-type:jwt",
                ),
                ("audience", audience),
                ("scope", "openid"),
            ])
            .send()
            .await
            .map_err(|error| {
                token_transport_failure(
                    error,
                    AppError::Forbidden,
                    TokenFor::Agent,
                    "Token exchange is unavailable.",
                )
            })?;
        if !response.status().is_success() {
            return Err(token_failure(
                system_identity::Error::from_status(response.status()),
                AppError::Forbidden,
                TokenFor::Agent,
                "Token exchange is unavailable.",
            ));
        }
        let unusable = || {
            token_failure(
                system_identity::Error::Failed,
                AppError::Forbidden,
                TokenFor::Agent,
                "Token exchange is unavailable.",
            )
        };
        let value: Value = response.json().await.map_err(|error| {
            token_transport_failure(
                error,
                AppError::Forbidden,
                TokenFor::Agent,
                "Token exchange is unavailable.",
            )
        })?;
        // A missing field is an unusable reply, waited out like an undecodable one. A token of
        // another type is the issuer's answer, final as in `system_identity` `exchange`.
        let (Some(token), Some(token_type), Some(issued_token_type)) = (
            value["access_token"].as_str(),
            value["token_type"].as_str(),
            value["issued_token_type"].as_str(),
        ) else {
            return Err(unusable());
        };
        if !token_type.eq_ignore_ascii_case("bearer")
            || issued_token_type != "urn:ietf:params:oauth:token-type:jwt"
        {
            return Err(AppError::Forbidden);
        }
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let verified = system_identity::verify(
            token,
            &self.verification_keys().await?,
            &system_identity::Trust {
                issuer: &self.config.issuer,
                audience,
                max_lifetime_seconds: 300,
            },
            now,
        )
        .map_err(|_| AppError::Unauthorized)?;
        if &verified.principal != principal {
            return Err(AppError::Forbidden);
        }
        Ok((token.to_owned(), verified.expires_at))
    }

    /// Redeem a sign-in's authorization code for its ID token. Zitadel refusing the code
    /// (a 4xx: replayed, expired or not this client's) is unauthorized; a Zitadel that did
    /// not answer or answered without a usable reply asks the person to try again. Either
    /// way the sign-in attempt is spent, so trying again starts a new sign-in.
    async fn code_token(&self, form: &[(String, String)]) -> AppResult<String> {
        let issuer = url::Url::parse(&self.config.issuer).map_err(|_| AppError::Unauthorized)?;
        let r = self
            .client
            .post(format!("{}/oauth/v2/token", self.config.api_url))
            .header(
                "Host",
                issuer[url::Position::BeforeHost..url::Position::AfterPort].to_owned(),
            )
            .form(form)
            .send()
            .await
            .map_err(|error| {
                token_transport_failure(
                    error,
                    AppError::Unauthorized,
                    TokenFor::Studio,
                    SIGN_IN_TRY_AGAIN,
                )
            })?;
        if !r.status().is_success() {
            return Err(token_failure(
                system_identity::Error::from_status(r.status()),
                AppError::Unauthorized,
                TokenFor::Studio,
                SIGN_IN_TRY_AGAIN,
            ));
        }
        let v: Value = r.json().await.map_err(|error| {
            token_transport_failure(
                error,
                AppError::Unauthorized,
                TokenFor::Studio,
                SIGN_IN_TRY_AGAIN,
            )
        })?;
        Ok(value_string(&v, "/id_token")
            .map_err(|_| {
                token_failure(
                    system_identity::Error::Failed,
                    AppError::Unauthorized,
                    TokenFor::Studio,
                    SIGN_IN_TRY_AGAIN,
                )
            })?
            .to_owned())
    }

    pub async fn get_session(&self, id: &str) -> AppResult<Value> {
        self.request(
            HttpMethod::GET,
            &format!("/v2/sessions/{}", segment(id)?),
            None,
        )
        .await
        .map_err(super::identity_sessions::provider_error)
    }
}
/// Whom a Zitadel token request serves, which decides how a failed TLS handshake reads.
#[derive(Clone, Copy)]
enum TokenFor {
    /// Studio's own calls, for signed-in users and people signing in: a failed handshake
    /// is unavailable (503), like Studio's other installation faults (an unreadable signing
    /// key), not a 401 that would make users look signed out.
    Studio,
    /// A sandbox agent's exchange: its owner waits out a 503 and fails a 4xx at once, so a
    /// failed handshake, which waiting will not cure, is the refusal.
    Agent,
}

/// Studio's answer for a Zitadel token request that did not succeed, read as the identity
/// client reads its service ([`system_identity::Error::from_status`] and
/// [`system_identity::Error::from_transport`]). A service that could not answer
/// (`Unavailable`) or answered without a usable reply (`Failed`) is unavailable, a 503 the
/// sandbox owner waits out, as its relays treat the identity service itself. Zitadel's
/// refusal (`Rejected`, a 4xx) is `refused`. A failed TLS handshake (`InvalidTrust`)
/// depends on whom the request serves ([`TokenFor`]).
fn token_failure(
    failure: system_identity::Error,
    refused: AppError,
    token_for: TokenFor,
    message: &str,
) -> AppError {
    match (failure, token_for) {
        (system_identity::Error::Unavailable | system_identity::Error::Failed, _)
        | (system_identity::Error::InvalidTrust, TokenFor::Studio) => {
            AppError::Unavailable(message.into())
        }
        _ => refused,
    }
}
/// [`token_failure`] for a request error, read with
/// [`system_identity::Error::from_transport`]. The answer drops the cause, so a failed TLS
/// handshake (an untrusted or mismatched certificate), which waiting will not cure, is
/// logged with it.
fn token_transport_failure(
    error: reqwest::Error,
    refused: AppError,
    token_for: TokenFor,
    message: &str,
) -> AppError {
    if system_identity::tls_handshake_failed(&error) {
        tracing::warn!(error = ?error, "TLS handshake with the identity service failed");
    }
    token_failure(
        system_identity::Error::from_transport(error),
        refused,
        token_for,
        message,
    )
}
fn verification_key(jwks: &JwkSet, kid: &str, algorithm: Algorithm) -> AppResult<DecodingKey> {
    system_identity::verification_key(jwks, kid, algorithm).map_err(|_| AppError::Unauthorized)
}

pub fn segment(s: &str) -> AppResult<String> {
    if s.is_empty()
        || s.len() > 256
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        Err(AppError::Invalid(
            "Studio cannot read this sign-in request. Start sign-in again.".into(),
        ))
    } else {
        Ok(s.into())
    }
}
fn value_string<'a>(v: &'a Value, pointer: &str) -> AppResult<&'a str> {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or(AppError::Unauthorized)
}
fn ensure_origin(s: &AppState, h: &HeaderMap) -> AppResult<()> {
    if h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(s.config.public_origin.as_str())
    {
        Err(AppError::Forbidden)
    } else {
        Ok(())
    }
}
fn preauth(s: &AppState, h: &HeaderMap, token: &str) -> AppResult<()> {
    ensure_origin(s, h)?;
    let expected = cookie(h, &cookie_name(s, "login")).map_err(|_| AppError::LoginExpired)?;
    if hash(&expected)
        .as_bytes()
        .ct_eq(hash(token).as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(AppError::LoginExpired);
    }
    Ok(())
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/config", get(configuration))
        .route("/auth/password", post(password_login))
        .route("/auth/password/policy", get(signup_password_policy))
        .route("/auth/signup", post(signup))
        .route("/auth/passkeys/begin", post(passkey_begin))
        .route("/auth/passkeys/finish", post(passkey_finish))
        .route("/auth/session/end", post(end_provider_session))
        .route("/auth/mfa/finish", post(mfa_finish))
        .route("/auth/mfa/enroll", post(mfa_enroll))
        .route("/auth/recovery/start", post(recovery_start))
        .route("/auth/recovery/finish", post(recovery_finish))
        .route("/auth/join", post(join::hold))
        .route("/auth/providers/{id}", post(provider_begin))
        .route("/auth/providers/callback", get(provider_callback))
}
async fn signup_password_policy(State(s): State<AppState>) -> AppResult<Json<Value>> {
    ZitadelClient::for_state(&s)?
        .password_policy()
        .await
        .map(Json)
}
/// The name this instance shows on its sign-in page and in the invitations it emails.
fn instance_name() -> String {
    studio_core::env::var("STUDIO_DISPLAY_NAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| studio_core::PRODUCT_NAME.into())
}
async fn configuration(State(s): State<AppState>, h: HeaderMap) -> AppResult<Response> {
    let config = IdentityConfig::from_env()?;
    let token = cookie(&h, &cookie_name(&s, "login")).unwrap_or(random()?);
    let first: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM users) AND NOT EXISTS(SELECT 1 FROM organizations)",
    )
    .fetch_one(&s.pool)
    .await?;
    let mut providers = sqlx::query("SELECT id,name FROM identity_providers ORDER BY name").fetch_all(&s.pool).await?.iter()
        .map(|r| json!({"id":r.get::<String,_>("id"),"name":r.get::<String,_>("name"),"kind":"identity"})).collect::<Vec<_>>();
    if let Ok(id) = env::var("STUDIO_ZITADEL_UPSTREAM_IDP_ID")
        && !providers.iter().any(|p| p["id"] == id)
    {
        providers.push(json!({"id":id,"name":"Hamster","kind":"identity"}));
    }
    if config.is_none() {
        providers.extend(
            super::federation::routes::providers(&s)
                .into_iter()
                .map(|p| json!({"id":p.id,"name":p.name,"kind":"federation"})),
        );
    }
    let local = super::local::options(&s).await?;
    let methods = if let Some(config) = &config {
        let z = ZitadelClient::new(config.clone())?;
        let policy = z.login_policy().await?;
        let recovery: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM external_identities e JOIN users u ON u.id=e.user_id WHERE e.issuer=$1 AND e.recovery AND u.active)")
            .bind(&config.issuer).fetch_one(&s.pool).await?;
        if !policy["settings"]["allowExternalIdp"]
            .as_bool()
            .unwrap_or(false)
        {
            providers.clear();
        }
        signin::methods(&policy["settings"], recovery)
    } else {
        json!({"password":false,"passkey":false})
    };
    let another_account = cookie(&h, &cookie_name(&s, super::ANOTHER_ACCOUNT_HINT)).is_ok();
    let instance_name = instance_name();
    let mut r = response(
        StatusCode::OK,
        json!({"instance":{"name":instance_name,"origin":s.config.public_origin},"methods":methods,"providers":providers,"configured":config.is_some(),"mode":s.config.federation.mode,"federationMode":s.config.federation.mode,"identityMode":config.as_ref().map(|c|if c.hosted{"hosted"}else{"local"}),"loginToken":token,"setupTokenRequired":first && config.as_ref().is_some_and(|c|c.setup_token_file.is_some()),"setupAvailable":first && config.as_ref().is_some_and(IdentityConfig::permits_owner_setup),"signupAvailable":config.as_ref().is_some_and(|c|!c.hosted),"issuer":config.as_ref().map(|c|&c.issuer),"local":local,"useAnotherAccount":another_account}),
    );
    set_cookie(&s, &mut r, "login", &token, 600)?;
    Ok(r)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LoginInput {
    login_name: String,
    password: String,
    login_token: String,
    auth_request: Option<String>,
    return_path: Option<String>,
}
async fn password_login(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<LoginInput>,
) -> AppResult<Response> {
    let result = password_login_inner(&s, &h, i).await;
    log_auth_event("password", &result);
    result
}
async fn password_login_inner(s: &AppState, h: &HeaderMap, i: LoginInput) -> AppResult<Response> {
    preauth(s, h, &i.login_token)?;
    if i.login_name.len() > 320 || i.password.len() > 1024 {
        return Err(AppError::Invalid(
            "The email or password is too long. Enter a shorter one.".into(),
        ));
    }
    let return_path = signin::return_path(i.return_path.as_deref())?;
    let z = ZitadelClient::for_state(s)?;
    let v = z
        .authenticate_password(&email_address(&i.login_name)?, &i.password)
        .await?;
    signin::response(
        complete_at(
            s,
            &z,
            value_string(&v, "/sessionId")?,
            value_string(&v, "/sessionToken")?,
            i.auth_request.as_deref(),
            &i.login_token,
            Destination::Given(return_path),
        )
        .await,
    )
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SignupInput {
    email: String,
    name: Option<String>,
    password: String,
    login_token: String,
    setup_token: Option<String>,
}
async fn signup(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<SignupInput>,
) -> AppResult<Response> {
    let result = async {
        preauth(&s, &h, &i.login_token)?;
        let z = ZitadelClient::for_state(&s)?;
        register(&s, &z, i).await
    }
    .await;
    log_auth_event("signup", &result);
    result
}
fn email_address(value: &str) -> AppResult<String> {
    let value = value.trim();
    if value.len() > 320
        || value.chars().any(char::is_whitespace)
        || !value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
    {
        return Err(AppError::Invalid("Enter a valid email address.".into()));
    }
    Ok(value.to_lowercase())
}
async fn register(s: &AppState, z: &ZitadelClient, i: SignupInput) -> AppResult<Response> {
    if !z.config.permits_owner_setup() {
        return Err(AppError::Forbidden);
    }
    let email = email_address(&i.email)?;
    let name = member_name(i.name.as_deref(), &email);
    if name.chars().count() > 200 {
        return Err(AppError::Invalid(
            "Enter a name of at most 200 characters.".into(),
        ));
    }
    if i.password.is_empty() || i.password.len() > 1024 {
        return Err(AppError::Invalid("Enter an email and password.".into()));
    }
    // Only the first owner receives installation authority. Later signups own
    // separate workspaces and cannot claim an existing installation or team.
    let mut tx = s.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(170329415)")
        .execute(&mut *tx)
        .await?;
    let first: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM users) AND NOT EXISTS(SELECT 1 FROM organizations)",
    )
    .fetch_one(&mut *tx)
    .await?;
    if z.config.hosted && !first {
        return Err(AppError::Forbidden);
    }
    if first && let Some(path) = &z.config.setup_token_file {
        let secret = tokio::fs::read_to_string(path)
            .await
            .map_err(|_| AppError::Unavailable("Setup credential unavailable.".into()))?;
        if secret.trim().is_empty() {
            return Err(AppError::Forbidden);
        }
        if hash(secret.trim())
            .as_bytes()
            .ct_eq(hash(i.setup_token.as_deref().unwrap_or("")).as_bytes())
            .unwrap_u8()
            != 1
        {
            return Err(AppError::ForbiddenBecause(
                "That setup code does not match the one in the setup-token file on the server."
                    .into(),
            ));
        }
    } else if first && !s.config.bind.ip().is_loopback() && !s.config.local_container {
        return Err(AppError::Forbidden);
    }
    let created=z.create_password_account(json!({"username":email,"organization":{"orgId":z.config.org_id},"profile":member_profile(name),"email":{"email":email,"isVerified":true},"password":{"password":i.password,"changeRequired":false}})).await?;
    let subject = value_string(&created, "/userId")?;
    let user = ensure_identity(
        &mut tx,
        &z.config.issuer,
        subject,
        name,
        Some(&email),
        z.config.hosted,
    )
    .await?;
    let org = if first {
        sqlx::query("INSERT INTO identity_administrators(identity_id) SELECT id FROM external_identities WHERE user_id=$1 AND issuer=$2 ON CONFLICT DO NOTHING").bind(user).bind(&z.config.issuer).execute(&mut *tx).await?;
        s.authz.bootstrap_org_in_tx(&mut tx, user).await?
    } else {
        s.authz.personal_org_in_tx(&mut tx, user).await?
    };
    sqlx::query("INSERT INTO browser_bootstraps(user_id,org_id) VALUES($1,$2)")
        .bind(user)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let checks = json!({"checks":{"user":{"userId":subject},"password":{"password":i.password}},"lifetime":super::identity_sessions::LIFETIME});
    let v = retry_session_projection(true, || {
        z.request(HttpMethod::POST, "/v2/sessions", Some(checks.clone()))
    })
    .await?;
    let session_id = value_string(&v, "/sessionId")?;
    let session_token = value_string(&v, "/sessionToken")?;
    let session = retry_session_projection(true, || z.get_session(session_id)).await?;
    complete_session_at(
        s,
        z,
        (session_id, &session),
        session_token,
        None,
        &i.login_token,
        Destination::Given(None),
    )
    .await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PasskeyBegin {
    user_id: Option<String>,
    login_name: Option<String>,
    login_token: String,
    auth_request: Option<String>,
    return_path: Option<String>,
}
fn seal_login_flow_token(
    s: &AppState,
    id_hash: &str,
    binding_hash: &str,
    token: &str,
) -> AppResult<String> {
    if token.is_empty() {
        return Ok(String::new());
    }
    studio_core::column_seal::seal(
        s.config.harness_service_secret.as_deref(),
        studio_core::column_seal::IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
        id_hash,
        binding_hash,
        token,
    )
}

#[cfg(test)]
pub(crate) fn open_login_flow_token(
    configured_secret: Option<&str>,
    id_hash: &str,
    binding_hash: &str,
    stored: &str,
) -> AppResult<String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    studio_core::column_seal::open(
        configured_secret,
        studio_core::column_seal::IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
        id_hash,
        binding_hash,
        stored,
    )
}

async fn passkey_begin(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<PasskeyBegin>,
) -> AppResult<Response> {
    let result = passkey_begin_inner(&s, &h, i).await;
    log_auth_event("passkey_begin", &result);
    result
}
async fn passkey_begin_inner(s: &AppState, h: &HeaderMap, i: PasskeyBegin) -> AppResult<Response> {
    preauth(s, h, &i.login_token)?;
    let return_path = signin::return_path(i.return_path.as_deref())?;
    let z = ZitadelClient::for_state(s)?;
    let checks = match (i.user_id.as_deref(), i.login_name.as_deref()) {
        (Some(id), None) => {
            segment(id)?;
            json!({"user": {"userId": id}})
        }
        (None, Some(email)) => {
            let subject = z
                .resolve_login(&email_address(email)?)
                .await?
                .ok_or(AppError::Unauthorized)?;
            json!({"user": {"userId": subject}})
        }
        (None, None) => json!({}),
        _ => return Err(AppError::Invalid("Choose one sign-in account.".into())),
    };
    let domain = url::Url::parse(&s.config.public_origin)
        .map_err(|_| AppError::Unauthorized)?
        .host_str()
        .ok_or(AppError::Unauthorized)?
        .to_owned();
    let v=z.request(HttpMethod::POST,"/v2/sessions",Some(json!({"checks":checks,"challenges":{"webAuthN":{"domain":domain,"userVerificationRequirement":"USER_VERIFICATION_REQUIREMENT_REQUIRED"}},"lifetime":"300s"}))).await?;
    let flow = random()?;
    let flow_hash = hash(&flow);
    let binding_hash = hash(&i.login_token);
    let sealed_session_token = seal_login_flow_token(
        s,
        &flow_hash,
        &binding_hash,
        value_string(&v, "/sessionToken")?,
    )?;
    sqlx::query("DELETE FROM identity_login_flows WHERE expires_at<=now()")
        .execute(&s.pool)
        .await?;
    sqlx::query("INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token,auth_request,return_path) VALUES($1,$2,$3,$4,$5,$6)").bind(&flow_hash).bind(&binding_hash).bind(value_string(&v,"/sessionId")?).bind(&sealed_session_token).bind(i.auth_request).bind(return_path).execute(&s.pool).await?;
    Ok(response(
        StatusCode::OK,
        json!({"flowId":flow,"expiresIn":300,"publicKey":v.pointer("/challenges/webAuthN/publicKeyCredentialRequestOptions").cloned().unwrap_or_else(||v["challenges"]["webAuthN"].clone())}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PasskeyFinish {
    flow_id: String,
    login_token: String,
    credential: Value,
}
async fn passkey_finish(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<PasskeyFinish>,
) -> AppResult<Response> {
    let result = passkey_finish_inner(&s, &h, i).await;
    log_auth_event("passkey_finish", &result);
    result
}
async fn passkey_finish_inner(
    s: &AppState,
    h: &HeaderMap,
    i: PasskeyFinish,
) -> AppResult<Response> {
    preauth(s, h, &i.login_token)?;
    let z = ZitadelClient::for_state(s)?;
    let flow=sqlx::query("DELETE FROM identity_login_flows WHERE id_hash=$1 AND binding_hash=$2 AND expires_at>now() RETURNING *").bind(hash(&i.flow_id)).bind(hash(&i.login_token)).fetch_optional(&s.pool).await?.ok_or(AppError::LoginExpired)?;
    let id: String = flow.get("provider_session_id");
    let v=z.request(HttpMethod::PATCH,&format!("/v2/sessions/{}",segment(&id)?),Some(json!({"checks":{"webAuthN":{"credentialAssertionData":i.credential}},"lifetime":super::identity_sessions::LIFETIME}))).await?;
    signin::response(
        complete_at(
            s,
            &z,
            &id,
            value_string(&v, "/sessionToken")?,
            flow.get::<Option<String>, _>("auth_request").as_deref(),
            &i.login_token,
            Destination::Given(flow.get::<Option<String>, _>("return_path").as_deref()),
        )
        .await,
    )
}
pub(super) async fn ensure_identity(
    conn: &mut sqlx::PgConnection,
    issuer: &str,
    subject: &str,
    name: &str,
    email: Option<&str>,
    recovery: bool,
) -> AppResult<Uuid> {
    let principal =
        system_identity::Principal::new(issuer, subject).map_err(|_| AppError::Unauthorized)?;
    let (issuer, subject) = (principal.issuer(), principal.subject());
    if let Some(id)=sqlx::query_scalar::<_,Uuid>("SELECT e.user_id FROM external_identities e JOIN users u ON u.id=e.user_id WHERE e.issuer=$1 AND e.subject=$2 AND u.active").bind(issuer).bind(subject).fetch_optional(&mut *conn).await?{return Ok(id);}
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM external_identities WHERE issuer=$1 AND subject=$2)",
    )
    .bind(issuer)
    .bind(subject)
    .fetch_one(&mut *conn)
    .await?
    {
        return Err(AppError::Forbidden);
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)")
        .bind(id)
        .bind(name.chars().take(200).collect::<String>())
        .bind(email)
        .execute(&mut *conn)
        .await?;
    sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject,recovery) VALUES($1,$2,$3,$4,$5)").bind(Uuid::new_v4()).bind(id).bind(issuer).bind(subject).bind(recovery).execute(&mut *conn).await?;
    Ok(id)
}
/// The live invitations a sign-in as `$2` admits: every one that needs no mailed link, and
/// the proof-required one minted with the join token whose hash (`$3`) this sign-in carries.
/// An invitation with projects or a non-default role is stored with `proof_required` and no
/// `join_token_hash`, which a Studio that does not apply access reads as "admits nobody"; its
/// proof is `scope_join_token_hash`. The same reading is in `identity_join`, recovery, People's
/// list and the invitation edit.
const ADMITTING: &str = "issuer=$1 AND subject=$2 AND revoked_at IS NULL \
    AND (expires_at IS NULL OR expires_at>now()) \
    AND (NOT (CASE WHEN ((projects IS NOT NULL OR tier IS NOT NULL) AND proof_required AND join_token_hash IS NULL) THEN scope_join_token_hash IS NOT NULL ELSE proof_required END) OR (CASE WHEN ((projects IS NOT NULL OR tier IS NOT NULL) AND proof_required AND join_token_hash IS NULL) THEN scope_join_token_hash ELSE join_token_hash END)=$3)";
#[cfg(test)]
pub(super) async fn complete(
    s: &AppState,
    z: &ZitadelClient,
    session_id: &str,
    session_token: &str,
    auth_request: Option<&str>,
    login_token: &str,
) -> AppResult<Response> {
    complete_at(
        s,
        z,
        session_id,
        session_token,
        auth_request,
        login_token,
        Destination::Given(None),
    )
    .await
}
/// Where a completed sign-in sends the browser.
#[derive(Clone, Copy)]
enum Destination<'a> {
    Given(Option<&'a str>),
    /// The live destination this browser's sign-in saved, spent by the transaction that
    /// issues its session or records its second-factor flow.
    Pending,
}
impl<'a> Destination<'a> {
    async fn take(
        self,
        tx: &mut sqlx::PgConnection,
        login_token: &str,
    ) -> AppResult<Option<std::borrow::Cow<'a, str>>> {
        let path: Option<String> = match self {
            Self::Given(path) => return Ok(path.map(std::borrow::Cow::Borrowed)),
            Self::Pending => {
                sqlx::query_scalar(
                    "DELETE FROM browser_logins \
                     WHERE binding_hash = $1 AND expires_at > now() AND return_path IS NOT NULL \
                     RETURNING return_path",
                )
                .bind(hash(login_token))
                .fetch_optional(tx)
                .await?
            }
        };

        signin::return_path(path.as_deref())?;
        Ok(path.map(std::borrow::Cow::Owned))
    }
}
async fn complete_at(
    s: &AppState,
    z: &ZitadelClient,
    session_id: &str,
    session_token: &str,
    auth_request: Option<&str>,
    login_token: &str,
    destination: Destination<'_>,
) -> AppResult<Response> {
    if let Destination::Given(path) = destination {
        signin::return_path(path)?;
    }
    let result = z.get_session(session_id).await?;
    complete_session_at(
        s,
        z,
        (session_id, &result),
        session_token,
        auth_request,
        login_token,
        destination,
    )
    .await
}
async fn complete_session_at(
    s: &AppState,
    z: &ZitadelClient,
    (session_id, result): (&str, &Value),
    session_token: &str,
    auth_request: Option<&str>,
    login_token: &str,
    destination: Destination<'_>,
) -> AppResult<Response> {
    let session = &result["session"];
    if session["expirationDate"]
        .as_str()
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .is_none_or(|v| v.timestamp() <= chrono::Utc::now().timestamp())
    {
        return Err(AppError::Unauthorized);
    }
    let expires = session["expirationDate"]
        .as_str()
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .ok_or(AppError::Unauthorized)?
        .timestamp()
        .min(chrono::Utc::now().timestamp() + super::identity_sessions::LIFETIME_SECONDS);
    let sub = value_string(session, "/factors/user/id")?;
    let password = session.pointer("/factors/password").is_some();
    let passkey = session.pointer("/factors/webAuthN").is_some();
    let external = session.pointer("/factors/intent").is_some();
    if !password && !passkey && !external {
        return Err(AppError::Unauthorized);
    }
    let designated_recovery:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM external_identities WHERE issuer=$1 AND subject=$2 AND recovery)").bind(&z.config.issuer).bind(sub).fetch_one(&s.pool).await?;
    let login_policy = z.login_policy().await?;
    let policy = &login_policy["settings"];
    if !external && !designated_recovery && !local_authentication_allowed(policy) {
        return Err(AppError::Forbidden);
    }
    if external && !policy["allowExternalIdp"].as_bool().unwrap_or(false) {
        return Err(AppError::Forbidden);
    }
    if passkey && policy["passkeysType"].as_str() == Some("PASSKEYS_TYPE_NOT_ALLOWED") {
        return Err(AppError::Forbidden);
    }
    let methods = z
        .request(
            HttpMethod::GET,
            &format!("/v2/users/{}/authentication_methods", segment(sub)?),
            None,
        )
        .await?;
    let enrolled_totp = methods["authMethodTypes"].as_array().is_some_and(|types| {
        types
            .iter()
            .any(|v| v.as_str() == Some("AUTHENTICATION_METHOD_TYPE_TOTP"))
    });
    if (policy["forceMfa"].as_bool().unwrap_or(false) || enrolled_totp)
        && !passkey
        && session.pointer("/factors/totp").is_none()
    {
        let flow = random()?;
        let flow_hash = hash(&flow);
        let binding_hash = hash(login_token);
        let sealed_session_token =
            seal_login_flow_token(s, &flow_hash, &binding_hash, session_token)?;
        let mut tx = s.pool.begin().await?;
        let return_path = destination.take(&mut tx, login_token).await?;
        sqlx::query(
            "INSERT INTO identity_login_flows \
             (id_hash, binding_hash, provider_session_id, provider_session_token, \
              auth_request, return_path) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&flow_hash)
        .bind(&binding_hash)
        .bind(session_id)
        .bind(&sealed_session_token)
        .bind(auth_request)
        .bind(return_path.as_deref())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(response(
            StatusCode::ACCEPTED,
            json!({"mfaRequired":true,"mfaEnrollmentRequired":!enrolled_totp,"flowId":flow,"expiresIn":300,"returnPath":return_path}),
        ));
    }
    let u = z
        .request(
            HttpMethod::GET,
            &format!("/v2/users/{}", segment(sub)?),
            None,
        )
        .await?;
    if u["user"]["state"].as_str() != Some("USER_STATE_ACTIVE")
        || u["user"]["details"]["resourceOwner"].as_str() != Some(z.config.org_id.as_str())
    {
        return Err(AppError::Unauthorized);
    }
    if let Some(request) = auth_request {
        let details = z
            .request(
                HttpMethod::GET,
                &format!("/v2/oidc/auth_requests/{}", segment(request)?),
                None,
            )
            .await?;
        let client = value_string(&details, "/authRequest/clientId")?;
        if client != z.config.client_id {
            // The dedicated provider owns this client's project/grant decision.
            // Completing its login must not create Studio workspace authority.
            return finish_auth_request(z, request, session_id, session_token).await;
        }
    }
    let tenant_role = super::tenant_roles::current(z, sub).await?;
    // A proof-required invitation admits only with the mailed join token this browser holds
    // for this account. The transaction below matches it again and deletes what it admits.
    let carried = join::carried_token(s, z, login_token, sub).await?;

    let mut tx = s.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(170329416)")
        .execute(&mut *tx)
        .await?;
    let known = sqlx::query(
        "SELECT e.user_id,e.recovery FROM external_identities e WHERE e.issuer=$1 AND e.subject=$2",
    )
    .bind(&z.config.issuer)
    .bind(sub)
    .fetch_optional(&mut *tx)
    .await?;
    let recovery = known.as_ref().is_some_and(|r| r.get::<bool, _>("recovery"));
    let bootstrap = z.config.bootstrap_subject.as_deref() == Some(sub);
    let invitations = format!(
        "SELECT id,org_id,invited_by,projects,tier,note FROM identity_invitations WHERE {ADMITTING}"
    );
    let invitations = sqlx::query(&invitations)
        .bind(&z.config.issuer)
        .bind(sub)
        .bind(&carried)
        .fetch_all(&mut *tx)
        .await?;
    let new_local_account = !z.config.hosted
        && known.is_none()
        && !bootstrap
        && invitations.is_empty()
        && !tenant_role.grants_membership();
    if known.is_none()
        && !bootstrap
        && invitations.is_empty()
        && !tenant_role.grants_membership()
        && !new_local_account
    {
        return Err(AppError::Forbidden);
    }
    let name = u
        .pointer("/user/human/profile/displayName")
        .and_then(Value::as_str)
        .unwrap_or(concat!(studio_core::product_name!(), " member"));
    let email = u.pointer("/user/human/email/email").and_then(Value::as_str);
    let user = ensure_identity(&mut tx, &z.config.issuer, sub, name, email, recovery).await?;
    if new_local_account {
        let org = s.authz.personal_org_in_tx(&mut tx, user).await?;
        sqlx::query("INSERT INTO browser_bootstraps(user_id,org_id) VALUES($1,$2)")
            .bind(user)
            .bind(org)
            .execute(&mut *tx)
            .await?;
    }
    if bootstrap
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM browser_bootstraps WHERE user_id=$1)",
        )
        .bind(user)
        .fetch_one(&mut *tx)
        .await?
    {
        let org = s.authz.bootstrap_org_in_tx(&mut tx, user).await?;
        sqlx::query("INSERT INTO browser_bootstraps(user_id,org_id) VALUES($1,$2)")
            .bind(user)
            .bind(org)
            .execute(&mut *tx)
            .await?;
    }
    if bootstrap {
        sqlx::query("INSERT INTO identity_administrators(identity_id) SELECT id FROM external_identities WHERE user_id=$1 AND issuer=$2 ON CONFLICT DO NOTHING").bind(user).bind(&z.config.issuer).execute(&mut *tx).await?;
    }
    super::tenant_roles::synchronize(s, &mut tx, user, tenant_role).await?;
    let mut admitted = Vec::new();
    let mut admitted_invites = Vec::new();
    for inv in invitations {
        if admit_invited(s, &mut tx, &inv, user).await? {
            admitted.push(inv.get::<Uuid, _>("id"));
            admitted_invites.push((
                inv.get::<Uuid, _>("org_id"),
                inv.get::<Uuid, _>("invited_by"),
            ));
        }
    }
    // An invitation whose organization still holds the person suspended stays pending.
    sqlx::query(&format!(
        "DELETE FROM identity_invitations WHERE {ADMITTING} AND id=ANY($4)"
    ))
    .bind(&z.config.issuer)
    .bind(sub)
    .bind(&carried)
    .bind(&admitted)
    .execute(&mut *tx)
    .await?;
    let active: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memberships WHERE user_id=$1 AND active)")
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
    if !active {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    for (org, sender) in admitted_invites {
        tracing::info!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.invite",
            channel = "browser",
            action = "accepted",
            org_id = %org,
            inviter_id = %sender,
            user_id = %user,
            outcome = "ok",
            "teammate invitation accepted"
        );
    }
    if let Some(request) = auth_request {
        return finish_auth_request(z, request, session_id, session_token).await;
    }
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,action,data) SELECT org_id,$1,'identity.login',$2 FROM memberships WHERE user_id=$1 AND active")
        .bind(user).bind(json!({"issuer":z.config.issuer,"subject":sub,"recovery":recovery})).execute(&s.pool).await?;
    let token = random()?;
    let csrf = random()?;
    let id = Uuid::new_v4();
    let mut tx = s.pool.begin().await?;
    let return_path = destination.take(&mut tx, login_token).await?;
    sqlx::query(
        "INSERT INTO browser_sessions \
         (id, user_id, session_hash, csrf_token, login_kind, expires_at, identity_id, \
          provider_session_id, provider_verified_at, authentication_time) \
         SELECT $1, $2, $3, $4, $5, to_timestamp($9), id, $6, now(), now() \
         FROM external_identities WHERE user_id = $2 AND issuer = $7 AND subject = $8",
    )
    .bind(id)
    .bind(user)
    .bind(hash(&token))
    .bind(csrf)
    .bind(if recovery { "recovery" } else { "oidc" })
    .bind(session_id)
    .bind(&z.config.issuer)
    .bind(sub)
    .bind(expires as f64)
    .execute(&mut *tx)
    .await?;
    let mut r = response(
        StatusCode::OK,
        json!({"userId":user,"redirectUrl":return_path}),
    );
    set_cookie(
        s,
        &mut r,
        "session",
        &token,
        expires - chrono::Utc::now().timestamp(),
    )?;
    tx.commit().await?;
    studio_core::onboarding::record_actor(Some(user), None);
    Ok(r)
}
/// Admits `user` to the invitation's organization and answers whether they are an active
/// member there now: already active, restored, or newly added. A membership suspended
/// before the invitation was issued is restored as its sender would restore it from People;
/// a sender who may not leaves the suspension in place, and the log says why.
async fn admit_invited(
    s: &AppState,
    tx: &mut sqlx::PgConnection,
    invitation: &sqlx::postgres::PgRow,
    user: Uuid,
) -> AppResult<bool> {
    let id = invitation.get::<Uuid, _>("id");
    let org = invitation.get::<Uuid, _>("org_id");
    let sender = invitation.get::<Uuid, _>("invited_by");
    let restore = crate::authz::restore_invited_in_tx(s, tx, id, sender, org, user).await?;
    if let crate::authz::InvitedRestore::Refused(reason) = restore {
        tracing::warn!(
            organization = %org,
            invitation = %id,
            reason,
            "Invitation did not restore a suspended member"
        );
    }
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(org)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    // The access the invitation names, in this transaction: a project invitation gives
    // nothing on the organization, so the person never holds more than it names.
    let access = crate::authz::InvitedAccess::stored(
        invitation.get::<Option<Vec<Uuid>>, _>("projects"),
        invitation.get::<Option<i16>, _>("tier"),
    );
    s.authz
        .grant_invited_access_in_tx(tx, org, user, &access)
        .await?;
    // The inviter's note reaches the person once they are in (`welcome`): the invitation email's
    // text is per message type, not per send, so it cannot carry it.
    let note = invitation.get::<Option<String>, _>("note");
    sqlx::query(
        "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) \
         VALUES($1,$2,$1,'identity.invitation.accepted',$3)",
    )
    .bind(org)
    .bind(user)
    .bind(json!({
        "invitationId": id, "invitedBy": sender, "note": note,
        "projects": access.stored_projects(), "role": access.role_name(),
    }))
    .execute(&mut *tx)
    .await?;
    let active = "SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2";
    Ok(sqlx::query_scalar(active)
        .bind(org)
        .bind(user)
        .fetch_one(&mut *tx)
        .await?)
}
async fn finish_auth_request(
    z: &ZitadelClient,
    request: &str,
    session_id: &str,
    session_token: &str,
) -> AppResult<Response> {
    let result = z
        .request(
            HttpMethod::POST,
            &format!("/v2/oidc/auth_requests/{}", segment(request)?),
            Some(json!({"session":{"sessionId":session_id,"sessionToken":session_token}})),
        )
        .await?;
    let redirect = value_string(&result, "/callbackUrl")?;
    Ok(response(StatusCode::OK, json!({"redirectUrl":redirect})))
}
pub(super) async fn audit_identity(
    s: &AppState,
    user: Uuid,
    action: &str,
    mut data: Value,
) -> AppResult<()> {
    if let Some(fields) = data.as_object_mut() {
        fields.entry("outcome").or_insert(json!("success"));
        fields.insert("correlationId".into(), json!(Uuid::new_v4()));
        fields.insert("actingOnBehalfOf".into(), Value::Null);
    }
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) SELECT org_id,$1,$1,$2,$3 FROM memberships WHERE user_id=$1 AND active")
        .bind(user).bind(action).bind(data).execute(&s.pool).await?;
    Ok(())
}
/// How long a verified provider session and its synced tenant role are trusted
/// before re-checking Zitadel. Matches agent `tenant_roles::reusable()` (30s).
const PROVIDER_VERIFIED_TTL_SECS: i64 = 30;

pub(super) fn provider_verification_fresh(
    verified_at: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    verified_at
        .is_some_and(|t| now.signed_duration_since(t).num_seconds() < PROVIDER_VERIFIED_TTL_SECS)
}

pub(super) struct ActiveSessionRow {
    pub(super) id: Uuid,
    pub(super) user_id: Uuid,
    pub(super) provider_session_id: Option<String>,
    pub(super) provider_verified_at: Option<chrono::DateTime<chrono::Utc>>,
    pub(super) subject: Option<String>,
    pub(super) issuer: Option<String>,
    pub(super) has_active_membership: bool,
}

pub async fn active(s: &AppState, id: Uuid, user: Uuid) -> AppResult<bool> {
    let row = sqlx::query(
        "SELECT b.provider_session_id, b.provider_verified_at, \
                e.subject, e.issuer, \
                EXISTS(SELECT 1 FROM memberships WHERE user_id = u.id AND active) AS has_active_membership \
         FROM browser_sessions b \
         JOIN external_identities e ON e.id = b.identity_id \
         JOIN users u ON u.id = e.user_id \
         WHERE b.id = $1 AND b.user_id = $2 AND b.expires_at > now() AND u.active",
    )
    .bind(id)
    .bind(user)
    .fetch_optional(&s.pool)
    .await?;
    let Some(row) = row else { return Ok(false) };
    active_with_session(
        s,
        ActiveSessionRow {
            id,
            user_id: user,
            provider_session_id: row.get("provider_session_id"),
            provider_verified_at: row.get("provider_verified_at"),
            subject: Some(row.get("subject")),
            issuer: Some(row.get("issuer")),
            has_active_membership: row.get("has_active_membership"),
        },
    )
    .await
}

pub(super) async fn active_with_session(s: &AppState, row: ActiveSessionRow) -> AppResult<bool> {
    if !row.has_active_membership || row.subject.is_none() || row.issuer.is_none() {
        return Ok(false);
    }
    let z = ZitadelClient::for_state(s)?;
    active_in(s, &z, row, super::tenant_roles::role_sync(), None).await
}

pub(super) async fn active_in(
    s: &AppState,
    z: &ZitadelClient,
    row: ActiveSessionRow,
    role_sync: bool,
    org: Option<Uuid>,
) -> AppResult<bool> {
    if !row.has_active_membership {
        return Ok(false);
    }
    let (Some(subject), Some(issuer)) = (row.subject, row.issuer) else {
        return Ok(false);
    };
    if issuer != z.config.issuer {
        return Ok(false);
    }
    // Warm fast-path: skip Zitadel session/user verification and tenant role sync
    // while `provider_verified_at` is within the 30s window. Login and every cold
    // re-check refresh both together; a refusal or error clears `provider_verified_at`.
    if provider_verification_fresh(row.provider_verified_at, chrono::Utc::now()) {
        return Ok(true);
    }
    let Some(provider_session) = row.provider_session_id else {
        return Ok(false);
    };
    if role_sync {
        let tenant_role = super::tenant_roles::current_in(z, &subject)
            .await
            .map_err(super::identity_sessions::provider_error)?;
        let mut tx = s.pool.begin().await?;
        match org {
            Some(org) => {
                super::tenant_roles::synchronize_for_org(s, &mut tx, org, row.user_id, tenant_role)
                    .await?;
            }
            None => {
                super::tenant_roles::synchronize(s, &mut tx, row.user_id, tenant_role).await?;
            }
        }
        tx.commit().await?;
    }
    // Stamped before the question goes out: an answer that settles late is no fresher
    // than its question, and never outruns a refusal given meanwhile.
    let asked = std::time::Instant::now();
    let checked = provider_session_and_user_active(z, &provider_session, &subject).await;
    apply_session_check(&s.pool, row.id, row.user_id, &subject, asked, checked).await
}

/// Settles a session check and records it on the session: a real pass moves the
/// 30-second shortcut (`provider_verified_at`) to now; a refusal clears it, so the
/// shortcut cannot keep a refused session either; a ride-through changes nothing.
pub(super) async fn apply_session_check(
    pool: &sqlx::PgPool,
    id: Uuid,
    user: Uuid,
    subject: &str,
    asked: std::time::Instant,
    checked: Result<bool, Failed>,
) -> AppResult<bool> {
    let settled = settle_session_check(id, user, subject, asked, checked);
    let verified_at = match settled {
        Ok(SessionCheck::RodeThrough) => return Ok(true),
        Ok(SessionCheck::Passed) => Some(chrono::Utc::now()),
        Ok(SessionCheck::Refused) | Err(_) => None,
    };
    sqlx::query("UPDATE browser_sessions SET provider_verified_at=$2 WHERE id=$1")
        .bind(id)
        .bind(verified_at)
        .execute(pool)
        .await?;
    settled.map(|settled| settled == SessionCheck::Passed)
}
/// How long a passed provider check stands in while the identity service gives no answer:
/// the same bound as service tokens (`system_identity::oidc::RIDE_THROUGH`, decision
/// 37008aac). It runs from the last real pass; a stand-in never extends it.
const SESSION_RIDE_THROUGH: std::time::Duration = std::time::Duration::from_secs(120);

/// Each browser session's last real pass of its provider check: when its question was
/// asked and the subject it passed for (`Some`), or when it was last refused (`None`), so
/// a pass answering an older question cannot put a refused session back. Kept only in
/// this process's memory, never stored or shared.
type SessionPasses = std::collections::HashMap<Uuid, (std::time::Instant, Option<String>)>;
static SESSION_PASSES: std::sync::LazyLock<std::sync::Mutex<SessionPasses>> =
    std::sync::LazyLock::new(Default::default);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SessionCheck {
    Passed,
    RodeThrough,
    Refused,
}

/// What a session check asked at `asked` means. A pass is remembered from when it was
/// asked, unless the session was refused after that; any answer that is not a pass
/// forgets it at once; no answer is ridden out only on a pass of the same session and
/// subject within [`SESSION_RIDE_THROUGH`], never extending it, and each such use is
/// logged by id.
pub(super) fn settle_session_check(
    session: Uuid,
    user: Uuid,
    subject: &str,
    asked: std::time::Instant,
    checked: Result<bool, Failed>,
) -> AppResult<SessionCheck> {
    let mut passes = SESSION_PASSES.lock().unwrap_or_else(|e| e.into_inner());
    let refused = |passes: &mut SessionPasses| {
        passes.insert(session, (std::time::Instant::now(), None));
    };
    match checked {
        Ok(true) => {
            passes.retain(|_, (at, _)| at.elapsed() <= SESSION_RIDE_THROUGH);
            match passes.get(&session) {
                // Refused after this question went out: the refusal is the newer answer.
                Some((at, None)) if *at >= asked => Ok(SessionCheck::Refused),
                // A newer pass is already kept.
                Some((at, Some(_))) if *at >= asked => Ok(SessionCheck::Passed),
                _ => {
                    passes.insert(session, (asked, Some(subject.to_owned())));
                    Ok(SessionCheck::Passed)
                }
            }
        }
        Ok(false) => {
            refused(&mut passes);
            Ok(SessionCheck::Refused)
        }
        Err(failed) if failed.unanswered => {
            let recent = passes
                .get(&session)
                .filter(|(at, passed_for)| {
                    at.elapsed() <= SESSION_RIDE_THROUGH && passed_for.as_deref() == Some(subject)
                })
                .map(|(at, _)| at.elapsed());
            let Some(age) = recent else {
                return Err(failed.error);
            };
            tracing::warn!(
                session_id = %session,
                user_id = %user,
                passed_seconds_ago = age.as_secs(),
                "identity service gave no answer; the session's recent check stands in"
            );
            Ok(SessionCheck::RodeThrough)
        }
        Err(failed) => {
            refused(&mut passes);
            Err(failed.error)
        }
    }
}

#[cfg(test)]
pub(super) fn remember_session_pass_at(session: Uuid, subject: &str, at: std::time::Instant) {
    SESSION_PASSES
        .lock()
        .unwrap()
        .insert(session, (at, Some(subject.to_owned())));
}

/// Whether the provider session is live for `subject` and the user active, as `active`
/// asks every 30 seconds. A failure says whether the identity service gave no answer.
pub(super) async fn provider_session_and_user_active(
    z: &ZitadelClient,
    provider_session: &str,
    subject: &str,
) -> Result<bool, Failed> {
    let get = |path: String| async move {
        z.send_classified(
            HttpMethod::GET,
            &path,
            None,
            true,
            IdentityRequestKind::General,
        )
        .await
        .map_err(|failed| Failed {
            error: super::identity_sessions::provider_error(failed.error),
            unanswered: failed.unanswered,
        })
    };
    let session_path = format!(
        "/v2/sessions/{}",
        segment(provider_session).map_err(Failed::answered)?
    );
    let session = match get(session_path).await {
        Ok(session) => session,
        Err(Failed {
            error: AppError::NotFound,
            ..
        }) => return Ok(false),
        Err(failed) => return Err(failed),
    };
    if !session_live_for(&session, subject) {
        return Ok(false);
    }
    let user = get(format!(
        "/v2/users/{}",
        segment(subject).map_err(Failed::answered)?
    ))
    .await?;
    Ok(user["user"]["state"].as_str() == Some("USER_STATE_ACTIVE"))
}

/// What the sign-in service says about a member's own account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Account {
    Active,
    /// It answered, and the account is not one that can sign in.
    Disabled,
    /// It did not answer, or its answer could not be read.
    NoAnswer,
    /// Studio has no sign-in service, or the member has no account at it.
    NotKnown,
}

/// Asks the sign-in service whether `user` can still sign in. For work that keeps going without
/// a browser session: that session is what otherwise notices a disabled person.
pub async fn account(s: &AppState, user: Uuid) -> AppResult<Account> {
    /// Less than the client's own limit: no caller needs this answer badly enough to wait.
    const WAIT: Duration = Duration::from_secs(5);
    if env::var_os("STUDIO_OIDC_ISSUER").is_none() {
        return Ok(Account::NotKnown);
    }
    let z = ZitadelClient::for_state(s)?;
    let subject: Option<String> = sqlx::query_scalar(
        "SELECT subject FROM external_identities WHERE user_id=$1 AND issuer=$2",
    )
    .bind(user)
    .bind(&z.config.issuer)
    .fetch_optional(&s.pool)
    .await?;
    let Some(subject) = subject else {
        return Ok(Account::NotKnown);
    };
    let path = format!("/v2/users/{}", segment(&subject)?);
    Ok(
        match tokio::time::timeout(WAIT, z.request(HttpMethod::GET, &path, None)).await {
            Ok(Ok(answer)) => match answer["user"]["state"].as_str() {
                Some("USER_STATE_ACTIVE") if answer["user"]["userId"] == subject.as_str() => {
                    Account::Active
                }
                Some(_) => Account::Disabled,
                None => Account::NoAnswer,
            },
            Ok(Err(AppError::NotFound)) => Account::Disabled,
            Ok(Err(_)) | Err(_) => Account::NoAnswer,
        },
    )
}

fn session_live_for(result: &Value, subject: &str) -> bool {
    result
        .pointer("/session/expirationDate")
        .and_then(Value::as_str)
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .is_some_and(|v| v.timestamp() > chrono::Utc::now().timestamp())
        && result
            .pointer("/session/factors/user/id")
            .and_then(Value::as_str)
            == Some(subject)
}

#[cfg(test)]
pub(super) async fn provider_session_valid(
    z: &ZitadelClient,
    id: &str,
    subject: &str,
) -> AppResult<bool> {
    let result = match z.get_session(id).await {
        Ok(result) => result,
        Err(AppError::NotFound) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(session_live_for(&result, subject))
}
async fn end_provider_session(State(s): State<AppState>, u: CurrentUser) -> AppResult<Response> {
    let id: Option<String> = sqlx::query_scalar(
        "SELECT provider_session_id FROM browser_sessions WHERE id=$1 AND user_id=$2",
    )
    .bind(u.session_id)
    .bind(u.user_id)
    .fetch_optional(&s.pool)
    .await?
    .flatten();
    let response = super::logout(State(s.clone()), u).await?;
    if let Some(id) = id
        && let Ok(z) = ZitadelClient::for_state(&s)
        && z.request(
            HttpMethod::DELETE,
            &format!("/v2/sessions/{}", segment(&id)?),
            None,
        )
        .await
        .is_err()
    {
        tracing::warn!("Upstream session termination unavailable; local session revoked");
    }
    Ok(response)
}

pub async fn oidc_login(
    s: &AppState,
    h: &HeaderMap,
    continuation: Option<Uuid>,
    return_path: Option<&str>,
) -> AppResult<Response> {
    if h.get(header::ORIGIN)
        .is_some_and(|v| v.to_str().ok() != Some(&s.config.public_origin))
    {
        return Err(AppError::Forbidden);
    }
    let z = ZitadelClient::for_state(s)?;
    let d = z
        .send(
            HttpMethod::GET,
            "/.well-known/openid-configuration",
            None,
            false,
        )
        .await?;
    if d["issuer"].as_str() != Some(&z.config.issuer) {
        return Err(AppError::Unauthorized);
    }
    let mut url = url::Url::parse(value_string(&d, "/authorization_endpoint")?)
        .map_err(|_| AppError::Unauthorized)?;
    if !url.as_str().starts_with(&format!("{}/", z.config.issuer)) {
        return Err(AppError::Unauthorized);
    }
    let state = random()?;
    let binding = random()?;
    let nonce = random()?;
    let verifier = random()?;
    let mut tx = s.pool.begin().await?;
    sqlx::query("INSERT INTO browser_logins(state_hash,binding_hash,nonce,verifier,expires_at,return_path) VALUES($1,$2,$3,$4,now()+interval '10 minutes',$5)").bind(hash(&state)).bind(hash(&binding)).bind(&nonce).bind(&verifier).bind(return_path).execute(&mut *tx).await?;
    if let Some(request) = continuation {
        sqlx::query("INSERT INTO federation_logins(state_hash,binding_hash,provider,issuer,nonce,verifier,continuation) VALUES($1,$2,'dedicated_identity',$3,$4,$5,$6)").bind(hash(&state)).bind(hash(&binding)).bind(&z.config.issuer).bind(&nonce).bind(&verifier).bind(request).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", z.config.client_id.as_str()),
        (
            "redirect_uri",
            &format!("{}/auth/callback", s.config.public_origin),
        ),
        ("response_type", "code"),
        ("scope", "openid profile email"),
        ("state", &state),
        ("nonce", &nonce),
        (
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        ),
        ("code_challenge_method", "S256"),
        ("max_age", "300"),
    ]);
    let mut r = response(StatusCode::SEE_OTHER, json!({}));
    r.headers_mut().insert(
        header::LOCATION,
        url.as_str().parse().map_err(|_| AppError::Unauthorized)?,
    );
    set_cookie(s, &mut r, "login", &binding, 600)?;
    Ok(r)
}
pub async fn oidc_callback(
    s: &AppState,
    h: &HeaderMap,
    code: Option<&str>,
    state: Option<&str>,
    error: Option<&str>,
) -> AppResult<Response> {
    let Some(state) = state.filter(|value| value.len() == 43) else {
        return signin::failure(None, "expired");
    };
    let Ok(binding) = cookie(h, &cookie_name(s, "login")) else {
        return signin::failure(None, "expired");
    };
    let return_path = sqlx::query_scalar::<_, Option<String>>(
        "SELECT return_path FROM browser_logins WHERE state_hash=$1 AND binding_hash=$2",
    )
    .bind(hash(state))
    .bind(hash(&binding))
    .fetch_optional(&s.pool)
    .await?
    .flatten();
    if error.is_some() {
        let removed = sqlx::query("DELETE FROM browser_logins WHERE state_hash=$1 AND binding_hash=$2 AND expires_at>now()")
            .bind(hash(state)).bind(hash(&binding)).execute(&s.pool).await?.rows_affected();
        return signin::failure(
            return_path.as_deref(),
            if removed > 0 { "cancelled" } else { "expired" },
        );
    }
    let result = match code.filter(|value| !value.is_empty() && value.len() <= 4096) {
        Some(code) => oidc_callback_inner(s, h, code, state).await,
        None => Err(AppError::LoginExpired),
    };
    match result {
        Ok(response) => Ok(response),
        Err(error) => {
            tracing::warn!(%error, "Instance sign-in did not finish");
            signin::failure(return_path.as_deref(), signin::error_code(&error))
        }
    }
}
async fn oidc_callback_inner(
    s: &AppState,
    h: &HeaderMap,
    code: &str,
    state: &str,
) -> AppResult<Response> {
    let binding = cookie(h, &cookie_name(s, "login"))?;
    let row=sqlx::query("DELETE FROM browser_logins WHERE state_hash=$1 AND binding_hash=$2 AND expires_at>now() RETURNING nonce,verifier,return_path").bind(hash(state)).bind(hash(&binding)).fetch_optional(&s.pool).await?.ok_or(AppError::LoginExpired)?;
    let return_path: Option<String> = row.get("return_path");
    let z = ZitadelClient::for_state(s)?;
    let mut form = vec![
        ("client_id".to_owned(), z.config.client_id.clone()),
        ("grant_type".into(), "authorization_code".into()),
        ("code".into(), code.into()),
        (
            "redirect_uri".into(),
            format!("{}/auth/callback", s.config.public_origin),
        ),
        ("code_verifier".into(), row.get("verifier")),
    ];
    if let Some(path) = &z.config.client_secret_file {
        form.push((
            "client_secret".into(),
            tokio::fs::read_to_string(path)
                .await
                .map_err(|_| AppError::Unavailable("OIDC client credential unavailable.".into()))?
                .trim()
                .into(),
        ));
    }
    let claims = z
        .verify_jwt(&z.code_token(&form).await?, &z.config.client_id)
        .await?;
    if claims["nonce"].as_str() != Some(row.get::<String, _>("nonce").as_str()) {
        return Err(AppError::Unauthorized);
    }
    let subject = value_string(&claims, "/sub")?;
    let auth_time = claims["auth_time"].as_i64().ok_or(AppError::Unauthorized)?;
    if chrono::Utc::now().timestamp() - auth_time > 300 {
        return Err(AppError::Unauthorized);
    }
    // ZITADEL v4.20's v2 OIDC sid is the SessionService session ID. Legacy
    // V1 sessions do not have the same revocation authority and are not admitted.
    let provider_session = value_string(&claims, "/sid")?;
    if provider_session.starts_with("V1_") {
        return Err(AppError::Unauthorized);
    }
    let verified = z.get_session(provider_session).await?;
    if verified
        .pointer("/session/factors/user/id")
        .and_then(Value::as_str)
        != Some(subject)
    {
        return Err(AppError::Unauthorized);
    }
    let continuation = take_continuation(s, state, &binding, &z.config.issuer).await?;
    let return_path = continuation
        .map(|request| format!("/auth/continue?request={request}"))
        .or(return_path);
    let completed = complete_at(
        s,
        &z,
        provider_session,
        "",
        None,
        &binding,
        Destination::Given(return_path.as_deref()),
    )
    .await?;
    redirect_completion(completed).await
}

pub(super) async fn take_continuation(
    s: &AppState,
    state: &str,
    binding: &str,
    issuer: &str,
) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar("DELETE FROM federation_logins WHERE state_hash=$1 AND binding_hash=$2 AND provider='dedicated_identity' AND issuer=$3 AND expires_at>now() RETURNING continuation").bind(hash(state)).bind(hash(binding)).bind(issuer).fetch_optional(&s.pool).await?.flatten())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderBegin {
    login_token: String,
    auth_request: Option<String>,
    return_path: Option<String>,
    #[serde(default)]
    use_another_account: bool,
}
async fn provider_begin(
    State(s): State<AppState>,
    h: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(i): Json<ProviderBegin>,
) -> AppResult<Response> {
    preauth(&s, &h, &i.login_token)?;
    let return_path = signin::return_path(i.return_path.as_deref())?;
    let z = ZitadelClient::for_state(&s)?;
    segment(&id)?;
    let known: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM identity_providers WHERE id=$1)")
            .bind(&id)
            .fetch_one(&s.pool)
            .await?;
    if !known && env::var("STUDIO_ZITADEL_UPSTREAM_IDP_ID").ok().as_deref() != Some(&id) {
        return Err(AppError::Forbidden);
    }
    let flow = random()?;
    let success = format!(
        "{}/auth/providers/callback?flow={flow}",
        s.config.public_origin
    );
    let v = z
        .request(
            HttpMethod::POST,
            "/v2/idp_intents",
            Some(json!({"idpId":id,"urls":{"successUrl":success,"failureUrl":success}})),
        )
        .await?;
    let redirect_url =
        signin::provider_redirect(value_string(&v, "/authUrl")?, i.use_another_account)?;
    sqlx::query("INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token,auth_request,return_path) VALUES($1,$2,'','',$3,$4)").bind(hash(&flow)).bind(hash(&i.login_token)).bind(i.auth_request).bind(return_path).execute(&s.pool).await?;
    Ok(response(
        StatusCode::OK,
        json!({"redirectUrl":redirect_url}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderCallback {
    flow: String,
    id: Option<String>,
    token: Option<String>,
    idp_intent_id: Option<String>,
    idp_intent_token: Option<String>,
    error: Option<String>,
    #[serde(alias = "user")]
    user_id: Option<String>,
}
async fn provider_callback(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(i): Query<ProviderCallback>,
) -> AppResult<Response> {
    let Ok(binding) = cookie(&h, &cookie_name(&s, "login")) else {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.auth_login",
            channel = "browser",
            method = "provider",
            outcome = "rejected",
            error_code = "expired_auth_request",
            "provider callback rejected: missing login cookie"
        );
        return signin::failure(None, "expired");
    };
    let return_path = sqlx::query_scalar::<_, Option<String>>(
        "SELECT return_path FROM identity_login_flows WHERE id_hash=$1 AND binding_hash=$2",
    )
    .bind(hash(&i.flow))
    .bind(hash(&binding))
    .fetch_optional(&s.pool)
    .await?
    .flatten();
    let cancelled = i.error.is_some();
    match provider_callback_inner(&s, h, i).await {
        Ok(response) => {
            tracing::info!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.auth_login",
                channel = "browser",
                method = "provider",
                outcome = "ok",
                "provider sign-in succeeded"
            );
            Ok(response)
        }
        Err(error) => {
            tracing::warn!(%error, "Provider sign-in did not finish");
            let code = if cancelled && !matches!(error, AppError::LoginExpired) {
                "cancelled"
            } else {
                signin::error_code(&error)
            };
            tracing::warn!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.auth_login",
                channel = "browser",
                method = "provider",
                outcome = "rejected",
                error_code = code,
                "provider sign-in did not finish"
            );
            signin::failure(return_path.as_deref(), code)
        }
    }
}
async fn provider_callback_inner(
    s: &AppState,
    h: HeaderMap,
    i: ProviderCallback,
) -> AppResult<Response> {
    let binding = cookie(&h, &cookie_name(s, "login"))?;
    let row=sqlx::query("DELETE FROM identity_login_flows WHERE id_hash=$1 AND binding_hash=$2 AND expires_at>now() RETURNING auth_request,return_path").bind(hash(&i.flow)).bind(hash(&binding)).fetch_optional(&s.pool).await?.ok_or(AppError::LoginExpired)?;
    if i.error.is_some() {
        return Err(AppError::Unauthorized);
    }
    let return_path: Option<String> = row.get("return_path");
    let id =
        i.id.as_deref()
            .or(i.idp_intent_id.as_deref())
            .ok_or(AppError::Unauthorized)?;
    let token = i
        .token
        .as_deref()
        .or(i.idp_intent_token.as_deref())
        .ok_or(AppError::Unauthorized)?;
    let z = ZitadelClient::for_state(s)?;
    let intent = z
        .request(
            HttpMethod::POST,
            &format!("/v2/idp_intents/{}", segment(id)?),
            Some(json!({"idpIntentToken":token})),
        )
        .await
        .inspect_err(|_| {
            tracing::warn!(stage = "provider-intent", "Provider sign-in failed");
        })?;
    let (subject, newly_created) = if let Some(subject) = intent["userId"]
        .as_str()
        .or(i.user_id.as_deref())
        .filter(|s| !s.is_empty())
    {
        (subject.to_owned(), false)
    } else {
        let (path, create) = external_creation(&intent, &z.config.org_id)?;
        let created = z.create_external_account(path, create).await?;
        (created_subject(&created)?.to_owned(), true)
    };
    let session = external_session(&z, &subject, id, token, newly_created)
        .await
        .inspect_err(|_| {
            tracing::warn!(stage = "provider-session", "Provider sign-in failed");
        })?;
    let r = complete_at(
        s,
        &z,
        value_string(&session, "/sessionId")?,
        value_string(&session, "/sessionToken")?,
        row.get::<Option<String>, _>("auth_request").as_deref(),
        &binding,
        Destination::Given(return_path.as_deref()),
    )
    .await
    .inspect_err(|_| {
        tracing::warn!(stage = "provider-completion", "Provider sign-in failed");
    })?;
    redirect_completion(r).await
}
async fn external_session(
    z: &ZitadelClient,
    subject: &str,
    intent: &str,
    token: &str,
    newly_created: bool,
) -> AppResult<Value> {
    let checks = json!({"checks":{"user":{"userId":subject},"idpIntent":{"idpIntentId":intent,"idpIntentToken":token}},"lifetime":super::identity_sessions::LIFETIME});
    retry_session_projection(newly_created, || {
        z.request(HttpMethod::POST, "/v2/sessions", Some(checks.clone()))
    })
    .await
}

async fn retry_session_projection<F, Fut>(newly_created: bool, mut request: F) -> AppResult<Value>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = AppResult<Value>>,
{
    // A just-created user or session may precede the provider's read projection.
    // Retry only explicit not-found; account creation and other errors stay final.
    let mut remaining = if newly_created { 4 } else { 0 };
    let mut delay = Duration::from_millis(100);
    loop {
        match request().await {
            Err(AppError::NotFound) if remaining > 0 => {
                remaining -= 1;
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
            result => return result,
        }
    }
}
fn external_creation(intent: &Value, org: &str) -> AppResult<(&'static str, Value)> {
    let current = intent.get("createUser").is_some();
    let mut create = intent
        .get(if current {
            "createUser"
        } else {
            "addHumanUser"
        })
        .filter(|value| value.is_object())
        .cloned()
        .ok_or(AppError::Unauthorized)?;
    let human = if current {
        create
            .get_mut("human")
            .and_then(Value::as_object_mut)
            .ok_or(AppError::Unauthorized)?
    } else {
        create.as_object_mut().ok_or(AppError::Unauthorized)?
    };
    let profile = human
        .entry("profile")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or(AppError::Unauthorized)?;
    // OIDC permits name without given_name or family_name; Zitadel requires both.
    // Display defaults leave email verification and the linked provider/subject IDs intact.
    let display = profile
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("External user")
        .chars()
        .take(200)
        .collect::<String>();
    for (field, fallback) in [("givenName", display.as_str()), ("familyName", "User")] {
        match profile.get(field) {
            Some(Value::String(value)) if !value.trim().is_empty() => {}
            None | Some(Value::String(_)) => {
                profile.insert(field.into(), json!(fallback));
            }
            _ => return Err(AppError::Unauthorized),
        }
    }
    if let Some(links) = human.get_mut("idpLinks") {
        for link in links.as_array_mut().ok_or(AppError::Unauthorized)? {
            let link = link.as_object_mut().ok_or(AppError::Unauthorized)?;
            match link.get("userName") {
                Some(Value::String(value)) if !value.trim().is_empty() => {}
                None | Some(Value::String(_)) => {
                    link.insert("userName".into(), json!(display));
                }
                _ => return Err(AppError::Unauthorized),
            }
        }
    }
    let path = if current {
        create["organizationId"] = json!(org);
        "/v2/users/new"
    } else {
        create["organization"] = json!({"orgId":org});
        "/v2/users/human"
    };
    Ok((path, create))
}
fn created_subject(value: &Value) -> AppResult<&str> {
    value["userId"]
        .as_str()
        .or(value["id"].as_str())
        .filter(|id| !id.is_empty())
        .ok_or(AppError::Unauthorized)
}
async fn redirect_completion(r: Response) -> AppResult<Response> {
    let status = r.status();
    let (mut parts, body) = r.into_parts();
    let bytes = axum::body::to_bytes(body, 16384)
        .await
        .map_err(|_| AppError::Unauthorized)?;
    let result: Value = serde_json::from_slice(&bytes).map_err(|_| AppError::Unauthorized)?;
    let target = if let Some(url) = result["redirectUrl"].as_str() {
        url.to_owned()
    } else if status == StatusCode::ACCEPTED {
        let mut target = signin::destination(
            result["returnPath"].as_str(),
            "mfa",
            result["flowId"].as_str().ok_or(AppError::Unauthorized)?,
        )?;
        if result["mfaEnrollmentRequired"] == true {
            let fragment = target.find('#').unwrap_or(target.len());
            target.insert_str(fragment, "&enroll=1");
        }
        target
    } else {
        "/".into()
    };
    parts.status = StatusCode::SEE_OTHER;
    parts.headers.insert(
        header::LOCATION,
        target.parse().map_err(|_| AppError::Unauthorized)?,
    );
    Ok(Response::from_parts(parts, axum::body::Body::empty()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MfaFinish {
    flow_id: String,
    login_token: String,
    code: String,
    #[serde(default)]
    enroll: bool,
}
async fn mfa_finish(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<MfaFinish>,
) -> AppResult<Response> {
    let result = mfa_finish_inner(&s, &h, i).await;
    log_auth_event("mfa_finish", &result);
    result
}
async fn mfa_finish_inner(s: &AppState, h: &HeaderMap, i: MfaFinish) -> AppResult<Response> {
    preauth(s, h, &i.login_token)?;
    if i.code.len() != 6 || !i.code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::Invalid(
            "Enter the six-digit authenticator code.".into(),
        ));
    }
    let z = ZitadelClient::for_state(s)?;
    let row=sqlx::query("SELECT * FROM identity_login_flows WHERE id_hash=$1 AND binding_hash=$2 AND expires_at>now()").bind(hash(&i.flow_id)).bind(hash(&i.login_token)).fetch_optional(&s.pool).await?.ok_or(AppError::LoginExpired)?;
    let id: String = row.get("provider_session_id");
    if i.enroll {
        let session = z.get_session(&id).await?;
        let sub = value_string(&session, "/session/factors/user/id")?;
        z.request(
            HttpMethod::POST,
            &format!("/v2/users/{}/totp/verify", segment(sub)?),
            Some(json!({"code":i.code})),
        )
        .await?;
    }
    let v = z
        .request(
            HttpMethod::PATCH,
            &format!("/v2/sessions/{}", segment(&id)?),
            Some(json!({"checks":{"totp":{"code":i.code}}})),
        )
        .await?;
    sqlx::query("DELETE FROM identity_login_flows WHERE id_hash=$1 AND binding_hash=$2")
        .bind(hash(&i.flow_id))
        .bind(hash(&i.login_token))
        .execute(&s.pool)
        .await?;
    signin::response(
        complete_at(
            s,
            &z,
            &id,
            value_string(&v, "/sessionToken")?,
            row.get::<Option<String>, _>("auth_request").as_deref(),
            &i.login_token,
            Destination::Given(row.get::<Option<String>, _>("return_path").as_deref()),
        )
        .await,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoveryStart {
    login_name: String,
    login_token: String,
}
async fn recovery_start(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<RecoveryStart>,
) -> AppResult<Response> {
    let result = async {
        preauth(&s, &h, &i.login_token)?;
        let z = ZitadelClient::for_state(&s)?;
        z.request_password_reset(&i.login_name, &s.config.public_origin)
            .await?;
        Ok(response(
            StatusCode::OK,
            json!({"message":"Check your email."}),
        ))
    }
    .await;
    log_auth_event("recovery_start", &result);
    result
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoveryFinish {
    subject: String,
    code: String,
    password: String,
    login_token: String,
    email_code: Option<String>,
    /// `code` is the identity service's emailed invite code, not a reset code.
    #[serde(default)]
    invite: bool,
}

/// A completed recovery proves the member's address, as an invitation does: its reset code
/// was emailed there or issued by an identity administrator. An invitation link carries its
/// own email code; a recovery link does not, and an invitation's email code can expire before
/// its reset code is used. Either way the address is verified with a code issued now, since
/// an unverified address is refused by services that require one (Our Git).
async fn verify_recovered_email(
    z: &ZitadelClient,
    id: &str,
    email_code: Option<String>,
) -> AppResult<()> {
    if let Some(code) = email_code
        && super::email_verification::verify_code(z, id, &code)
            .await
            .is_ok()
    {
        return Ok(());
    }
    super::email_verification::verify_with_issued_code(z, id).await?;
    Ok(())
}
/// The rule an invitation's first password misses, in the words the identity service's own
/// refusal maps to, or `None` when it meets the policy (byte length, then ASCII classes).
fn invitation_password_refusal(policy: &Value, password: &str) -> Option<&'static str> {
    let min_length = policy["minLength"].as_u64().unwrap_or(0);
    if (password.len() as u64) < min_length {
        return Some(PASSWORD_TOO_SHORT);
    }
    type PasswordClass = (&'static str, fn(&u8) -> bool, &'static str);
    let classes: [PasswordClass; 4] = [
        (
            "hasLowercase",
            u8::is_ascii_lowercase,
            PASSWORD_NEEDS_LOWERCASE,
        ),
        (
            "hasUppercase",
            u8::is_ascii_uppercase,
            PASSWORD_NEEDS_UPPERCASE,
        ),
        ("hasNumber", u8::is_ascii_digit, PASSWORD_NEEDS_NUMBER),
        (
            "hasSymbol",
            |byte| !byte.is_ascii_alphanumeric(),
            PASSWORD_NEEDS_SYMBOL,
        ),
    ];
    let missing = classes.into_iter().find(|(field, satisfies, _)| {
        policy[*field] == true && !password.bytes().any(|byte| satisfies(&byte))
    });
    missing.map(|(_, _, refusal)| refusal)
}
/// An instance's emailed invitation. Verifying its code spends it and verifies the address,
/// then the first password is set with the service account's authority in a second call.
/// The service's API takes the code and the password only in separate calls (its combined
/// command is reached only from its own login pages), so the policy is checked here first.
/// A failed policy read or a password that misses a current requirement spends nothing.
async fn accept_invite_code(
    z: &ZitadelClient,
    id: &str,
    code: &str,
    password: &str,
) -> AppResult<()> {
    let policy = z.password_policy().await?;
    if let Some(refusal) = invitation_password_refusal(&policy, password) {
        return Err(AppError::PasswordPolicy(refusal.into()));
    }
    z.send_typed(
        HttpMethod::POST,
        &format!("/v2/users/{id}/invite_code/verify"),
        Some(json!({"verificationCode": code})),
        true,
        IdentityRequestKind::InviteCode,
    )
    .await?;
    z.send_typed(
        HttpMethod::POST,
        &format!("/v2/users/{id}/password"),
        Some(json!({"newPassword": {"password": password, "changeRequired": false}})),
        true,
        IdentityRequestKind::InvitePassword,
    )
    .await
    .map_err(|error| match error {
        AppError::InvitationLinkDead => error,
        _ => invite_password_failure(None),
    })?;
    Ok(())
}
async fn recovery_finish(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<RecoveryFinish>,
) -> AppResult<Response> {
    let is_invite = i.invite;
    let method = if is_invite {
        "invite_accept"
    } else {
        "recovery_finish"
    };
    let result = recovery_finish_inner(&s, &h, i).await;
    log_auth_event(method, &result);
    if is_invite && let Err(error) = &result {
        let (outcome, error_code) = studio_core::onboarding::classify_error(error);
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.invite",
            channel = "browser",
            action = "rejected",
            outcome,
            error_code,
            "invite acceptance rejected"
        );
    }
    result
}
async fn recovery_finish_inner(
    s: &AppState,
    h: &HeaderMap,
    i: RecoveryFinish,
) -> AppResult<Response> {
    preauth(s, h, &i.login_token)?;
    let z = ZitadelClient::for_state(s)?;
    let id = segment(&i.subject)?;
    if i.invite {
        // Studio mails every invite code for an invitation of its own; once that invitation
        // is revoked, expired or consumed, its code admits nobody.
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM identity_invitations WHERE issuer=$1 AND subject=$2 \
             AND NOT (CASE WHEN ((projects IS NOT NULL OR tier IS NOT NULL) AND proof_required AND join_token_hash IS NULL) THEN scope_join_token_hash IS NOT NULL ELSE proof_required END) AND revoked_at IS NULL \
             AND (expires_at IS NULL OR expires_at>now()))",
        )
        .bind(&z.config.issuer)
        .bind(&i.subject)
        .fetch_one(&s.pool)
        .await?;
        if !pending {
            return Err(AppError::InvitationLinkDead);
        }
        accept_invite_code(&z, &id, &i.code, &i.password).await?;
    } else {
        z.reset_password(&id, &i.code, &i.password).await?;
        // The password is changed and the code spent: a failure of the email check here, or
        // of the recovery audit entry below, does not fail the reset. A failure to create
        // the session, including the sign-in audit entry inside that step, still answers
        // with its error.
        if let Err(error) = verify_recovered_email(&z, &id, i.email_code).await {
            tracing::warn!(%error, "Email not verified after a completed password reset");
        }
    }
    let session=z.request(HttpMethod::POST,"/v2/sessions",Some(json!({"checks":{"user":{"userId":id},"password":{"password":i.password}},"lifetime":super::identity_sessions::LIFETIME}))).await?;
    // Whatever the link, only the browser that opened a sign-in in the last ten minutes, such
    // as an agent's approval, holds a pending destination; it returns there once.
    let result = complete_at(
        s,
        &z,
        value_string(&session, "/sessionId")?,
        value_string(&session, "/sessionToken")?,
        None,
        &i.login_token,
        Destination::Pending,
    )
    .await;
    if let Err(error) = audit_recovery(s, &z, &i.subject, result.is_ok()).await {
        tracing::warn!(%error, "Audit entry for a completed recovery not written");
    }
    signin::response(result)
}
/// Records a finished recovery for the Studio user `subject` signs in as, if there is one.
async fn audit_recovery(
    s: &AppState,
    z: &ZitadelClient,
    subject: &str,
    signed_in: bool,
) -> AppResult<()> {
    let user = sqlx::query_scalar::<_, Uuid>(
        "SELECT user_id FROM external_identities WHERE issuer=$1 AND subject=$2",
    )
    .bind(&z.config.issuer)
    .bind(subject)
    .fetch_optional(&s.pool)
    .await?;
    let Some(user) = user else {
        return Ok(());
    };
    let outcome = if signed_in { "success" } else { "failure" };
    audit_identity(
        s,
        user,
        "identity.recovery.complete",
        json!({"outcome": outcome}),
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MfaEnroll {
    flow_id: String,
    login_token: String,
}
async fn mfa_enroll(
    State(s): State<AppState>,
    h: HeaderMap,
    Json(i): Json<MfaEnroll>,
) -> AppResult<Response> {
    let result = async {
        preauth(&s, &h, &i.login_token)?;
        let z = ZitadelClient::for_state(&s)?;
        let id:Option<String>=sqlx::query_scalar("SELECT provider_session_id FROM identity_login_flows WHERE id_hash=$1 AND binding_hash=$2 AND expires_at>now()").bind(hash(&i.flow_id)).bind(hash(&i.login_token)).fetch_optional(&s.pool).await?;
        let session = z.get_session(&id.ok_or(AppError::LoginExpired)?).await?;
        let sub = value_string(&session, "/session/factors/user/id")?;
        if session.pointer("/session/factors/password").is_none()
            && session.pointer("/session/factors/intent").is_none()
        {
            return Err(AppError::Unauthorized);
        }
        let result = z
            .request(
                HttpMethod::POST,
                &format!("/v2/users/{}/totp", segment(sub)?),
                Some(json!({})),
            )
            .await?;
        Ok(response(StatusCode::OK, result))
    }
    .await;
    log_auth_event("mfa_enroll", &result);
    result
}

#[cfg(test)]
#[path = "identity_local_tests.rs"]
mod local_account_tests;

#[cfg(test)]
mod token_request_tests {
    use super::*;

    /// A Zitadel whose token endpoint answers every request with `status` and no body.
    async fn zitadel(status: u16) -> ZitadelClient {
        replying(status, "").await
    }

    /// A Zitadel whose token endpoint answers every request with `status` and `body`.
    async fn replying(status: u16, body: &'static str) -> ZitadelClient {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/oauth/v2/token",
            axum::routing::post(
                move || async move { (StatusCode::from_u16(status).unwrap(), body) },
            ),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        ZitadelClient::new(IdentityConfig {
            api_url: url,
            issuer: "http://identity.test".into(),
            service_token_file: PathBuf::new(),
            service_key_file: None,
            client_id: "studio".into(),
            client_secret_file: None,
            org_id: "org".into(),
            project_id: "project".into(),
            hosted: false,
            bootstrap_subject: None,
            setup_token_file: None,
        })
        .unwrap()
    }

    /// The sandbox owner waits out a 503 from Studio and fails a 403 at once. Zitadel
    /// restarting behind its proxy (502-504), failing (its own 500) or answering with no
    /// usable body must therefore reach it as unavailable, as the identity client reads its
    /// service; only Zitadel's refusal (a 4xx) is a refused agent.
    #[tokio::test]
    async fn an_unavailable_token_exchange_is_unavailable_and_a_refusal_is_forbidden() {
        let principal = system_identity::Principal::new("http://identity.test", "agent").unwrap();
        for (status, unavailable) in [
            (502, true),
            (503, true),
            (504, true),
            (500, true),
            // A success with an empty body, which is not the expected JSON.
            (200, true),
            (400, false),
            (403, false),
        ] {
            let error = zitadel(status)
                .await
                .exchange(
                    "actor-token",
                    "exchange-client",
                    "secret",
                    &principal,
                    "project",
                )
                .await
                .unwrap_err();
            assert_eq!(
                matches!(error, AppError::Unavailable(_)),
                unavailable,
                "{status}: {error:?}"
            );
            if !unavailable {
                assert!(matches!(error, AppError::Forbidden), "{status}: {error:?}");
            }
        }
        // Zitadel unreachable: nothing listens on port 1, and no test server is given it.
        let mut unreachable = zitadel(200).await;
        unreachable.config.api_url = "http://127.0.0.1:1".into();
        let error = unreachable
            .exchange(
                "actor-token",
                "exchange-client",
                "secret",
                &principal,
                "project",
            )
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::Unavailable(_)), "{error:?}");
    }

    /// A 200 whose JSON lacks the token is a reply the agent cannot use, as an undecodable
    /// one is: unavailable, which the owner waits out. A token of another type is the
    /// issuer's answer: forbidden, as `system_identity` treats it.
    #[tokio::test]
    async fn a_token_exchange_reply_missing_the_token_is_unavailable_and_another_type_forbidden() {
        let principal = system_identity::Principal::new("http://identity.test", "agent").unwrap();
        for (body, unavailable) in [
            (
                r#"{"token_type":"Bearer","issued_token_type":"urn:ietf:params:oauth:token-type:jwt"}"#,
                true,
            ),
            (
                r#"{"access_token":"token","issued_token_type":"urn:ietf:params:oauth:token-type:jwt"}"#,
                true,
            ),
            (
                r#"{"access_token":"token","token_type":"N_A","issued_token_type":"urn:ietf:params:oauth:token-type:jwt"}"#,
                false,
            ),
            (
                r#"{"access_token":"token","token_type":"Bearer","issued_token_type":"urn:ietf:params:oauth:token-type:access_token"}"#,
                false,
            ),
        ] {
            let error = replying(200, body)
                .await
                .exchange(
                    "actor-token",
                    "exchange-client",
                    "secret",
                    &principal,
                    "project",
                )
                .await
                .unwrap_err();
            if unavailable {
                assert!(
                    matches!(error, AppError::Unavailable(_)),
                    "{body}: {error:?}"
                );
            } else {
                assert!(matches!(error, AppError::Forbidden), "{body}: {error:?}");
            }
        }
    }

    /// Someone finishing sign-in while Zitadel restarts (502-504), fails (500) or answers
    /// with no usable reply is told to try again, not that they are unauthorized. Zitadel's
    /// refusal of the code (a 4xx, such as a replayed or expired code) stays a refusal.
    #[tokio::test]
    async fn a_sign_in_code_exchange_during_an_outage_is_unavailable_and_a_refusal_unauthorized() {
        let form = [("code".to_owned(), "code".to_owned())];
        for (status, body, unavailable) in [
            (502, "", true),
            (503, "", true),
            (504, "", true),
            (500, "", true),
            (200, "", true),
            (200, "{}", true),
            (400, r#"{"error":"invalid_grant"}"#, false),
            (401, "", false),
        ] {
            let error = replying(status, body)
                .await
                .code_token(&form)
                .await
                .unwrap_err();
            if unavailable {
                assert!(
                    matches!(error, AppError::Unavailable(_)),
                    "{status} {body}: {error:?}"
                );
            } else {
                assert!(
                    matches!(error, AppError::Unauthorized),
                    "{status} {body}: {error:?}"
                );
            }
        }
        let token = replying(200, r#"{"id_token":"id-token"}"#)
            .await
            .code_token(&form)
            .await
            .unwrap();
        assert_eq!(token, "id-token");
        let mut unreachable = zitadel(200).await;
        unreachable.config.api_url = "http://127.0.0.1:1".into();
        let error = unreachable.code_token(&form).await.unwrap_err();
        assert!(matches!(error, AppError::Unavailable(_)), "{error:?}");
    }

    /// A failed TLS handshake with Zitadel is a refusal for a sandbox agent, whose owner
    /// would otherwise wait it out, but unavailable for Studio's own calls, where a 401
    /// would make signed-in users look signed out.
    #[test]
    fn a_tls_failure_refuses_an_agent_and_is_unavailable_to_studio() {
        use system_identity::Error::{Failed, InvalidTrust, Rejected, Unavailable};
        let read = |failure, token_for| token_failure(failure, AppError::Forbidden, token_for, "x");
        for token_for in [TokenFor::Studio, TokenFor::Agent] {
            assert!(matches!(
                read(Unavailable, token_for),
                AppError::Unavailable(_)
            ));
            assert!(matches!(read(Failed, token_for), AppError::Unavailable(_)));
            assert!(matches!(read(Rejected, token_for), AppError::Forbidden));
        }
        assert!(matches!(
            read(InvalidTrust, TokenFor::Studio),
            AppError::Unavailable(_)
        ));
        assert!(matches!(
            read(InvalidTrust, TokenFor::Agent),
            AppError::Forbidden
        ));
    }
}

#[cfg(test)]
mod creation_tests {
    #[tokio::test]
    #[ignore = "requires an isolated live Zitadel installation"]
    async fn live_registered_agent_exchange_preserves_issuer_subject_and_lifetime() {
        use super::*;
        let path = env::var("SYSTEM_IDENTITY_TEST_BACKEND").expect("live backend configuration");
        let values: std::collections::HashMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        // SAFETY: this ignored interoperability test runs alone in its process.
        #[allow(unsafe_code)]
        unsafe {
            for name in [
                "SYSTEM_TOKEN_EXCHANGE_CLIENT_ID",
                "SYSTEM_TOKEN_EXCHANGE_CLIENT_SECRET_FILE",
            ] {
                env::set_var(name, &values[name]);
            }
        }
        let config = IdentityConfig {
            api_url: values["STUDIO_ZITADEL_API_URL"].clone(),
            issuer: values["STUDIO_OIDC_ISSUER"].clone(),
            service_key_file: Some(values["STUDIO_ZITADEL_SERVICE_KEY_FILE"].clone().into()),
            service_token_file: PathBuf::new(),
            client_id: values["STUDIO_OIDC_CLIENT_ID"].clone(),
            client_secret_file: None,
            org_id: values["STUDIO_ZITADEL_ORG_ID"].clone(),
            project_id: values["STUDIO_ZITADEL_PROJECT_ID"].clone(),
            hosted: false,
            bootstrap_subject: None,
            setup_token_file: None,
        };
        let client = ZitadelClient::new(config).unwrap();
        let principal = system_identity::Principal::new(
            &client.config.issuer,
            env::var("SYSTEM_IDENTITY_TEST_SUBJECT").expect("registered test agent subject"),
        )
        .unwrap();
        let (_, expiry) = client
            .agent_token(&principal, &client.config.project_id)
            .await
            .expect("agent token exchange");
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        assert!(expiry > now && expiry <= now + 300);
    }
    use super::*;

    #[test]
    fn session_projection_first_success_and_other_errors_never_wait() {
        use futures::FutureExt;

        for expected in [Ok(json!({"sessionId":"created"})), Err(AppError::Forbidden)] {
            let succeeds = expected.is_ok();
            let mut response = Some(expected);
            let result = retry_session_projection(true, || {
                std::future::ready(response.take().expect("only one request"))
            })
            .now_or_never()
            .expect("first success and non-404 errors complete without a timer");
            if succeeds {
                assert_eq!(result.unwrap()["sessionId"], "created");
            } else {
                assert!(matches!(result, Err(AppError::Forbidden)));
            }
        }
    }

    #[test]
    fn accepts_zitadel_callback_user_parameter() {
        let uri = axum::http::Uri::from_static(
            "/auth/providers/callback?flow=flow&id=intent&token=opaque&user=linked-user",
        );
        let query = axum::extract::Query::<ProviderCallback>::try_from_uri(&uri).unwrap();
        assert_eq!(query.user_id.as_deref(), Some("linked-user"));
    }
    #[test]
    fn dedicated_jwks_rejects_conflicting_key_metadata_and_duplicate_ids() {
        let key = json!({"kty":"RSA","kid":"test-key","n":"AQAB","e":"AQAB","alg":"RS256","use":"sig","key_ops":["verify"]});
        let set =
            |keys: Vec<Value>| serde_json::from_value::<JwkSet>(json!({"keys":keys})).unwrap();
        assert!(verification_key(&set(vec![key.clone()]), "test-key", Algorithm::RS256).is_ok());
        assert!(matches!(
            verification_key(
                &set(vec![key.clone(), key.clone()]),
                "test-key",
                Algorithm::RS256
            ),
            Err(AppError::Unauthorized)
        ));
        for (field, value) in [
            ("use", json!("enc")),
            ("key_ops", json!(["sign"])),
            ("alg", json!("RS512")),
        ] {
            let mut invalid = key.clone();
            invalid[field] = value;
            assert!(
                matches!(
                    verification_key(&set(vec![invalid]), "test-key", Algorithm::RS256),
                    Err(AppError::Unauthorized)
                ),
                "must reject conflicting {field}"
            );
        }
    }
    #[tokio::test]
    async fn federation_retries_only_new_user_session_projection_not_found() -> anyhow::Result<()> {
        use std::{
            io::Write,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let failures = Arc::new(AtomicUsize::new(2));
        let status = Arc::new(AtomicUsize::new(404));
        let count = calls.clone();
        let fail = failures.clone();
        let code = status.clone();
        let app = Router::new().route(
            "/v2/sessions",
            axum::routing::post(move |Json(body): Json<Value>| {
                let count = count.clone();
                let fail = fail.clone();
                let code = code.clone();
                async move {
                    assert_eq!(body["checks"]["user"]["userId"], "exact-created-subject");
                    assert_eq!(body["checks"]["idpIntent"]["idpIntentId"], "exact-intent");
                    assert_eq!(
                        body["checks"]["idpIntent"]["idpIntentToken"],
                        "disposable-proof"
                    );
                    let call = count.fetch_add(1, Ordering::SeqCst);
                    if call < fail.load(Ordering::SeqCst) {
                        return (
                            StatusCode::from_u16(code.load(Ordering::SeqCst) as u16).unwrap(),
                            Json(json!({})),
                        );
                    }
                    (
                        StatusCode::CREATED,
                        Json(json!({"sessionId":"created-session"})),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let mut credential = tempfile::NamedTempFile::new()?;
        writeln!(credential, "disposable-mock-token-no-provider-authority")?;
        let z = ZitadelClient::new(IdentityConfig {
            api_url: format!("http://{address}"),
            issuer: format!("http://{address}"),
            service_token_file: credential.path().into(),
            service_key_file: None,
            client_id: "fixture".into(),
            client_secret_file: None,
            org_id: "fixture".into(),
            project_id: String::new(),
            hosted: false,
            bootstrap_subject: None,
            setup_token_file: None,
        })?;
        assert_eq!(
            external_session(
                &z,
                "exact-created-subject",
                "exact-intent",
                "disposable-proof",
                true
            )
            .await?["sessionId"],
            "created-session"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "new subject can wait for its provider read projection"
        );
        calls.store(0, Ordering::SeqCst);
        assert!(matches!(
            external_session(
                &z,
                "exact-created-subject",
                "exact-intent",
                "disposable-proof",
                false
            )
            .await,
            Err(AppError::NotFound)
        ));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "existing-user denial is final"
        );
        calls.store(0, Ordering::SeqCst);
        status.store(403, Ordering::SeqCst);
        assert!(matches!(
            external_session(
                &z,
                "exact-created-subject",
                "exact-intent",
                "disposable-proof",
                true
            )
            .await,
            Err(AppError::Forbidden)
        ));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "provider authorization denial is final even after creation"
        );
        calls.store(0, Ordering::SeqCst);
        status.store(404, Ordering::SeqCst);
        failures.store(usize::MAX, Ordering::SeqCst);
        assert!(matches!(
            external_session(
                &z,
                "exact-created-subject",
                "exact-intent",
                "disposable-proof",
                true
            )
            .await,
            Err(AppError::NotFound)
        ));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            5,
            "read-projection retries have a fixed bound"
        );
        server.abort();
        Ok(())
    }
    #[test]
    fn a_person_without_a_given_name_is_named_by_their_address() {
        let email = "cloak+1119@example.test";
        for missing in [None, Some(""), Some("   ")] {
            assert_eq!(member_name(missing, email), "cloak+1119", "{missing:?}");
        }
        assert_eq!(member_name(Some("Ada Lovelace"), email), "Ada Lovelace");
        assert_eq!(member_name(Some("  Ada  "), email), "Ada");
    }
    #[test]
    fn federation_fills_missing_display_names_without_changing_identity_authority() {
        let human = json!({"profile":{"displayName":"External fixture"},"email":{"email":"fixture@example.test","isVerified":false},"idpLinks":[{"idpId":"exact-provider","userId":"exact-subject"}]});
        let (path, created) = external_creation(
            &json!({"createUser":{"organizationId":"foreign","human":human.clone()}}),
            "configured-org",
        )
        .unwrap();
        assert_eq!(path, "/v2/users/new");
        assert_eq!(created["organizationId"], "configured-org");
        assert_eq!(created["human"]["profile"]["givenName"], "External fixture");
        assert_eq!(created["human"]["profile"]["familyName"], "User");
        assert_eq!(created["human"]["email"], human["email"]);
        assert_eq!(
            created["human"]["idpLinks"][0]["idpId"],
            human["idpLinks"][0]["idpId"]
        );
        assert_eq!(
            created["human"]["idpLinks"][0]["userId"],
            human["idpLinks"][0]["userId"]
        );
        assert_eq!(
            created["human"]["idpLinks"][0]["userName"],
            "External fixture"
        );
        let original = json!({"profile":{"givenName":"Original","familyName":"Name"},"email":{"isVerified":false},"idpLinks":[{"idpId":"provider","userId":"subject","userName":"Original link name"}]});
        let (path, legacy) =
            external_creation(&json!({"addHumanUser":original.clone()}), "configured-org").unwrap();
        assert_eq!(path, "/v2/users/human");
        assert_eq!(legacy["profile"], original["profile"]);
        assert_eq!(legacy["email"], original["email"]);
        assert_eq!(legacy["idpLinks"], original["idpLinks"]);
        let (_, bounded) = external_creation(
            &json!({"createUser":{"human":{"profile":{"displayName":"界".repeat(250)}}}}),
            "configured-org",
        )
        .unwrap();
        assert_eq!(
            bounded["human"]["profile"]["givenName"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            200
        );
        for invalid in [
            json!({"createUser":{"machine":{}}}),
            json!({"createUser":{"human":{"profile":false}}}),
            json!({"addHumanUser":{"profile":{"givenName":7}}}),
            json!({"addHumanUser":{"idpLinks":[{"userName":false}]}}),
        ] {
            assert!(matches!(
                external_creation(&invalid, "configured-org"),
                Err(AppError::Unauthorized)
            ));
        }
    }
    #[test]
    fn federation_accepts_current_and_legacy_create_user_responses() {
        assert_eq!(
            created_subject(&json!({"id":"current-user"})).unwrap(),
            "current-user"
        );
        assert_eq!(
            created_subject(&json!({"userId":"legacy-user"})).unwrap(),
            "legacy-user"
        );
        for value in [json!({}), json!({"id":null}), json!({"id":""})] {
            assert!(matches!(
                created_subject(&value),
                Err(AppError::Unauthorized)
            ));
        }
    }
}

#[cfg(test)]
mod recovery_email_tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    /// A Zitadel holding one member whose email is VERIFIED; it records each user call.
    async fn member(
        verified: bool,
    ) -> (
        ZitadelClient,
        Arc<Mutex<Vec<String>>>,
        tempfile::NamedTempFile,
    ) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let app = axum::Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri, body: String| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(format!("{method} {} {body}", uri.path()));
                match (method.as_str(), uri.path()) {
                    ("GET", "/v2/users/member") => Json(json!({"user":{"userId":"member","human":{"email":{"email":"member@example.test","isVerified":verified}}}})).into_response(),
                    ("POST", "/v2/users/member/email/send") => Json(json!({"verificationCode":"issued-email-code"})).into_response(),
                    ("POST", "/v2/users/member/email/verify") if body.contains("expired") => (StatusCode::BAD_REQUEST, Json(json!({"code":3,"message":"Code is expired"}))).into_response(),
                    _ => Json(json!({})).into_response(),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut credential = tempfile::NamedTempFile::new().unwrap();
        writeln!(credential, "disposable-mock-token-no-provider-authority").unwrap();
        let z = ZitadelClient::new(IdentityConfig {
            api_url: format!("http://{address}"),
            issuer: format!("http://{address}"),
            service_token_file: credential.path().into(),
            service_key_file: None,
            client_id: "fixture".into(),
            client_secret_file: None,
            org_id: "fixture".into(),
            project_id: String::new(),
            hosted: false,
            bootstrap_subject: None,
            setup_token_file: None,
        })
        .unwrap();
        (z, calls, credential)
    }

    #[tokio::test]
    async fn a_recovery_verifies_an_unverified_email_with_a_fresh_code() {
        let (z, calls, _credential) = member(false).await;
        verify_recovered_email(&z, "member", None).await.unwrap();
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        assert!(
            calls[1].starts_with("POST /v2/users/member/email/send")
                && calls[1].contains("returnCode")
        );
        assert!(
            calls[2].starts_with("POST /v2/users/member/email/verify")
                && calls[2].contains("issued-email-code")
        );
    }

    #[tokio::test]
    async fn a_verified_email_is_left_alone_and_an_invitation_uses_its_own_code() {
        let (z, calls, _credential) = member(true).await;
        verify_recovered_email(&z, "member", None).await.unwrap();
        assert_eq!(
            calls.lock().unwrap().clone(),
            vec!["GET /v2/users/member ".to_string()]
        );
        calls.lock().unwrap().clear();
        verify_recovered_email(&z, "member", Some("invitation-email-code".into()))
            .await
            .unwrap();
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0].starts_with("POST /v2/users/member/email/verify")
                && calls[0].contains("invitation-email-code")
        );
    }

    #[tokio::test]
    async fn an_expired_invitation_email_code_falls_back_to_a_fresh_code() {
        let (z, calls, _credential) = member(false).await;
        verify_recovered_email(&z, "member", Some("expired-invitation-code".into()))
            .await
            .unwrap();
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 4);
        assert!(
            calls[3].starts_with("POST /v2/users/member/email/verify")
                && calls[3].contains("issued-email-code")
        );
    }
}

#[cfg(test)]
mod active_role_cache_tests {
    use super::*;
    use axum::{
        Json, Router,
        http::StatusCode,
        routing::{get, post},
    };
    use std::io::Write;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    #[test]
    fn provider_verification_fresh_respects_30s_window() {
        let now = chrono::Utc::now();
        assert!(!provider_verification_fresh(None, now));
        assert!(provider_verification_fresh(Some(now), now));
        assert!(provider_verification_fresh(
            Some(now - chrono::Duration::seconds(29)),
            now
        ));
        assert!(!provider_verification_fresh(
            Some(now - chrono::Duration::seconds(30)),
            now
        ));
        assert!(!provider_verification_fresh(
            Some(now - chrono::Duration::seconds(60)),
            now
        ));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_active_skips_zitadel_role_sync_when_warm_and_refreshes_when_stale_or_invalidated()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("active_role_cache", |pool| async move {
            let state = crate::auth::identity_tests::state(pool.clone()).await?;
            let grant_calls = Arc::new(AtomicUsize::new(0));
            let session_calls = Arc::new(AtomicUsize::new(0));
            let user_calls = Arc::new(AtomicUsize::new(0));
            let session_valid = Arc::new(AtomicBool::new(true));

            let gc = grant_calls.clone();
            let sc = session_calls.clone();
            let uc = user_calls.clone();
            let sv = session_valid.clone();
            let app = Router::new()
                .route(
                    "/management/v1/users/grants/_search",
                    post(move || {
                        let gc = gc.clone();
                        async move {
                            gc.fetch_add(1, Ordering::SeqCst);
                            Json(json!({
                                "result": [{
                                    "userId": "hosted-subject",
                                    "projectId": "project",
                                    "state": "USER_GRANT_STATE_ACTIVE",
                                    "roleKeys": ["tenant_member"]
                                }]
                            }))
                        }
                    }),
                )
                .route(
                    "/v2/sessions/prov-sess",
                    get(move || {
                        let sc = sc.clone();
                        let sv = sv.clone();
                        async move {
                            sc.fetch_add(1, Ordering::SeqCst);
                            if sv.load(Ordering::SeqCst) {
                                let expires = (chrono::Utc::now() + chrono::Duration::hours(1))
                                    .to_rfc3339();
                                (
                                    StatusCode::OK,
                                    Json(json!({
                                        "session": {
                                            "id": "prov-sess",
                                            "expirationDate": expires,
                                            "factors": { "user": { "id": "hosted-subject" } }
                                        }
                                    })),
                                )
                            } else {
                                (StatusCode::NOT_FOUND, Json(json!({})))
                            }
                        }
                    }),
                )
                .route(
                    "/v2/users/hosted-subject",
                    get(move || {
                        let uc = uc.clone();
                        async move {
                            uc.fetch_add(1, Ordering::SeqCst);
                            Json(json!({
                                "user": {
                                    "userId": "hosted-subject",
                                    "state": "USER_STATE_ACTIVE"
                                }
                            }))
                        }
                    }),
                );

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?;
            let server = tokio::spawn(async move { axum::serve(listener, app).await });
            let mut credential = tempfile::NamedTempFile::new()?;
            writeln!(credential, "disposable-mock-token")?;
            let z = ZitadelClient::new(IdentityConfig {
                api_url: format!("http://{address}"),
                issuer: format!("http://{address}"),
                service_token_file: credential.path().into(),
                service_key_file: None,
                client_id: "fixture".into(),
                client_secret_file: None,
                org_id: "fixture".into(),
                project_id: "project".into(),
                hosted: true,
                bootstrap_subject: None,
                setup_token_file: None,
            })?;

            let owner = Uuid::new_v4();
            let user = Uuid::new_v4();
            for id in [owner, user] {
                sqlx::query("INSERT INTO users(id,name) VALUES($1,'Role cache test')")
                    .bind(id)
                    .execute(&pool)
                    .await?;
            }
            let org = state.authz.bootstrap_org(owner).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)")
                .bind(org)
                .bind(user)
                .execute(&pool)
                .await?;
            let identity_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO external_identities(id,user_id,issuer,subject,recovery) \
                 VALUES($1,$2,$3,'hosted-subject',false)",
            )
            .bind(identity_id)
            .bind(user)
            .bind(&z.config.issuer)
            .execute(&pool)
            .await?;
            let session_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO browser_sessions(id,user_id,identity_id,session_hash,csrf_token,login_kind,expires_at,provider_session_id,provider_verified_at) \
                 VALUES($1,$2,$3,'warm-hash','csrf','oidc',now()+interval '1 hour','prov-sess',now())",
            )
            .bind(session_id)
            .bind(user)
            .bind(identity_id)
            .execute(&pool)
            .await?;

            let make_row = |verified_at: Option<chrono::DateTime<chrono::Utc>>, active_member: bool| {
                ActiveSessionRow {
                    id: session_id,
                    user_id: user,
                    provider_session_id: Some("prov-sess".into()),
                    provider_verified_at: verified_at,
                    subject: Some("hosted-subject".into()),
                    issuer: Some(z.config.issuer.clone()),
                    has_active_membership: active_member,
                }
            };

            // Warm requests within 30s must make 0 Zitadel calls.
            for _ in 0..5 {
                assert!(
                    active_in(&state, &z, make_row(Some(chrono::Utc::now()), true), true, Some(org))
                        .await?
                );
            }
            assert_eq!(grant_calls.load(Ordering::SeqCst), 0);
            assert_eq!(session_calls.load(Ordering::SeqCst), 0);
            assert_eq!(user_calls.load(Ordering::SeqCst), 0);

            // Stale (>30s) request refreshes role sync and session check, and re-warms DB.
            let stale = chrono::Utc::now() - chrono::Duration::seconds(31);
            assert!(active_in(&state, &z, make_row(Some(stale), true), true, Some(org)).await?);
            assert_eq!(grant_calls.load(Ordering::SeqCst), 1);
            assert_eq!(session_calls.load(Ordering::SeqCst), 1);
            assert_eq!(user_calls.load(Ordering::SeqCst), 1);
            state.authz.check(user, org, org, "read").await?;

            // Re-read provider_verified_at from DB and verify next request is warm again.
            let refreshed: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
                "SELECT provider_verified_at FROM browser_sessions WHERE id=$1",
            )
            .bind(session_id)
            .fetch_one(&pool)
            .await?;
            assert!(provider_verification_fresh(refreshed, chrono::Utc::now()));
            assert!(active_in(&state, &z, make_row(refreshed, true), true, Some(org)).await?);
            assert_eq!(grant_calls.load(Ordering::SeqCst), 1);

            // Invalidated (None) + revoked provider session must re-check and fail closed.
            session_valid.store(false, Ordering::SeqCst);
            assert!(!active_in(&state, &z, make_row(None, true), true, Some(org)).await?);
            assert_eq!(grant_calls.load(Ordering::SeqCst), 2);
            let cleared: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
                "SELECT provider_verified_at FROM browser_sessions WHERE id=$1",
            )
            .bind(session_id)
            .fetch_one(&pool)
            .await?;
            assert!(cleared.is_none());

            // Inactive membership fails immediately without calling Zitadel.
            assert!(!active_in(&state, &z, make_row(None, false), true, Some(org)).await?);
            assert_eq!(grant_calls.load(Ordering::SeqCst), 2);

            server.abort();
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod password_login_and_invite_copy_tests {
    use super::*;

    #[test]
    fn password_login_412_no_password_set_maps_to_generic_invalid_credentials() {
        let body = br#"{"code":9,"message":"User has not set a password (COMMAND-3nJ4t)","details":[{"id":"COMMAND-3nJ4t"}]}"#;
        for status in [400, 403, 404, 409, 412] {
            let err = identity_failure(IdentityRequestKind::PasswordLogin, status, body);
            match err {
                AppError::Invalid(message) => {
                    assert_eq!(message, "The email or password is incorrect.");
                    assert!(!message.to_lowercase().contains("hamster"));
                    assert!(!message.to_lowercase().contains("oidc"));
                }
                other => panic!("expected AppError::Invalid for status {status}, got {other:?}"),
            }
        }
        assert!(matches!(
            identity_failure(IdentityRequestKind::PasswordLogin, 503, b""),
            AppError::Unavailable(_)
        ));
    }

    #[test]
    fn hosted_invite_copy_directs_to_tryhamster_without_local_auth_toggle() {
        let hosted = password_invitations_disabled_message(true);
        assert!(hosted.contains("tryhamster.dev"));
        assert!(hosted.contains("existing account"));
        assert!(!hosted.contains("enable local authentication"));

        let local = password_invitations_disabled_message(false);
        assert_eq!(local, PRIVATE_PASSWORD_INVITATIONS_DISABLED);
    }
}
