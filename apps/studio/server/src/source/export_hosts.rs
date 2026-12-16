//! The pull request calls of each Git host: find, open, update, close and merge comment.
//! Each host needs only its REST API and the export target's access token; no app is
//! installed on it.
use super::{
    export::{Kind, vetted},
    export_errors,
};
use crate::error::{AppError, AppResult};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

#[cfg(test)]
#[path = "export_hosts_tests.rs"]
mod tests;

/// Maximum bytes of an error response body kept for diagnostic classification.
const ERROR_TEXT_LIMIT: usize = 4096;
/// Page size for Gitea / Forgejo open PR listing (Gitea has no branch filter).
pub(super) const GITEA_PAGE_LIMIT: usize = 50;
/// Maximum pages fetched for Gitea / Forgejo open PR listing (1,000 open PRs).
pub(super) const GITEA_MAX_PAGES: usize = 20;
/// Maximum leading path segments considered as a self-hosted GitLab instance prefix.
const MAX_GITLAB_PREFIX_SEGMENTS: usize = 4;

/// One request to a Git host's API.
#[derive(Debug, PartialEq)]
pub(super) struct Call {
    pub(super) method: Method,
    pub(super) url: String,
    pub(super) body: Option<Value>,
}

/// One response from a Git host's API. `text` is bounded and only used for internal
/// error classification; it is never echoed to users.
#[derive(Debug)]
pub(super) struct Response {
    pub(super) status: StatusCode,
    pub(super) json: Value,
    pub(super) text: String,
}

/// A pull request as its host names it.
#[derive(Debug, PartialEq)]
pub(super) struct Pull {
    pub(super) number: String,
    /// The page address, kept only when it is safe to show as a link.
    pub(super) url: Option<String>,
}

/// The host's current state of one mirrored pull request, used for Layer B reconciliation.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PullState {
    pub(super) merged: bool,
    pub(super) head_sha: Option<String>,
    pub(super) merge_sha: Option<String>,
    pub(super) base: Option<String>,
}

/// Resolved API target for a Git host repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HostApi {
    Github {
        base: String,
        owner: String,
    },
    Gitlab {
        base: String,
    },
    BitbucketCloud {
        base: String,
    },
    BitbucketServer {
        base: String,
        project: String,
        repo: String,
    },
    Gitea {
        base: String,
    },
}

fn unsupported() -> AppError {
    AppError::Invalid(
        concat!(
            studio_core::product_name!(),
            " cannot open pull requests on this Git host."
        )
        .into(),
    )
}

fn encoded(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// Split a repository URL path into non-empty segments with any trailing `.git` removed.
fn path_segments(remote: &url::Url) -> Option<Vec<&str>> {
    let trimmed = remote.path().trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let mut segments: Vec<&str> = trimmed.split('/').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return None;
    }
    if let Some(last) = segments.last_mut()
        && let Some(stripped) = last.strip_suffix(".git")
    {
        if stripped.is_empty() {
            return None;
        }
        *last = stripped;
    }
    Some(segments)
}

/// Parse a Bitbucket Server / Data Center clone or browse URL into its REST API 1.0 base.
/// Accepts `/[prefix/]scm/<project>/<repo>[.git]` and `/[prefix/]projects/<project>/repos/<repo>[.git|/browse]`.
fn parse_bitbucket_server(remote: &url::Url) -> AppResult<HostApi> {
    let origin = &remote[..url::Position::BeforePath];
    let mut segments = path_segments(remote).ok_or_else(unsupported)?;
    let (prefix_segs, project, repo) =
        if segments.len() >= 3 && segments[segments.len() - 3].eq_ignore_ascii_case("scm") {
            let n = segments.len();
            (&segments[..n - 3], segments[n - 2], segments[n - 1])
        } else {
            if segments.len() >= 5
                && segments
                    .last()
                    .is_some_and(|s| s.eq_ignore_ascii_case("browse"))
            {
                segments.pop();
            }
            if segments.len() >= 4
                && segments[segments.len() - 4].eq_ignore_ascii_case("projects")
                && segments[segments.len() - 2].eq_ignore_ascii_case("repos")
            {
                let n = segments.len();
                (&segments[..n - 4], segments[n - 3], segments[n - 1])
            } else {
                return Err(unsupported());
            }
        };
    let prefix = if prefix_segs.is_empty() {
        String::new()
    } else {
        format!("/{}", prefix_segs.join("/"))
    };
    Ok(HostApi::BitbucketServer {
        base: format!(
            "{origin}{prefix}/rest/api/1.0/projects/{}/repos/{}",
            encoded(project),
            encoded(repo)
        ),
        project: project.to_owned(),
        repo: repo.to_owned(),
    })
}

/// Candidate API targets for `remote`.
///
/// For self-hosted GitLab with 3+ path segments, candidate 0 is always root-hosted
/// (`{origin}/api/v4/projects/{full_path}`), preserving nested subgroups with zero extra
/// requests. Subsequent candidates split off 1..=4 leading path segments as a GitLab
/// relative URL prefix (`{origin}/{prefix}/api/v4/projects/{project_path}`) and are tried
/// only if earlier candidates return 404.
pub(super) fn candidates(kind: Kind, remote: &url::Url) -> AppResult<Vec<HostApi>> {
    let segments = path_segments(remote).ok_or_else(unsupported)?;
    if segments.len() < 2 {
        return Err(unsupported());
    }
    let path = segments.join("/");
    let host = remote.host_str().ok_or_else(unsupported)?;
    let origin = &remote[..url::Position::BeforePath];
    match kind {
        Kind::Github => {
            let base = if host.eq_ignore_ascii_case("github.com") {
                format!("https://api.github.com/repos/{path}")
            } else {
                format!("{origin}/api/v3/repos/{path}")
            };
            Ok(vec![HostApi::Github {
                base,
                owner: segments[0].to_owned(),
            }])
        }
        Kind::Gitlab => {
            let mut list = vec![HostApi::Gitlab {
                base: format!("{origin}/api/v4/projects/{}", encoded(&path)),
            }];
            // gitlab.com is never path-prefixed; self-hosted GitLab may have a relative URL prefix.
            if !host.eq_ignore_ascii_case("gitlab.com") && segments.len() >= 3 {
                let max_split = (segments.len() - 2).min(MAX_GITLAB_PREFIX_SEGMENTS);
                for split in 1..=max_split {
                    let prefix = segments[..split].join("/");
                    let project_path = segments[split..].join("/");
                    list.push(HostApi::Gitlab {
                        base: format!(
                            "{origin}/{prefix}/api/v4/projects/{}",
                            encoded(&project_path)
                        ),
                    });
                }
            }
            Ok(list)
        }
        Kind::Bitbucket if host.eq_ignore_ascii_case("bitbucket.org") => {
            Ok(vec![HostApi::BitbucketCloud {
                base: format!("https://api.bitbucket.org/2.0/repositories/{path}"),
            }])
        }
        Kind::Bitbucket => Ok(vec![parse_bitbucket_server(remote)?]),
        Kind::Gitea => Ok(vec![HostApi::Gitea {
            base: format!("{origin}/api/v1/repos/{path}"),
        }]),
    }
}

fn get(url: String) -> Call {
    Call {
        method: Method::GET,
        url,
        body: None,
    }
}

/// List open pull requests that may be from `branch` (with 1-indexed `page` for Gitea).
pub(super) fn find_call(api: &HostApi, branch: &str, page: usize) -> Call {
    let name = branch.replace('"', "");
    let branch_enc = encoded(branch);
    get(match api {
        HostApi::Github { base, owner } => {
            format!("{base}/pulls?state=open&head={owner}:{branch_enc}")
        }
        HostApi::Gitlab { base } => {
            format!("{base}/merge_requests?state=opened&source_branch={branch_enc}")
        }
        HostApi::BitbucketCloud { base } => format!(
            "{base}/pullrequests?state=OPEN&q={}",
            encoded(&format!("source.branch.name=\"{name}\""))
        ),
        HostApi::BitbucketServer { base, .. } => format!(
            "{base}/pull-requests?state=OPEN&direction=OUTGOING&at={}&limit=50",
            encoded(&format!("refs/heads/{branch}"))
        ),
        HostApi::Gitea { base } => {
            let page = page.max(1);
            format!("{base}/pulls?state=open&limit={GITEA_PAGE_LIMIT}&page={page}")
        }
    })
}

/// The open pull request from `branch` in a `find` response.
pub(super) fn found(
    api: &HostApi,
    remote: &url::Url,
    branch: &str,
    response: &Value,
) -> Option<Pull> {
    let list = match api {
        HostApi::BitbucketCloud { .. } | HostApi::BitbucketServer { .. } => &response["values"],
        _ => response,
    };
    let full_ref = format!("refs/heads/{branch}");
    list.as_array()?
        .iter()
        .find(|item| {
            let branch_matches = match api {
                HostApi::Github { .. } | HostApi::Gitea { .. } => item["head"]["ref"] == branch,
                HostApi::Gitlab { .. } => item["source_branch"] == branch,
                HostApi::BitbucketCloud { .. } => item["source"]["branch"]["name"] == branch,
                HostApi::BitbucketServer { .. } => {
                    item["fromRef"]["displayId"] == branch || item["fromRef"]["id"] == full_ref
                }
            };
            // A pull request from a fork can use the same branch name; it is not Hamster's.
            let same_repository = match api {
                HostApi::Github { .. } | HostApi::Gitea { .. } => {
                    item["head"]["repo"]["id"] == item["base"]["repo"]["id"]
                }
                HostApi::Gitlab { .. } => item["source_project_id"] == item["target_project_id"],
                HostApi::BitbucketCloud { .. } => {
                    item["source"]["repository"]["full_name"]
                        == item["destination"]["repository"]["full_name"]
                }
                HostApi::BitbucketServer { .. } => {
                    item["fromRef"]["repository"]["slug"] == item["toRef"]["repository"]["slug"]
                        && item["fromRef"]["repository"]["project"]["key"]
                            == item["toRef"]["repository"]["project"]["key"]
                }
            };
            branch_matches && same_repository
        })
        .and_then(|item| pull(api, remote, item))
}

/// The number and page address in a host's pull request. The address is shown to
/// people as a link, so it is kept only when it is a web address on the repository's
/// own host and port with no credential in it. The number is kept without it, so a host
/// with another web address still gets one pull request, not a new one each try.
pub(super) fn pull(api: &HostApi, remote: &url::Url, item: &Value) -> Option<Pull> {
    let (number, address) = match api {
        HostApi::Github { .. } | HostApi::Gitea { .. } => (&item["number"], &item["html_url"]),
        HostApi::Gitlab { .. } => (&item["iid"], &item["web_url"]),
        HostApi::BitbucketCloud { .. } => (&item["id"], &item["links"]["html"]["href"]),
        HostApi::BitbucketServer { .. } => (&item["id"], &item["links"]["self"][0]["href"]),
    };
    let page = address
        .as_str()
        .and_then(|address| url::Url::parse(address).ok());
    let url = page.filter(|page| {
        page.scheme() == remote.scheme()
            && page.host_str() == remote.host_str()
            && page.port_or_known_default() == remote.port_or_known_default()
            && page.username().is_empty()
            && page.password().is_none()
    });
    Some(Pull {
        number: number.as_u64()?.to_string(),
        url: url.map(String::from),
    })
}

/// Open a pull request from `branch` into `base`.
pub(super) fn open_call(
    api: &HostApi,
    branch: &str,
    base_branch: &str,
    title: &str,
    text: &str,
) -> Call {
    let (url, body) = match api {
        HostApi::Github { base, .. } | HostApi::Gitea { base } => (
            format!("{base}/pulls"),
            json!({"title":title,"head":branch,"base":base_branch,"body":text}),
        ),
        HostApi::Gitlab { base } => (
            format!("{base}/merge_requests"),
            json!({"title":title,"source_branch":branch,"target_branch":base_branch,"description":text}),
        ),
        HostApi::BitbucketCloud { base } => (
            format!("{base}/pullrequests"),
            json!({"title":title,"description":text,
                "source":{"branch":{"name":branch}},"destination":{"branch":{"name":base_branch}}}),
        ),
        HostApi::BitbucketServer {
            base,
            project,
            repo,
        } => (
            format!("{base}/pull-requests"),
            json!({
                "title": title,
                "description": text,
                "fromRef": {
                    "id": format!("refs/heads/{branch}"),
                    "repository": {
                        "slug": repo,
                        "project": { "key": project }
                    }
                },
                "toRef": {
                    "id": format!("refs/heads/{base_branch}"),
                    "repository": {
                        "slug": repo,
                        "project": { "key": project }
                    }
                }
            }),
        ),
    };
    Call {
        method: Method::POST,
        url,
        body: Some(body),
    }
}

/// Update an existing mirrored pull request's title and description after a re-submission.
pub(super) fn update_call(
    api: &HostApi,
    number: &str,
    title: &str,
    text: &str,
    version: Option<u64>,
    reviewers: Option<&Value>,
) -> Call {
    let (method, url, body) = match api {
        HostApi::Github { base, .. } | HostApi::Gitea { base } => (
            Method::PATCH,
            format!("{base}/pulls/{number}"),
            json!({"title":title,"body":text}),
        ),
        HostApi::Gitlab { base } => (
            Method::PUT,
            format!("{base}/merge_requests/{number}"),
            json!({"title":title,"description":text}),
        ),
        HostApi::BitbucketCloud { base } => (
            Method::PUT,
            format!("{base}/pullrequests/{number}"),
            json!({"title":title,"description":text}),
        ),
        HostApi::BitbucketServer { base, .. } => {
            let mut body = json!({
                "id": number.parse::<u64>().unwrap_or(0),
                "version": version.unwrap_or(0),
                "title": title,
                "description": text,
            });
            if let Some(reviewers) = reviewers.filter(|r| r.is_array()) {
                body["reviewers"] = reviewers.clone();
            }
            (Method::PUT, format!("{base}/pull-requests/{number}"), body)
        }
    };
    Call {
        method,
        url,
        body: Some(body),
    }
}

/// Close or decline a pull request without merging it.
pub(super) fn close_call(api: &HostApi, number: &str, version: Option<u64>) -> Call {
    let (method, url, body) = match api {
        HostApi::Github { base, .. } | HostApi::Gitea { base } => (
            Method::PATCH,
            format!("{base}/pulls/{number}"),
            Some(json!({"state":"closed"})),
        ),
        HostApi::Gitlab { base } => (
            Method::PUT,
            format!("{base}/merge_requests/{number}"),
            Some(json!({"state_event":"close"})),
        ),
        HostApi::BitbucketCloud { base } => (
            Method::POST,
            format!("{base}/pullrequests/{number}/decline"),
            None,
        ),
        HostApi::BitbucketServer { base, .. } => {
            let v = version.unwrap_or(0);
            (
                Method::POST,
                format!("{base}/pull-requests/{number}/decline?version={v}"),
                Some(json!({"version": v})),
            )
        }
    };
    Call { method, url, body }
}

/// Read one pull request by its host number.
pub(super) fn pull_state_call(api: &HostApi, number: &str) -> Call {
    get(match api {
        HostApi::Github { base, .. } | HostApi::Gitea { base } => format!("{base}/pulls/{number}"),
        HostApi::Gitlab { base } => format!("{base}/merge_requests/{number}"),
        HostApi::BitbucketCloud { base } => format!("{base}/pullrequests/{number}"),
        HostApi::BitbucketServer { base, .. } => format!("{base}/pull-requests/{number}"),
    })
}

fn non_empty_str(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Extract merged state, head SHA, merge commit SHA, and base branch from a host's
/// pull request JSON response. Missing fields leave the corresponding option `None`.
pub(super) fn parse_pull_state(api: &HostApi, item: &Value) -> PullState {
    match api {
        HostApi::Github { .. } | HostApi::Gitea { .. } => PullState {
            merged: item["merged"].as_bool().unwrap_or(false),
            head_sha: non_empty_str(&item["head"]["sha"]),
            merge_sha: non_empty_str(&item["merge_commit_sha"]),
            base: non_empty_str(&item["base"]["ref"]),
        },
        HostApi::Gitlab { .. } => PullState {
            merged: item["state"].as_str() == Some("merged"),
            head_sha: non_empty_str(&item["sha"]),
            merge_sha: non_empty_str(&item["squash_commit_sha"])
                .or_else(|| non_empty_str(&item["merge_commit_sha"])),
            base: non_empty_str(&item["target_branch"]),
        },
        HostApi::BitbucketCloud { .. } => PullState {
            merged: item["state"].as_str() == Some("MERGED"),
            head_sha: non_empty_str(&item["source"]["commit"]["hash"]),
            merge_sha: non_empty_str(&item["merge_commit"]["hash"]),
            base: non_empty_str(&item["destination"]["branch"]["name"]),
        },
        HostApi::BitbucketServer { .. } => PullState {
            merged: item["state"].as_str() == Some("MERGED"),
            head_sha: non_empty_str(&item["fromRef"]["latestCommit"]),
            merge_sha: non_empty_str(&item["properties"]["mergeCommit"]["id"]),
            base: non_empty_str(&item["toRef"]["displayId"]).or_else(|| {
                non_empty_str(&item["toRef"]["id"])
                    .and_then(|s| s.strip_prefix("refs/heads/").map(str::to_owned))
            }),
        },
    }
}

/// Post-merge comment call for hosts that do not automatically mark mirrored PRs merged
/// (Gitea / Forgejo) or where a merge comment records the Hamster merge SHA (Bitbucket Server).
pub(super) fn merge_comment_call(api: &HostApi, number: &str, text: &str) -> Option<Call> {
    match api {
        HostApi::Gitea { base } => Some(Call {
            method: Method::POST,
            url: format!("{base}/issues/{number}/comments"),
            body: Some(json!({"body": text})),
        }),
        HostApi::BitbucketServer { base, .. } => Some(Call {
            method: Method::POST,
            url: format!("{base}/pull-requests/{number}/comments"),
            body: Some(json!({"text": text})),
        }),
        HostApi::Github { .. } | HostApi::Gitlab { .. } | HostApi::BitbucketCloud { .. } => None,
    }
}

/// Stateful per-attempt pull request API client. Handles Gitea pagination, self-hosted
/// GitLab path-prefix discovery, and Bitbucket Server `version` concurrency.
pub(super) struct Client<'a> {
    kind: Kind,
    remote: &'a url::Url,
    token: &'a str,
    development: bool,
    candidates: Vec<HostApi>,
    resolved: Option<HostApi>,
}

impl<'a> Client<'a> {
    pub(super) fn new(
        kind: Kind,
        remote: &'a url::Url,
        token: &'a str,
        development: bool,
    ) -> AppResult<Self> {
        let candidates = candidates(kind, remote)?;
        Ok(Self {
            kind,
            remote,
            token,
            development,
            candidates,
            resolved: None,
        })
    }

    fn active_api(&self) -> &HostApi {
        self.resolved
            .as_ref()
            .unwrap_or_else(|| &self.candidates[0])
    }

    /// Execute a request against the resolved `HostApi`, falling back across candidates
    /// on 404 (used for self-hosted GitLab instances hosted under a path prefix).
    async fn send_resolved(&mut self, build: impl Fn(&HostApi) -> Call) -> AppResult<Response> {
        if let Some(api) = &self.resolved {
            return send(self.kind, self.token, build(api), self.development).await;
        }
        let last = self.candidates.len() - 1;
        for (idx, candidate) in self.candidates.iter().enumerate() {
            let response = send(self.kind, self.token, build(candidate), self.development).await?;
            if response.status != StatusCode::NOT_FOUND || idx == last {
                if response.status.is_success() {
                    self.resolved = Some(candidate.clone());
                }
                return Ok(response);
            }
        }
        Err(unsupported())
    }

    /// Find an open pull request for `branch`. For Gitea / Forgejo, paginates across
    /// up to `GITEA_MAX_PAGES` pages of `GITEA_PAGE_LIMIT` items, stopping early on a
    /// match or short page.
    pub(super) async fn find_open(
        &mut self,
        branch: &str,
    ) -> AppResult<Result<Option<Pull>, Response>> {
        let max_pages = if self.kind == Kind::Gitea {
            GITEA_MAX_PAGES
        } else {
            1
        };
        for page in 1..=max_pages {
            let response = self
                .send_resolved(|api| find_call(api, branch, page))
                .await?;
            if !response.status.is_success() {
                return Ok(Err(response));
            }
            if let Some(found_pull) = found(self.active_api(), self.remote, branch, &response.json)
            {
                return Ok(Ok(Some(found_pull)));
            }
            if self.kind == Kind::Gitea {
                let count = response.json.as_array().map_or(0, Vec::len);
                if count < GITEA_PAGE_LIMIT {
                    break;
                }
            }
        }
        Ok(Ok(None))
    }

    /// Open a new pull request from `branch` into `base_branch`.
    pub(super) async fn open_pull(
        &mut self,
        branch: &str,
        base_branch: &str,
        title: &str,
        text: &str,
    ) -> AppResult<Result<Option<Pull>, Response>> {
        let response = self
            .send_resolved(|api| open_call(api, branch, base_branch, title, text))
            .await?;
        if !response.status.is_success() {
            return Ok(Err(response));
        }
        Ok(Ok(pull(self.active_api(), self.remote, &response.json)))
    }

    /// Update an existing pull request's title and description.
    /// For Bitbucket Server, fetches the current `version` (and preserves `reviewers`)
    /// before PUTting, retrying once on 409 Conflict.
    pub(super) async fn update_pull(
        &mut self,
        number: &str,
        title: &str,
        text: &str,
    ) -> AppResult<Response> {
        if let HostApi::BitbucketServer { base, .. } = self.active_api().clone() {
            let get_url = format!("{base}/pull-requests/{number}");
            for attempt in 0..2 {
                let current = send(
                    self.kind,
                    self.token,
                    get(get_url.clone()),
                    self.development,
                )
                .await?;
                if !current.status.is_success() {
                    return Ok(current);
                }
                let version = current.json["version"].as_u64();
                let reviewers = current.json.get("reviewers");
                let call = update_call(self.active_api(), number, title, text, version, reviewers);
                let updated = send(self.kind, self.token, call, self.development).await?;
                if updated.status == StatusCode::CONFLICT && attempt == 0 {
                    continue;
                }
                return Ok(updated);
            }
        }
        self.send_resolved(|api| update_call(api, number, title, text, None, None))
            .await
    }

    /// Close or decline an open pull request.
    /// For Bitbucket Server, reads the current `state` and `version` first: if already
    /// `MERGED` or `DECLINED`, returns success without declining; otherwise declines with
    /// `version`, retrying once on 409 Conflict.
    pub(super) async fn close_pull(&mut self, number: &str) -> AppResult<Response> {
        if let HostApi::BitbucketServer { base, .. } = self.active_api().clone() {
            let get_url = format!("{base}/pull-requests/{number}");
            for attempt in 0..2 {
                let current = send(
                    self.kind,
                    self.token,
                    get(get_url.clone()),
                    self.development,
                )
                .await?;
                if !current.status.is_success() {
                    return Ok(current);
                }
                if matches!(current.json["state"].as_str(), Some("MERGED" | "DECLINED")) {
                    return Ok(current);
                }
                let version = current.json["version"].as_u64();
                let call = close_call(self.active_api(), number, version);
                let closed = send(self.kind, self.token, call, self.development).await?;
                if closed.status == StatusCode::CONFLICT && attempt == 0 {
                    continue;
                }
                return Ok(closed);
            }
        }
        self.send_resolved(|api| close_call(api, number, None))
            .await
    }

    /// Post-merge cleanup for a mirrored pull request after the change merged in Hamster.
    /// Returns `Ok(None)` on success (or when the host auto-merges on base push), or
    /// `Ok(Some(response))` on an unexpected non-2xx API error.
    pub(super) async fn finish_merged(
        &mut self,
        number: &str,
        text: &str,
    ) -> AppResult<Option<Response>> {
        let Some(comment_call) = merge_comment_call(self.active_api(), number, text) else {
            return Ok(None);
        };
        let commented = send(self.kind, self.token, comment_call, self.development).await?;
        if !commented.status.is_success()
            && !matches!(commented.status.as_u16(), 404 | 409 | 410 | 422)
        {
            return Ok(Some(commented));
        }
        let closed = self.close_pull(number).await?;
        if !closed.status.is_success() && !matches!(closed.status.as_u16(), 404 | 409 | 410 | 422) {
            return Ok(Some(closed));
        }
        Ok(None)
    }

    /// Read one pull request's merged state, head SHA, merge commit SHA, and base branch.
    pub(super) async fn pull_state(
        &mut self,
        number: &str,
    ) -> AppResult<Result<PullState, Response>> {
        let response = self
            .send_resolved(|api| pull_state_call(api, number))
            .await?;
        if !response.status.is_success() {
            return Ok(Err(response));
        }
        Ok(Ok(parse_pull_state(self.active_api(), &response.json)))
    }
}

/// Send one call with the target's token; the status, JSON body, and bounded text.
/// Hamster connects only to a checked public address and follows no redirect.
pub(super) async fn send(
    kind: Kind,
    token: &str,
    call: Call,
    development: bool,
) -> AppResult<Response> {
    let failure = || {
        AppError::Unavailable(
            concat!(
                studio_core::product_name!(),
                " could not reach the remote Git host API. Check the repository address and network access."
            )
            .into(),
        )
    };
    let url = url::Url::parse(&call.url).map_err(|_| unsupported())?;
    let mut client = reqwest::Client::builder()
        .user_agent(concat!("hamster-source/", env!("CARGO_PKG_VERSION")))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20));
    if let Some(address) = vetted(&url, development).await? {
        client = client.resolve(url.host_str().unwrap_or_default(), address);
    }
    let scheme = if kind == Kind::Gitea {
        "token"
    } else {
        "Bearer"
    };
    let mut authorization = reqwest::header::HeaderValue::from_str(&format!("{scheme} {token}"))
        .map_err(|_| failure())?;
    authorization.set_sensitive(true);
    let mut request = client
        .build()
        .map_err(|_| failure())?
        .request(call.method, url)
        .header(reqwest::header::AUTHORIZATION, authorization)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(body) = &call.body {
        request = request.json(body);
    }
    let mut response = request
        .send()
        .await
        .map_err(|error| export_errors::classify_transport_error(&error))?;
    let status = response.status();
    // The host is not trusted: read at most 1 MiB of its answer.
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| export_errors::classify_transport_error(&error))?
    {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > 1 << 20 {
            return Err(failure());
        }
    }
    let text_len = bytes.len().min(ERROR_TEXT_LIMIT);
    let text = String::from_utf8_lossy(&bytes[..text_len]).into_owned();
    Ok(Response {
        status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        text,
    })
}
