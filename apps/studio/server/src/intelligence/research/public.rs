use super::*;
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use url::Url;

pub(super) fn approved_url(base: &str, path: &str) -> AppResult<Url> {
    let base = Url::parse(base).map_err(|_| unavailable())?;
    if base.scheme() != "https"
        || base.host_str().is_none()
        || base.port_or_known_default() != Some(443)
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
        || !base.path().ends_with('/')
    {
        return Err(unavailable());
    }
    // Relative paths only; no encoded traversal, alternate authority, or secret query strings.
    if path.starts_with('/')
        || path.contains(['\\', '%', '?', '#', ':'])
        || path.split('/').any(|p| p == ".." || p == ".")
    {
        return Err(AppError::Invalid(
            "Use a relative path within the approved public source.".into(),
        ));
    }
    let url = base
        .join(path)
        .map_err(|_| AppError::Invalid("Invalid research path.".into()))?;
    if url.origin() != base.origin() || !url.path().starts_with(base.path()) {
        return Err(AppError::Forbidden);
    }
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
            let segments = ip.segments();
            segments[0] & 0xe000 == 0x2000
                && !(segments[0] == 0x2001 && (segments[1] < 0x0200 || segments[1] == 0x0db8))
                && segments[0] != 0x2002
                && !(segments[0] == 0x3fff && segments[1] & 0xf000 == 0)
        }
    }
}
pub(super) async fn fetch(base: &str, path: &str) -> AppResult<Value> {
    let url = approved_url(base, path)?;
    let host = url.host_str().ok_or_else(unavailable)?;
    let addresses: Vec<SocketAddr> =
        tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host((host, 443)))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?
            .take(17)
            .collect();
    if addresses.is_empty() || addresses.len() > 16 || addresses.iter().any(|a| !public_ip(a.ip()))
    {
        return Err(AppError::Forbidden);
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|_| unavailable())?;
    let mut response = client
        .get(url.clone())
        .header("Accept-Encoding", "identity")
        .header("User-Agent", "Foundry-Research/1")
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(AppError::Unavailable(
            "Approved public source did not return a successful response; redirects are disabled."
                .into(),
        ));
    }
    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= 1024)
        .map(str::to_owned);
    let last_modified = response
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= 256)
        .map(str::to_owned);
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !(mime.starts_with("text/")
        || [
            "application/json",
            "application/xml",
            "application/xhtml+xml",
            "application/javascript",
        ]
        .contains(&mime.as_str()))
    {
        return Err(AppError::Invalid(
            "Research sources must return UTF-8 text.".into(),
        ));
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_SOURCE_BYTES as u64)
    {
        return Err(AppError::Invalid(
            "Research source exceeds the read limit.".into(),
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len().saturating_add(chunk.len()) > MAX_SOURCE_BYTES {
            return Err(AppError::Invalid(
                "Research source exceeds the read limit.".into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    let version = version(&bytes);
    let content = String::from_utf8(bytes)
        .map_err(|_| AppError::Invalid("Research source is not UTF-8 text.".into()))?;
    Ok(
        json!({"url":url.as_str(),"contentType":mime,"content":content,"version":version,"etag":etag,"lastModified":last_modified}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocks_ssrf_ranges_and_origin_escape() {
        for ip in [
            "127.0.0.1",
            "10.2.3.4",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "::1",
            "::ffff:8.8.8.8",
            "fc00::1",
            "2002:7f00:1::",
            "2001:db8::1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
        for path in [
            "../private",
            "/escape",
            "//127.0.0.1",
            "https://elsewhere/",
            "%2e%2e/private",
            "file?token=x",
            "a\\b",
        ] {
            assert!(
                approved_url("https://example.com/docs/", path).is_err(),
                "{path}"
            );
        }
        assert_eq!(
            approved_url("https://example.com/docs/", "")
                .unwrap()
                .as_str(),
            "https://example.com/docs/"
        );
        assert_eq!(
            approved_url("https://example.com/docs/", "guide.md")
                .unwrap()
                .as_str(),
            "https://example.com/docs/guide.md"
        );
    }
}
