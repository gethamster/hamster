use super::*;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get as axum_get, post as axum_post, put as axum_put},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

fn remote(address: &str) -> url::Url {
    url::Url::parse(address).unwrap()
}

fn first_api(kind: Kind, address: &str) -> HostApi {
    candidates(kind, &remote(address))
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
}

/// Each host kind gets its own API address, and a repository path with groups stays whole.
#[test]
fn each_host_has_its_api_address() {
    assert_eq!(
        first_api(Kind::Github, "https://github.com/team/app.git"),
        HostApi::Github {
            base: "https://api.github.com/repos/team/app".into(),
            owner: "team".into(),
        }
    );
    assert_eq!(
        first_api(Kind::Github, "https://git.corp.example/team/app"),
        HostApi::Github {
            base: "https://git.corp.example/api/v3/repos/team/app".into(),
            owner: "team".into(),
        }
    );
    // gitlab.com is never path-prefixed: only one candidate, keeping nested subgroups intact.
    assert_eq!(
        candidates(
            Kind::Gitlab,
            &remote("https://gitlab.com/team/group/sub/app.git")
        )
        .unwrap(),
        vec![HostApi::Gitlab {
            base: "https://gitlab.com/api/v4/projects/team%2Fgroup%2Fsub%2Fapp".into(),
        }]
    );
    // Self-hosted GitLab with 3+ segments tries root-hosted first, then path-prefixed splits.
    assert_eq!(
        candidates(
            Kind::Gitlab,
            &remote("https://git.example.com/gitlab/group/subgroup/repo.git")
        )
        .unwrap(),
        vec![
            HostApi::Gitlab {
                base: "https://git.example.com/api/v4/projects/gitlab%2Fgroup%2Fsubgroup%2Frepo"
                    .into(),
            },
            HostApi::Gitlab {
                base: "https://git.example.com/gitlab/api/v4/projects/group%2Fsubgroup%2Frepo"
                    .into(),
            },
            HostApi::Gitlab {
                base: "https://git.example.com/gitlab/group/api/v4/projects/subgroup%2Frepo".into(),
            },
        ]
    );
    assert_eq!(
        first_api(Kind::Bitbucket, "https://bitbucket.org/team/app.git"),
        HostApi::BitbucketCloud {
            base: "https://api.bitbucket.org/2.0/repositories/team/app".into(),
        }
    );
    // Bitbucket Server / Data Center: /scm/<project>/<repo>.git and /projects/<project>/repos/<repo>.
    assert_eq!(
        first_api(
            Kind::Bitbucket,
            "https://bitbucket.corp.example/scm/PROJ/app.git"
        ),
        HostApi::BitbucketServer {
            base: "https://bitbucket.corp.example/rest/api/1.0/projects/PROJ/repos/app".into(),
            project: "PROJ".into(),
            repo: "app".into(),
        }
    );
    assert_eq!(
        first_api(
            Kind::Bitbucket,
            "https://git.corp.example/bitbucket/scm/~jdoe/app.git"
        ),
        HostApi::BitbucketServer {
            base: "https://git.corp.example/bitbucket/rest/api/1.0/projects/%7Ejdoe/repos/app"
                .into(),
            project: "~jdoe".into(),
            repo: "app".into(),
        }
    );
    assert_eq!(
        first_api(
            Kind::Bitbucket,
            "https://bitbucket.corp.example/projects/PROJ/repos/app"
        ),
        HostApi::BitbucketServer {
            base: "https://bitbucket.corp.example/rest/api/1.0/projects/PROJ/repos/app".into(),
            project: "PROJ".into(),
            repo: "app".into(),
        }
    );
    assert_eq!(
        first_api(
            Kind::Bitbucket,
            "https://git.corp.example/bb/projects/PROJ/repos/app/browse"
        ),
        HostApi::BitbucketServer {
            base: "https://git.corp.example/bb/rest/api/1.0/projects/PROJ/repos/app".into(),
            project: "PROJ".into(),
            repo: "app".into(),
        }
    );
    assert_eq!(
        first_api(Kind::Gitea, "https://git.example.com:8443/team/app.git"),
        HostApi::Gitea {
            base: "https://git.example.com:8443/api/v1/repos/team/app".into(),
        }
    );
    // Unrecognized non-bitbucket.org Bitbucket path (missing /scm/ or /projects/.../repos/) is rejected.
    assert!(
        candidates(
            Kind::Bitbucket,
            &remote("https://bitbucket.corp.example/team/app.git")
        )
        .is_err()
    );
    assert!(candidates(Kind::Github, &remote("https://github.com/app.git")).is_err());
}

/// The calls that open, find, update and close a pull request are the ones each host documents.
#[test]
fn pull_request_calls_match_each_host() {
    let branch = "threads/1b2c";
    let github = first_api(Kind::Github, "https://github.com/team/app.git");
    assert_eq!(
        find_call(&github, branch, 1).url,
        "https://api.github.com/repos/team/app/pulls?state=open&head=team:threads%2F1b2c"
    );
    assert_eq!(
        open_call(&github, branch, "main", "Title", "Text"),
        Call {
            method: Method::POST,
            url: "https://api.github.com/repos/team/app/pulls".into(),
            body: Some(json!({"title":"Title","head":branch,"base":"main","body":"Text"})),
        }
    );
    let gitlab = first_api(Kind::Gitlab, "https://gitlab.com/team/app.git");
    assert_eq!(
        open_call(&gitlab, branch, "main", "Title", "Text").body,
        Some(
            json!({"title":"Title","source_branch":branch,"target_branch":"main","description":"Text"})
        )
    );
    assert_eq!(
        close_call(&gitlab, "7", None),
        Call {
            method: Method::PUT,
            url: "https://gitlab.com/api/v4/projects/team%2Fapp/merge_requests/7".into(),
            body: Some(json!({"state_event":"close"})),
        }
    );
    let bitbucket_cloud = first_api(Kind::Bitbucket, "https://bitbucket.org/team/app.git");
    assert_eq!(
        close_call(&bitbucket_cloud, "7", None).url,
        "https://api.bitbucket.org/2.0/repositories/team/app/pullrequests/7/decline"
    );
    assert!(merge_comment_call(&bitbucket_cloud, "7", "Merged.").is_none());

    let bb_server = first_api(
        Kind::Bitbucket,
        "https://bitbucket.corp.example/scm/PROJ/app.git",
    );
    assert_eq!(
        find_call(&bb_server, branch, 1).url,
        "https://bitbucket.corp.example/rest/api/1.0/projects/PROJ/repos/app/pull-requests?state=OPEN&direction=OUTGOING&at=refs%2Fheads%2Fthreads%2F1b2c&limit=50"
    );
    assert_eq!(
        close_call(&bb_server, "7", Some(3)),
        Call {
            method: Method::POST,
            url: "https://bitbucket.corp.example/rest/api/1.0/projects/PROJ/repos/app/pull-requests/7/decline?version=3".into(),
            body: Some(json!({"version":3})),
        }
    );
    assert_eq!(
        merge_comment_call(&bb_server, "7", "Merged in Hamster as abc."),
        Some(Call {
            method: Method::POST,
            url: "https://bitbucket.corp.example/rest/api/1.0/projects/PROJ/repos/app/pull-requests/7/comments".into(),
            body: Some(json!({"text":"Merged in Hamster as abc."})),
        })
    );

    assert!(merge_comment_call(&github, "7", "Merged.").is_none());
    let gitea = first_api(Kind::Gitea, "https://git.example.com/team/app.git");
    assert_eq!(
        find_call(&gitea, branch, 3).url,
        "https://git.example.com/api/v1/repos/team/app/pulls?state=open&limit=50&page=3"
    );
    assert!(merge_comment_call(&gitea, "7", "Merged.").is_some());
    assert_eq!(
        update_call(&github, "7", "New title", "New body", None, None),
        Call {
            method: Method::PATCH,
            url: "https://api.github.com/repos/team/app/pulls/7".into(),
            body: Some(json!({"title":"New title","body":"New body"})),
        }
    );
    assert_eq!(
        update_call(&gitlab, "7", "New title", "New body", None, None),
        Call {
            method: Method::PUT,
            url: "https://gitlab.com/api/v4/projects/team%2Fapp/merge_requests/7".into(),
            body: Some(json!({"title":"New title","description":"New body"})),
        }
    );
    assert_eq!(
        update_call(&bitbucket_cloud, "7", "New title", "New body", None, None),
        Call {
            method: Method::PUT,
            url: "https://api.bitbucket.org/2.0/repositories/team/app/pullrequests/7".into(),
            body: Some(json!({"title":"New title","description":"New body"})),
        }
    );
    assert_eq!(
        update_call(&gitea, "7", "New title", "New body", None, None),
        Call {
            method: Method::PATCH,
            url: "https://git.example.com/api/v1/repos/team/app/pulls/7".into(),
            body: Some(json!({"title":"New title","body":"New body"})),
        }
    );
}

/// A host's answer gives the pull request of the branch; a page address that is not on
/// the repository's host is not shown as a link.
#[test]
fn only_a_link_on_the_repository_host_is_kept() {
    let branch = "threads/1b2c";
    let gitea_url = remote("https://git.example.com/team/app.git");
    let gitea = first_api(Kind::Gitea, gitea_url.as_str());
    let list = json!([
        {"number":3,"html_url":"https://git.example.com/team/app/pulls/3","head":{"ref":"other","repo":{"id":1}},"base":{"repo":{"id":1}}},
        {"number":8,"html_url":"https://git.example.com/fork/app/pulls/8","head":{"ref":branch,"repo":{"id":2}},"base":{"repo":{"id":1}}},
        {"number":4,"html_url":"https://git.example.com/team/app/pulls/4","head":{"ref":branch,"repo":{"id":1}},"base":{"repo":{"id":1}}},
    ]);
    assert_eq!(
        found(&gitea, &gitea_url, branch, &list),
        Some(Pull {
            number: "4".into(),
            url: Some("https://git.example.com/team/app/pulls/4".into())
        })
    );
    assert_eq!(found(&gitea, &gitea_url, "missing", &list), None);

    let gitlab_url = remote("https://gitlab.com/team/app.git");
    let gitlab = first_api(Kind::Gitlab, gitlab_url.as_str());
    assert_eq!(
        pull(
            &gitlab,
            &gitlab_url,
            &json!({"iid":9,"web_url":"https://gitlab.com/team/app/-/merge_requests/9"})
        ),
        Some(Pull {
            number: "9".into(),
            url: Some("https://gitlab.com/team/app/-/merge_requests/9".into())
        })
    );

    let bb_cloud_url = remote("https://bitbucket.org/team/app.git");
    let bb_cloud = first_api(Kind::Bitbucket, bb_cloud_url.as_str());
    let values = json!({"values":[{"id":5,"links":{"html":{"href":"https://bitbucket.org/team/app/pull-requests/5"}},
        "source":{"branch":{"name":branch}}}]});
    assert_eq!(
        found(&bb_cloud, &bb_cloud_url, branch, &values)
            .unwrap()
            .number,
        "5"
    );

    let bb_srv_url = remote("https://bitbucket.corp.example/scm/PROJ/app.git");
    let bb_srv = first_api(Kind::Bitbucket, bb_srv_url.as_str());
    let srv_values = json!({"values":[
        {
            "id": 10,
            "fromRef": {"id": format!("refs/heads/{branch}"), "displayId": branch, "repository": {"slug": "app", "project": {"key": "FORK"}}},
            "toRef": {"id": "refs/heads/main", "displayId": "main", "repository": {"slug": "app", "project": {"key": "PROJ"}}},
            "links": {"self": [{"href": "https://bitbucket.corp.example/projects/PROJ/repos/app/pull-requests/10"}]}
        },
        {
            "id": 11,
            "fromRef": {"id": format!("refs/heads/{branch}"), "displayId": branch, "repository": {"slug": "app", "project": {"key": "PROJ"}}},
            "toRef": {"id": "refs/heads/main", "displayId": "main", "repository": {"slug": "app", "project": {"key": "PROJ"}}},
            "links": {"self": [{"href": "https://bitbucket.corp.example/projects/PROJ/repos/app/pull-requests/11"}]}
        }
    ]});
    assert_eq!(
        found(&bb_srv, &bb_srv_url, branch, &srv_values),
        Some(Pull {
            number: "11".into(),
            url: Some(
                "https://bitbucket.corp.example/projects/PROJ/repos/app/pull-requests/11".into()
            )
        })
    );

    for address in [
        "javascript:alert(1)",
        "https://evil.example/team/app/pulls/4",
        "http://gitlab.com/x",
        "https://gitlab.com:444/x",
        "https://user:secret@gitlab.com/x",
    ] {
        // The pull request is still known by its number; only the link is dropped.
        assert_eq!(
            pull(&gitlab, &gitlab_url, &json!({"iid":9,"web_url":address})),
            Some(Pull {
                number: "9".into(),
                url: None
            }),
            "{address}"
        );
    }
}

async fn spawn_mock(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

/// Gitea / Forgejo PR pagination finds an existing mirrored PR beyond the first 50 open PRs
/// (eliminating duplicates) and stops early on match or short page.
#[tokio::test]
async fn gitea_find_open_paginates_past_50_open_prs() {
    #[derive(Default)]
    struct GiteaState {
        pages_requested: Vec<usize>,
        pulls: Vec<Value>,
    }
    let state = Arc::new(Mutex::new(GiteaState::default()));
    let target_branch = "hamster/1234/fix-paginated-abcd1234";

    let router = Router::new()
        .route(
            "/api/v1/repos/team/app/pulls",
            axum_get(
                |State(st): State<Arc<Mutex<GiteaState>>>,
                 Query(params): Query<HashMap<String, String>>| async move {
                    let page: usize = params.get("page").and_then(|v| v.parse().ok()).unwrap_or(1);
                    let limit: usize = params
                        .get("limit")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(50);
                    let mut guard = st.lock().unwrap();
                    guard.pages_requested.push(page);
                    let start = (page - 1) * limit;
                    let slice: Vec<Value> = guard
                        .pulls
                        .iter()
                        .skip(start)
                        .take(limit)
                        .cloned()
                        .collect();
                    Json(Value::Array(slice))
                },
            ),
        )
        .with_state(state.clone());

    let origin = spawn_mock(router).await;

    // Seed 125 open PRs across 3 pages (50, 50, 25); target PR is #112 on page 3.
    {
        let mut guard = state.lock().unwrap();
        for i in 1..=125u64 {
            let branch = if i == 112 {
                target_branch.to_owned()
            } else {
                format!("other/branch-{i}")
            };
            guard.pulls.push(json!({
                "number": i,
                "html_url": format!("{origin}/team/app/pulls/{i}"),
                "head": {"ref": branch, "repo": {"id": 1}},
                "base": {"repo": {"id": 1}},
            }));
        }
    }

    let remote_url = remote(&format!("{origin}/team/app.git"));
    let mut client = Client::new(Kind::Gitea, &remote_url, "gitea-tok", true).unwrap();
    let found_pr = client.find_open(target_branch).await.unwrap().unwrap();
    assert_eq!(
        found_pr,
        Some(Pull {
            number: "112".into(),
            url: Some(format!("{origin}/team/app/pulls/112")),
        })
    );
    assert_eq!(state.lock().unwrap().pages_requested, vec![1, 2, 3]);

    // A branch that doesn't exist stops on page 3 (short page of 25 < 50) without requesting page 4.
    state.lock().unwrap().pages_requested.clear();
    let missing = client.find_open("hamster/missing").await.unwrap().unwrap();
    assert_eq!(missing, None);
    assert_eq!(state.lock().unwrap().pages_requested, vec![1, 2, 3]);
}

/// Path-prefixed self-hosted GitLab discovers `/gitlab/api/v4/...` on 404 fallback,
/// completes open/find/update/close, and root-hosted nested subgroups still work on first try.
#[tokio::test]
async fn gitlab_path_prefix_and_root_nested_subgroups() {
    #[derive(Default)]
    struct GitlabState {
        root_hits: usize,
        prefix_hits: usize,
        next_iid: u64,
        mrs: Vec<Value>,
        closed_iids: Vec<String>,
        updated_titles: Vec<String>,
    }

    // 1) Path-prefixed GitLab at /gitlab/group/subgroup/repo.git
    let prefixed_state = Arc::new(Mutex::new(GitlabState::default()));
    let origin_box: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let origin_for_routes = origin_box.clone();

    let prefixed_router = Router::new()
        .route(
            "/api/v4/projects/{project}/merge_requests",
            axum_get({
                let st = prefixed_state.clone();
                move || async move {
                    st.lock().unwrap().root_hits += 1;
                    StatusCode::NOT_FOUND
                }
            }),
        )
        .route(
            "/gitlab/api/v4/projects/{project}/merge_requests",
            axum_get({
                let st = prefixed_state.clone();
                move |Path(project): Path<String>, Query(q): Query<HashMap<String, String>>| async move {
                    let mut guard = st.lock().unwrap();
                    guard.prefix_hits += 1;
                    if project != "group/subgroup/repo" {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    let branch = q.get("source_branch").cloned().unwrap_or_default();
                    let list: Vec<Value> = guard
                        .mrs
                        .iter()
                        .filter(|mr| mr["source_branch"] == branch && mr["state"] == "opened")
                        .cloned()
                        .collect();
                    Json(Value::Array(list)).into_response()
                }
            })
            .post({
                let st = prefixed_state.clone();
                let orig = origin_for_routes.clone();
                move |Path(project): Path<String>, Json(body): Json<Value>| async move {
                    let mut guard = st.lock().unwrap();
                    guard.prefix_hits += 1;
                    if project != "group/subgroup/repo" {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    guard.next_iid += 1;
                    let iid = guard.next_iid;
                    let origin = orig.lock().unwrap().clone();
                    let mr = json!({
                        "iid": iid,
                        "state": "opened",
                        "title": body["title"],
                        "description": body["description"],
                        "source_branch": body["source_branch"],
                        "source_project_id": 42,
                        "target_project_id": 42,
                        "web_url": format!("{origin}/gitlab/group/subgroup/repo/-/merge_requests/{iid}"),
                    });
                    guard.mrs.push(mr.clone());
                    (StatusCode::CREATED, Json(mr)).into_response()
                }
            }),
        )
        .route(
            "/gitlab/api/v4/projects/{project}/merge_requests/{iid}",
            axum_put({
                let st = prefixed_state.clone();
                move |Path((project, iid)): Path<(String, String)>, Json(body): Json<Value>| async move {
                    let mut guard = st.lock().unwrap();
                    guard.prefix_hits += 1;
                    if project != "group/subgroup/repo" {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    if body.get("state_event").and_then(Value::as_str) == Some("close") {
                        guard.closed_iids.push(iid.clone());
                        for mr in &mut guard.mrs {
                            if mr["iid"].to_string() == iid {
                                mr["state"] = json!("closed");
                            }
                        }
                    } else if let Some(title) = body.get("title").and_then(Value::as_str) {
                        guard.updated_titles.push(title.to_owned());
                    }
                    (StatusCode::OK, Json(json!({"iid": iid.parse::<u64>().unwrap_or(0)}))).into_response()
                }
            }),
        );

    let prefixed_origin = spawn_mock(prefixed_router).await;
    *origin_box.lock().unwrap() = prefixed_origin.clone();

    let prefixed_url = remote(&format!("{prefixed_origin}/gitlab/group/subgroup/repo.git"));
    let mut client = Client::new(Kind::Gitlab, &prefixed_url, "gl-tok", true).unwrap();

    // Find falls back from /api/v4 (404) to /gitlab/api/v4 (200 []) and caches the prefix.
    assert_eq!(client.find_open("threads/1").await.unwrap().unwrap(), None);
    assert_eq!(prefixed_state.lock().unwrap().root_hits, 1);

    // Open reuses the cached /gitlab/api/v4 prefix (no extra root hit).
    let opened = client
        .open_pull("threads/1", "main", "Wave 3 MR", "Body")
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(opened.number, "1");
    assert_eq!(
        opened.url.as_deref(),
        Some(format!("{prefixed_origin}/gitlab/group/subgroup/repo/-/merge_requests/1").as_str())
    );
    assert_eq!(prefixed_state.lock().unwrap().root_hits, 1);

    // Fresh client (like a later reconciliation pass) finds, updates, and closes under /gitlab/api/v4.
    let mut fresh = Client::new(Kind::Gitlab, &prefixed_url, "gl-tok", true).unwrap();
    assert_eq!(
        fresh
            .find_open("threads/1")
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .number,
        "1"
    );
    assert!(
        fresh
            .update_pull("1", "Updated title", "Updated body")
            .await
            .unwrap()
            .status
            .is_success()
    );
    assert!(fresh.close_pull("1").await.unwrap().status.is_success());
    assert_eq!(
        prefixed_state.lock().unwrap().updated_titles,
        vec!["Updated title"]
    );
    assert_eq!(prefixed_state.lock().unwrap().closed_iids, vec!["1"]);

    // 2) Regression check: root-hosted GitLab with nested subgroups succeeds on candidate 0 with 0 fallback probes.
    let root_state = Arc::new(Mutex::new(GitlabState::default()));
    let root_router = Router::new().route(
        "/api/v4/projects/{project}/merge_requests",
        axum_get({
            let st = root_state.clone();
            move |Path(project): Path<String>| async move {
                let mut guard = st.lock().unwrap();
                guard.root_hits += 1;
                if project == "group/sub1/sub2/repo" {
                    Json(Value::Array(vec![])).into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }
        }),
    );
    let root_origin = spawn_mock(root_router).await;
    let root_url = remote(&format!("{root_origin}/group/sub1/sub2/repo.git"));
    let mut root_client = Client::new(Kind::Gitlab, &root_url, "gl-tok", true).unwrap();
    assert_eq!(
        root_client.find_open("threads/2").await.unwrap().unwrap(),
        None
    );
    assert_eq!(root_state.lock().unwrap().root_hits, 1);
}

/// Bitbucket Server / Data Center open, find, update (with version + 409 retry),
/// decline-close (with version), and merge comment flows.
#[tokio::test]
async fn bitbucket_server_full_pr_lifecycle_with_version_concurrency() {
    #[derive(Default)]
    struct BbState {
        next_id: u64,
        version: u64,
        state: String,
        title: String,
        description: String,
        reviewers: Value,
        inject_conflict_once: bool,
        comments: Vec<String>,
        declined_versions: Vec<u64>,
    }

    let st = Arc::new(Mutex::new(BbState {
        reviewers: json!([{"user": {"name": "alice"}}]),
        ..Default::default()
    }));
    let origin_box: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));

    let router = Router::new()
        .route(
            "/rest/api/1.0/projects/PROJ/repos/app/pull-requests",
            axum_get({
                let st = st.clone();
                let orig = origin_box.clone();
                move || async move {
                    let guard = st.lock().unwrap();
                    let origin = orig.lock().unwrap().clone();
                    let values = if guard.next_id > 0 && guard.state == "OPEN" {
                        vec![json!({
                            "id": guard.next_id,
                            "version": guard.version,
                            "state": guard.state,
                            "fromRef": {"id": "refs/heads/threads/bb1", "displayId": "threads/bb1", "repository": {"slug": "app", "project": {"key": "PROJ"}}},
                            "toRef": {"id": "refs/heads/main", "displayId": "main", "repository": {"slug": "app", "project": {"key": "PROJ"}}},
                            "links": {"self": [{"href": format!("{origin}/projects/PROJ/repos/app/pull-requests/{}", guard.next_id)}]}
                        })]
                    } else {
                        vec![]
                    };
                    Json(json!({"values": values, "isLastPage": true}))
                }
            })
            .post({
                let st = st.clone();
                let orig = origin_box.clone();
                move |Json(body): Json<Value>| async move {
                    let mut guard = st.lock().unwrap();
                    guard.next_id += 1;
                    guard.version = 0;
                    guard.state = "OPEN".into();
                    guard.title = body["title"].as_str().unwrap_or_default().to_owned();
                    guard.description = body["description"].as_str().unwrap_or_default().to_owned();
                    let origin = orig.lock().unwrap().clone();
                    let id = guard.next_id;
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "id": id,
                            "version": guard.version,
                            "state": "OPEN",
                            "links": {"self": [{"href": format!("{origin}/projects/PROJ/repos/app/pull-requests/{id}")}]}
                        })),
                    )
                }
            }),
        )
        .route(
            "/rest/api/1.0/projects/PROJ/repos/app/pull-requests/{id}",
            axum_get({
                let st = st.clone();
                move |Path(id): Path<u64>| async move {
                    let guard = st.lock().unwrap();
                    Json(json!({
                        "id": id,
                        "version": guard.version,
                        "state": guard.state,
                        "reviewers": guard.reviewers,
                    }))
                }
            })
            .put({
                let st = st.clone();
                move |Json(body): Json<Value>| async move {
                    let mut guard = st.lock().unwrap();
                    if guard.inject_conflict_once {
                        guard.inject_conflict_once = false;
                        guard.version += 1;
                        return StatusCode::CONFLICT.into_response();
                    }
                    if body["version"].as_u64() != Some(guard.version) {
                        return StatusCode::CONFLICT.into_response();
                    }
                    // Verify reviewers were preserved on PUT.
                    assert_eq!(body["reviewers"], guard.reviewers);
                    guard.version += 1;
                    guard.title = body["title"].as_str().unwrap_or_default().to_owned();
                    guard.description = body["description"].as_str().unwrap_or_default().to_owned();
                    (StatusCode::OK, Json(json!({"id": guard.next_id, "version": guard.version})))
                        .into_response()
                }
            }),
        )
        .route(
            "/rest/api/1.0/projects/PROJ/repos/app/pull-requests/{id}/decline",
            axum_post({
                let st = st.clone();
                move |Json(body): Json<Value>| async move {
                    let mut guard = st.lock().unwrap();
                    let v = body["version"].as_u64();
                    if v != Some(guard.version) {
                        return StatusCode::CONFLICT.into_response();
                    }
                    let cur = guard.version;
                    guard.declined_versions.push(cur);
                    guard.version += 1;
                    guard.state = "DECLINED".into();
                    (StatusCode::OK, Json(json!({"state": "DECLINED", "version": guard.version})))
                        .into_response()
                }
            }),
        )
        .route(
            "/rest/api/1.0/projects/PROJ/repos/app/pull-requests/{id}/comments",
            axum_post({
                let st = st.clone();
                move |Json(body): Json<Value>| async move {
                    let mut guard = st.lock().unwrap();
                    guard
                        .comments
                        .push(body["text"].as_str().unwrap_or_default().to_owned());
                    (StatusCode::CREATED, Json(json!({"id": 1})))
                }
            }),
        );

    let origin = spawn_mock(router).await;
    *origin_box.lock().unwrap() = origin.clone();

    let bb_url = remote(&format!("{origin}/scm/PROJ/app.git"));
    let mut client = Client::new(Kind::Bitbucket, &bb_url, "bb-tok", true).unwrap();

    // 1. Open PR
    let opened = client
        .open_pull("threads/bb1", "main", "Initial PR", "First body")
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(opened.number, "1");
    assert_eq!(
        opened.url.as_deref(),
        Some(format!("{origin}/projects/PROJ/repos/app/pull-requests/1").as_str())
    );

    // 2. Find open PR
    let found_pr = client.find_open("threads/bb1").await.unwrap().unwrap();
    assert_eq!(found_pr.as_ref().map(|p| p.number.as_str()), Some("1"));

    // 3. Update PR with simulated 409 version conflict -> retries once with fresh version and succeeds!
    st.lock().unwrap().inject_conflict_once = true;
    let updated = client
        .update_pull("1", "Updated PR", "Second body")
        .await
        .unwrap();
    assert!(updated.status.is_success());
    assert_eq!(st.lock().unwrap().title, "Updated PR");

    // 4. Merge comment + decline-close with current version
    let merged_err = client
        .finish_merged("1", "Merged in Hamster as deadbeef.")
        .await
        .unwrap();
    assert!(merged_err.is_none());
    let guard = st.lock().unwrap();
    assert_eq!(guard.comments, vec!["Merged in Hamster as deadbeef."]);
    assert_eq!(guard.state, "DECLINED");
    assert_eq!(guard.declined_versions, vec![2]);
}

#[test]
fn pull_state_reads_each_hosts_merged_fields() {
    let gh = HostApi::Github {
        base: "https://api.github.com/repos/acme/app".into(),
        owner: "acme".into(),
    };
    assert_eq!(
        parse_pull_state(
            &gh,
            &json!({
                "merged": true,
                "head": {"sha": "1111111111111111111111111111111111111111"},
                "merge_commit_sha": "2222222222222222222222222222222222222222",
                "base": {"ref": "main"},
            })
        ),
        PullState {
            merged: true,
            head_sha: Some("1111111111111111111111111111111111111111".into()),
            merge_sha: Some("2222222222222222222222222222222222222222".into()),
            base: Some("main".into()),
        }
    );
    assert_eq!(
        parse_pull_state(&gh, &json!({})),
        PullState {
            merged: false,
            head_sha: None,
            merge_sha: None,
            base: None,
        }
    );

    let gitea = HostApi::Gitea {
        base: "https://git.example/api/v1/repos/acme/app".into(),
    };
    assert_eq!(
        parse_pull_state(
            &gitea,
            &json!({
                "merged": true,
                "head": {"sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
                "merge_commit_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "base": {"ref": "main"},
            })
        ),
        PullState {
            merged: true,
            head_sha: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
            merge_sha: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into()),
            base: Some("main".into()),
        }
    );

    let gl = HostApi::Gitlab {
        base: "https://gitlab.com/api/v4/projects/acme%2Fapp".into(),
    };
    assert_eq!(
        parse_pull_state(
            &gl,
            &json!({
                "state": "merged",
                "sha": "cccccccccccccccccccccccccccccccccccccccc",
                "squash_commit_sha": "dddddddddddddddddddddddddddddddddddddddd",
                "merge_commit_sha": null,
                "target_branch": "main",
            })
        ),
        PullState {
            merged: true,
            head_sha: Some("cccccccccccccccccccccccccccccccccccccccc".into()),
            merge_sha: Some("dddddddddddddddddddddddddddddddddddddddd".into()),
            base: Some("main".into()),
        }
    );

    let bbc = HostApi::BitbucketCloud {
        base: "https://api.bitbucket.org/2.0/repositories/acme/app".into(),
    };
    assert_eq!(
        parse_pull_state(
            &bbc,
            &json!({
                "state": "MERGED",
                "source": {"commit": {"hash": "1234567890ab"}},
                "merge_commit": {"hash": "fedcba098765"},
                "destination": {"branch": {"name": "main"}},
            })
        ),
        PullState {
            merged: true,
            head_sha: Some("1234567890ab".into()),
            merge_sha: Some("fedcba098765".into()),
            base: Some("main".into()),
        }
    );

    let bbs = HostApi::BitbucketServer {
        base: "https://bb.example/rest/api/1.0/projects/P/repos/app".into(),
        project: "P".into(),
        repo: "app".into(),
    };
    assert_eq!(
        parse_pull_state(
            &bbs,
            &json!({
                "state": "MERGED",
                "fromRef": {"latestCommit": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"},
                "toRef": {"displayId": "main"},
                "properties": {"mergeCommit": {"id": "ffffffffffffffffffffffffffffffffffffffff"}},
            })
        ),
        PullState {
            merged: true,
            head_sha: Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into()),
            merge_sha: Some("ffffffffffffffffffffffffffffffffffffffff".into()),
            base: Some("main".into()),
        }
    );
}
