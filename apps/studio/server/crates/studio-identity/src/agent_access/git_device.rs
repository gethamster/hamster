//! The device sign-in for a member's Git credential (OAuth 2.0 device authorization grant,
//! RFC 8628), for a machine with no browser: an SSH box or a container. The Git helper asks
//! `/oauth/device_authorization` for a code, prints the short user code and the address of
//! `/device`, and polls `/oauth/token`. The member opens that address in a browser elsewhere,
//! signs in, checks the code and the machine, and approves. The machine then gets the same
//! `hog_` Git token, with the same 30-day life, as the browser sign-in.
use super::{
    git_connections::{BROWSER_LIFE_DAYS, Ceiling, Issue, insert, new_token},
    oauth::oauth_error,
    *,
};
use crate::auth::CurrentUser;
use axum::{
    Form,
    extract::{FromRequest, Query, Request},
    response::{IntoResponse, Redirect, Response},
};
use serde_json::{Value, json};

/// The grant type a polling machine sends to `/oauth/token`.
pub(super) const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// How long a code waits for the member, and the least time between two polls.
const LIFE_SECONDS: i64 = 600;
const INTERVAL_SECONDS: i32 = 5;
/// Consonants only, so a code spells no word and reads the same in any case (RFC 8628 §6.1).
const USER_CODE_ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";
const USER_CODE_LENGTH: usize = 8;
/// Most open device requests across the instance; more get `slow_down` until some end.
const OPEN_MAX: i64 = 1000;
const NOT_FOUND: &str =
    "This code is wrong or has expired. Run Git again on that machine to get a new code.";

/// `XXXXXXXX` from the member's input: case, spaces and the dash do not matter.
fn normalize(code: &str) -> Option<String> {
    let code: String = code
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.len() == USER_CODE_LENGTH && code.bytes().all(|b| USER_CODE_ALPHABET.contains(&b)))
        .then_some(code)
}
fn display(code: &str) -> String {
    format!("{}-{}", &code[..4], &code[4..])
}
fn user_code() -> AppResult<String> {
    let mut code = String::with_capacity(USER_CODE_LENGTH);
    while code.len() < USER_CODE_LENGTH {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes)
            .map_err(|_| AppError::Unavailable("Git access is unavailable. Try again.".into()))?;
        // 20 divides 240: drawing again above it keeps each letter uniform.
        for byte in bytes.into_iter().filter(|b| *b < 240) {
            if code.len() < USER_CODE_LENGTH {
                code.push(USER_CODE_ALPHABET[usize::from(byte % 20)] as char);
            }
        }
    }
    Ok(code)
}
fn verification_uri(state: &AppState) -> String {
    format!("{}/device", state.config.origin())
}

/// Unrecognized parameters are ignored, as RFC 6749 requires.
#[derive(Deserialize)]
pub(super) struct DeviceRequest {
    client_id: String,
    scope: Option<String>,
    resource: Option<String>,
    /// The machine the Git helper runs on, shown on the approval page.
    label: Option<String>,
}

/// `POST /oauth/device_authorization`: a new device code and user code for the Git helper.
pub(super) async fn authorization(State(state): State<AppState>, request: Request) -> Response {
    match authorization_inner(&state, request).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}
async fn authorization_inner(state: &AppState, request: Request) -> AppResult<Response> {
    let address = studio_core::http::client_address(&request).map(|ip| ip.to_string());
    let Ok(Form(input)) = Form::<DeviceRequest>::from_request(request, state).await else {
        return Ok(oauth_error("invalid_request"));
    };
    if input.client_id != registration::GIT_CLIENT_ID {
        return Ok(oauth_error("invalid_client"));
    }
    if input
        .resource
        .as_ref()
        .is_some_and(|r| *r != git_oauth::resource(state))
    {
        return Ok(oauth_error("invalid_target"));
    }
    let Some(ceiling) = Ceiling::from_scope(input.scope.as_deref()) else {
        return Ok(oauth_error("invalid_scope"));
    };
    let label = input
        .label
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    if label.is_some_and(|l| l.chars().count() > 120 || l.chars().any(char::is_control)) {
        return Ok(oauth_error("invalid_request"));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("DELETE FROM git_device_codes WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM git_device_codes")
        .fetch_one(&mut *tx)
        .await?;
    if open >= OPEN_MAX {
        return Ok(oauth_error("slow_down"));
    }
    let device_code = random()?;
    let code = user_code()?;
    sqlx::query("INSERT INTO git_device_codes(device_code_hash,user_code_hash,client_id,ceiling,label,requested_address,expires_at,interval_seconds) VALUES($1,$2,$3,$4,$5,$6,now()+make_interval(secs=>$7::double precision),$8)")
        .bind(hash(&device_code)).bind(hash(&code)).bind(&input.client_id).bind(ceiling.as_str())
        .bind(label).bind(address).bind(LIFE_SECONDS as f64).bind(INTERVAL_SECONDS)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    let uri = verification_uri(state);
    let shown = display(&code);
    Ok(Json(json!({
        "device_code":device_code,"user_code":shown,"verification_uri":uri,
        "verification_uri_complete":format!("{uri}?user_code={shown}"),
        "expires_in":LIFE_SECONDS,"interval":INTERVAL_SECONDS
    }))
    .into_response())
}

/// `/oauth/token` with the device grant: pending, too fast, denied, expired, or the token.
pub(super) async fn token(
    state: &AppState,
    client_id: &str,
    device_code: &str,
) -> AppResult<Response> {
    if client_id != registration::GIT_CLIENT_ID {
        return Ok(oauth_error("invalid_client"));
    }
    if device_code.len() != 43 {
        return Ok(oauth_error("invalid_grant"));
    }
    let key = hash(device_code);
    let mut tx = state.pool.begin().await?;
    let row: Option<(bool, bool, Option<Uuid>, bool)> = sqlx::query_as("SELECT expires_at<=now(),denied_at IS NOT NULL,connection_id,polled_at IS NOT NULL AND polled_at>now()-make_interval(secs=>interval_seconds) FROM git_device_codes WHERE device_code_hash=$1 AND client_id=$2 FOR UPDATE")
        .bind(&key).bind(client_id).fetch_optional(&mut *tx).await?;
    let Some((expired, denied, connection, too_fast)) = row else {
        return Ok(oauth_error("invalid_grant"));
    };
    if expired || denied {
        sqlx::query("DELETE FROM git_device_codes WHERE device_code_hash=$1")
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(oauth_error(if expired {
            "expired_token"
        } else {
            "access_denied"
        }));
    }
    let Some(connection) = connection else {
        // RFC 8628 §3.5: a client that polls faster than the interval waits 5 seconds more.
        let code = if too_fast {
            sqlx::query("UPDATE git_device_codes SET interval_seconds=least(interval_seconds+5,60),polled_at=now() WHERE device_code_hash=$1")
                .bind(&key).execute(&mut *tx).await?;
            "slow_down"
        } else {
            sqlx::query("UPDATE git_device_codes SET polled_at=now() WHERE device_code_hash=$1")
                .bind(&key)
                .execute(&mut *tx)
                .await?;
            "authorization_pending"
        };
        tx.commit().await?;
        return Ok(oauth_error(code));
    };
    sqlx::query("DELETE FROM git_device_codes WHERE device_code_hash=$1")
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    let credential = new_token()?;
    let issued: Option<(i64, String)> = sqlx::query_as("UPDATE git_connections c SET token_hash=$2 FROM users u WHERE c.id=$1 AND u.id=c.actor_id AND u.active AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NULL RETURNING floor(extract(epoch FROM c.expires_at-now()))::bigint,c.ceiling")
        .bind(connection).bind(hash(&credential)).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    let Some((remaining, ceiling)) = issued else {
        return Ok(oauth_error("access_denied"));
    };
    let scope = Ceiling::parse(&ceiling).unwrap_or(Ceiling::Read).scope();
    Ok(Json(json!({"access_token":credential,"token_type":"Bearer","expires_in":remaining,"scope":scope})).into_response())
}

#[derive(Deserialize)]
pub(super) struct PageQuery {
    user_code: Option<String>,
}

/// `GET /device`, the address the machine prints: sign in first, then the approval page.
pub(super) async fn page(
    user: Result<CurrentUser, AppError>,
    Query(query): Query<PageQuery>,
) -> AppResult<Response> {
    let code = query
        .user_code
        .as_deref()
        .and_then(normalize)
        .map(|c| display(&c));
    match user {
        Ok(_) => {}
        Err(AppError::Unauthorized) => {
            let here = code.as_ref().map_or_else(
                || "/device".to_owned(),
                |code| format!("/device?user_code={code}"),
            );
            let next: String = url::form_urlencoded::byte_serialize(here.as_bytes()).collect();
            return Ok(Redirect::to(&format!("/auth/login?next={next}")).into_response());
        }
        Err(error) => return Err(error),
    }
    // The fragment keeps the code out of asset requests and referrers.
    let fragment = code.map_or_else(String::new, |code| format!("#user_code={code}"));
    Ok(Redirect::to(&format!("/git-device{fragment}")).into_response())
}

/// An open request as the approval page reads it: ceiling, machine, address, age, time left.
type OpenRequest = (String, Option<String>, Option<String>, i64, i64);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Lookup {
    user_code: String,
}

/// The open request a user code names, for the approval page: the machine, the access it
/// asks for and where it asked from. Wrong codes count against the member, so nobody can
/// try codes until one matches.
pub(super) async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(input): Query<Lookup>,
) -> AppResult<Json<Value>> {
    if !crate::auth::limits::admit_device_lookup(user.user_id) {
        return Err(AppError::Invalid(
            "Too many codes were tried. Wait a minute, then try again.".into(),
        ));
    }
    let code = normalize(&input.user_code).ok_or_else(|| AppError::Invalid(NOT_FOUND.into()))?;
    let row: Option<OpenRequest> = sqlx::query_as("SELECT ceiling,label,requested_address,floor(extract(epoch FROM now()-created_at))::bigint,floor(extract(epoch FROM expires_at-now()))::bigint FROM git_device_codes WHERE user_code_hash=$1 AND expires_at>now() AND connection_id IS NULL AND denied_at IS NULL")
        .bind(hash(&code)).fetch_optional(&state.pool).await?;
    let Some((ceiling, label, address, age, remaining)) = row else {
        return Err(AppError::Invalid(NOT_FOUND.into()));
    };
    let identity=sqlx::query("SELECT s.csrf_token,u.name FROM browser_sessions s JOIN users u ON u.id=s.user_id WHERE s.id=$1 AND s.user_id=$2 AND s.expires_at>now()")
        .bind(user.session_id).bind(user.user_id).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    Ok(Json(json!({
        "userCode":display(&code),"userName":identity.get::<String,_>("name"),
        "csrfToken":identity.get::<String,_>("csrf_token"),
        "git":{"ceiling":ceiling,"label":label,"instance":state.config.origin(),"days":BROWSER_LIFE_DAYS},
        "requestedFrom":address,"requestedSecondsAgo":age,"expiresInSeconds":remaining
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Decision {
    user_code: String,
    approve: bool,
}

/// The member approves or denies the request. Approving makes the Git connection now; the
/// machine's next poll receives its token.
pub(super) async fn decide(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Decision>,
) -> AppResult<Json<Value>> {
    let code = normalize(&input.user_code).ok_or_else(|| AppError::Invalid(NOT_FOUND.into()))?;
    let mut tx = state.pool.begin().await?;
    let row: Option<(String, String, Option<String>)> = sqlx::query_as("SELECT device_code_hash,ceiling,label FROM git_device_codes WHERE user_code_hash=$1 AND expires_at>now() AND connection_id IS NULL AND denied_at IS NULL FOR UPDATE")
        .bind(hash(&code)).fetch_optional(&mut *tx).await?;
    let Some((key, ceiling, machine)) = row else {
        return Err(AppError::Invalid(NOT_FOUND.into()));
    };
    if !input.approve {
        sqlx::query("UPDATE git_device_codes SET denied_at=now() WHERE device_code_hash=$1")
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(Json(json!({"status":"denied"})));
    }
    let label = machine.map_or_else(|| "Git".to_owned(), |m| format!("Git on {m}"));
    let label: String = label.chars().take(120).collect();
    let id = insert(
        &state,
        &mut tx,
        &Issue {
            user: user.user_id,
            label: &label,
            ceiling: Ceiling::parse(&ceiling).unwrap_or(Ceiling::Read),
            days: BROWSER_LIFE_DAYS,
            issued_by: "device",
            client_id: Some(registration::GIT_CLIENT_ID),
        },
        None,
    )
    .await
    .map_err(|error| match error {
        AppError::Forbidden => AppError::Invalid(
            "You can't read Git in any project yet. Ask a project admin for Read Git.".into(),
        ),
        other => other,
    })?;
    sqlx::query("UPDATE git_device_codes SET connection_id=$2 WHERE device_code_hash=$1")
        .bind(&key)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"status":"approved","label":label})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[test]
    fn user_codes_are_consonants_in_two_groups() -> anyhow::Result<()> {
        for _ in 0..200 {
            let code = user_code()?;
            assert_eq!(normalize(&code).as_deref(), Some(code.as_str()));
            let shown = display(&code);
            assert_eq!(shown.len(), 9);
            assert_eq!(&shown[4..5], "-");
        }
        assert_eq!(normalize("bcdf-ghjk").as_deref(), Some("BCDFGHJK"));
        assert_eq!(normalize(" BCDF GHJK ").as_deref(), Some("BCDFGHJK"));
        assert_eq!(normalize("BCDF-GHJA"), None);
        assert_eq!(normalize("BCDF-GHJ"), None);
        assert_eq!(normalize("BCDF-GHJKL"), None);
        Ok(())
    }

    async fn body(response: Response) -> anyhow::Result<(StatusCode, Value)> {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 65536).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }
    async fn ask(state: &AppState, form: &str) -> anyhow::Result<(StatusCode, Value)> {
        let request = Request::builder()
            .method("POST")
            .uri("/oauth/device_authorization")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(form.to_owned()))?;
        body(authorization(State(state.clone()), request).await).await
    }
    async fn poll(state: &AppState, device_code: &str) -> anyhow::Result<Value> {
        Ok(
            body(token(state, registration::GIT_CLIENT_ID, device_code).await?)
                .await?
                .1,
        )
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
    async fn postgres_device_sign_in_gives_a_headless_machine_a_git_token() -> anyhow::Result<()> {
        studio_db::test_util::isolated("git_device", |pool| async move {
            let state = crate::auth::identity_tests::state(pool.clone()).await?;
            let (owner, member) = (Uuid::new_v4(), Uuid::new_v4());
            for (id, name) in [(owner, "Owner"), (member, "Member")] {
                sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)").bind(id).bind(name).bind(format!("{id}@example.test")).execute(&pool).await?;
            }
            let org = state.authz.bootstrap_org(owner).await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Device fixture','device-fixture')").bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)").bind(project).bind(org).bind(owner).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(org).bind(member).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','manual' FROM authz_roles WHERE org_id=$2 AND tier=2").bind(Uuid::new_v4()).bind(org).bind(project).bind(member).execute(&pool).await?;
            let resource = format!("{}/git", state.config.origin());
            let user = CurrentUser { user_id: member, session_id: Uuid::new_v4() };

            // Only the Git helper may ask, only for the Git resource and a Git scope.
            assert_eq!(ask(&state, "client_id=dcr_other&scope=git:write").await?.1["error"], "invalid_client");
            assert_eq!(ask(&state, "client_id=hamster-git&resource=https://elsewhere.test/git").await?.1["error"], "invalid_target");
            assert_eq!(ask(&state, "client_id=hamster-git&scope=system:access").await?.1["error"], "invalid_scope");

            let form = format!("client_id=hamster-git&scope=git:write&resource={}&label=build-box", url::form_urlencoded::byte_serialize(resource.as_bytes()).collect::<String>());
            let (status, issued) = ask(&state, &form).await?;
            assert_eq!(status, StatusCode::OK, "{issued}");
            assert_eq!(issued["interval"], 5);
            assert_eq!(issued["expires_in"], 600);
            assert_eq!(issued["verification_uri"], format!("{}/device", state.config.origin()));
            let device_code = issued["device_code"].as_str().unwrap().to_owned();
            let shown = issued["user_code"].as_str().unwrap().to_owned();
            assert_eq!(issued["verification_uri_complete"], format!("{}/device?user_code={shown}", state.config.origin()));

            // Waiting, then polling too fast, which adds five seconds to the interval.
            assert_eq!(poll(&state, &device_code).await?["error"], "authorization_pending");
            assert_eq!(poll(&state, &device_code).await?["error"], "slow_down");
            let interval: i32 = sqlx::query_scalar("SELECT interval_seconds FROM git_device_codes").fetch_one(&pool).await?;
            assert_eq!(interval, 10);

            // The member types the code in lower case with spaces; approving makes the connection.
            let typed = shown.to_lowercase().replace('-', " ");
            let decided = decide(State(state.clone()), user, Json(Decision { user_code: typed, approve: true })).await?.0;
            assert_eq!(decided, json!({"status":"approved","label":"Git on build-box"}));
            let again = decide(State(state.clone()), user, Json(Decision { user_code: shown.clone(), approve: true })).await;
            assert!(matches!(again, Err(AppError::Invalid(_))), "a code is approved once");

            let granted = poll(&state, &device_code).await?;
            let token = granted["access_token"].as_str().unwrap();
            assert!(crate::agent_access::is_git_token(token), "{granted}");
            assert_eq!(granted["scope"], "git:write");
            assert!(granted["expires_in"].as_i64().unwrap() > 29 * 86400);
            let (label, issued_by, client): (String, String, Option<String>) = sqlx::query_as("SELECT label,issued_by,client_id FROM git_connections WHERE actor_id=$1").bind(member).fetch_one(&pool).await?;
            assert_eq!((label.as_str(), issued_by.as_str(), client.as_deref()), ("Git on build-box", "device", Some("hamster-git")));
            let member_found = crate::agent_access::authenticate_git_token(&state, token, None, "read").await?;
            assert_eq!(member_found.map(|m| m.user), Some(member));
            // The device code works once.
            assert_eq!(poll(&state, &device_code).await?["error"], "invalid_grant");

            // A denied request ends with access_denied; an expired one with expired_token.
            let (_, denied) = ask(&state, "client_id=hamster-git&scope=git:read").await?;
            let denied_code = denied["device_code"].as_str().unwrap().to_owned();
            let outcome = decide(State(state.clone()), user, Json(Decision { user_code: denied["user_code"].as_str().unwrap().into(), approve: false })).await?.0;
            assert_eq!(outcome["status"], "denied");
            assert_eq!(poll(&state, &denied_code).await?["error"], "access_denied");
            let (_, late) = ask(&state, "client_id=hamster-git").await?;
            sqlx::query("UPDATE git_device_codes SET expires_at=now()-interval '1 second'").execute(&pool).await?;
            assert_eq!(poll(&state, late["device_code"].as_str().unwrap()).await?["error"], "expired_token");
            assert!(matches!(
                decide(State(state.clone()), user, Json(Decision { user_code: late["user_code"].as_str().unwrap().into(), approve: true })).await,
                Err(AppError::Invalid(_))
            ));
            // Someone with no Read Git anywhere cannot approve a machine.
            let (_, other) = ask(&state, "client_id=hamster-git").await?;
            let outsider = CurrentUser { user_id: owner, session_id: Uuid::new_v4() };
            sqlx::query("DELETE FROM authz_grants WHERE subject_id=$1").bind(owner).execute(&pool).await?;
            sqlx::query("DELETE FROM memberships WHERE user_id=$1").bind(owner).execute(&pool).await?;
            let refused = decide(State(state.clone()), outsider, Json(Decision { user_code: other["user_code"].as_str().unwrap().into(), approve: true })).await;
            assert!(matches!(refused, Err(AppError::Invalid(_))));
            Ok(())
        })
        .await
    }
}
