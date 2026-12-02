//! The pull request calls of each Git host: find, open and close. Each host needs only
//! its REST API and the export target's access token; no app is installed on it.
use super::{
    export::{Kind, vetted},
    export_errors,
};
use crate::error::{AppError, AppResult};
use reqwest::Method;
use serde_json::{Value, json};
use std::time::Duration;

#[cfg(test)]
#[path = "export_hosts_tests.rs"]
mod tests;

/// Maximum bytes of an error response body kept for diagnostic classification.
const ERROR_TEXT_LIMIT: usize = 4096;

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
    pub(super) status: reqwest::StatusCode,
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

/// The API address of the repository that `remote` names.
/// ponytail: GitLab under a path prefix and Bitbucket Server are not supported.
fn repository(kind: Kind, remote: &url::Url) -> AppResult<String> {
    let path = remote.path().trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.split('/').count() < 2 || path.split('/').any(str::is_empty) {
        return Err(unsupported());
    }
    let host = remote.host_str().ok_or_else(unsupported)?;
    let origin = &remote[..url::Position::BeforePath];
    Ok(match kind {
        Kind::Github if host.eq_ignore_ascii_case("github.com") => {
            format!("https://api.github.com/repos/{path}")
        }
        Kind::Github => format!("{origin}/api/v3/repos/{path}"),
        Kind::Gitlab => format!("{origin}/api/v4/projects/{}", encoded(path)),
        Kind::Bitbucket if host.eq_ignore_ascii_case("bitbucket.org") => {
            format!("https://api.bitbucket.org/2.0/repositories/{path}")
        }
        Kind::Bitbucket => return Err(unsupported()),
        Kind::Gitea => format!("{origin}/api/v1/repos/{path}"),
    })
}

fn get(url: String) -> Call {
    Call {
        method: Method::GET,
        url,
        body: None,
    }
}

/// List the open pull requests that may be from `branch`.
pub(super) fn find(kind: Kind, remote: &url::Url, branch: &str) -> AppResult<Call> {
    let base = repository(kind, remote)?;
    let name = branch.replace('"', "");
    let branch = encoded(branch);
    Ok(get(match kind {
        Kind::Github => {
            let owner = remote
                .path()
                .trim_matches('/')
                .split('/')
                .next()
                .unwrap_or_default();
            format!("{base}/pulls?state=open&head={owner}:{branch}")
        }
        Kind::Gitlab => format!("{base}/merge_requests?state=opened&source_branch={branch}"),
        Kind::Bitbucket => format!(
            "{base}/pullrequests?state=OPEN&q={}",
            encoded(&format!("source.branch.name=\"{name}\""))
        ),
        // ponytail: Gitea has no branch filter; the newest 50 open pull requests are read.
        Kind::Gitea => format!("{base}/pulls?state=open&limit=50"),
    }))
}

/// The open pull request from `branch` in a `find` response.
pub(super) fn found(kind: Kind, remote: &url::Url, branch: &str, response: &Value) -> Option<Pull> {
    let list = match kind {
        Kind::Bitbucket => &response["values"],
        _ => response,
    };
    list.as_array()?
        .iter()
        .find(|item| {
            let source = match kind {
                Kind::Github | Kind::Gitea => &item["head"]["ref"],
                Kind::Gitlab => &item["source_branch"],
                Kind::Bitbucket => &item["source"]["branch"]["name"],
            };
            // A pull request from a fork can use the same branch name; it is not Studio's.
            let same_repository = match kind {
                Kind::Github | Kind::Gitea => {
                    item["head"]["repo"]["id"] == item["base"]["repo"]["id"]
                }
                Kind::Gitlab => item["source_project_id"] == item["target_project_id"],
                Kind::Bitbucket => {
                    item["source"]["repository"]["full_name"]
                        == item["destination"]["repository"]["full_name"]
                }
            };
            source == branch && same_repository
        })
        .and_then(|item| pull(kind, remote, item))
}

/// The number and page address in a host's pull request. The address is shown to
/// people as a link, so it is kept only when it is a web address on the repository's
/// own host and port with no credential in it. The number is kept without it, so a host
/// with another web address still gets one pull request, not a new one each try.
pub(super) fn pull(kind: Kind, remote: &url::Url, item: &Value) -> Option<Pull> {
    let (number, address) = match kind {
        Kind::Github | Kind::Gitea => (&item["number"], &item["html_url"]),
        Kind::Gitlab => (&item["iid"], &item["web_url"]),
        Kind::Bitbucket => (&item["id"], &item["links"]["html"]["href"]),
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
pub(super) fn open(
    kind: Kind,
    remote: &url::Url,
    branch: &str,
    base: &str,
    title: &str,
    text: &str,
) -> AppResult<Call> {
    let api = repository(kind, remote)?;
    let (url, body) = match kind {
        Kind::Github | Kind::Gitea => (
            format!("{api}/pulls"),
            json!({"title":title,"head":branch,"base":base,"body":text}),
        ),
        Kind::Gitlab => (
            format!("{api}/merge_requests"),
            json!({"title":title,"source_branch":branch,"target_branch":base,"description":text}),
        ),
        Kind::Bitbucket => (
            format!("{api}/pullrequests"),
            json!({"title":title,"description":text,
                "source":{"branch":{"name":branch}},"destination":{"branch":{"name":base}}}),
        ),
    };
    Ok(Call {
        method: Method::POST,
        url,
        body: Some(body),
    })
}

/// Update an existing mirrored pull request's title and description after a re-submission.
pub(super) fn update(
    kind: Kind,
    remote: &url::Url,
    number: &str,
    title: &str,
    text: &str,
) -> AppResult<Call> {
    let api = repository(kind, remote)?;
    let (method, url, body) = match kind {
        Kind::Github | Kind::Gitea => (
            Method::PATCH,
            format!("{api}/pulls/{number}"),
            json!({"title":title,"body":text}),
        ),
        Kind::Gitlab => (
            Method::PUT,
            format!("{api}/merge_requests/{number}"),
            json!({"title":title,"description":text}),
        ),
        Kind::Bitbucket => (
            Method::PUT,
            format!("{api}/pullrequests/{number}"),
            json!({"title":title,"description":text}),
        ),
    };
    Ok(Call {
        method,
        url,
        body: Some(body),
    })
}

/// Close a pull request without merging it.
pub(super) fn close(kind: Kind, remote: &url::Url, number: &str) -> AppResult<Call> {
    let api = repository(kind, remote)?;
    let (method, url, body) = match kind {
        Kind::Github | Kind::Gitea => (
            Method::PATCH,
            format!("{api}/pulls/{number}"),
            Some(json!({"state":"closed"})),
        ),
        Kind::Gitlab => (
            Method::PUT,
            format!("{api}/merge_requests/{number}"),
            Some(json!({"state_event":"close"})),
        ),
        Kind::Bitbucket => (
            Method::POST,
            format!("{api}/pullrequests/{number}/decline"),
            None,
        ),
    };
    Ok(Call { method, url, body })
}

/// What a host needs after the change merged in Supabuild. GitHub, GitLab and Bitbucket
/// show the pull request as merged when the base branch gets its commits. Gitea does
/// not, so Studio says where it merged and closes it.
pub(super) fn merged(
    kind: Kind,
    remote: &url::Url,
    number: &str,
    text: &str,
) -> AppResult<Vec<Call>> {
    if kind != Kind::Gitea {
        return Ok(Vec::new());
    }
    Ok(vec![
        Call {
            method: Method::POST,
            url: format!("{}/issues/{number}/comments", repository(kind, remote)?),
            body: Some(json!({"body":text})),
        },
        close(kind, remote, number)?,
    ])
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
