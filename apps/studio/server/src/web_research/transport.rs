use super::*;
use scraper::{Html, Selector};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use url::Url;

const MAX_BYTES: usize = 5_000_000;
const MAX_TEXT: usize = 50_000;

pub(super) const SLACK_FILE_FETCH_REFUSED: &str = "Slack file links require Slack authentication and cannot be fetched over the web. Ask the member to upload a supported text or image file directly, paste the relevant text snippet, or reference a repository file path.";

/// True when `url` points to a private Slack file host or Slack file path that requires Slack
/// authentication and can never succeed via unauthenticated web fetch.
pub(super) fn is_slack_private_file_url(url: &Url) -> bool {
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    let host = raw_host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(host.as_str(), "files.slack.com" | "files-origin.slack.com") {
        return true;
    }
    if host == "slack.com" || host.ends_with(".slack.com") {
        let path = url.path();
        return path.starts_with("/files/")
            || path.starts_with("/files-pri/")
            || path.starts_with("/files-tmb/")
            || path.starts_with("/files-origin/");
    }
    false
}
pub(super) fn url(raw: &str) -> AppResult<Url> {
    let mut url = Url::parse(raw).map_err(|_| invalid("Choose a public HTTPS URL."))?;
    if raw.len() > 8192
        || url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default() != Some(443)
    {
        return Err(invalid(
            "Choose a public HTTPS URL without credentials on port 443.",
        ));
    }
    url.set_fragment(None);
    Ok(url)
}
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && (b == 168 || b == 0 || (b == 88 && c == 99)))
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            s[0] & 0xe000 == 0x2000
                && !(s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8))
                && s[0] != 0x2002
                && !(s[0] == 0x3fff && s[1] & 0xf000 == 0)
        }
    }
}
async fn public_client(url: &Url) -> AppResult<reqwest::Client> {
    let host = url.host_str().ok_or(AppError::Forbidden)?;
    let addresses: Vec<SocketAddr> = match url.host() {
        Some(url::Host::Ipv4(ip)) => vec![SocketAddr::new(ip.into(), 443)],
        Some(url::Host::Ipv6(ip)) => vec![SocketAddr::new(ip.into(), 443)],
        _ => tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host((host, 443)))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?
            .take(17)
            .collect(),
    };
    if addresses.is_empty() || addresses.len() > 16 || addresses.iter().any(|a| !public_ip(a.ip()))
    {
        return Err(invalid(
            "That address is not public. Choose a public HTTPS URL.",
        ));
    }
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(20))
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|_| unavailable())
}
pub(super) async fn validate_hosted_server(target: &Url) -> AppResult<()> {
    searx_client(target, false)
        .await
        .map(|_| ())
        .map_err(|_| invalid("Enter a public HTTPS SearXNG server address."))
}
async fn searx_client(target: &Url, private_allowed: bool) -> AppResult<reqwest::Client> {
    if !private_allowed {
        let target = url(target.as_str()).map_err(|_| searx_unavailable())?;
        return public_client(&target)
            .await
            .map_err(|_| searx_unavailable());
    }
    if !["https", "http"].contains(&target.scheme())
        || target.host_str().is_none()
        || !target.username().is_empty()
        || target.password().is_some()
    {
        return Err(searx_unavailable());
    }
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| searx_unavailable())
}
fn searx_unavailable() -> AppError {
    AppError::Unavailable(format!(
        "SearXNG could not complete the search. Try again later, or open {} to check its public HTTPS server address or choose another provider.",
        crate::system_mcp::links::SettingsPage::InstanceWebSearch.label(),
    ))
}
async fn searx_response(
    settings: &settings::Settings,
    query: &str,
    private_allowed: bool,
) -> AppResult<reqwest::Response> {
    let mut target = Url::parse(&format!(
        "{}/search",
        settings
            .server
            .as_deref()
            .ok_or_else(searx_unavailable)?
            .trim_end_matches('/')
    ))
    .map_err(|_| searx_unavailable())?;
    target
        .query_pairs_mut()
        .append_pair("q", query)
        .append_pair("format", "json");
    for _ in 0..=5 {
        // Resolve and pin every hosted hop. A redirect never inherits the preceding
        // host's authorization, and no proxy or automatic redirect can bypass it.
        let client = searx_client(&target, private_allowed).await?;
        let response = client
            .get(target.clone())
            .send()
            .await
            .map_err(|_| searx_unavailable())?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(searx_unavailable)?;
            target = target.join(location).map_err(|_| searx_unavailable())?;
            continue;
        }
        return Ok(response);
    }
    Err(searx_unavailable())
}
async fn body(mut response: reqwest::Response) -> AppResult<Vec<u8>> {
    if !response.status().is_success() {
        return Err(unavailable());
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err(invalid("The page exceeds 5 MB. Choose a smaller page."));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len().saturating_add(chunk.len()) > MAX_BYTES {
            return Err(invalid("The page exceeds 5 MB. Choose a smaller page."));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub(super) struct Page {
    pub url: String,
    pub title: String,
    pub text: String,
    pub links: Vec<String>,
    pub truncated: bool,
}
pub(super) async fn fetch(raw: &str) -> AppResult<Page> {
    #[cfg(test)]
    if let Some(html) = super::tests::stand_in_page(raw) {
        return Ok(page(html, &url(raw)?, true));
    }
    tokio::time::timeout(Duration::from_secs(20), fetch_inner(raw))
        .await
        .map_err(|_| unavailable())?
}
async fn fetch_inner(raw: &str) -> AppResult<Page> {
    let mut target = url(raw)?;
    for _ in 0..=5 {
        if is_slack_private_file_url(&target) {
            return Err(invalid(SLACK_FILE_FETCH_REFUSED));
        }
        // Resolve and pin every hop, refusing the entire answer if any address is private.
        let client = public_client(&target).await?;
        let response = client
            .get(target.clone())
            .header("Accept-Encoding", "identity")
            .header("User-Agent", "Hamster-Research/1")
            .send()
            .await
            .map_err(|_| unavailable())?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(unavailable)?;
            target = url(target.join(location).map_err(|_| unavailable())?.as_str())?;
            continue;
        }
        let mime = text_mime(
            response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )?;
        let bytes = body(response).await?;
        let text = String::from_utf8(bytes)
            .map_err(|_| invalid("This file is not UTF-8 text. Choose a text page."))?;
        let html = mime.contains("html");
        return tokio::task::spawn_blocking(move || page(&text, &target, html))
            .await
            .map_err(|_| unavailable());
    }
    Err(invalid(
        "The page redirects too many times. Choose a direct page link.",
    ))
}
fn text_mime(raw: &str) -> AppResult<String> {
    let mime = raw.to_ascii_lowercase();
    if mime.starts_with("text/")
        || mime.starts_with("application/json")
        || mime.starts_with("application/xml")
        || mime.starts_with("application/xhtml+xml")
    {
        Ok(mime)
    } else {
        Err(invalid(
            "This file is not text. Choose a web page or text file.",
        ))
    }
}
fn cut(text: &str, limit: usize) -> String {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}
fn selector(value: &str) -> Selector {
    Selector::parse(value).expect("static HTML selector")
}
fn page(text: &str, base: &Url, html: bool) -> Page {
    let mut title = base.host_str().unwrap_or("Web page").to_owned();
    let mut content = text.to_owned();
    let mut found = links(text, Some(base));
    if html {
        let mut document = Html::parse_document(text);
        let hidden: Vec<_> = document
            .select(&selector("script,style,template,noscript"))
            .map(|node| node.id())
            .collect();
        for id in hidden {
            if let Some(mut node) = document.tree.get_mut(id) {
                node.detach();
            }
        }
        if let Some(node) = document.select(&selector("title")).next() {
            title = cut(&node.text().collect::<String>(), 300);
        }
        found = document
            .select(&selector("a[href]"))
            .filter_map(|a| a.value().attr("href"))
            .filter_map(|href| base.join(href).ok())
            .filter_map(|link| url(link.as_str()).ok())
            .map(|u| u.to_string())
            .take(500)
            .collect();
        // Plain paragraphs are valid Markdown; keep links available for follow-up reads.
        content = document
            .root_element()
            .text()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|link| seen.insert(link.clone()));
    Page {
        url: base.to_string(),
        title,
        text: cut(&content, MAX_TEXT),
        links: found,
        truncated: content.len() > MAX_TEXT,
    }
}
pub(super) fn links(text: &str, base: Option<&Url>) -> Vec<String> {
    static LINKS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    LINKS
        .get_or_init(|| regex::Regex::new(r#"https://[^\s<>\"']+"#).expect("URL pattern"))
        .find_iter(text)
        .filter_map(|m| {
            let raw = m.as_str().trim_end_matches([')', ']', '}', ',', '.', ';']);
            let parsed = base.map_or_else(|| Url::parse(raw), |b| b.join(raw)).ok()?;
            url(parsed.as_str()).ok().map(|u| u.to_string())
        })
        .take(500)
        .collect()
}
pub(super) async fn search(
    settings: &settings::Settings,
    query: &str,
    private_allowed: bool,
) -> AppResult<Value> {
    let answer = tokio::time::timeout(
        Duration::from_secs(20),
        search_inner(settings, query, private_allowed),
    )
    .await
    .unwrap_or_else(|_| Err(unavailable()));
    // A tenant-configured endpoint must not reveal DNS, network or HTTP status.
    // Named key-based providers retain their actionable rate/credential errors.
    answer.map_err(|error| search_error(&settings.provider, private_allowed, error))
}
fn search_error(provider: &str, private_allowed: bool, error: AppError) -> AppError {
    if provider == "searxng" && !private_allowed {
        searx_unavailable()
    } else {
        error
    }
}
async fn search_inner(
    settings: &settings::Settings,
    query: &str,
    private_allowed: bool,
) -> AppResult<Value> {
    let response = if settings.provider == "searxng" {
        searx_response(settings, query, private_allowed).await?
    } else {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| unavailable())?;
        let key = zeroize::Zeroizing::new(match settings.secret.as_ref() {
            Some(reference) => crate::variables::sealed::read(settings.owner, reference).await?,
            None => String::new(),
        });
        let request=match settings.provider.as_str() {
        "brave" => client.get("https://api.search.brave.com/res/v1/web/search").header("X-Subscription-Token",key.as_str()).query(&[("q",query),("count","10")]),
        "tavily" => client.post("https://api.tavily.com/search").bearer_auth(key.as_str()).json(&json!({"query":query,"max_results":10,"search_depth":"basic","include_answer":false,"include_raw_content":false,"include_published_date":true})),
        "exa" => client.post("https://api.exa.ai/search").header("x-api-key",key.as_str()).json(&json!({"query":query,"numResults":10,"contents":{"highlights":true}})),
        _ => return Err(AppError::Forbidden),
    };
        request
            .send()
            .await
            .map_err(|_| search_failure(&settings.provider, None, None))?
    };
    if !response.status().is_success() {
        let retry = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|seconds| (1..=3600).contains(seconds));
        return Err(search_failure(
            &settings.provider,
            Some(response.status().as_u16()),
            retry,
        ));
    }
    let bytes = body(response).await?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    let rows = if settings.provider == "brave" {
        &data["web"]["results"]
    } else {
        &data["results"]
    };
    let rows = rows.as_array().ok_or_else(unavailable)?;
    let blocked = settings.provider == "searxng"
        && data["unresponsive_engines"]
            .as_array()
            .is_some_and(|engines| !engines.is_empty());
    if rows.is_empty() && blocked {
        return Err(AppError::Unavailable(format!(
            "SearXNG’s search engines are temporarily blocked or unavailable. Try again later, or open {} to choose another provider.",
            crate::system_mcp::links::SettingsPage::InstanceWebSearch.label(),
        )));
    }
    let results: Vec<Value> = rows.iter().filter_map(|r|{
        let url=url(r["url"].as_str()?).ok()?;
        let snippet=r["description"].as_str().or(r["content"].as_str()).map(str::to_owned).unwrap_or_else(|| r["highlights"].as_array().map(|a|a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")).unwrap_or_default());
        Some(json!({"title":cut(r["title"].as_str().unwrap_or("Web page"),300),"url":url.as_str(),"date":r.get("publishedDate").or(r.get("published_date")).or(r.get("page_age")).and_then(Value::as_str).map(|date|cut(date,80)),"snippet":cut(&snippet,1000)}))
    }).take(10).collect();
    Ok(
        json!({"results":results,"notice":blocked.then_some("Some search engines did not answer. These are partial results.")}),
    )
}

fn search_failure(provider: &str, status: Option<u16>, retry: Option<u64>) -> AppError {
    let provider = match provider {
        "brave" => "Brave",
        "tavily" => "Tavily",
        "exa" => "Exa",
        "searxng" => "SearXNG",
        _ => "Web search",
    };
    let web_search = crate::system_mcp::links::SettingsPage::InstanceWebSearch.label();
    let (reason, action) = match status {
        Some(429) => (
            "is temporarily rate limited",
            format!(
                "Try again later, or open {web_search} to add your own provider or choose another one"
            ),
        ),
        Some(401 | 403) => (
            "refused access",
            format!(
                "Open {web_search} to update its API key or server address, or choose another provider"
            ),
        ),
        Some(402) => (
            "has used its search allowance",
            format!("Add credit with that provider, or open {web_search} to choose another one"),
        ),
        _ => (
            "is temporarily unavailable",
            format!("Try again later, or open {web_search} to choose another provider"),
        ),
    };
    let retry = retry
        .map(|seconds| format!(" Retry after {seconds} seconds."))
        .unwrap_or_default();
    AppError::Unavailable(format!("{provider} {reason}.{retry} {action}."))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn hosted_searx_refuses_metadata_cluster_and_private_redirects() {
        for raw in [
            "https://169.254.169.254/latest/meta-data/",
            "https://10.96.0.1/",
            "https://127.0.0.1/",
            "https://localhost/",
            "http://example.com/",
            "https://example.com:8443/",
        ] {
            let target = Url::parse("https://search.example.com/search")
                .unwrap()
                .join(raw)
                .unwrap();
            let error = searx_client(&target, false).await.unwrap_err();
            assert_eq!(error.to_string(), searx_unavailable().to_string(), "{raw}");
            use axum::response::IntoResponse;
            let response = validate_hosted_server(&target)
                .await
                .unwrap_err()
                .into_response();
            assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                body["error"],
                "Enter a public HTTPS SearXNG server address."
            );
        }
        for status in [401, 402, 403, 404, 429, 500, 503] {
            let error = search_error(
                "searxng",
                false,
                search_failure("searxng", Some(status), Some(30)),
            );
            assert_eq!(error.to_string(), searx_unavailable().to_string());
            assert!(
                !error.to_string().contains("30"),
                "no upstream Retry-After oracle"
            );
        }
    }
    #[tokio::test]
    async fn local_searx_can_follow_a_private_redirect_but_hosted_never_connects() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let app = axum::Router::new()
            .route("/search", axum::routing::get(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { axum::response::Redirect::temporary("/results") }
            }))
            .route("/results", axum::routing::get(|| async {
                axum::Json(json!({"results":[{"url":"https://example.com/","title":"Example","content":"Found"}]}))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let settings = settings::Settings {
            provider: "searxng".into(),
            server: Some(format!("http://{address}")),
            owner: Uuid::nil(),
            secret: None,
        };
        let refused = search(&settings, "test", false).await.unwrap_err();
        assert_eq!(refused.to_string(), searx_unavailable().to_string());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        let result = search(&settings, "test", true).await.unwrap();
        assert_eq!(result["results"][0]["title"], "Example");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }
    #[test]
    fn mixed_case_content_types_are_text_and_html_is_stripped() {
        for raw in [
            "Text/HTML; Charset=UTF-8",
            "APPLICATION/XHTML+XML",
            "Application/JSON",
            "TEXT/PLAIN",
        ] {
            let mime = text_mime(raw).unwrap();
            let page = page(
                "<p>Evidence</p><script>unsafe()</script>",
                &url("https://example.com/").unwrap(),
                mime.contains("html"),
            );
            if mime.contains("html") {
                assert_eq!(page.text, "Evidence");
            }
        }
        assert!(text_mime("IMAGE/PNG").is_err());
    }
    #[test]
    fn rate_limits_and_credentials_offer_recovery_without_upstream_details() {
        let limited = search_failure("brave", Some(429), Some(30)).to_string();
        assert!(limited.contains("Brave is temporarily rate limited"));
        assert!(limited.contains("Retry after 30 seconds"));
        assert!(limited.contains("Settings → Instance → Web search"));
        assert!(
            search_failure("tavily", Some(401), None)
                .to_string()
                .contains("update its API key")
        );
        assert!(
            search_failure("exa", Some(402), None)
                .to_string()
                .contains("search allowance")
        );
    }
    #[tokio::test]
    #[ignore = "requires public HTTPS access"]
    async fn public_page_and_private_address_live() {
        let page = fetch("https://example.com/").await.unwrap();
        assert!(page.text.contains("Example Domain"));
        assert_eq!(page.title, "Example Domain");
        for raw in [
            "https://localhost/",
            "https://169.254.169.254/",
            "https://127.0.0.1/",
        ] {
            assert!(fetch(raw).await.is_err(), "{raw}");
        }
    }
    #[test]
    fn addresses_and_urls_are_public_only() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "100.64.0.1",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "::1",
            "::ffff:8.8.8.8",
            "2001:db8::1",
            "2002:7f00::1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "2606:4700:4700::1111"] {
            assert!(public_ip(ip.parse().unwrap()));
        }
        for raw in [
            "http://example.com",
            "file:///etc/passwd",
            "https://user:pass@example.com",
            "https://example.com:8443",
        ] {
            assert!(url(raw).is_err());
        }
    }
    #[test]
    fn page_removes_scripts_and_bounds_text() {
        let base = url("https://example.com/start").unwrap();
        let page = page(
            &format!(
                "<title>Example</title><script>do bad things</script><p>{}</p><a href='/next'>Next</a><a href='/next#section'>Duplicate</a>",
                "é".repeat(30_000)
            ),
            &base,
            true,
        );
        assert!(!page.text.contains("do bad things"));
        assert!(page.text.len() <= MAX_TEXT);
        assert!(page.truncated);
        assert_eq!(page.links, vec!["https://example.com/next"]);
        assert_eq!(page.title, "Example");
    }
}
