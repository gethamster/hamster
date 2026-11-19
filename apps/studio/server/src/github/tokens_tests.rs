use super::*;
use crate::github::access::tests::SandboxAccessStandIn;
use sqlx::PgPool;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
};
use system_github_authority::fake::{self, GitHub};

/// An organization and project with repositories 2 and 3 of installation 7,
/// bound by `first` and `second` (each a login of the fake GitHub, or `None`
/// for a member who never linked GitHub in Studio). Answers the binders too.
pub(crate) async fn seed(
    pool: &PgPool,
    first: Option<&str>,
    second: Option<&str>,
) -> anyhow::Result<(Uuid, Uuid, [Uuid; 2])> {
    let (org, project) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Guard',$2)")
        .bind(org)
        .bind(format!("guard-{}", org.simple()))
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Guard','guard')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'owner-7','Organization')").bind(org).execute(pool).await?;
    let mut members = [Uuid::nil(); 2];
    for (index, (repository, name, login)) in [(2, "acme/two", first), (3, "acme/three", second)]
        .into_iter()
        .enumerate()
    {
        let member = Uuid::new_v4();
        members[index] = member;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Binder')")
            .bind(member)
            .execute(pool)
            .await?;
        if let Some(login) = login {
            sqlx::query(
                "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,$3)",
            )
            .bind(member)
            .bind(fake::user_id(login) as i64)
            .bind(login)
            .execute(pool)
            .await?;
        }
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,7,$3,$4,'main',$5)")
            .bind(project)
            .bind(org)
            .bind(repository)
            .bind(name)
            .bind(member)
            .execute(pool)
            .await?;
    }
    Ok((org, project, members))
}

async fn bound(pool: &PgPool, project: Uuid) -> anyhow::Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT repository_id FROM project_repositories WHERE project_id=$1 ORDER BY repository_id",
    )
    .bind(project)
    .fetch_all(pool)
    .await?)
}

async fn revocations(pool: &PgPool, project: Uuid) -> anyhow::Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT data->>'reason' FROM audit_events WHERE resource_id=$1 AND action='project.repositories.revoked' AND actor_id IS NULL ORDER BY id",
    )
    .bind(project)
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_binder_who_lost_write_is_unbound_and_the_rest_still_mint() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_rotation_denied", |pool| async move {
        let (github, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        for denied in ["reader", "stranger", "imposter", "nobody"] {
            let (org, project, _) = seed(&pool, Some("writer"), Some(denied)).await?;
            let rotated = rotate(&pool, &app, org, project).await?;
            assert!(matches!(rotated, Rotation::Token { .. }), "{denied}");
            assert_eq!(bound(&pool, project).await?, vec![2], "{denied}");
            assert_eq!(
                revocations(&pool, project).await?,
                vec!["binder_cannot_push"]
            );
        }
        // Each rotation minted once for both repositories, checked both binders with
        // that token, then minted once for the one that stayed.
        let minted = github.minted();
        assert_eq!(minted.len(), 8);
        assert_eq!(minted[0], vec![2, 3]);
        assert_eq!(minted[1], vec![2]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_an_unanswered_check_mints_nothing_and_keeps_every_binding() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_rotation_unknown", |pool| async move {
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        for unknown in ["flaky", "limited", "forbidden"] {
            let (org, project, _) = seed(&pool, Some("reader"), Some(unknown)).await?;
            assert!(matches!(
                rotate(&pool, &app, org, project).await,
                Err(AppError::Unavailable(_))
            ));
            assert_eq!(bound(&pool, project).await?, vec![2, 3], "{unknown}");
            assert!(revocations(&pool, project).await?.is_empty());
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_binder_who_never_linked_or_whose_user_is_gone_waits() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_rotation_never_linked", |pool| async move {
        let (github, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        // Repository 2's binder never linked GitHub; repository 3's user is deleted.
        let (org, project, members) = seed(&pool, None, Some("writer")).await?;
        sqlx::query(
            "UPDATE project_repositories SET added_by=NULL WHERE project_id=$1 AND repository_id=3",
        )
        .bind(project)
        .execute(&pool)
        .await?;
        assert!(matches!(
            rotate(&pool, &app, org, project).await,
            Ok(Rotation::Waiting { unbound: false })
        ));
        assert_eq!(bound(&pool, project).await?, vec![2, 3]);
        assert!(revocations(&pool, project).await?.is_empty());
        assert!(github.minted().is_empty());
        // Once the binder links, their repository mints; the other still waits.
        sqlx::query(
            "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,'writer')",
        )
        .bind(members[0])
        .bind(fake::USER_ID as i64)
        .execute(&pool)
        .await?;
        assert!(matches!(
            rotate(&pool, &app, org, project).await,
            Ok(Rotation::Token { .. })
        ));
        assert_eq!(github.minted(), vec![vec![2]]);
        assert_eq!(bound(&pool, project).await?, vec![2, 3]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_an_installation_github_refuses_waits_and_keeps_its_bindings() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_rotation_refused", |pool| async move {
        let (github, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        let (org, project, _) = seed(&pool, Some("writer"), Some("writer")).await?;
        // The fake refuses every mint in installation 4 (403).
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,4,'owner-4','Organization')")
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE project_repositories SET installation_id=4 WHERE project_id=$1")
            .bind(project)
            .execute(&pool)
            .await?;
        assert!(matches!(
            rotate(&pool, &app, org, project).await,
            Ok(Rotation::Waiting { unbound: false })
        ));
        // The mint, and the metadata mint that would list what is left: both refused.
        assert_eq!(github.minted(), vec![vec![2, 3], vec![]]);
        assert_eq!(bound(&pool, project).await?, vec![2, 3]);
        assert!(revocations(&pool, project).await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_unlinking_github_unbinds_what_the_member_added_with_that_reason()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_unlink_unbinds", |pool| async move {
        let (state, _, _, _) = crate::model_access::smoke::seed(pool.clone()).await?;
        let (_, project, members) = seed(&pool, Some("writer"), Some("admin")).await?;
        unbind_member(&state, members[0]).await?;
        assert_eq!(bound(&pool, project).await?, vec![3]);
        assert_eq!(
            revocations(&pool, project).await?,
            vec!["binder_unlinked_github"]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_read_mint_changes_no_state_even_when_its_binder_lost_write()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_read_mint", |pool| async move {
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        let (org, project, _) = seed(&pool, Some("writer"), Some("reader")).await?;
        let lost = Grant::load(&pool, org, project, 3).await?.expect("linked");
        assert!(matches!(
            app.token_for(&lost, None).await,
            Err(AppError::Forbidden)
        ));
        let kept = Grant::load(&pool, org, project, 2).await?.expect("linked");
        assert!(app.token_for(&kept, None).await.is_ok());
        assert_eq!(bound(&pool, project).await?, vec![2, 3]);
        assert!(revocations(&pool, project).await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_switching_to_access_mode_waits_for_links_and_deletes_nothing()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_mode_switch", |pool| async move {
        let (_, api) = GitHub::serve().await?;
        let (org, project, members) = seed(&pool, Some("writer"), Some("writer")).await?;
        let key = GitHubApp::fixture(&api);
        assert!(matches!(
            rotate(&pool, &key, org, project).await?,
            Rotation::Token { .. }
        ));

        // The same rows under sandbox access, which never saw these members link,
        // so no installation is connected there.
        let stand_in = SandboxAccessStandIn::serve(&api).await?;
        let access = stand_in.app(&api);
        assert!(matches!(
            rotate(&pool, &access, org, project).await?,
            Rotation::Waiting { unbound: false }
        ));
        let grant = Grant::load(&pool, org, project, 2).await?.expect("linked");
        assert!(matches!(
            access.token_for(&grant, None).await,
            Err(AppError::NotFound)
        ));
        assert_eq!(bound(&pool, project).await?, vec![2, 3]);
        assert!(revocations(&pool, project).await?.is_empty());

        // One binder links, which connects the installation. Only that binder's
        // repository is minted, and the other still waits without being removed.
        stand_in.link(members[0]);
        let Rotation::Token { .. } = rotate(&pool, &access, org, project).await? else {
            panic!("the linked binder's repository mints");
        };
        assert_eq!(stand_in.minted_for(), vec![2]);
        assert_eq!(bound(&pool, project).await?, vec![2, 3]);
        stand_in.link(members[1]);
        assert!(matches!(
            rotate(&pool, &access, org, project).await?,
            Rotation::Token { .. }
        ));
        assert_eq!(stand_in.minted_for(), vec![2, 3]);
        assert!(revocations(&pool, project).await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_renamed_repository_takes_githubs_current_name_at_rotation() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_rotation_renamed", |pool| async move {
        let (_, api) = GitHub::serve().await?;
        let (org, project, members) = seed(&pool, Some("writer"), Some("writer")).await?;
        let renamed = || async {
            sqlx::query("UPDATE project_repositories SET full_name='acme/old-two' WHERE project_id=$1 AND repository_id=2")
                .bind(project)
                .execute(&pool)
                .await
        };
        let name = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT full_name FROM project_repositories WHERE project_id=$1 AND repository_id=2",
            )
            .bind(project)
            .fetch_one(&pool)
            .await
        };
        // Key mode, and through sandbox access, which carries the names over the wire.
        let stand_in = SandboxAccessStandIn::serve(&api).await?;
        stand_in.link(members[0]);
        stand_in.link(members[1]);
        for app in [GitHubApp::fixture(&api), stand_in.app(&api)] {
            renamed().await?;
            assert!(matches!(
                rotate(&pool, &app, org, project).await?,
                Rotation::Token { .. }
            ));
            assert_eq!(name().await?, "acme/two");
        }
        assert_eq!(bound(&pool, project).await?, vec![2, 3]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_unbinding_while_the_rest_waits_says_the_stored_token_must_go()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_rotation_unbound_waiting", |pool| async move {
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        // Repository 2's binder lost write; repository 3's binder never linked.
        let (org, project, _) = seed(&pool, Some("reader"), None).await?;
        assert!(matches!(
            rotate(&pool, &app, org, project).await?,
            Rotation::Waiting { unbound: true }
        ));
        assert_eq!(bound(&pool, project).await?, vec![3]);
        assert_eq!(
            revocations(&pool, project).await?,
            vec!["binder_cannot_push"]
        );
        // Nothing removed on the next pass, so a stored token may stay.
        assert!(matches!(
            rotate(&pool, &app, org, project).await?,
            Rotation::Waiting { unbound: false }
        ));
        Ok(())
    })
    .await
}

/// `written()` is process-wide, and `recheck_waiting` clears every waiting entry,
/// so the tests that read it run one at a time.
static WRITTEN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn a_link_rechecks_only_waiting_projects() {
    let _alone = WRITTEN.lock();
    let (minted, waiting) = (Uuid::new_v4(), Uuid::new_v4());
    let now = chrono::Utc::now();
    if let Ok(mut map) = written().lock() {
        map.insert(minted, Written::Expires(now + chrono::Duration::hours(1)));
        map.insert(waiting, Written::Waiting(now + WAITING_RECHECK));
    }
    assert!(!due(minted, now));
    assert!(!due(waiting, now));
    recheck_waiting();
    assert!(!due(minted, now), "a stored token is not re-minted early");
    assert!(due(waiting, now));
    assert!(due(waiting, now + WAITING_RECHECK));
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_an_unbind_leaves_a_binding_re_bound_since_it_was_checked() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_unbind_rebound", |pool| async move {
        let (org, project, members) = seed(&pool, Some("writer"), Some("reader")).await?;
        // A manager re-binds repository 3 to the writer after the reader was checked.
        sqlx::query(
            "UPDATE project_repositories SET added_by=$2 WHERE project_id=$1 AND repository_id=3",
        )
        .bind(project)
        .bind(members[0])
        .execute(&pool)
        .await?;
        let checked = Revocation {
            repository_id: 3,
            full_name: "acme/three",
            added_by: Some(members[1]),
            why: Revoked::CannotPush,
        };
        assert!(!unbind(&pool, org, project, &[checked]).await?);
        assert_eq!(bound(&pool, project).await?, vec![2, 3]);
        assert!(revocations(&pool, project).await?.is_empty());
        Ok(())
    })
    .await
}

/// Sandbox access's OpenShell provider calls, each answered with one gRPC code,
/// recording every method with the provider a `DeleteProvider` names.
pub(crate) struct Gateway {
    endpoint: String,
    calls: Arc<Mutex<Vec<(String, String)>>>,
    code: Arc<AtomicI32>,
    identity: system_identity::test_util::IdentityFixture,
    providers: Arc<
        Mutex<
            std::collections::HashMap<
                (String, String),
                system_sandbox_access::proto::openshell::datamodel::v1::Provider,
            >,
        >,
    >,
}

/// A unary gRPC answer: the empty message on success, then the status trailer.
struct Reply(VecDeque<http_body::Frame<axum::body::Bytes>>);

impl http_body::Body for Reply {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;
    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::task::Poll::Ready(self.get_mut().0.pop_front().map(Ok))
    }
}

impl Gateway {
    pub(crate) async fn serve() -> anyhow::Result<Self> {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let code = Arc::new(AtomicI32::new(0));
        let providers = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let stored = providers.clone();
        let (seen, answer) = (calls.clone(), code.clone());
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let (seen, answer) = (seen.clone(), answer.clone());
            let stored = stored.clone();
            async move {
                let method = request
                    .uri()
                    .path()
                    .trim_start_matches("/openshell.v1.OpenShell/")
                    .to_owned();
                let runtime = request
                    .headers()
                    .get("x-openshell-runtime")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("docker")
                    .to_owned();
                let body = axum::body::to_bytes(request.into_body(), 1 << 20)
                    .await
                    .unwrap_or_default();
                // A five-byte frame header, then field 1 (the provider name) of
                // `DeleteProvider`: its tag, a one-byte length, the name.
                let named = match (method.as_str(), body.get(6)) {
                    ("DeleteProvider", Some(&length)) => body
                        .get(7..7 + length as usize)
                        .map(|name| String::from_utf8_lossy(name).into_owned())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                let code = answer.load(Ordering::SeqCst);
                if code == 0 && matches!(method.as_str(), "CreateProvider" | "UpdateProvider") {
                    use prost::Message;
                    use system_sandbox_access::proto::openshell::v1::{
                        CreateProviderRequest, UpdateProviderRequest,
                    };
                    let provider = match method.as_str() {
                        "CreateProvider" => {
                            CreateProviderRequest::decode(&body[5..])
                                .expect("valid provider frame")
                                .provider
                        }
                        _ => {
                            UpdateProviderRequest::decode(&body[5..])
                                .expect("valid provider frame")
                                .provider
                        }
                    }
                    .expect("provider write");
                    let name = provider
                        .metadata
                        .as_ref()
                        .expect("provider metadata")
                        .name
                        .clone();
                    stored
                        .lock()
                        .expect("providers")
                        .insert((runtime, name), provider);
                }
                seen.lock().expect("calls").push((method, named));
                let mut frames = VecDeque::new();
                if code == 0 {
                    frames.push_back(http_body::Frame::data(axum::body::Bytes::from_static(
                        &[0; 5],
                    )));
                }
                let mut trailers = axum::http::HeaderMap::new();
                trailers.insert("grpc-status", code.into());
                frames.push_back(http_body::Frame::trailers(trailers));
                axum::response::Response::builder()
                    .header("content-type", "application/grpc")
                    .body(axum::body::Body::new(Reply(frames)))
                    .unwrap_or_default()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self {
            endpoint,
            calls,
            code,
            identity: system_identity::test_util::IdentityFixture::start().await,
            providers,
        })
    }

    pub(crate) fn access(&self) -> SandboxAccess {
        SandboxAccess::new(
            self.endpoint.clone(),
            "tenant".into(),
            None,
            self.identity.path.clone(),
        )
    }

    pub(crate) fn configure(&self, command: &mut tokio::process::Command) {
        command
            .env("STUDIO_SANDBOX_ACCESS_URL", &self.endpoint)
            .env("STUDIO_SANDBOX_ACCESS_TENANT", "tenant")
            .env("SYSTEM_SERVICE_IDENTITY_FILE", &self.identity.path)
            .env("SYSTEM_SANDBOX_RUNTIME_MODE", "dual")
            .env("STUDIO_DEV_WEBHOOKS", "loopback");
    }

    /// Answer every later call with this gRPC code.
    pub(crate) fn answer(&self, code: tonic::Code) {
        self.code.store(code as i32, Ordering::SeqCst);
    }

    pub(crate) fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().expect("calls").clone()
    }

    pub(crate) fn credential(&self, member: Uuid) -> Option<String> {
        self.providers
            .lock()
            .expect("providers")
            .get(&(
                "docker".to_owned(),
                system_github_authority::user_provider(member),
            ))
            .and_then(|provider| {
                provider
                    .credentials
                    .get(system_github_authority::USER_CREDENTIAL)
            })
            .cloned()
    }
}

fn deleted(project: Uuid) -> (String, String) {
    ("DeleteProvider".into(), repo_provider(project))
}

#[test]
fn a_token_that_outlived_its_repositories_is_deleted_first_and_stays_due() {
    let _alone = WRITTEN.lock();
    let now = chrono::Utc::now();
    let expires = Some(Written::Expires(now + chrono::Duration::hours(1)));
    let waiting = Some(Written::Waiting(now + WAITING_RECHECK));
    for (removed, written, owed) in [
        (false, None, false),
        (true, None, true),
        (false, expires, false),
        (true, expires, true),
        (false, waiting, false),
        (true, waiting, true),
        (false, Some(Written::Stale), true),
    ] {
        assert_eq!(owes_delete(removed, written), owed);
    }
    let stale = Uuid::new_v4();
    record(stale, Some(Written::Stale));
    recheck_waiting();
    assert!(matches!(recorded(stale), Some(Written::Stale)));
    assert!(due(stale, now));
}

#[test]
fn a_failed_rotation_waits_unless_its_token_is_stale() {
    let _alone = WRITTEN.lock();
    let now = chrono::Utc::now();
    let (failed, stale) = (Uuid::new_v4(), Uuid::new_v4());
    record(failed, Some(Written::Expires(now)));
    record(stale, Some(Written::Stale));
    back_off(failed, now);
    back_off(stale, now);
    assert!(!due(failed, now));
    assert!(due(failed, now + FAILED_RECHECK));
    assert!(matches!(recorded(stale), Some(Written::Stale)));
    assert!(due(stale, now));
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_unlinking_deletes_the_stored_token_before_a_mint_that_fails() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_unlink_deletes_first", |pool| async move {
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        let gateway = Gateway::serve().await?;
        let access = gateway.access();
        // GitHub answers 502 when the remaining binder is checked.
        let (_, project, members) = seed(&pool, Some("writer"), Some("flaky")).await?;
        unbind_member_with(&pool, Some((&app, &access)), members[0]).await?;
        assert_eq!(bound(&pool, project).await?, vec![3]);
        assert_eq!(gateway.calls(), vec![deleted(project)]);
        assert!(recorded(project).is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_failed_delete_is_not_recorded_as_waiting_and_is_retried_first()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_rotation_delete_fails", |pool| async move {
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        let gateway = Gateway::serve().await?;
        let access = gateway.access();
        // Repository 2's binder lost write; repository 3's binder never linked.
        let (org, project, _) = seed(&pool, Some("reader"), None).await?;
        let now = chrono::Utc::now();
        gateway.answer(tonic::Code::Unavailable);
        assert!(
            store_rotation(&pool, &app, &access, org, project, false)
                .await
                .is_err()
        );
        assert_eq!(bound(&pool, project).await?, vec![3]);
        assert!(matches!(recorded(project), Some(Written::Stale)));
        assert!(due(project, now));
        // The next pass deletes before it checks anything, then waits.
        gateway.answer(tonic::Code::Ok);
        store_rotation(&pool, &app, &access, org, project, false).await?;
        assert_eq!(gateway.calls(), vec![deleted(project), deleted(project)]);
        assert!(matches!(recorded(project), Some(Written::Waiting(_))));
        assert!(!due(project, now));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_repository_that_left_the_installation_is_unbound_and_the_rest_still_mint()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_rotation_left_installation", |pool| async move {
        let (github, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        github.leave(3);
        let (org, project, _) = seed(&pool, Some("writer"), Some("writer")).await?;
        assert!(matches!(
            rotate(&pool, &app, org, project).await?,
            Rotation::Token { unbound: true, .. }
        ));
        assert_eq!(bound(&pool, project).await?, vec![2]);
        assert_eq!(
            revocations(&pool, project).await?,
            vec!["repository_left_installation"]
        );
        Ok(())
    })
    .await
}
