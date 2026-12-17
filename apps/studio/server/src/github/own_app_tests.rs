use super::*;
use crate::github::{
    access::tests::{SandboxAccessStandIn, held, learning, own},
    app::{GitHubApp, Source, UNAVAILABLE},
    tokens::tests::{Gateway, seed},
};
use crate::sandbox_access::SandboxAccess;
use axum::{Router, routing::get};
use sqlx::PgPool;
use system_github_authority::fake;

const ORIGIN: &str = "https://acme.tryhamster.dev";

/// A sandbox access that answers the App lookup with `identity`, as it is on the wire.
async fn answering(
    identity: Value,
) -> (SandboxAccess, system_identity::test_util::IdentityFixture) {
    let identity_fixture = system_identity::test_util::IdentityFixture::start().await;
    let router = Router::new().route(
        wire::route::APP,
        get(move || {
            let identity = identity.clone();
            async move { Json(identity) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, router).await });
    let access = SandboxAccess::new(
        endpoint,
        "tenant".into(),
        None,
        identity_fixture.path.clone(),
    );
    (access, identity_fixture)
}

/// What the page shows of the App in use.
async fn status_of(github: &GitHub) -> Value {
    let app = in_use(github).await.expect("the App in use");
    status(github, app.as_deref())
}

#[tokio::test]
async fn an_own_app_is_offered_only_through_a_sandbox_access_that_can_hold_one() {
    let (_, api) = fake::GitHub::serve().await.expect("fake GitHub");
    let stand_in = SandboxAccessStandIn::serve(&api).await.expect("stand-in");
    let github = GitHub::new(
        Source::Access {
            access: stand_in.access(),
            api: api.clone(),
            web: api.clone(),
        },
        ORIGIN,
    );
    let shown = status_of(&github).await;
    assert_eq!(
        shown,
        json!({"available": true, "app": {"slug": "app-1", "own": false}, "callbackUrl": format!("{ORIGIN}/api/v1/github/callback")})
    );
    stand_in.hold(Some(own(2)));
    assert_eq!(
        status_of(&github).await["app"],
        json!({"slug": "app-2", "own": true})
    );
    // Holding no App, sandbox access cannot say whether it can hold the tenant's own.
    stand_in.hold(None);
    let none = status_of(&github).await;
    assert_eq!(
        (none["available"].clone(), none["app"].clone()),
        (json!(false), Value::Null)
    );

    // A sandbox access older than tenant Apps answers without `own`: the App
    // is shown as no one's in particular, and nothing offers to replace it.
    let (older, _identity) = answering(json!({
        "appId": 1, "clientId": fake::CLIENT_ID, "slug": "hamster-system",
        "callbackUrl": "https://tryhamster.dev/api/v1/github/callback"
    }))
    .await;
    let github = learning(older, &api);
    let shown = status_of(&github).await;
    assert_eq!(shown["available"], false);
    assert_eq!(shown["app"], json!({"slug": "hamster-system", "own": null}));
    let app = github.app().await.expect("the shared App works as before");
    assert_eq!(
        app.redirect_uri().expect("route"),
        "https://tryhamster.dev/api/v1/github/callback"
    );

    // A Studio whose App is in its own settings offers nothing either, and
    // does not call that App the platform's.
    let key = GitHub::new(Source::Key(GitHubApp::fixture(&api)), ORIGIN);
    let shown = status_of(&key).await;
    assert_eq!(shown["available"], false);
    assert_eq!(shown["app"], json!({"slug": "fixture", "own": null}));
    assert!(matches!(access(&key), Err(AppError::Conflict(_))));
}

#[test]
fn the_manifest_is_for_a_public_app_whose_name_github_accepts() {
    let flow = "0123456789abcdef";
    let manifest = own_manifest("https://acme.tryhamster.dev", flow);
    assert_eq!(manifest["name"], "System acme 012345");
    assert_eq!(manifest["public"], true);
    assert_eq!(
        manifest["callback_urls"],
        json!(["https://acme.tryhamster.dev/api/v1/github/callback"])
    );
    assert_eq!(
        manifest["redirect_url"],
        "https://acme.tryhamster.dev/api/v1/admin/github/app/created"
    );
    // A rename arrives as a `repository` event, which `metadata: read` already allows.
    assert!(
        manifest["default_events"]
            .as_array()
            .is_some_and(|events| events.contains(&json!("repository"))),
        "{manifest}"
    );
    assert_eq!(manifest["default_permissions"]["metadata"], "read");
    // GitHub refuses an App name longer than 34 characters.
    let long = own_manifest(
        "https://a-tenant-label-far-longer-than-most.tryhamster.dev",
        flow,
    );
    assert_eq!(long["name"], "System a-tenant-label-far-l 012345");
    assert_eq!(long["name"].as_str().map(str::len), Some(34));
}

#[test]
fn github_returns_to_the_page_that_says_what_happened() {
    assert_eq!(landing(&Ok(())), "/?githubApp=created");
    assert_eq!(
        landing(&Err(AppError::LoginExpired)),
        "/?githubAppError=expired"
    );
    // GitHub or sandbox access did not accept the App: nothing changed.
    assert_eq!(
        landing(&Err(AppError::Invalid("refused".into()))),
        "/?githubAppError=refused"
    );
    assert_eq!(
        landing(&Err(AppError::Unavailable("down".into()))),
        "/?githubAppError=failed"
    );
    // Someone connected GitHub meanwhile, as Studio or sandbox access finds
    // it: the previous App is still in use.
    assert_eq!(
        landing(&Err(crate::github::access::from_refusal(
            wire::Refusal::AppConnected
        ))),
        "/?githubAppError=connected"
    );
    assert_eq!(
        landing(&Err(AppError::Conflict("another conflict".into()))),
        "/?githubAppError=failed"
    );
}

/// Make each seeded binder a member of `org`, so their own organization is known.
async fn members_of(pool: &PgPool, org: Uuid, members: &[Uuid]) -> anyhow::Result<()> {
    for member in members {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(member)
            .execute(pool)
            .await?;
    }
    Ok(())
}

async fn linked_rows(pool: &PgPool) -> anyhow::Result<Vec<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT user_id FROM member_github_accounts ORDER BY user_id")
            .fetch_all(pool)
            .await?,
    )
}

async fn installations(pool: &PgPool) -> anyhow::Result<Vec<i64>> {
    Ok(
        sqlx::query_scalar("SELECT installation_id FROM github_installations")
            .fetch_all(pool)
            .await?,
    )
}

/// The issuer installation administrators sign in with.
const ISSUER: &str = "https://identity.test";

/// A Studio whose sandbox access is a stand-in holding App 1. Its two seeded
/// members are linked in Studio, in sandbox access and in one organization,
/// with installation 7 connected and a repository bound.
struct Connected {
    state: AppState,
    stand_in: SandboxAccessStandIn,
    github: GitHub,
    gateway: Gateway,
    members: [Uuid; 2],
}

impl Connected {
    async fn start(pool: &PgPool) -> anyhow::Result<Self> {
        let (state, ..) = crate::model_access::smoke::seed(pool.clone()).await?;
        let (_, api) = fake::GitHub::serve().await?;
        let stand_in = SandboxAccessStandIn::serve(&api).await?;
        let (org, _, members) = seed(pool, Some("writer"), Some("admin")).await?;
        members_of(pool, org, &members).await?;
        stand_in.link(members[0]);
        stand_in.link_as(members[1], "admin");
        Ok(Self {
            state,
            github: learning(stand_in.access(), &api),
            stand_in,
            gateway: Gateway::serve().await?,
            members,
        })
    }

    fn state(&self) -> State<AppState> {
        State(self.state.clone())
    }

    fn host(&self) -> Host<'_> {
        Host {
            github: &self.github,
            gateway: Ok(self.gateway.access()),
            issuer: Some(ISSUER.into()),
        }
    }

    /// Where a `created` request with `flow` sends the browser.
    async fn lands(&self, user: CurrentUser, flow: &str) -> String {
        let input = Created {
            code: Some("code".into()),
            state: Some(flow.into()),
        };
        let response = created(self.state(), user, self.host(), Query(input)).await;
        response.headers()["location"]
            .to_str()
            .expect("location")
            .to_owned()
    }

    /// The flow of a manifest `user` starts.
    async fn starts(&self, user: CurrentUser) -> AppResult<String> {
        let new = Json(NewApp { organization: None });
        let started = manifest(self.state(), user, self.host(), new).await?.0;
        let url = started["url"].as_str().expect("url");
        Ok(url.split("state=").nth(1).expect("state").to_owned())
    }
}

/// Someone signed in `minutes` ago, an installation administrator or not.
async fn signed_in(
    pool: &PgPool,
    administrator: bool,
    minutes: i32,
) -> anyhow::Result<CurrentUser> {
    let user = CurrentUser {
        user_id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
    };
    let identity = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Signed in')")
        .bind(user.user_id)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,$4)")
        .bind(identity)
        .bind(user.user_id)
        .bind(ISSUER)
        .bind(identity.to_string())
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO browser_sessions(id,user_id,identity_id,session_hash,csrf_token,login_kind,expires_at,authentication_time) VALUES($1,$2,$3,$4,'csrf','oidc',now()+interval '1 hour',now()-make_interval(mins=>$5))")
        .bind(user.session_id)
        .bind(user.user_id)
        .bind(identity)
        .bind(user.session_id.to_string())
        .bind(minutes)
        .execute(pool)
        .await?;
    if administrator {
        sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES($1)")
            .bind(identity)
            .execute(pool)
            .await?;
    }
    Ok(user)
}

/// The credentials of App `app_id`, as an administrator gives them.
fn credentials(app_id: u64) -> Json<wire::AppCredentials> {
    Json(wire::AppCredentials {
        app_id,
        client_id: format!("Iv1.own-{app_id}"),
        slug: format!("app-{app_id}"),
        private_key: "key".into(),
        client_secret: "secret".into(),
    })
}

/// Whether `answer` is the refusal of a change while something is connected.
fn connected_first(answer: AppResult<Json<Value>>) -> bool {
    matches!(answer, Err(AppError::Conflict(why)) if why == CONNECTED)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_the_app_changes_only_while_nothing_is_connected() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_own_app_connected", |pool| async move {
        let studio = Connected::start(&pool).await?;
        let admin = signed_in(&pool, true, 0).await?;
        let shown = show(studio.state(), admin, studio.host()).await?.0;
        assert_eq!(
            shown["connected"],
            json!({"installations": 1, "members": 2})
        );

        // On the platform App: no own App is taken, and no one is sent to
        // GitHub to create one.
        assert!(connected_first(
            put(studio.state(), admin, studio.host(), credentials(2)).await
        ));
        assert!(matches!(
            studio.starts(admin).await,
            Err(AppError::Conflict(why)) if why == CONNECTED
        ));
        // On the tenant's own App: neither a return nor another App.
        studio.stand_in.hold(Some(own(2)));
        assert!(connected_first(
            delete(studio.state(), admin, studio.host()).await
        ));
        assert!(connected_first(
            put(studio.state(), admin, studio.host(), credentials(3)).await
        ));
        assert_eq!(studio.stand_in.changes(), Vec::<&str>::new());
        let flows: i64 = sqlx::query_scalar("SELECT count(*) FROM github_flows")
            .fetch_one(&pool)
            .await?;
        assert_eq!(flows, 0);

        // The same App again, as with a new key, is taken as things are.
        let saved = put(studio.state(), admin, studio.host(), credentials(2))
            .await?
            .0;
        assert_eq!(saved["app"], json!({"slug": "app-2", "own": true}));
        assert_eq!(studio.stand_in.changes(), ["PUT"]);
        assert_eq!(linked_rows(&pool).await?.len(), 2);
        assert_eq!(installations(&pool).await?, vec![7]);

        // Sandbox access decides it too, where it makes the change: a link
        // it holds refuses another App, in the same words.
        let client = access(&studio.github)?;
        assert!(matches!(
            client.remove_app().await,
            Err(AppError::Conflict(why)) if why == CONNECTED
        ));
        assert_eq!(studio.stand_in.changes(), ["PUT", "DELETE"]);
        assert_eq!(
            show(studio.state(), admin, studio.host()).await?.0["app"],
            json!({"slug": "app-2", "own": true})
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_disconnecting_github_for_everyone_says_what_remains_and_is_asked_again()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_own_app_disconnect", |pool| async move {
        let studio = Connected::start(&pool).await?;
        let admin = signed_in(&pool, true, 0).await?;
        let [member, gone] = studio.members;
        // The second member is in no organization now. A third is linked in
        // sandbox access only, as after an answer that was lost. Both count.
        sqlx::query("DELETE FROM memberships WHERE user_id=$1")
            .bind(gone)
            .execute(&pool)
            .await?;
        studio.stand_in.link_as(Uuid::new_v4(), "two-only");
        let shown = show(studio.state(), admin, studio.host()).await?.0;
        assert_eq!(
            shown["connected"],
            json!({"installations": 1, "members": 3})
        );
        let all = || disconnect(studio.state(), admin, studio.host());
        let own = || put(studio.state(), admin, studio.host(), credentials(2));

        // A running thread holds a credential: the installation goes, and
        // the members stay linked, with nothing set aside.
        let attached = wire::Refusal::CredentialAttached;
        studio.stand_in.refuse_unlinks(Some(attached));
        let left = all().await?.0;
        assert_eq!(
            left["remains"],
            "A running thread still uses GitHub. Wait a minute, then select Disconnect GitHub for everyone again."
        );
        assert_eq!(left["connected"], json!({"installations": 0, "members": 3}));
        assert_eq!(linked_rows(&pool).await?.len(), 2);
        assert!(connected_first(own().await));

        // The credential cannot be removed: the same, with its own reason.
        let failed = wire::Refusal::CredentialStoreFailed;
        studio.stand_in.refuse_unlinks(Some(failed));
        assert_eq!(all().await?.0["remains"], UNAVAILABLE);
        assert_eq!(studio.stand_in.linked().len(), 3);
        studio.stand_in.refuse_unlinks(None);
        // Studio removed the credential too, of the one member it can act
        // for, as a sandbox access that only forgets a link needs. While
        // that fails, sandbox access is not asked to forget that member.
        let removals = || {
            let calls = studio.gateway.calls();
            calls.into_iter().map(|(_, provider)| provider).collect::<BTreeSet<_>>()
        };
        assert_eq!(removals(), [authority::user_provider(member)].into());
        studio.gateway.answer(tonic::Code::FailedPrecondition);
        let left = all().await?.0;
        assert!(left["remains"].as_str().is_some_and(|why| why.starts_with("A running thread")));
        assert_eq!(studio.stand_in.linked(), vec![member]);
        assert_eq!(linked_rows(&pool).await?, vec![member]);
        studio.gateway.answer(tonic::Code::Ok);

        // Sandbox access cannot say who is linked: that is not "no one".
        studio.stand_in.answers(wire::route::LINKS, false);
        let unknown = |answer: AppResult<Json<Value>>| {
            matches!(answer, Err(AppError::Unavailable(_)))
        };
        assert!(unknown(show(studio.state(), admin, studio.host()).await));
        assert!(unknown(all().await));
        assert!(unknown(own().await));
        assert_eq!(studio.stand_in.changes(), Vec::<&str>::new());
        studio.stand_in.answers(wire::route::LINKS, true);

        // The member connects again after sandbox access forgot them and
        // before Studio removes its row: the new row stays, with the link
        // sandbox access now holds, and the answer says so.
        let (again, reconnect) = (studio.stand_in.clone(), pool.clone());
        let hook = move |unlinked| -> futures::future::BoxFuture<'static, ()> {
            let (again, reconnect) = (again.clone(), reconnect.clone());
            Box::pin(async move {
                if unlinked != member {
                    return;
                }
                again.link(member);
                sqlx::query("UPDATE member_github_accounts SET linked_at=now()+interval '1 second' WHERE user_id=$1")
                    .bind(member)
                    .execute(&reconnect)
                    .await
                    .expect("reconnected");
            })
        };
        studio.stand_in.after_unlink(Some(Arc::new(hook)));
        let left = all().await?.0;
        assert_eq!(
            left["remains"],
            "A member connected GitHub again. Select Disconnect GitHub for everyone again."
        );
        assert_eq!(left["connected"], json!({"installations": 0, "members": 1}));
        assert_eq!(linked_rows(&pool).await?, vec![member]);
        assert_eq!(studio.stand_in.linked(), vec![member]);
        studio.stand_in.after_unlink(None);

        // Asked again: no one remains, in Studio or in sandbox access, and
        // the App can change.
        let done = all().await?.0;
        assert_eq!(done["remains"], Value::Null);
        assert_eq!(done["connected"], json!({"installations": 0, "members": 0}));
        assert_eq!(linked_rows(&pool).await?, Vec::<Uuid>::new());
        assert_eq!(studio.stand_in.linked(), Vec::<Uuid>::new());
        assert_eq!(own().await?.0["app"], json!({"slug": "app-2", "own": true}));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_change_is_settled_by_sandbox_access_own_answer() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_own_app_answer", |pool| async move {
        let studio = Connected::start(&pool).await?;
        let admin = signed_in(&pool, true, 0).await?;
        let clean = disconnect(studio.state(), admin, studio.host()).await?.0;
        assert_eq!(clean["connected"], json!({"installations": 0, "members": 0}));
        let change = || put(studio.state(), admin, studio.host(), credentials(2));
        let platform = json!({"slug": "app-1", "own": false});
        let tenants = json!({"slug": "app-2", "own": true});

        // Sandbox access refuses the App: nothing changed.
        let refused = wire::Refusal::AppRefused;
        studio
            .stand_in
            .answer_with(Some((refused.status().as_u16(), Some(refused.code()))));
        assert!(matches!(change().await, Err(AppError::Invalid(_))));
        let shown = show(studio.state(), admin, studio.host()).await?.0;
        assert_eq!(shown["app"], platform);

        // Sandbox access takes the App and its answer is lost: the answer is
        // the App it holds, not an error that would have the App made again.
        studio.stand_in.answer_with(Some((502, None)));
        assert_eq!(change().await?.0["app"], tenants);
        // The same App again with the answer lost: whether it was taken
        // cannot be told, so the error stands.
        assert!(matches!(change().await, Err(AppError::Unavailable(_))));
        studio.stand_in.answer_with(None);
        assert_eq!(
            delete(studio.state(), admin, studio.host()).await?.0["app"],
            platform
        );

        // Sandbox access takes the App, answers, and then cannot say which
        // App it holds: its answer to the change is enough, and Studio holds
        // that App from then on.
        // Nor can it list its links then: what was connected was read
        // before the change, and a change that was made is never an error.
        let silent: &[&str] = &[wire::route::APP, wire::route::LINKS];
        studio.stand_in.silent_after_change(silent);
        let changed = change().await?.0;
        assert_eq!(changed["app"], tenants);
        assert_eq!(
            changed["connected"],
            json!({"installations": 0, "members": 0})
        );
        assert_eq!(studio.github.app().await?.slug, "app-2");
        // A return to the platform App answers no App, so it is asked for;
        // the links are not.
        studio.stand_in.silent_after_change(&[wire::route::LINKS]);
        studio.stand_in.answers(wire::route::APP, true);
        studio.stand_in.answers(wire::route::LINKS, true);
        assert_eq!(
            delete(studio.state(), admin, studio.host()).await?.0["app"],
            platform
        );
        studio.stand_in.silent_after_change(&[]);
        // The same on GitHub's return with a created App: created, never the
        // page for a setup that could not be confirmed.
        let flow = studio.starts(admin).await?;
        let other = studio.starts(admin).await?;
        studio.stand_in.silent_after_change(silent);
        assert_eq!(studio.lands(admin, &flow).await, "/?githubApp=created");
        assert_eq!(studio.github.app().await?.slug, "app-2");
        // A reload of that address finds the flow spent and the tenant's own
        // App in use: created still.
        studio.stand_in.silent_after_change(&[]);
        assert_eq!(studio.lands(admin, &flow).await, "/?githubApp=created");

        // GitHub's return is refused when someone connected since the
        // manifest was started: the earlier App stays, and sandbox access
        // is asked for nothing.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,1,'writer')")
            .bind(studio.members[0])
            .execute(&pool)
            .await?;
        let asked = studio.stand_in.changes().len();
        assert_eq!(
            studio.lands(admin, &other).await,
            "/?githubAppError=connected"
        );
        assert_eq!(studio.stand_in.changes().len(), asked);
        assert_eq!(
            show(studio.state(), admin, studio.host()).await?.0["app"],
            tenants
        );
        // With that flow spent too, the address is an expired setup once the
        // platform App is in use.
        sqlx::query("DELETE FROM member_github_accounts")
            .execute(&pool)
            .await?;
        assert_eq!(
            delete(studio.state(), admin, studio.host()).await?.0["app"],
            platform
        );
        assert_eq!(
            studio.lands(admin, &other).await,
            "/?githubAppError=expired"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_only_a_recently_signed_in_installation_administrator_changes_the_app()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_own_app_gates", |pool| async move {
        let studio = Connected::start(&pool).await?;
        let (state, host) = (|| studio.state(), || studio.host());

        // Not an installation administrator: every route refuses.
        let member = signed_in(&pool, false, 0).await?;
        let forbidden = |answer: AppResult<Json<Value>>| matches!(answer, Err(AppError::Forbidden));
        assert!(forbidden(show(state(), member, host()).await));
        assert!(forbidden(put(state(), member, host(), credentials(2)).await));
        assert!(forbidden(delete(state(), member, host()).await));
        assert!(forbidden(disconnect(state(), member, host()).await));
        assert!(matches!(studio.starts(member).await, Err(AppError::Forbidden)));
        assert_eq!(studio.lands(member, "state").await, "/?githubAppError=failed");

        // An administrator who signed in more than five minutes ago may look,
        // and must sign in again for anything else.
        let stale = signed_in(&pool, true, 6).await?;
        let sign_in = |answer: AppResult<Json<Value>>| {
            matches!(answer, Err(AppError::ReauthenticationRequired))
        };
        assert!(show(state(), stale, host()).await.is_ok());
        assert!(sign_in(put(state(), stale, host(), credentials(2)).await));
        assert!(sign_in(delete(state(), stale, host()).await));
        assert!(sign_in(disconnect(state(), stale, host()).await));
        assert!(matches!(
            studio.starts(stale).await,
            Err(AppError::ReauthenticationRequired)
        ));

        // A sandbox access older than tenant Apps cannot hold one: no change
        // is asked of it, and no one is sent to GitHub to create an App. The
        // page shows Studio's own count, and asks it for no links.
        let admin = signed_in(&pool, true, 0).await?;
        studio.stand_in.hold(Some(wire::AppIdentity {
            own: None,
            ..held(1)
        }));
        studio.stand_in.answers(wire::route::LINKS, false);
        let shown = show(state(), admin, host()).await?.0;
        assert_eq!(shown["available"], false);
        assert_eq!(
            shown["connected"],
            json!({"installations": 1, "members": 2})
        );
        studio.stand_in.answers(wire::route::LINKS, true);
        let cannot = |answer: AppResult<Json<Value>>| {
            matches!(answer, Err(AppError::Conflict(why)) if why.contains("cannot hold your own GitHub App"))
        };
        assert!(cannot(put(state(), admin, host(), credentials(2)).await));
        assert!(cannot(delete(state(), admin, host()).await));
        assert!(cannot(disconnect(state(), admin, host()).await));
        assert!(matches!(
            studio.starts(admin).await,
            Err(AppError::Conflict(why)) if why.contains("cannot hold your own GitHub App")
        ));

        // A sandbox access that holds no App, as one from before its GitHub
        // routes: the page still loads, with Studio's own count.
        studio.stand_in.hold(None);
        studio.stand_in.answers(wire::route::LINKS, false);
        let shown = show(state(), admin, host()).await?.0;
        assert_eq!(shown["available"], false);
        assert_eq!(shown["app"], Value::Null);
        assert_eq!(
            shown["connected"],
            json!({"installations": 1, "members": 2})
        );
        studio.stand_in.answers(wire::route::LINKS, true);

        // GitHub's return is taken only with the flow its administrator
        // started: another's, or none, reaches sandbox access with nothing.
        studio.stand_in.hold(Some(held(1)));
        flows::record_app_flow(&pool, "flow", admin.user_id).await?;
        assert_eq!(studio.lands(stale, "flow").await, "/?githubAppError=expired");
        assert_eq!(studio.lands(admin, "unknown").await, "/?githubAppError=expired");

        // None of that asked sandbox access for a change, or removed anything.
        assert_eq!(studio.stand_in.changes(), Vec::<&str>::new());
        assert_eq!(studio.gateway.calls(), Vec::new());
        assert_eq!(studio.stand_in.linked().len(), 2);
        assert_eq!(linked_rows(&pool).await?.len(), 2);
        assert_eq!(installations(&pool).await?, vec![7]);
        Ok(())
    })
    .await
}
