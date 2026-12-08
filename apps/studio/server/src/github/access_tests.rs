use super::*;
use crate::github::{
    GitHubApp,
    app::{GitHub, Source, UNAVAILABLE, unusable},
    authority::{Authority, Binding, Grant},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use std::sync::{Arc, Mutex};
use system_github_authority::{
    self as authority, Ask, GitHubAccount, GitHubLink, GitHubTenant, Outcome, Reach, fake,
    wire::Refusal,
};

/// A stand-in for sandbox access: what it saw first-hand, held as sandbox
/// access holds it, and sandbox access's own decisions on that record
/// ([`GitHubTenant`]) against the fake GitHub.
#[derive(Clone)]
pub(crate) struct SandboxAccessStandIn {
    inner: Arc<Inner>,
    endpoint: String,
    _identity: Arc<system_identity::test_util::IdentityFixture>,
}

struct Inner {
    github: authority::App,
    /// The App it holds, if any.
    identity: Mutex<Option<wire::AppIdentity>>,
    /// Each member's account and reach as the stand-in saw them at linking.
    tenant: Mutex<GitHubTenant>,
    /// Answer every token request, and every change of App, with this refusal
    /// or this bare status instead.
    status: Mutex<Option<(u16, Option<&'static str>)>>,
    device_state: Mutex<Option<wire::DeviceState>>,
    /// The changes of App asked of it, by method.
    changes: Mutex<Vec<&'static str>>,
    /// The routes whose `GET` it cannot answer.
    failing: Mutex<Vec<&'static str>>,
    /// Once it made a change of App, it cannot answer a `GET` of these routes.
    silent_after_change: Mutex<&'static [&'static str]>,
    /// Runs when it forgot a member, as a member who connects again then.
    after_unlink: Mutex<Option<Hook>>,
    /// Refuse every unlink with this, as while a credential cannot be removed.
    unlinking: Mutex<Option<Refusal>>,
    /// Answer one outcome fewer than the binders named.
    truncate: Mutex<bool>,
    /// Omit `levels` even when requested, simulating a level-1 `sandbox-access`.
    omit_levels: Mutex<bool>,
    /// Return a non-empty `levels` list whose length does not match `binders`.
    mismatch_levels: Mutex<bool>,
    minted_for: Mutex<Vec<u64>>,
}

/// What a test has the stand-in do after it forgot a member.
pub(crate) type Hook = Arc<dyn Fn(Uuid) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

/// A refusal as sandbox access words it.
fn refused(refusal: Refusal) -> Response {
    (
        refusal.status(),
        Json(serde_json::json!({"error": {"code": refusal.code(), "message": refusal.code()}})),
    )
        .into_response()
}

/// Whether the stand-in cannot answer a `GET` of `route`.
fn fails(stand_in: &Inner, route: &str) -> bool {
    stand_in.failing.lock().expect("failing").contains(&route)
}

async fn identity(State(stand_in): State<Arc<Inner>>) -> Response {
    if fails(&stand_in, wire::route::APP) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match stand_in.identity.lock().expect("identity").clone() {
        Some(held) => Json(held).into_response(),
        None => refused(Refusal::GitHubNotConfigured),
    }
}

/// The answer `status` asks for in place of the stand-in's own.
fn instead(status: u16, code: Option<&str>) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    match code {
        Some(code) => (status, Json(serde_json::json!({"error": {"code": code}}))).into_response(),
        None => status.into_response(),
    }
}

/// `PUT` or `DELETE` of the App, as sandbox access does it: it holds `to`,
/// unless that is another App while a member is linked. A refusal changes
/// nothing; a bare status changes the App and loses the answer.
fn change(stand_in: &Inner, method: &'static str, to: wire::AppIdentity) -> Response {
    stand_in.changes.lock().expect("changes").push(method);
    let status = *stand_in.status.lock().expect("status");
    if let Some((status, Some(code))) = status {
        return instead(status, Some(code));
    }
    {
        let mut held = stand_in.identity.lock().expect("identity");
        let same = held
            .as_ref()
            .is_some_and(|held| (held.app_id, held.own) == (to.app_id, to.own));
        if !same && !tenant(stand_in).links.is_empty() {
            return refused(Refusal::AppConnected);
        }
        *held = Some(to.clone());
    }
    let silent = *stand_in.silent_after_change.lock().expect("silent");
    stand_in.failing.lock().expect("failing").extend(silent);
    match (status, method) {
        (Some((status, _)), _) => instead(status, None),
        (None, "DELETE") => StatusCode::NO_CONTENT.into_response(),
        (None, _) => Json(to).into_response(),
    }
}

fn tenant(stand_in: &Inner) -> GitHubTenant {
    stand_in.tenant.lock().expect("tenant").clone()
}

async fn links(State(stand_in): State<Arc<Inner>>) -> Response {
    if fails(&stand_in, wire::route::LINKS) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(tenant(&stand_in).links()).into_response()
}

/// Forget a member, as sandbox access does once it removed their credential.
async fn unlink(State(stand_in): State<Arc<Inner>>, Path(member): Path<Uuid>) -> Response {
    if let Some(refusal) = *stand_in.unlinking.lock().expect("unlinking") {
        return refused(refusal);
    }
    stand_in
        .tenant
        .lock()
        .expect("tenant")
        .links
        .remove(&member);
    let hook = stand_in.after_unlink.lock().expect("hook").clone();
    if let Some(hook) = hook {
        hook(member).await;
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn installation(State(stand_in): State<Arc<Inner>>, Path(id): Path<u64>) -> Response {
    match tenant(&stand_in).installation(&stand_in.github, id).await {
        Ok(found) => Json(found).into_response(),
        Err(refusal) => refused(refusal),
    }
}

async fn repositories(
    State(stand_in): State<Arc<Inner>>,
    Path((member, id)): Path<(Uuid, u64)>,
) -> Response {
    if let Some((status, code)) = *stand_in.status.lock().expect("status") {
        return instead(status, code);
    }
    match tenant(&stand_in)
        .repositories(&stand_in.github, member, id)
        .await
    {
        Ok(repositories) => Json(wire::Repositories { repositories }).into_response(),
        Err(refusal) => refused(refusal),
    }
}

#[derive(serde::Deserialize, Default)]
struct ChecksQuery {
    #[serde(default)]
    levels: Option<String>,
}

async fn decide(
    stand_in: Arc<Inner>,
    installation: u64,
    binders: &[wire::Standing],
    ask: Ask<'_>,
    include_levels: bool,
) -> Response {
    if let Some((status, code)) = *stand_in.status.lock().expect("status") {
        return instead(status, code);
    }
    // Sandbox access's own decision.
    let decided = match tenant(&stand_in)
        .decide(&stand_in.github, installation, binders, ask)
        .await
    {
        Ok(decided) => decided,
        Err(refusal) => return refused(refusal),
    };
    let (mut all, token, mut levels) = (decided.outcomes, decided.token, decided.levels);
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
    if !include_levels || *stand_in.omit_levels.lock().expect("omit_levels") {
        levels.clear();
    } else if *stand_in.mismatch_levels.lock().expect("mismatch_levels") {
        levels.push(None);
    }
    Json(wire::Decided {
        outcomes: all,
        token,
        levels,
    })
    .into_response()
}

impl SandboxAccessStandIn {
    /// Serve a stand-in holding App 1 against the fake GitHub at `api`.
    pub(crate) async fn serve(api: &str) -> anyhow::Result<Self> {
        let inner = Arc::new(Inner {
            github: authority::App::fixture(1, api),
            identity: Mutex::new(Some(held(1))),
            tenant: Mutex::default(),
            status: Mutex::default(),
            device_state: Mutex::default(),
            changes: Mutex::default(),
            failing: Mutex::default(),
            silent_after_change: Mutex::default(),
            after_unlink: Mutex::default(),
            unlinking: Mutex::default(),
            truncate: Mutex::default(),
            omit_levels: Mutex::default(),
            mismatch_levels: Mutex::default(),
            minted_for: Mutex::default(),
        });
        let router = Router::new()
            .route(
                wire::route::APP,
                get(identity)
                    .put(|State(stand_in): State<Arc<Inner>>| async move {
                        change(&stand_in, "PUT", own(2))
                    })
                    .delete(|State(stand_in): State<Arc<Inner>>| async move {
                        change(&stand_in, "DELETE", held(1))
                    }),
            )
            .route(wire::route::LINKS, get(links))
            .route(wire::route::MEMBER, delete(unlink))
            .route(wire::route::INSTALLATION, get(installation))
            .route(wire::route::REPOSITORIES, get(repositories))
            .route(
                wire::route::DEVICE_LINK,
                post(|State(stand_in): State<Arc<Inner>>| async move {
                    if let Some(state) = *stand_in.device_state.lock().expect("device state") {
                        let refusal = if state == wire::DeviceState::Refused {
                            Refusal::CodeRefused
                        } else {
                            Refusal::DevicePending
                        };
                        return (
                            refusal.status(),
                            Json(serde_json::json!({
                                "error": {"code": refusal.code(), "deviceState": state}
                            })),
                        )
                            .into_response();
                    }
                    match *stand_in.status.lock().expect("status") {
                        Some((status, code)) => instead(status, code),
                        None => refused(Refusal::DevicePending),
                    }
                }),
            )
            .route(
                wire::route::TOKENS,
                post(
                    |State(stand_in): State<Arc<Inner>>,
                     Json(request): Json<wire::TokensRequest>| async move {
                        let ask = Ask::Mint(request.permissions.as_ref());
                        decide(stand_in, request.installation, &request.binders, ask, false).await
                    },
                ),
            )
            .route(
                wire::route::CHECKS,
                post(
                    |State(stand_in): State<Arc<Inner>>,
                     Query(query): Query<ChecksQuery>,
                     Json(request): Json<wire::ChecksRequest>| async move {
                        let include_levels = matches!(query.levels.as_deref(), Some("1" | "true"));
                        decide(
                            stand_in,
                            request.installation,
                            &request.binders,
                            Ask::Check,
                            include_levels,
                        )
                        .await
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

    pub(crate) fn access(&self) -> SandboxAccess {
        SandboxAccess::new(
            self.endpoint.clone(),
            "tenant".into(),
            None,
            self._identity.path.clone(),
        )
    }

    /// A sandbox access nothing listens at.
    pub(crate) fn offline(&self) -> SandboxAccess {
        SandboxAccess::new(
            "http://127.0.0.1:9".into(),
            "tenant".into(),
            None,
            self._identity.path.clone(),
        )
    }

    /// A sandbox access that answers every call 503: Studio learns at once that it is
    /// unavailable. A test that asks it many times uses this, not [`Self::offline`], whose
    /// unreached calls each wait out the caller's 45-second ride-through.
    pub(crate) async fn unavailable(&self) -> anyhow::Result<SandboxAccess> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let router = Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE });
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(SandboxAccess::new(
            endpoint,
            "tenant".into(),
            None,
            self._identity.path.clone(),
        ))
    }

    /// A Studio with no App settings of its own, calling this stand-in.
    pub(crate) fn app(&self, api: &str) -> GitHubApp {
        GitHubApp::with_authority(api, Authority::Access(Client::new(self.access())))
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

    pub(crate) fn answer_with(&self, status: Option<(u16, Option<&'static str>)>) {
        *self.inner.status.lock().expect("status") = status;
    }

    /// The changes of App asked of the stand-in, by method.
    pub(crate) fn changes(&self) -> Vec<&'static str> {
        self.inner.changes.lock().expect("changes").clone()
    }

    /// Whether the stand-in answers a `GET` of `route`.
    pub(crate) fn answers(&self, route: &'static str, answers: bool) {
        let mut failing = self.inner.failing.lock().expect("failing");
        failing.retain(|failing| *failing != route);
        if !answers {
            failing.push(route);
        }
    }

    /// Once it made a change of App, the stand-in cannot answer a `GET` of
    /// `routes`; with none, it answers every route again.
    pub(crate) fn silent_after_change(&self, routes: &'static [&'static str]) {
        *self.inner.silent_after_change.lock().expect("silent") = routes;
        if routes.is_empty() {
            self.inner.failing.lock().expect("failing").clear();
        }
    }

    /// Run `hook` each time the stand-in forgot a member; none to stop.
    pub(crate) fn after_unlink(&self, hook: Option<Hook>) {
        *self.inner.after_unlink.lock().expect("hook") = hook;
    }

    /// Refuse every unlink with `refusal`; none to unlink again.
    pub(crate) fn refuse_unlinks(&self, refusal: Option<Refusal>) {
        *self.inner.unlinking.lock().expect("unlinking") = refusal;
    }

    /// The members the stand-in holds a link of.
    pub(crate) fn linked(&self) -> Vec<Uuid> {
        tenant(&self.inner).links.keys().copied().collect()
    }

    /// Answer one outcome fewer than the binders named.
    pub(crate) fn truncate(&self) {
        *self.inner.truncate.lock().expect("truncate") = true;
    }

    pub(crate) fn hold(&self, identity: Option<wire::AppIdentity>) {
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

/// The tenant's own App as the stand-in holds it: its own client ID, and no
/// shared callback.
pub(crate) fn own(app_id: u64) -> wire::AppIdentity {
    wire::AppIdentity {
        client_id: format!("Iv1.own-{app_id}"),
        callback_url: None,
        own: Some(true),
        ..held(app_id)
    }
}

/// The App the stand-in holds as `app_id`, with the shared callback.
pub(crate) fn held(app_id: u64) -> wire::AppIdentity {
    wire::AppIdentity {
        app_id,
        client_id: fake::CLIENT_ID.into(),
        slug: format!("app-{app_id}"),
        callback_url: Some(SHARED.into()),
        own: Some(false),
    }
}

const SHARED: &str = "https://tryhamster.dev/api/v1/github/callback";

const ORIGIN: &str = "https://acme.tryhamster.dev";

/// A Studio with none of its own settings, learning its App from `access`, as
/// start-up sets it up.
pub(crate) fn learning(access: SandboxAccess, api: &str) -> GitHub {
    GitHub::new(
        Source::Access {
            access,
            api: api.into(),
            web: api.into(),
        },
        ORIGIN,
    )
}

#[tokio::test]
async fn studio_learns_the_app_sandbox_access_holds_once_it_holds_one() {
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    // Holding no App: not configured, which settings show as such.
    stand_in.hold(None);
    let github = learning(stand_in.access(), &api);
    let none = github.app().await;
    assert!(matches!(none, Err(AppError::NotConfigured(_))));
    assert_eq!(unusable(&none), None);

    // Holding the App: learned with its slug, client ID and shared callback.
    stand_in.hold(Some(held(1)));
    let github = learning(stand_in.access(), &api);
    let app = github.app().await.expect("learned");
    assert_eq!(app.slug, "app-1");
    assert_eq!(app.client_id, fake::CLIENT_ID);
    assert_eq!(app.redirect_uri().expect("route"), SHARED);
    assert_eq!(
        app.install_url(),
        format!("{api}/apps/app-1/installations/new")
    );
    assert_eq!(app.callback_problem(), None);

    // Kept: a later change in sandbox access is not seen by callers that only
    // need a token, until the App is learned again for anything handed out.
    stand_in.hold(Some(held(2)));
    assert_eq!(github.app().await.expect("kept").slug, "app-1");
    assert_eq!(github.current().await.expect("learned").slug, "app-2");
    assert_eq!(github.app().await.expect("replaced").slug, "app-2");
    // An App removed in sandbox access is gone for every caller.
    stand_in.hold(None);
    assert!(matches!(
        github.current().await,
        Err(AppError::NotConfigured(_))
    ));
    assert!(matches!(
        github.app().await,
        Err(AppError::NotConfigured(_))
    ));
}

#[tokio::test]
async fn a_learned_callback_that_cannot_return_here_says_why() {
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let github = GitHub::new(
        Source::Access {
            access: stand_in.access(),
            api: api.clone(),
            web: api.clone(),
        },
        "https://acme.example.dev",
    );
    let app = github.app().await;
    assert!(
        unusable(&app).is_some_and(|problem| problem.contains("cannot be connected")),
        "{:?}",
        unusable(&app)
    );
}

#[tokio::test]
async fn an_unreachable_or_unreadable_sandbox_access_leaves_github_unavailable() {
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let github = learning(stand_in.offline(), &api);
    let unreachable = github.app().await;
    assert!(matches!(unreachable, Err(AppError::Unavailable(_))));
    assert_eq!(unusable(&unreachable).as_deref(), Some(UNAVAILABLE));
    // An App this Studio cannot use is unavailable too, never half-learned.
    stand_in.hold(Some(wire::AppIdentity {
        slug: "not a slug".into(),
        ..held(1)
    }));
    let github = learning(stand_in.access(), &api);
    let unreadable = github.app().await;
    assert!(matches!(unreadable, Err(AppError::Unavailable(_))));
}

/// What a sandbox access serving `router` answers Studio's lookup.
async fn ask(router: Router) -> AppResult<()> {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, router).await });
    let access = SandboxAccess::new(endpoint, "tenant".into(), None, identity.path.clone());
    learning(access, "http://127.0.0.1:9")
        .app()
        .await
        .map(|_| ())
}

#[tokio::test]
async fn an_older_sandbox_access_is_no_app_or_unavailable_never_an_app() {
    // Before its GitHub routes existed, sandbox access answered a bare 404.
    assert!(matches!(
        ask(Router::new()).await,
        Err(AppError::NotConfigured(_))
    ));
    // An identity without the slug Studio needs cannot be used.
    let unsluggish = Router::new().route(
        wire::route::APP,
        get(|| async { Json(serde_json::json!({"appId": 1, "clientId": fake::CLIENT_ID})) }),
    );
    assert!(matches!(
        ask(unsluggish).await,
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
async fn device_absence_and_pending_are_typed_not_terminal_refusals() {
    use super::super::authority::DeviceAnswer;
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let app = stand_in.app(&api);
    let member = Uuid::new_v4();
    *stand_in.inner.device_state.lock().expect("device state") = Some(wire::DeviceState::NotHeld);
    assert!(matches!(
        app.authority
            .device_link("opaque", member, Uuid::new_v4())
            .await,
        Ok(DeviceAnswer::NotHeldByThisProcess)
    ));
    *stand_in.inner.device_state.lock().expect("device state") = None;
    stand_in.answer_with(Some((409, Some(Refusal::DevicePending.code()))));
    assert!(matches!(
        app.authority
            .device_link("opaque", member, Uuid::new_v4())
            .await,
        Ok(DeviceAnswer::Pending { interval: None })
    ));
    stand_in.answer_with(Some((409, Some(Refusal::CodeRefused.code()))));
    assert!(matches!(
        app.authority
            .device_link("opaque", member, Uuid::new_v4())
            .await,
        Ok(DeviceAnswer::NotHeldByThisProcess)
    ));
    *stand_in.inner.device_state.lock().expect("device state") = Some(wire::DeviceState::Refused);
    assert!(matches!(
        app.authority
            .device_link("opaque", member, Uuid::new_v4())
            .await,
        Err(AppError::ReauthenticationRequired)
    ));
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

#[tokio::test]
async fn member_reach_in_access_mode_reads_levels_and_falls_back_on_level_1_provider() {
    use crate::github::repositories::{Reach as MemberReach, member_reach_for_account};

    let (github, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let member = Uuid::new_v4();
    stand_in.link(member);
    let app = stand_in.app(&api);
    let repo = crate::github::authority::BinderRow {
        installation_id: 7,
        repository_id: 2,
        full_name: "acme/two".into(),
        added_by: None,
        github_user_id: None,
        login: None,
    };
    let gid = fake::user_id("writer") as i64;

    // Level-2 sandbox-access: admin/write -> Write, read -> Read, none -> None.
    for (perm, expected) in [
        ("admin", MemberReach::Write),
        ("write", MemberReach::Write),
        ("read", MemberReach::Read),
        ("none", MemberReach::None),
    ] {
        github.answer("writer", perm);
        let got = member_reach_for_account(&app, member, gid, "writer".into(), &repo)
            .await
            .expect("member_reach");
        assert_eq!(got, expected, "level-2 permission={perm}");
    }

    // Legacy level-1 sandbox-access (omits `levels`): write -> Write, read -> None (fail closed).
    *stand_in.inner.omit_levels.lock().expect("omit_levels") = true;
    github.answer("writer", "write");
    assert_eq!(
        member_reach_for_account(&app, member, gid, "writer".into(), &repo)
            .await
            .expect("legacy write"),
        MemberReach::Write
    );
    github.answer("writer", "read");
    assert_eq!(
        member_reach_for_account(&app, member, gid, "writer".into(), &repo)
            .await
            .expect("legacy read"),
        MemberReach::None
    );
}

#[tokio::test]
async fn mismatched_levels_from_sandbox_access_is_refused() {
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let member = Uuid::new_v4();
    stand_in.link(member);
    *stand_in
        .inner
        .mismatch_levels
        .lock()
        .expect("mismatch_levels") = true;
    let app = stand_in.app(&api);
    assert!(matches!(
        app.authority.check(&grant(member, "writer")).await,
        Err(AppError::Internal(_))
    ));
}

#[tokio::test]
async fn open_pull_request_maps_level_3_outcomes_and_legacy_404() {
    let identity = system_identity::test_util::IdentityFixture::start().await;
    let mode: Arc<Mutex<&'static str>> = Arc::new(Mutex::new("opened"));
    let router = Router::new().route(
        wire::route::PULLS,
        post({
            let mode = mode.clone();
            move |Json(req): Json<wire::OpenPullRequest>| async move {
                match *mode.lock().expect("mode") {
                    "opened" => Json(wire::OpenedPullRequest {
                        number: 42,
                        url: format!("https://github.com/{}/pull/42", req.full_name),
                        author_id: 99,
                    })
                    .into_response(),
                    "legacy_empty_404" => StatusCode::NOT_FOUND.into_response(),
                    "nonempty_404_no_code" => {
                        (StatusCode::NOT_FOUND, "not found").into_response()
                    }
                    "member_not_linked_404" => refused(Refusal::MemberNotLinked),
                    "github_not_found_404" => refused(Refusal::GitHubNotFound),
                    "exists_409" => refused(Refusal::PullRequestExists),
                    "credential_unusable_409" => refused(Refusal::MemberCredentialUnusable),
                    "refused_409" => refused(Refusal::PullRequestRefused),
                    "forbidden_403" => refused(Refusal::GitHubRefused),
                    "unavailable_503" => refused(Refusal::GitHubUnavailable),
                    "bare_500" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    _ => StatusCode::BAD_REQUEST.into_response(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let endpoint = format!("http://{}", listener.local_addr().expect("addr"));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::new(SandboxAccess::new(
        endpoint,
        "tenant-1".into(),
        None,
        identity.path.clone(),
    ));
    let req = wire::OpenPullRequest {
        member: Uuid::new_v4(),
        repository_id: 9,
        api: "https://api.github.com".into(),
        full_name: "owner/repo".into(),
        head: "feat/x".into(),
        base: "main".into(),
        title: "Add feature X".into(),
        body: Some("Details\n\nThread: https://foundry.tryhamster.dev/threads/t".into()),
    };

    assert!(matches!(
        client.open_pull_request(&req).await.expect("opened"),
        OpenPullOutcome::Opened(opened) if opened.number == 42 && opened.author_id == 99
    ));
    *mode.lock().unwrap() = "legacy_empty_404";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("legacy 404"),
        OpenPullOutcome::Unsupported
    ));
    // Non-empty 404 without a fixed refusal code is NOT treated as legacy older sandbox access.
    *mode.lock().unwrap() = "nonempty_404_no_code";
    assert!(matches!(
        client.open_pull_request(&req).await,
        Err(AppError::Internal(_))
    ));
    *mode.lock().unwrap() = "member_not_linked_404";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("not linked"),
        OpenPullOutcome::MustLinkGitHub
    ));
    *mode.lock().unwrap() = "github_not_found_404";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("gh 404"),
        OpenPullOutcome::NotFound
    ));
    *mode.lock().unwrap() = "exists_409";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("exists"),
        OpenPullOutcome::AlreadyExists
    ));
    *mode.lock().unwrap() = "credential_unusable_409";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("unusable"),
        OpenPullOutcome::MustLinkGitHub
    ));
    *mode.lock().unwrap() = "refused_409";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("refused"),
        OpenPullOutcome::Refused
    ));
    *mode.lock().unwrap() = "forbidden_403";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("forbidden"),
        OpenPullOutcome::Forbidden
    ));
    *mode.lock().unwrap() = "unavailable_503";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("unavailable"),
        OpenPullOutcome::Uncertain(_)
    ));
    *mode.lock().unwrap() = "bare_500";
    assert!(matches!(
        client.open_pull_request(&req).await.expect("bare 500"),
        OpenPullOutcome::Uncertain(_)
    ));

    server.abort();
}
