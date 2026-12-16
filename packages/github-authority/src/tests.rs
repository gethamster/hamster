use super::*;
use fake::GitHub;

async fn app() -> (App, GitHub) {
    let (github, url) = GitHub::serve().await.expect("fake GitHub");
    (App::fixture(1, &url), github)
}

fn account(login: &str) -> GitHubAccount {
    GitHubAccount {
        github_user_id: fake::user_id(login),
        login: login.into(),
    }
}

fn bound(repository_id: u64, account: &GitHubAccount) -> Bound<'_> {
    Bound {
        repository_id,
        account,
    }
}

#[test]
fn only_write_and_admin_grant_write() {
    for permission in ["write", "admin"] {
        assert!(grants_write(permission), "{permission}");
    }
    for permission in ["read", "triage", "maintain", "none", ""] {
        assert!(!grants_write(permission), "{permission}");
    }
}

#[test]
fn requested_permissions_stay_within_the_installation() {
    let granted: Permissions = [
        ("contents".into(), "write".into()),
        ("metadata".into(), "read".into()),
    ]
    .into();
    let request = |pairs: &[(&str, &str)]| -> Permissions {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    assert!(within(&request(&[("contents", "read")]), &granted));
    assert!(within(&request(&[("contents", "write")]), &granted));
    assert!(!within(&request(&[("contents", "admin")]), &granted));
    assert!(!within(&request(&[("metadata", "write")]), &granted));
    assert!(!within(&request(&[("administration", "read")]), &granted));
    assert!(!within(&request(&[("contents", "owner")]), &granted));
}

#[test]
fn the_apps_rate_limit_is_unavailable_not_a_refusal() {
    use reqwest::{StatusCode, header::HeaderMap};
    let headers = |pairs: &[(&'static str, &'static str)]| -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    reqwest::header::HeaderName::from_static(name),
                    reqwest::header::HeaderValue::from_static(value),
                )
            })
            .collect()
    };
    let none = headers(&[]);
    assert!(classify(StatusCode::OK, &none).is_ok());
    assert!(matches!(
        classify(StatusCode::NOT_FOUND, &none),
        Err(Error::NotFound)
    ));
    for (status, headers) in [
        (StatusCode::TOO_MANY_REQUESTS, none.clone()),
        (
            StatusCode::FORBIDDEN,
            headers(&[("x-ratelimit-remaining", "0")]),
        ),
        (StatusCode::FORBIDDEN, headers(&[("retry-after", "60")])),
        (StatusCode::BAD_GATEWAY, none.clone()),
    ] {
        assert!(
            matches!(classify(status, &headers), Err(Error::Unavailable)),
            "{status}"
        );
    }
    for status in [StatusCode::FORBIDDEN, StatusCode::UNPROCESSABLE_ENTITY] {
        assert!(
            matches!(classify(status, &none), Err(Error::Refused)),
            "{status}"
        );
    }
}

#[tokio::test]
async fn the_measured_answers_decide_a_binders_outcome() {
    let (app, _) = app().await;
    for (login, expected) in [
        ("writer", Outcome::Write),
        ("admin", Outcome::Write),
        ("reader", Outcome::Denied),
        ("stranger", Outcome::Denied),
        ("imposter", Outcome::Denied),
        ("nobody", Outcome::Denied),
    ] {
        let binder = account(login);
        let (checked, _) = app
            .check_binders(5, &[bound(2, &binder)])
            .await
            .expect("answered");
        assert_eq!(checked, vec![expected], "{login}");
    }
    for login in ["forbidden", "limited", "flaky"] {
        let binder = account(login);
        assert!(
            matches!(
                app.check_binders(5, &[bound(2, &binder)]).await,
                Err(Error::Unavailable)
            ),
            "{login}"
        );
    }
}

#[tokio::test]
async fn a_binder_is_checked_on_the_repository_the_token_covers_not_a_name_it_was_given() {
    let (app, github) = app().await;
    // `two-only` can push to acme/two (id 2) only. Standing on it for both ids
    // must not yield a token for id 3.
    let binder = account("two-only");
    let decided = app
        .mint_checked(5, &[bound(3, &binder), bound(2, &binder)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Denied, Outcome::Write]);
    assert!(decided.token.is_some());
    assert_eq!(github.minted().last(), Some(&vec![2]));
}

#[tokio::test]
async fn a_renamed_github_account_keeps_its_bindings() {
    let (app, github) = app().await;
    let binder = account("writer");
    github.rename("writer", "writer-renamed");
    let decided = app
        .mint_checked(5, &[bound(2, &binder)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Write]);
    assert!(decided.token.is_some());
}

#[tokio::test]
async fn a_mint_covers_exactly_the_repositories_that_kept_a_binder() {
    let (app, github) = app().await;
    let (writer, reader) = (account("writer"), account("reader"));
    let decided = app
        .mint_checked(5, &[bound(2, &writer), bound(3, &writer)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Write, Outcome::Write]);
    assert!(decided.token.is_some());
    assert_eq!(github.minted(), vec![vec![2, 3]]);

    // A repository with no binder left drops out; the token is re-minted for the rest.
    let decided = app
        .mint_checked(5, &[bound(2, &writer), bound(3, &reader)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Write, Outcome::Denied]);
    assert!(decided.token.is_some());
    assert_eq!(github.minted()[2], vec![2]);
    assert_eq!(github.calls("DELETE", "installation/token").len(), 1);

    let decided = app
        .mint_checked(5, &[bound(3, &reader)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Denied]);
    assert!(decided.token.is_none());
}

#[tokio::test]
async fn a_repository_has_one_binder() {
    let (app, github) = app().await;
    let (writer, reader) = (account("writer"), account("reader"));
    let result = app
        .mint_checked(5, &[bound(2, &writer), bound(2, &reader)], None)
        .await;
    assert!(matches!(result, Err(Error::Invalid(_))));
    assert!(github.minted().is_empty());
}

#[tokio::test]
async fn a_repository_that_left_the_installation_is_not_covered_and_the_rest_still_minted() {
    let (app, github) = app().await;
    let writer = account("writer");
    github.leave(3);
    let decided = app
        .mint_checked(5, &[bound(2, &writer), bound(3, &writer)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Write, Outcome::NotCovered]);
    assert!(decided.token.is_some());
    // Refused whole, listed with a metadata token, then minted for what remains.
    assert_eq!(github.minted(), vec![vec![2, 3], vec![], vec![2]]);
    let (outcomes, levels) = app
        .check_binders(5, &[bound(3, &writer)])
        .await
        .expect("outcomes");
    assert_eq!(outcomes, vec![Outcome::NotCovered]);
    assert_eq!(levels, vec![None]);
    let decided = app
        .mint_checked(5, &[bound(3, &writer)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::NotCovered]);
    assert!(decided.token.is_none());
}

#[tokio::test]
async fn a_listing_cut_at_the_page_cap_refuses_instead_of_dropping_bindings() {
    let (app, github) = app().await;
    let writer = account("writer");
    github.leave(3);
    // One repository more than the pages read: the listing is cut.
    github.crowd(MAX_PAGES as usize * PER_PAGE + 1);
    assert!(matches!(
        app.mint_checked(5, &[bound(2, &writer), bound(3, &writer)], None)
            .await,
        Err(Error::Refused)
    ));
    // Refused whole, then listed with a metadata token; nothing is minted again.
    assert_eq!(github.minted(), vec![vec![2, 3], vec![]]);
}

#[tokio::test]
async fn a_complete_listing_of_exactly_the_page_cap_still_re_mints() {
    let (app, github) = app().await;
    let writer = account("writer");
    github.leave(3);
    github.crowd(MAX_PAGES as usize * PER_PAGE);
    let decided = app
        .mint_checked(5, &[bound(2, &writer), bound(3, &writer)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Write, Outcome::NotCovered]);
    assert_eq!(github.minted(), vec![vec![2, 3], vec![], vec![2]]);
}

#[tokio::test]
async fn listing_leaves_out_an_archived_repository() {
    let (app, github) = app().await;
    let writer = account("writer");
    github.archive(3);
    let listed = app
        .repositories(5, &[2, 3].into(), &writer)
        .await
        .expect("listed");
    assert_eq!(
        listed
            .iter()
            .map(|repository| repository.id)
            .collect::<Vec<_>>(),
        vec![2]
    );
    // Archiving unbinds nothing: a bound repository still mints.
    let decided = app
        .mint_checked(5, &[bound(3, &writer)], None)
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Write]);
}

#[test]
fn an_identity_answer_with_a_field_added_later_still_reads() {
    let identity: crate::wire::AppIdentity = serde_json::from_value(serde_json::json!({
        "appId": 1, "clientId": "Iv1.x", "slug": "x", "callbackUrl": null, "addedLater": true
    }))
    .expect("identity");
    assert_eq!(identity.slug, "x");
}

#[test]
fn one_rule_for_the_slug_and_the_shared_callback() {
    assert!(crate::valid_slug("hamster-system-dev"));
    for slug in ["", "hamster app", "hamster/app", "hamster?"] {
        assert!(!crate::valid_slug(slug), "{slug:?}");
    }
    for callback in [
        "https://tryhamster.dev/api/v1/github/callback",
        "http://127.0.0.1:8080/api/v1/github/callback",
        "http://localhost/api/v1/github/callback",
    ] {
        assert_eq!(crate::check_shared_callback(callback), Ok(()), "{callback}");
    }
    for callback in [
        "tryhamster.dev/api/v1/github/callback",
        "http://tryhamster.dev/api/v1/github/callback",
        "https://tryhamster.dev/api/v1/github/other",
        "https://tryhamster.dev/api/v1/github/callback?next=x",
        "https://tryhamster.dev/api/v1/github/callback#x",
        "https://user@tryhamster.dev/api/v1/github/callback",
    ] {
        assert!(
            crate::check_shared_callback(callback).is_err(),
            "{callback}"
        );
    }
}

#[tokio::test]
async fn read_only_permissions_reach_every_mint() {
    let (app, github) = app().await;
    let (writer, reader) = (account("writer"), account("reader"));
    let read: Permissions = [("contents".to_owned(), "read".to_owned())].into();
    app.mint_checked(5, &[bound(2, &writer), bound(3, &reader)], Some(&read))
        .await
        .expect("decided");
    let mints = github.calls("POST", "/access_tokens");
    assert_eq!(mints.len(), 2, "the first mint and the narrowed one");
    for mint in mints {
        assert_eq!(mint.body["permissions"], json!({"contents": "read"}));
    }
}

#[tokio::test]
async fn the_apps_rate_limit_is_unavailable_not_refused() {
    let (app, _) = app().await;
    let writer = account("writer");
    // 6: 403 with `x-ratelimit-remaining: 0`; 3: 429; 10: 403 with `retry-after`.
    for installation in [6, 3, 10] {
        let limited = app
            .mint_checked(installation, &[bound(2, &writer)], None)
            .await;
        assert!(
            matches!(limited, Err(Error::Unavailable)),
            "{installation}: {limited:?}"
        );
    }
    let refused = app.mint_checked(4, &[bound(2, &writer)], None).await;
    assert!(matches!(refused, Err(Error::Refused)), "{refused:?}");
}

#[tokio::test]
async fn an_unanswered_check_mints_nothing() {
    let (app, github) = app().await;
    let (writer, limited) = (account("writer"), account("limited"));
    let result = app
        .mint_checked(5, &[bound(2, &writer), bound(3, &limited)], None)
        .await;
    assert!(matches!(result, Err(Error::Unavailable)));
    assert_eq!(github.calls("DELETE", "installation/token").len(), 1);
}

#[tokio::test]
async fn checking_binders_mints_once_and_leaves_no_token_behind() {
    let (app, github) = app().await;
    let (writer, reader) = (account("writer"), account("reader"));
    let (outcomes, levels) = app
        .check_binders(5, &[bound(2, &writer), bound(3, &reader)])
        .await
        .expect("outcomes");
    assert_eq!(outcomes, vec![Outcome::Write, Outcome::Denied]);
    assert_eq!(
        levels,
        vec![Some("write".to_owned()), Some("read".to_owned())]
    );
    let minted = github.calls("POST", "/access_tokens");
    assert_eq!(minted.len(), 1);
    assert_eq!(
        minted[0].body,
        json!({"repository_ids": [2, 3], "permissions": {"metadata": "read"}})
    );
    assert_eq!(github.calls("DELETE", "installation/token").len(), 1);
}

#[tokio::test]
async fn deciding_stands_only_on_members_the_key_holder_saw_linked() {
    let (app, github) = app().await;
    let (linked, stranger) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let links: BTreeMap<Uuid, GitHubAccount> = [(linked, account("writer"))].into();
    let binders = [
        wire::Standing {
            repository_id: 2,
            member: linked,
        },
        wire::Standing {
            repository_id: 3,
            member: stranger,
        },
    ];
    let decided = app
        .decide(5, &binders, &links, Ask::Mint(None))
        .await
        .expect("decided");
    assert_eq!(decided.outcomes, vec![Outcome::Write, Outcome::NotLinked]);
    assert_eq!(github.minted(), vec![vec![2]]);
    let checked = app
        .decide(5, &binders, &links, Ask::Check)
        .await
        .expect("checked");
    assert!(checked.token.is_none());
}

#[tokio::test]
async fn listing_names_only_what_the_member_reaches_with_a_metadata_only_token() {
    let (app, github) = app().await;
    let repositories = app
        .repositories(5, &[2].into(), &account("two-only"))
        .await
        .expect("repositories");
    assert_eq!(
        repositories.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![2]
    );
    assert_eq!(
        github.calls("POST", "/access_tokens")[0].body,
        json!({"permissions": {"metadata": "read"}})
    );
    assert_eq!(github.calls("DELETE", "installation/token").len(), 1);
    assert!(
        app.repositories(5, &BTreeSet::new(), &account("writer"))
            .await
            .expect("none")
            .is_empty()
    );
}

#[tokio::test]
async fn listing_adds_a_repository_granted_after_the_link_only_where_github_answers_write() {
    let (app, github) = app().await;
    let ids =
        |repositories: Vec<Repository>| repositories.into_iter().map(|r| r.id).collect::<Vec<_>>();
    // Reach recorded `acme/two` only; `acme/three` joined the installation later.
    let listed = |login: &'static str| {
        let app = &app;
        async move {
            app.repositories(5, &[2].into(), &account(login))
                .await
                .expect("listed")
        }
    };
    assert_eq!(ids(listed("writer").await), vec![2, 3]);
    assert_eq!(ids(listed("admin").await), vec![2, 3]);
    assert_eq!(ids(listed("reader").await), vec![2]);
    // GitHub answers this login with another account's id: not the member.
    assert_eq!(ids(listed("imposter").await), vec![2]);
    // An unanswered check lists nothing new and fails nothing.
    assert_eq!(ids(listed("flaky").await), vec![2]);
    // Every check reads with a metadata-only token that is given back.
    assert!(
        github
            .calls("POST", "/access_tokens")
            .iter()
            .all(|call| call.body == json!({"permissions": {"metadata": "read"}}))
    );
    assert_eq!(
        github.calls("POST", "/access_tokens").len(),
        github.calls("DELETE", "installation/token").len()
    );
}

#[tokio::test]
async fn listing_checks_at_most_a_bounded_number_of_repositories_outside_reach() {
    let (app, github) = app().await;
    github.crowd(500);
    app.repositories(5, &[2].into(), &account("reader"))
        .await
        .expect("listed");
    let checked: BTreeSet<String> = github
        .calls("GET", "/permission")
        .into_iter()
        .map(|call| call.path)
        .collect();
    assert_eq!(
        checked.len(),
        MAX_NEW_REACH,
        "repositories checked outside reach"
    );
    // Newest first: the highest ids, so a repository created since the link is
    // checked before older ones.
    assert!(
        checked
            .iter()
            .any(|path| path.contains("acme/filler-1497/")),
        "{checked:?}"
    );
    assert!(
        !checked.iter().any(|path| path.contains("acme/three/")),
        "{checked:?}"
    );
}

#[tokio::test]
async fn a_link_records_what_the_member_reaches_in_this_apps_installations() {
    let (app, _) = app().await;
    let link = |code: &str, installation: Option<u64>| wire::LinkRequest {
        code: code.into(),
        redirect_uri: "https://acme.example/cb".into(),
        member: Uuid::from_u128(3),
        installation,
    };
    let (token, linked) = app.link(&link("writer", None)).await.expect("linked");
    assert_eq!(token.access_token, "ghu_writer");
    assert_eq!(linked.account, account("writer"));
    // 8 is read-only for the member and 9 is another App's.
    assert_eq!(linked.reach, [(7, [2, 3].into())].into());
    assert_eq!(
        linked
            .installations
            .iter()
            .map(|i| i.id)
            .collect::<Vec<_>>(),
        vec![7]
    );
    assert!(!linked.forbidden);
    let (_, two) = app.link(&link("two-only", None)).await.expect("linked");
    assert_eq!(two.reach, [(7, [2].into())].into());
    let (_, reader) = app.link(&link("reader", None)).await.expect("linked");
    assert!(reader.reach.is_empty() && reader.installations.is_empty());
    for named in [8, 9, 404] {
        let (_, refused) = app
            .link(&link("writer", Some(named)))
            .await
            .expect("linked");
        assert!(
            refused.forbidden && refused.installations.is_empty(),
            "{named}"
        );
    }
}

#[tokio::test]
async fn a_link_fails_when_github_cannot_answer_for_one_installation() {
    let (app, github) = app().await;
    let link = |installation: Option<u64>| wire::LinkRequest {
        code: "writer".into(),
        redirect_uri: "https://acme.example/cb".into(),
        member: Uuid::from_u128(3),
        installation,
    };
    github.fail_listing(8);
    for installation in [None, Some(7)] {
        let linked = app
            .link(&link(installation))
            .await
            .map(|(_, linked)| linked);
        assert!(matches!(linked, Err(Error::Unavailable)), "{linked:?}");
    }
}

#[test]
fn every_refusal_round_trips_its_code() {
    for refusal in wire::Refusal::ALL {
        assert_eq!(
            wire::Refusal::from_code(refusal.code()),
            Some(*refusal),
            "{refusal:?}"
        );
    }
    assert_eq!(wire::Refusal::from_code("not_a_refusal"), None);
}

#[tokio::test]
async fn only_the_apps_own_client_secret_exchanges_a_code() {
    let (app, _) = app().await;
    let token = |refresh_token: Option<&str>, expires_in: Option<i64>| UserToken {
        access_token: "ghu_fixture".into(),
        refresh_token: refresh_token.map(Into::into),
        expires_in,
    };
    let refresh = app
        .refresh(&token(Some("ghr_fixture"), Some(28_800)))
        .expect("refreshing");
    assert_eq!(refresh.material["client_secret"], fake::CLIENT_SECRET);
    assert_eq!(refresh.material["refresh_token"], "ghr_fixture");
    assert!(
        refresh
            .secret_keys
            .iter()
            .all(|key| refresh.material.contains_key(*key))
    );
    let lead = refresh.expires_at - chrono::Utc::now();
    assert!(lead > chrono::TimeDelta::hours(7) && lead <= chrono::TimeDelta::hours(8));
    // A token that does not expire is stored as it is.
    assert!(app.refresh(&token(Some("ghr_fixture"), None)).is_none());
    assert!(app.refresh(&token(None, Some(28_800))).is_none());
}

#[test]
fn a_key_that_is_not_rsa_is_refused() {
    let config = Config {
        app_id: 1,
        client_id: "Iv1.x".into(),
        slug: "x".into(),
        callback_url: None,
        client_secret: "s".into(),
        private_key_pem: "not a key".into(),
        api: "https://api.github.com".into(),
        web: "https://github.com".into(),
        user_agent: "hamster-system-test".into(),
    };
    assert!(matches!(App::new(config), Err(Error::Invalid(_))));
}

#[test]
fn the_provider_names_are_fixed() {
    let id = Uuid::from_u128(0x0123_4567_89ab_4cde_8f01_2345_6789_abcd);
    assert_eq!(user_provider(id), "github-user-0123456789ab");
    assert!(user_provider(id).starts_with(USER_PROVIDER_PREFIX));
    assert_eq!(repo_provider(id), "github-repo-0123456789ab");
    assert!(repo_provider(id).starts_with(REPO_PROVIDER_PREFIX));
}

#[test]
fn the_manifest_asks_least_privilege_and_returns_the_code_to_the_redirect() {
    let origins = ["https://acme.tryhamster.dev".to_owned()];
    let manifest = manifest(
        "Acme System",
        &origins,
        "https://acme.tryhamster.dev/created",
        false,
    );
    assert_eq!(manifest["url"], "https://acme.tryhamster.dev");
    assert_eq!(
        manifest["redirect_url"],
        "https://acme.tryhamster.dev/created"
    );
    assert_eq!(
        manifest["callback_urls"],
        serde_json::json!(["https://acme.tryhamster.dev/api/v1/github/callback"])
    );
    assert_eq!(manifest["request_oauth_on_install"], true);
    let multi = crate::manifest(
        "Acme System",
        &[
            "https://acme.tryhamster.dev".into(),
            "http://localhost:28765".into(),
        ],
        "https://acme.tryhamster.dev/created",
        false,
    );
    assert_eq!(multi["request_oauth_on_install"], false);
    assert_eq!(manifest["public"], false);
    assert_eq!(
        manifest["hook_attributes"]["url"],
        "https://acme.tryhamster.dev/api/v1/github/webhook"
    );
    assert_eq!(
        manifest["default_permissions"],
        serde_json::json!({"contents": "write", "pull_requests": "write", "metadata": "read", "checks": "read", "statuses": "read", "issues": "read", "actions": "read"})
    );
    assert_eq!(
        new_app_url("https://github.com/", Some("acme corp"), "a.b"),
        "https://github.com/organizations/acme+corp/settings/apps/new?state=a.b"
    );
    assert_eq!(
        new_app_url("https://github.com", None, "s"),
        "https://github.com/settings/apps/new?state=s"
    );
}

#[test]
fn an_identity_from_a_sandbox_access_older_than_tenant_apps_says_nothing_of_its_own() {
    let older: crate::wire::AppIdentity = serde_json::from_value(serde_json::json!({
        "appId": 1, "clientId": "Iv1.x", "slug": "x", "callbackUrl": null
    }))
    .expect("identity");
    assert_eq!(older.own, None);
    assert_eq!(App::fixture(1, "http://x").identity().own, Some(false));
}

/// A tenant's own App, as `credentials` would configure it against `url`.
fn tenant_config(url: &str, app_id: u64, private_key_pem: String) -> Config {
    Config {
        app_id,
        client_id: fake::TENANT_CLIENT_ID.into(),
        slug: fake::TENANT_SLUG.into(),
        callback_url: None,
        client_secret: fake::TENANT_CLIENT_SECRET.into(),
        private_key_pem,
        api: url.into(),
        web: url.into(),
        user_agent: "hamster-system-test".into(),
    }
}

#[tokio::test]
async fn an_app_created_from_a_manifest_is_its_own_app_on_github() {
    let (github, url) = GitHub::serve().await.expect("fake GitHub");
    let key = fake::rsa_key();
    github.tenant_app(&key);
    let created = convert_manifest("code", &url, "hamster-system-test")
        .await
        .expect("converted");
    assert_eq!(created.app_id, fake::TENANT_APP_ID);
    assert_eq!(created.slug, fake::TENANT_SLUG);
    assert_eq!(created.private_key, key);
    assert_eq!(created.client_secret, fake::TENANT_CLIENT_SECRET);
    let app =
        App::new(tenant_config(&url, created.app_id, created.private_key)).expect("an RSA key");
    app.verify()
        .await
        .expect("GitHub knows this App by its key");
    // Its own client secret exchanges codes, and it reaches only its own installation.
    let (_, linked) = app
        .link(&wire::LinkRequest {
            code: "writer".into(),
            redirect_uri: format!("{url}/api/v1/github/callback"),
            member: Uuid::from_u128(3),
            installation: None,
        })
        .await
        .expect("linked");
    assert_eq!(linked.reach, [(9, [2, 3].into())].into());
    // A code GitHub already exchanged is refused.
    assert!(matches!(
        convert_manifest(fake::SPENT_CODE, &url, "hamster-system-test").await,
        Err(Error::NotFound)
    ));
}

#[tokio::test]
async fn only_the_app_github_has_under_that_id_and_key_verifies() {
    let (github, url) = GitHub::serve().await.expect("fake GitHub");
    let key = fake::rsa_key();
    // Before GitHub has the App, its key verifies nothing.
    let unknown = App::new(tenant_config(&url, fake::TENANT_APP_ID, key.clone())).expect("key");
    assert!(matches!(unknown.verify().await, Err(Error::Refused)));
    github.tenant_app(&key);
    unknown.verify().await.expect("now GitHub has it");
    // Another App's ID with this key, this App under another slug, or with a
    // client secret that is not its own, is refused.
    let other = App::new(tenant_config(&url, 3, key.clone())).expect("key");
    assert!(other.verify().await.is_err());
    // Another RSA key under this App's ID is not the key GitHub has for it.
    let forged = App::new(tenant_config(&url, fake::TENANT_APP_ID, fake::rsa_key())).expect("key");
    assert!(matches!(forged.verify().await, Err(Error::Refused)));
    for unlike in [
        Config {
            slug: "another".into(),
            ..tenant_config(&url, fake::TENANT_APP_ID, key.clone())
        },
        Config {
            client_secret: "mistyped".into(),
            ..tenant_config(&url, fake::TENANT_APP_ID, key.clone())
        },
    ] {
        let app = App::new(unlike).expect("key");
        assert!(matches!(app.verify().await, Err(Error::Invalid(_))));
    }
}

#[tokio::test]
async fn a_device_authorization_links_once_the_member_approves() {
    let (app, _) = app().await;
    let started = app.device_start().await.expect("started");
    assert_eq!(started.user_code, "WDJB-MJHT");
    assert!(matches!(
        app.device_link("pending").await.expect("pending"),
        DeviceReply::Pending
    ));
    let DeviceReply::Linked(token, linked) =
        app.device_link(&started.device_code).await.expect("linked")
    else {
        panic!("approved device must link");
    };
    assert_eq!(token.access_token, "ghu_writer");
    assert_eq!(linked.account, account("writer"));
    assert_eq!(linked.reach, [(7, [2, 3].into())].into());
    assert!(matches!(
        app.device_link("expired").await.expect("expired"),
        DeviceReply::Refused("expired_token")
    ));

    let flows = DeviceFlows::default();
    let member = Uuid::from_u128(3);
    let handle = flows.hold("tenant-a", member, 1, &started);
    assert!(matches!(
        flows
            .link(&app, &handle, "tenant-b", member)
            .await
            .expect("owner"),
        DeviceLink::NotHeld
    ));
    assert!(matches!(
        flows
            .link(&app, &handle, "tenant-a", Uuid::from_u128(4))
            .await
            .expect("member"),
        DeviceLink::NotHeld
    ));
    let other_app = App::fixture(2, &app.api);
    assert!(matches!(
        flows
            .link(&other_app, &handle, "tenant-a", member)
            .await
            .expect("app"),
        DeviceLink::NotHeld
    ));
    assert_eq!(flows.handles("tenant-a", 1), vec![handle.clone()]);
    assert!(flows.handles("tenant-b", 1).is_empty());
    assert!(flows.handles("tenant-a", 2).is_empty());
    assert!(matches!(
        flows
            .link(&app, &handle, "tenant-a", member)
            .await
            .expect("held"),
        DeviceLink::Linked(_, _)
    ));
    flows.forget(&handle);
    assert!(matches!(
        flows
            .link(&app, &handle, "tenant-a", member)
            .await
            .expect("forgotten"),
        DeviceLink::NotHeld
    ));
    assert!(flows.handles("tenant-a", 1).is_empty());
}

#[derive(Clone)]
struct DeviceOAuth {
    replies: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Value>>>,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    entered: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
    block_first: bool,
}

struct DeviceOAuthServer {
    state: DeviceOAuth,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for DeviceOAuthServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl DeviceOAuthServer {
    async fn serve(app: &mut App, replies: Vec<Value>, block_first: bool) -> Self {
        let state = DeviceOAuth {
            replies: std::sync::Arc::new(std::sync::Mutex::new(replies.into())),
            calls: Default::default(),
            entered: Default::default(),
            release: Default::default(),
            block_first,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("OAuth listener");
        app.web = format!("http://{}", listener.local_addr().expect("OAuth address"));
        let router = axum::Router::new()
            .route(
                "/login/oauth/access_token",
                axum::routing::post(device_oauth_reply),
            )
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.expect("OAuth server");
        });
        Self { state, task }
    }

    fn calls(&self) -> usize {
        self.state.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

async fn device_oauth_reply(
    axum::extract::State(state): axum::extract::State<DeviceOAuth>,
) -> axum::Json<Value> {
    let call = state
        .calls
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let reply = state
        .replies
        .lock()
        .expect("OAuth replies")
        .pop_front()
        .expect("unexpected additional OAuth request");
    state.entered.notify_one();
    if call == 0 && state.block_first {
        state.release.notified().await;
    }
    axum::Json(reply)
}

fn held_device(flows: &DeviceFlows, member: Uuid) -> String {
    flows.hold(
        "tenant-a",
        member,
        1,
        &DeviceCode {
            device_code: "private-device-secret".into(),
            user_code: "PRIVATE-USER-CODE".into(),
            verification_uri: "https://github.com/login/device".into(),
            expires_in: 900,
            interval: 5,
        },
    )
}

fn allow_device_poll(flows: &DeviceFlows, handle: &str) {
    flows
        .0
        .lock()
        .expect("held devices")
        .get_mut(handle)
        .expect("held device")
        .next_poll = std::time::Instant::now();
}

#[tokio::test]
async fn immediate_legacy_device_polls_never_repeat_oauth_requests() {
    let (mut app, _) = app().await;
    let oauth = DeviceOAuthServer::serve(
        &mut app,
        vec![serde_json::json!({"error": "authorization_pending"})],
        false,
    )
    .await;
    let flows = DeviceFlows::default();
    let member = Uuid::from_u128(3);
    let handle = held_device(&flows, member);
    assert!(matches!(
        flows
            .link(&app, &handle, "tenant-a", member)
            .await
            .expect("first poll"),
        DeviceLink::Pending {
            state: wire::DeviceState::Pending,
            interval: 10
        }
    ));
    for _ in 0..20 {
        // Old clients discard both state and interval and immediately ask again.
        let _ = flows
            .link(&app, &handle, "tenant-a", member)
            .await
            .expect("repeated poll");
    }
    assert_eq!(oauth.calls(), 1);
}

#[tokio::test]
async fn an_inflight_device_poll_gates_requests_without_holding_the_mutex() {
    let (mut app, _) = app().await;
    let oauth = DeviceOAuthServer::serve(
        &mut app,
        vec![serde_json::json!({"error": "authorization_pending"}); 2],
        true,
    )
    .await;
    let flows = DeviceFlows::default();
    let member = Uuid::from_u128(3);
    let handle = held_device(&flows, member);
    let (first, released_at) = tokio::join!(flows.link(&app, &handle, "tenant-a", member), async {
        oauth.state.entered.notified().await;
        for _ in 0..20 {
            assert!(matches!(
                flows
                    .link(&app, &handle, "tenant-a", member)
                    .await
                    .expect("inflight poll"),
                DeviceLink::Pending {
                    state: wire::DeviceState::Pending,
                    interval: 10
                }
            ));
        }
        assert_eq!(oauth.calls(), 1);
        assert_eq!(flows.handles("tenant-a", 1), vec![handle.clone()]);
        let released_at = std::time::Instant::now();
        oauth.state.release.notify_one();
        released_at
    });
    assert!(matches!(
        first.expect("completed poll"),
        DeviceLink::Pending {
            state: wire::DeviceState::Pending,
            interval: 10
        }
    ));
    // The interval begins at completion, not when the HTTP request started.
    let next_poll = flows.0.lock().expect("held devices")[&handle].next_poll;
    assert!(next_poll >= released_at + Duration::from_secs(10));
    let _ = flows
        .link(&app, &handle, "tenant-a", member)
        .await
        .expect("post-response poll");
    assert_eq!(oauth.calls(), 1);
}

#[tokio::test]
async fn an_accepted_device_reply_survives_expiry_while_another_member_starts() {
    let (mut app, _) = app().await;
    let oauth = DeviceOAuthServer::serve(
        &mut app,
        vec![serde_json::json!({"access_token": "ghu_writer", "expires_in": 28800})],
        true,
    )
    .await;
    let flows = DeviceFlows::default();
    let member = Uuid::from_u128(3);
    let handle = held_device(&flows, member);
    let (answer, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(flows.link(&app, &handle, "tenant-a", member), async {
            oauth.state.entered.notified().await;
            flows
                .0
                .lock()
                .expect("held devices")
                .get_mut(&handle)
                .expect("accepted attempt")
                .expires = std::time::Instant::now() - Duration::from_secs(1);
            held_device(&flows, Uuid::from_u128(4));
            oauth.state.release.notify_one();
        })
    })
    .await
    .expect("accepted reply completes within its bound");
    assert!(
        matches!(
            answer.expect("accepted redemption"),
            DeviceLink::Linked(_, _)
        ),
        "starting another attempt cannot discard an in-flight accepted response"
    );
    assert_eq!(oauth.calls(), 1);
}

#[tokio::test]
async fn device_slow_down_is_cumulative_and_pending_does_not_reset_it() {
    let (mut app, _) = app().await;
    let oauth = DeviceOAuthServer::serve(
        &mut app,
        vec![
            serde_json::json!({"error": "authorization_pending"}),
            serde_json::json!({"error": "slow_down"}),
            serde_json::json!({"error": "authorization_pending"}),
            serde_json::json!({"error": "slow_down"}),
        ],
        false,
    )
    .await;
    let flows = DeviceFlows::default();
    let member = Uuid::from_u128(3);
    let handle = held_device(&flows, member);
    for (index, (state, expected)) in [
        (wire::DeviceState::Pending, 10),
        (wire::DeviceState::SlowDown, 15),
        (wire::DeviceState::Pending, 15),
        (wire::DeviceState::SlowDown, 20),
    ]
    .into_iter()
    .enumerate()
    {
        allow_device_poll(&flows, &handle);
        let DeviceLink::Pending {
            state: actual_state,
            interval,
        } = flows
            .link(&app, &handle, "tenant-a", member)
            .await
            .expect("eligible poll")
        else {
            panic!("device must remain pending");
        };
        assert_eq!(actual_state, state);
        assert_eq!(interval, expected);
        for _ in 0..3 {
            let _ = flows
                .link(&app, &handle, "tenant-a", member)
                .await
                .expect("early poll");
        }
        assert_eq!(oauth.calls(), index + 1);
    }
}

type DeviceLog = (tracing::Level, BTreeMap<String, String>);

#[derive(Clone, Default)]
struct DeviceLogs(std::sync::Arc<std::sync::Mutex<Vec<DeviceLog>>>);

struct DeviceLogFields(BTreeMap<String, String>);

impl tracing::field::Visit for DeviceLogFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for DeviceLogs {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if !event
            .metadata()
            .target()
            .starts_with("system_github_authority")
        {
            return;
        }
        let mut fields = DeviceLogFields(BTreeMap::new());
        event.record(&mut fields);
        self.0
            .lock()
            .expect("device logs")
            .push((*event.metadata().level(), fields.0));
    }
}

#[tokio::test]
async fn device_outcomes_log_safe_info_fields_and_pending_stays_quiet() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::prelude::*;

    let (mut app, _) = app().await;
    let oauth = DeviceOAuthServer::serve(&mut app, vec![
        serde_json::json!({"error": "authorization_pending"}),
        serde_json::json!({"error": "slow_down"}),
        serde_json::json!({"error": "expired_token"}),
        serde_json::json!({"error": "access_denied"}),
        serde_json::json!({"error": "provider-private-error", "error_description": "private-description"}),
        serde_json::json!({"access_token": "ghu_writer", "refresh_token": "private-refresh-token"}),
    ], false).await;
    let flows = DeviceFlows::default();
    let member = Uuid::from_u128(3);
    let logs = DeviceLogs::default();
    async {
        let handle = held_device(&flows, member);
        assert!(matches!(
            flows
                .link(&app, &handle, "tenant-a", member)
                .await
                .expect("pending"),
            DeviceLink::Pending {
                state: wire::DeviceState::Pending,
                interval: 10
            }
        ));
        assert!(
            logs.0.lock().expect("logs").is_empty(),
            "pending must stay quiet"
        );
        allow_device_poll(&flows, &handle);
        assert!(matches!(
            flows
                .link(&app, &handle, "tenant-a", member)
                .await
                .expect("slow down"),
            DeviceLink::Pending {
                state: wire::DeviceState::SlowDown,
                interval: 15
            }
        ));
        for expected in ["expired_token", "access_denied", "unexpected_error"] {
            let handle = held_device(&flows, member);
            assert!(
                matches!(
                    flows.link(&app, &handle, "tenant-a", member).await,
                    Err(Error::Reauthenticate)
                ),
                "{expected}"
            );
        }
        let handle = held_device(&flows, member);
        assert!(matches!(
            flows
                .link(&app, &handle, "tenant-a", member)
                .await
                .expect("success"),
            DeviceLink::Linked(_, _)
        ));
    }
    .with_subscriber(tracing_subscriber::registry().with(logs.clone()))
    .await;
    assert_eq!(oauth.calls(), 6);
    let events = logs.0.lock().expect("logs");
    let outcomes: Vec<_> = events
        .iter()
        .filter(|(_, fields)| fields.contains_key("oauth_code"))
        .collect();
    assert_eq!(outcomes.len(), 5);
    for ((level, fields), code) in outcomes.iter().zip([
        "slow_down",
        "expired_token",
        "access_denied",
        "unexpected_error",
        "success",
    ]) {
        assert_eq!(*level, tracing::Level::INFO);
        assert_eq!(fields["oauth_code"], code);
        assert!(fields.contains_key("interval"));
    }
    assert_eq!(outcomes[0].1["interval"], "15");
    let recorded = format!("{events:?}");
    for secret in [
        "private-device-secret",
        "PRIVATE-USER-CODE",
        "fixture-secret",
        "ghu_writer",
        "private-refresh-token",
        "provider-private-error",
        "private-description",
    ] {
        assert!(!recorded.contains(secret), "logged secret: {secret}");
    }
}

#[test]
fn device_poll_intervals_have_a_minimum_and_a_safety_margin() {
    for (raw, expected) in [(0, 10), (1, 10), (5, 10), (10, 15)] {
        assert_eq!(device_poll_interval(raw), expected);
    }
}

#[test]
fn decided_wire_is_backwards_compatible_with_and_without_levels() {
    // Legacy level-1 payload omits `levels`: deserializes cleanly with empty `levels`.
    let legacy = r#"{"outcomes":["write","denied"],"token":null}"#;
    let decoded: wire::Decided = serde_json::from_str(legacy).expect("legacy decided");
    assert_eq!(decoded.outcomes, vec![Outcome::Write, Outcome::Denied]);
    assert!(decoded.token.is_none());
    assert!(decoded.levels.is_empty());

    // Empty `levels` is omitted on serialization so level-1 callers (deny_unknown_fields) succeed.
    let reencoded = serde_json::to_value(&decoded).expect("serialize legacy");
    assert!(
        reencoded.get("levels").is_none(),
        "empty levels must be omitted on the wire: {reencoded}"
    );

    // Level-2 payload carries `levels` alongside `outcomes` and round-trips.
    let with_levels = wire::Decided {
        outcomes: vec![
            Outcome::Write,
            Outcome::Denied,
            Outcome::Denied,
            Outcome::NotLinked,
        ],
        token: None,
        levels: vec![
            Some("admin".into()),
            Some("read".into()),
            Some("none".into()),
            None,
        ],
    };
    let json = serde_json::to_string(&with_levels).expect("serialize with levels");
    let round_tripped: wire::Decided =
        serde_json::from_str(&json).expect("deserialize with levels");
    assert_eq!(round_tripped.outcomes, with_levels.outcomes);
    assert_eq!(round_tripped.levels, with_levels.levels);
}

#[tokio::test]
async fn decide_check_carries_collaborator_levels_alongside_outcomes() {
    let (app, github) = app().await;
    github.answer("admin", "admin");
    github.answer("writer", "write");
    github.answer("reader", "read");
    github.answer("stranger", "none");

    let admin = Uuid::new_v4();
    let writer = Uuid::new_v4();
    let reader = Uuid::new_v4();
    let stranger = Uuid::new_v4();
    let unlinked = Uuid::new_v4();
    let links: BTreeMap<Uuid, GitHubAccount> = [
        (admin, account("admin")),
        (writer, account("writer")),
        (reader, account("reader")),
        (stranger, account("stranger")),
    ]
    .into();

    // Check each permission level individually on covered repository 2.
    for (member, expected_outcome, expected_level) in [
        (admin, Outcome::Write, Some("admin")),
        (writer, Outcome::Write, Some("write")),
        (reader, Outcome::Denied, Some("read")),
        (stranger, Outcome::Denied, Some("none")),
        (unlinked, Outcome::NotLinked, None),
    ] {
        let decided = app
            .decide(
                7,
                &[wire::Standing {
                    repository_id: 2,
                    member,
                }],
                &links,
                Ask::Check,
            )
            .await
            .expect("decide check");
        assert_eq!(decided.outcomes, vec![expected_outcome]);
        assert_eq!(
            decided.levels,
            vec![expected_level.map(ToOwned::to_owned)],
            "level mismatch for {expected_outcome:?}"
        );
        assert!(decided.token.is_none());
    }

    // Repository 999 is not covered by installation 7 -> NotCovered + None.
    let not_covered = app
        .decide(
            7,
            &[wire::Standing {
                repository_id: 999,
                member: reader,
            }],
            &links,
            Ask::Check,
        )
        .await
        .expect("decide not covered");
    assert_eq!(not_covered.outcomes, vec![Outcome::NotCovered]);
    assert_eq!(not_covered.levels, vec![None]);
}

#[test]
fn open_pull_request_wire_round_trips_and_denies_unknown_fields() {
    let request = wire::OpenPullRequest {
        member: Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111),
        repository_id: 2,
        api: DEFAULT_API.into(),
        full_name: "acme/two".into(),
        head: "feat/demo".into(),
        base: "main".into(),
        title: "Add feature".into(),
        body: None,
    };
    let json = serde_json::to_value(&request).expect("serialize");
    assert_eq!(json["repositoryId"], 2);
    assert_eq!(json["fullName"], "acme/two");
    let decoded: wire::OpenPullRequest = serde_json::from_value(json).expect("deserialize");
    assert_eq!(decoded, request);

    // Unknown field is rejected.
    let mut with_extra = serde_json::to_value(&request).expect("serialize");
    with_extra["extra"] = serde_json::json!(true);
    assert!(serde_json::from_value::<wire::OpenPullRequest>(with_extra).is_err());

    // Omitted body defaults to None.
    let without_body = serde_json::json!({
        "member": request.member,
        "repositoryId": 2,
        "api": DEFAULT_API,
        "fullName": "acme/two",
        "head": "feat/demo",
        "base": "main",
        "title": "Add feature",
    });
    assert_eq!(
        serde_json::from_value::<wire::OpenPullRequest>(without_body)
            .expect("omit body")
            .body,
        None
    );

    // The three new refusals all map to 409 Conflict and round-trip their codes.
    for (refusal, code) in [
        (
            wire::Refusal::MemberCredentialUnusable,
            "github_member_credential_unusable",
        ),
        (
            wire::Refusal::PullRequestExists,
            "github_pull_request_exists",
        ),
        (
            wire::Refusal::PullRequestRefused,
            "github_pull_request_refused",
        ),
    ] {
        assert_eq!(refusal.code(), code);
        assert_eq!(refusal.status(), reqwest::StatusCode::CONFLICT);
        assert_eq!(wire::Refusal::from_code(code), Some(refusal));
    }
}

#[test]
fn pulls_validate_enforces_field_bounds_and_rejects_fork_syntax() {
    let valid = || wire::OpenPullRequest {
        member: Uuid::from_u128(1),
        repository_id: 2,
        api: DEFAULT_API.into(),
        full_name: "acme/two".into(),
        head: "chowed/phase3a".into(),
        base: "main".into(),
        title: "Open PR as member".into(),
        body: Some("Line 1\nLine 2".into()),
    };
    assert_eq!(pulls::validate(&valid()), Ok(()));

    // Boundary lengths accepted: 256-char title and 64 KiB body.
    let mut boundary = valid();
    boundary.title = "a".repeat(256);
    boundary.body = Some("b".repeat(64 * 1024));
    assert_eq!(pulls::validate(&boundary), Ok(()));

    let bad_cases: Vec<(&str, wire::OpenPullRequest)> = vec![
        ("zero repo id", {
            let mut r = valid();
            r.repository_id = 0;
            r
        }),
        ("missing slash in full_name", {
            let mut r = valid();
            r.full_name = "acme".into();
            r
        }),
        ("dot-dot owner in full_name", {
            let mut r = valid();
            r.full_name = "../two".into();
            r
        }),
        ("dot-dot repo in full_name", {
            let mut r = valid();
            r.full_name = "acme/..".into();
            r
        }),
        ("fork head with colon", {
            let mut r = valid();
            r.head = "forker:feat".into();
            r
        }),
        ("fork base with colon", {
            let mut r = valid();
            r.base = "acme:main".into();
            r
        }),
        ("control char in head", {
            let mut r = valid();
            r.head = "feat\nnext".into();
            r
        }),
        ("whitespace in base", {
            let mut r = valid();
            r.base = "main branch".into();
            r
        }),
        ("head equals base", {
            let mut r = valid();
            r.head = "main".into();
            r.base = "main".into();
            r
        }),
        ("empty title", {
            let mut r = valid();
            r.title = "   ".into();
            r
        }),
        ("title over 256 chars", {
            let mut r = valid();
            r.title = "x".repeat(257);
            r
        }),
        ("control char in title", {
            let mut r = valid();
            r.title = "Line 1\nLine 2".into();
            r
        }),
        ("body over 64 KiB", {
            let mut r = valid();
            r.body = Some("x".repeat(64 * 1024 + 1));
            r
        }),
        ("nul byte in body", {
            let mut r = valid();
            r.body = Some("hello\0world".into());
            r
        }),
    ];
    for (label, case) in bad_cases {
        assert_eq!(
            pulls::validate(&case),
            Err(wire::Refusal::InvalidRequest),
            "expected InvalidRequest for {label}"
        );
    }
}

#[tokio::test]
async fn pulls_open_maps_statuses_verifies_repo_ids_and_never_redirects_or_retries() {
    use reqwest::StatusCode;
    use serde_json::json;

    let (github, url) = fake::GitHub::serve().await.expect("fake GitHub");
    let request = wire::OpenPullRequest {
        member: Uuid::from_u128(1),
        repository_id: 2,
        api: url.clone(),
        full_name: "acme/two".into(),
        head: "feat/demo".into(),
        base: "main".into(),
        title: "Add feature".into(),
        body: Some("Summary".into()),
    };

    // 201 Created happy path.
    let opened = pulls::open(&url, "hamster-test", "ghu_writer", &request)
        .await
        .expect("opened");
    assert_eq!(
        opened,
        wire::OpenedPullRequest {
            number: 1,
            url: "https://github.com/acme/two/pull/1".into(),
            author_id: fake::user_id("writer"),
        }
    );

    // Status code mappings (including secret body marker that must never leak).
    let secret_body = "RAW_UPSTREAM_BODY_ghu_writer_SECRET";
    let cases = [
        (
            "401 unauthorized",
            StatusCode::UNAUTHORIZED,
            None,
            json!({"message": secret_body}),
            wire::Refusal::MemberCredentialUnusable,
        ),
        (
            "422 already exists",
            StatusCode::UNPROCESSABLE_ENTITY,
            None,
            json!({
                "message": "Validation Failed",
                "errors": [{"resource": "PullRequest", "code": "custom", "message": "A pull request already exists for acme:feat/demo."}]
            }),
            wire::Refusal::PullRequestExists,
        ),
        (
            "422 other",
            StatusCode::UNPROCESSABLE_ENTITY,
            None,
            json!({
                "message": "Validation Failed",
                "errors": [{"resource": "PullRequest", "code": "custom", "message": format!("No commits between main and feat/demo {secret_body}")}]
            }),
            wire::Refusal::PullRequestRefused,
        ),
        (
            "403 forbidden",
            StatusCode::FORBIDDEN,
            None,
            json!({"message": secret_body}),
            wire::Refusal::GitHubRefused,
        ),
        (
            "403 primary rate limit",
            StatusCode::FORBIDDEN,
            Some(("x-ratelimit-remaining".into(), "0".into())),
            json!({"message": "API rate limit exceeded"}),
            wire::Refusal::GitHubUnavailable,
        ),
        (
            "403 secondary rate limit",
            StatusCode::FORBIDDEN,
            Some(("retry-after".into(), "60".into())),
            json!({"message": "Secondary rate limit"}),
            wire::Refusal::GitHubUnavailable,
        ),
        (
            "429 too many requests",
            StatusCode::TOO_MANY_REQUESTS,
            None,
            json!({"message": "rate limit"}),
            wire::Refusal::GitHubUnavailable,
        ),
        (
            "404 not found",
            StatusCode::NOT_FOUND,
            None,
            json!({"message": secret_body}),
            wire::Refusal::GitHubNotFound,
        ),
    ];
    for (label, status, header, body, expected) in cases {
        github.answer_pulls(Some((status, header, body)));
        let err = pulls::open(&url, "hamster-test", "ghu_writer", &request)
            .await
            .expect_err(label);
        assert_eq!(err, expected, "{label}");
        let rendered = format!("{err:?} {}", err.code());
        assert!(!rendered.contains("ghu_"), "token leaked in {label}");
        assert!(
            !rendered.contains(secret_body),
            "raw body leaked in {label}"
        );
    }

    // 5xx: maps to GitHubUnavailable and NEVER retries on POST.
    let before_5xx = github.calls("POST", "/pulls").len();
    github.answer_pulls(Some((
        StatusCode::BAD_GATEWAY,
        None,
        json!({"message": secret_body}),
    )));
    assert_eq!(
        pulls::open(&url, "hamster-test", "ghu_writer", &request).await,
        Err(wire::Refusal::GitHubUnavailable)
    );
    assert_eq!(
        github.calls("POST", "/pulls").len(),
        before_5xx + 1,
        "POST /pulls must not retry on 5xx"
    );

    // 307 redirect: NEVER followed with bearer token attached.
    github.answer_pulls(Some((
        StatusCode::TEMPORARY_REDIRECT,
        Some(("location".into(), format!("{url}/redirected-sink"))),
        json!({"message": "Moved"}),
    )));
    assert_eq!(
        pulls::open(&url, "hamster-test", "ghu_writer", &request).await,
        Err(wire::Refusal::GitHubRefused)
    );
    assert!(
        github.calls("POST", "/redirected-sink").is_empty()
            && github.calls("GET", "/redirected-sink").is_empty(),
        "redirects must never be followed with the member token attached"
    );

    // Repo ID mismatch on base.repo.id -> GitHubRefused.
    github.answer_pulls(Some((
        StatusCode::CREATED,
        None,
        json!({
            "number": 9,
            "html_url": "https://github.com/acme/two/pull/9",
            "user": {"id": 10},
            "base": {"repo": {"id": 999}},
            "head": {"repo": {"id": 2}},
        }),
    )));
    assert_eq!(
        pulls::open(&url, "hamster-test", "ghu_writer", &request).await,
        Err(wire::Refusal::GitHubRefused)
    );

    // Repo ID mismatch on head.repo.id -> GitHubRefused.
    github.answer_pulls(Some((
        StatusCode::CREATED,
        None,
        json!({
            "number": 10,
            "html_url": "https://github.com/acme/two/pull/10",
            "user": {"id": 10},
            "base": {"repo": {"id": 2}},
            "head": {"repo": {"id": 999}},
        }),
    )));
    assert_eq!(
        pulls::open(&url, "hamster-test", "ghu_writer", &request).await,
        Err(wire::Refusal::GitHubRefused)
    );
}

#[tokio::test]
async fn sync_refreshes_installations_concurrently() {
    let (github, url) = GitHub::serve().await.expect("fake");
    github.slow(std::time::Duration::from_millis(80));
    let app = App::fixture(1, &url);
    let started = std::time::Instant::now();
    let linked = app.sync("ghu_writer").await.expect("sync");
    let elapsed = started.elapsed();
    assert_eq!(linked.account.login, "writer");
    assert_eq!(linked.installations.len(), 1);
    assert_eq!(linked.installations[0].id, 7);
    assert_eq!(linked.reach[&7], BTreeSet::from([2, 3]));
    // Sequential execution across /user, /user/installations, 3x /repositories and 2x /app/installations
    // would take >= 7 * 80ms = 560ms; concurrent execution finishes in 3 parallel hops (~240ms).
    assert!(
        elapsed < std::time::Duration::from_millis(480),
        "expected concurrent sync, took {elapsed:?}"
    );
}
