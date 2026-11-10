use super::*;
use crate::github::{
    GitHubApp,
    authority::{Authority, Binding, Grant},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::sync::{Arc, Mutex};
use system_github_authority::{
    self as authority, Ask, GitHubAccount, GitHubLink, GitHubTenant, Outcome, Reach, fake,
    wire::Refusal,
};

/// A stand-in for sandbox access: what it saw first-hand, held as sandbox
/// access holds it, and the crate's real rule against the fake GitHub for
/// everything else.
#[derive(Clone)]
pub(crate) struct SandboxAccessStandIn {
    inner: Arc<Inner>,
    endpoint: String,
    _identity: Arc<system_identity::test_util::IdentityFixture>,
}

struct Inner {
    github: authority::App,
    identity: Mutex<wire::AppIdentity>,
    /// Each member's account and reach as the stand-in saw them at linking.
    tenant: Mutex<GitHubTenant>,
    /// Answer every token request with this refusal, or this bare status, instead.
    status: Mutex<Option<(u16, Option<&'static str>)>>,
    /// Answer one outcome fewer than the binders named.
    truncate: Mutex<bool>,
    minted_for: Mutex<Vec<u64>>,
}

/// More binders than any one project names, as sandbox access bounds them.
const MAX_BINDERS: usize = 100;

/// A refusal as sandbox access words it.
fn refused(refusal: Refusal) -> Response {
    (
        refusal.status(),
        Json(serde_json::json!({"error": {"code": refusal.code(), "message": refusal.code()}})),
    )
        .into_response()
}

async fn identity(State(stand_in): State<Arc<Inner>>) -> Json<wire::AppIdentity> {
    Json(stand_in.identity.lock().expect("identity").clone())
}

async fn links(State(stand_in): State<Arc<Inner>>) -> Json<wire::Links> {
    let tenant = stand_in.tenant.lock().expect("tenant").clone();
    Json(wire::Links {
        installations: tenant.installations().into_iter().collect(),
        members: tenant.links.into_keys().collect(),
    })
}

/// The tenant's record and the live installation, only while a linked member
/// reaches it, refused as sandbox access refuses it.
async fn connected(
    stand_in: &Inner,
    id: u64,
) -> Result<(GitHubTenant, authority::Installation), Refusal> {
    let tenant = stand_in.tenant.lock().expect("tenant").clone();
    if !tenant.installations().contains(&id) {
        return Err(Refusal::InstallationNotConnected);
    }
    match stand_in.github.installation(id).await {
        Ok(found) => Ok((tenant, found)),
        Err(authority::Error::NotFound) => Err(Refusal::InstallationNotConnected),
        Err(error) => Err(Refusal::of(&error)),
    }
}

async fn installation(State(stand_in): State<Arc<Inner>>, Path(id): Path<u64>) -> Response {
    match connected(&stand_in, id).await {
        Ok((_, found)) => Json(found).into_response(),
        Err(refusal) => refused(refusal),
    }
}

async fn repositories(
    State(stand_in): State<Arc<Inner>>,
    Path((member, id)): Path<(Uuid, u64)>,
) -> Response {
    let tenant = match connected(&stand_in, id).await {
        Ok((tenant, _)) => tenant,
        Err(refusal) => return refused(refusal),
    };
    let Some(link) = tenant.links.get(&member) else {
        return refused(Refusal::MemberNotLinked);
    };
    let reach = link.reach.get(&id).cloned().unwrap_or_default();
    match stand_in.github.repositories(id, &reach).await {
        Ok(repositories) => Json(wire::Repositories { repositories }).into_response(),
        Err(error) => refused(Refusal::of(&error)),
    }
}

async fn decide(
    stand_in: Arc<Inner>,
    installation: u64,
    binders: &[wire::Standing],
    ask: Ask<'_>,
) -> Response {
    if let Some((status, code)) = *stand_in.status.lock().expect("status") {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return match code {
            Some(code) => {
                (status, Json(serde_json::json!({"error": {"code": code}}))).into_response()
            }
            None => status.into_response(),
        };
    }
    if binders.is_empty() || binders.len() > MAX_BINDERS {
        return refused(Refusal::InvalidRequest);
    }
    let (tenant, found) = match connected(&stand_in, installation).await {
        Ok(connected) => connected,
        Err(refusal) => return refused(refusal),
    };
    if let Ask::Mint(Some(permissions)) = ask
        && !authority::within(permissions, &found.permissions)
    {
        return refused(Refusal::PermissionsExceedInstallation);
    }
    // The crate's own rule, as sandbox access runs it.
    let decided = match stand_in
        .github
        .decide(installation, binders, &tenant.accounts(), ask)
        .await
    {
        Ok(decided) => decided,
        Err(error) => return refused(Refusal::of(&error)),
    };
    let (mut all, token) = (decided.outcomes, decided.token);
    if *stand_in.truncate.lock().expect("truncate") {
        all.pop();
    }
    if token.is_some() {
        *stand_in.minted_for.lock().expect("minted") = binders
            .iter()
            .zip(&all)
            .filter(|(_, outcome)| **outcome == Outcome::Write)
            .map(|(standing, _)| standing.repository_id)
            .collect();
    }
    Json(wire::Decided {
        outcomes: all,
        token,
    })
    .into_response()
}

impl SandboxAccessStandIn {
    /// Serve a stand-in holding App 1 against the fake GitHub at `api`.
    pub(crate) async fn serve(api: &str) -> anyhow::Result<Self> {
        let inner = Arc::new(Inner {
            github: authority::App::fixture(1, api),
            identity: Mutex::new(wire::AppIdentity {
                app_id: 1,
                client_id: fake::CLIENT_ID.into(),
            }),
            tenant: Mutex::default(),
            status: Mutex::default(),
            truncate: Mutex::default(),
            minted_for: Mutex::default(),
        });
        let router = Router::new()
            .route(wire::route::APP, get(identity))
            .route(wire::route::LINKS, get(links))
            .route(wire::route::INSTALLATION, get(installation))
            .route(wire::route::REPOSITORIES, get(repositories))
            .route(
                wire::route::TOKENS,
                post(
                    |State(stand_in): State<Arc<Inner>>,
                     Json(request): Json<wire::TokensRequest>| async move {
                        let ask = Ask::Mint(request.permissions.as_ref());
                        decide(stand_in, request.installation, &request.binders, ask).await
                    },
                ),
            )
            .route(
                wire::route::CHECKS,
                post(
                    |State(stand_in): State<Arc<Inner>>,
                     Json(request): Json<wire::ChecksRequest>| async move {
                        decide(stand_in, request.installation, &request.binders, Ask::Check).await
                    },
                ),
            )
            .with_state(inner.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self {
            inner,
            endpoint,
            _identity: Arc::new(system_identity::test_util::IdentityFixture::start().await),
        })
    }

    /// A Studio in access mode, with App 1's settings, calling this stand-in.
    pub(crate) fn app(&self, api: &str) -> GitHubApp {
        let access = SandboxAccess::new(
            self.endpoint.clone(),
            "tenant".into(),
            None,
            self._identity.path.clone(),
        );
        GitHubApp::with_authority(
            api,
            Authority::access(
                access,
                wire::AppIdentity {
                    app_id: 1,
                    client_id: fake::CLIENT_ID.into(),
                },
            ),
        )
    }

    /// The member links GitHub as `writer` through the stand-in.
    pub(crate) fn link(&self, member: Uuid) {
        self.link_as(member, "writer");
    }

    /// The member links as `login`, having reached both repositories of 7.
    pub(crate) fn link_as(&self, member: Uuid, login: &str) {
        self.link_reaching(member, login, &[2, 3]);
    }

    /// The member links as `login`, having reached `reached` in 7; reaching
    /// none, they reach no installation, as GitHub lists them.
    pub(crate) fn link_reaching(&self, member: Uuid, login: &str, reached: &[u64]) {
        let reach = if reached.is_empty() {
            Reach::new()
        } else {
            [(7, reached.iter().copied().collect())].into()
        };
        self.link_with(member, login, reach);
    }

    /// The member links as `login`, having reached `reach`.
    pub(crate) fn link_with(&self, member: Uuid, login: &str, reach: Reach) {
        let account = GitHubAccount {
            github_user_id: fake::user_id(login),
            login: login.into(),
        };
        self.inner
            .tenant
            .lock()
            .expect("tenant")
            .links
            .insert(member, GitHubLink { account, reach });
    }

    /// The repositories the last token covered.
    pub(crate) fn minted_for(&self) -> Vec<u64> {
        self.inner.minted_for.lock().expect("minted").clone()
    }

    fn answer_with(&self, status: Option<(u16, Option<&'static str>)>) {
        *self.inner.status.lock().expect("status") = status;
    }

    /// Answer one outcome fewer than the binders named.
    pub(crate) fn truncate(&self) {
        *self.inner.truncate.lock().expect("truncate") = true;
    }

    fn hold(&self, identity: wire::AppIdentity) {
        *self.inner.identity.lock().expect("identity") = identity;
    }
}

fn grant(member: Uuid, login: &str) -> Grant {
    Grant {
        installation: 7,
        binders: vec![Binding {
            repository_id: 2,
            member,
            account: GitHubAccount {
                github_user_id: fake::user_id(login),
                login: login.into(),
            },
        }],
    }
}

#[tokio::test]
async fn a_mismatched_app_stops_startup_and_every_call() {
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let app = stand_in.app(&api);
    assert!(crate::github::verified(&app).await.is_ok());
    for held in [
        wire::AppIdentity {
            app_id: 2,
            client_id: fake::CLIENT_ID.into(),
        },
        wire::AppIdentity {
            app_id: 1,
            client_id: "Iv1.other".into(),
        },
    ] {
        stand_in.hold(held);
        let app = stand_in.app(&api);
        let refused = crate::github::verified(&app).await;
        assert!(
            refused
                .err()
                .is_some_and(|error| error.to_string().contains("another App")),
        );
        assert!(matches!(
            app.authority.installation(7).await,
            Err(AppError::NotConfigured(_))
        ));
    }
    // An unreachable sandbox access only warns at startup; each call checks again.
    let offline = GitHubApp::with_authority(
        &api,
        Authority::access(
            SandboxAccess::new(
                "http://127.0.0.1:9".into(),
                "tenant".into(),
                None,
                stand_in._identity.path.clone(),
            ),
            wire::AppIdentity {
                app_id: 1,
                client_id: fake::CLIENT_ID.into(),
            },
        ),
    );
    assert!(crate::github::verified(&offline).await.is_ok());
    assert!(matches!(
        offline.authority.installation(7).await,
        Err(AppError::Unavailable(_))
    ));
}

#[tokio::test]
async fn an_unlinked_binder_with_write_on_github_gets_no_token() {
    let (github, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    // Another member's link connects 7.
    stand_in.link(Uuid::new_v4());
    let app = stand_in.app(&api);
    let member = Uuid::new_v4();
    // "writer" holds write on GitHub, but this member never linked through sandbox access.
    let decided = app
        .authority
        .mint(&grant(member, "writer"), None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::NotLinked]);
    assert!(decided.token.is_none());
    // Not a denial: the binder reconnects GitHub once.
    let error = app
        .token_for(&grant(member, "writer"), None)
        .await
        .expect_err("not linked");
    assert!(
        matches!(
            error,
            AppError::BinderWaiting(crate::error::BinderWait::MustLink)
        ),
        "{error:?}"
    );
    assert!(github.calls("POST", "/access_tokens").is_empty());
    stand_in.link(member);
    assert!(app.token_for(&grant(member, "writer"), None).await.is_ok());
}

#[tokio::test]
async fn sandbox_access_answers_map_to_studio_errors() {
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let (member, reader) = (Uuid::new_v4(), Uuid::new_v4());
    stand_in.link(member);
    stand_in.link_as(reader, "reader");
    let app = stand_in.app(&api);
    assert!(app.token_for(&grant(member, "writer"), None).await.is_ok());
    // The account sandbox access saw at linking decides, not the one Studio names.
    assert!(matches!(
        app.token_for(&grant(reader, "writer"), None).await,
        Err(AppError::Forbidden)
    ));
    assert_eq!(
        app.authority
            .installation(7)
            .await
            .expect("installation")
            .id,
        7
    );
    assert!(matches!(
        app.authority.installation(8).await,
        Err(AppError::NotFound)
    ));
    for (status, code, expected) in [
        (503, None, "unavailable"),
        (429, None, "unavailable"),
        (503, Some("store_unavailable"), "unavailable"),
        (403, Some(Refusal::GitHubRefused.code()), "forbidden"),
        (
            404,
            Some(Refusal::InstallationNotConnected.code()),
            "not found",
        ),
        (409, Some(Refusal::CodeRefused.code()), "reauthenticate"),
        // Outside the contract: no code, or a code this Studio does not know.
        (404, None, "internal"),
        (403, Some("studio_required"), "internal"),
        (422, None, "internal"),
        (418, None, "internal"),
    ] {
        stand_in.answer_with(Some((status, code)));
        let error = app
            .token_for(&grant(member, "writer"), None)
            .await
            .expect_err("refused");
        let kind = match error {
            AppError::Unavailable(_) => "unavailable",
            AppError::Forbidden => "forbidden",
            AppError::NotFound => "not found",
            AppError::ReauthenticationRequired => "reauthenticate",
            AppError::Internal(_) => "internal",
            _ => "other",
        };
        assert_eq!(kind, expected, "{status} {code:?}");
    }
}

#[tokio::test]
async fn a_short_answer_from_sandbox_access_is_refused() {
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let member = Uuid::new_v4();
    stand_in.link(member);
    stand_in.truncate();
    let app = stand_in.app(&api);
    assert!(matches!(
        app.authority.check(&grant(member, "writer")).await,
        Err(AppError::Internal(_))
    ));
    assert!(matches!(
        app.authority.mint(&grant(member, "writer"), None).await,
        Err(AppError::Internal(_))
    ));
}

#[tokio::test]
async fn read_only_permissions_reach_the_mint_in_access_mode() {
    let (github, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let member = Uuid::new_v4();
    stand_in.link(member);
    let app = stand_in.app(&api);
    app.contents_token(&grant(member, "writer"))
        .await
        .expect("token");
    let mints = github.calls("POST", "/access_tokens");
    assert_eq!(
        mints.last().expect("minted").body["permissions"],
        serde_json::json!({"contents": "read"})
    );
}
