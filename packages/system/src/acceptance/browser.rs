//! Opt-in scoped session and CSRF acceptance without exporting credentials.
use super::probe_support::{credentials, token, write_receipt};
use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{
    Method,
    blocking::Client,
    cookie::{CookieStore, Jar},
    redirect::Policy,
};
use serde_json::{Value, json};
use std::{io::Read, path::Path, sync::Arc, time::Duration};

pub fn run(scope: &str, state: &Path) -> Result<Value> {
    let credentials = credentials(state, scope)?;
    let own = origin(scope)?;
    let other = origin(if scope == "standalone" {
        "local"
    } else {
        "standalone"
    })?;
    let jar = Arc::new(Jar::default());
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(15))
        .cookie_provider(jar.clone())
        .build()
        .map_err(|_| anyhow!("cannot initialize browser acceptance client"))?;
    let result = probe(
        scope,
        token(&credentials, "human")?,
        &own,
        &other,
        &client,
        &jar,
    )?;
    write_receipt(&state.join("browser-isolation-probe.json"), &result, true)?;
    Ok(result)
}

fn origin(scope: &str) -> Result<String> {
    match scope {
        "standalone" => Ok("http://standalone.localhost:17300".into()),
        "local" => Ok("http://local.localhost:17400".into()),
        _ => bail!("browser acceptance requires Standalone or Local"),
    }
}

struct Reply {
    status: u16,
    body: Value,
    cookies_host_only_http_only: bool,
}

fn request(
    client: &Client,
    url: &str,
    method: Method,
    payload: Option<&Value>,
    headers: &[(&str, &str)],
) -> Result<Reply> {
    let message = client
        .request(method, url)
        .header("Content-Type", "application/json");
    let message = headers.iter().fold(message, |message, (key, value)| {
        message.header(*key, *value)
    });
    let message = if let Some(payload) = payload {
        message.json(payload)
    } else {
        message
    };
    let response = message
        .send()
        .map_err(|_| anyhow!("browser acceptance request failed"))?;
    let status = response.status().as_u16();
    let cookies_host_only_http_only = response
        .cookies()
        .all(|cookie| cookie.domain().is_none() && cookie.http_only());
    if !(200..300).contains(&status) {
        return Ok(Reply {
            status,
            body: json!({}),
            cookies_host_only_http_only,
        });
    }
    let mut bytes = Vec::new();
    response
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("cannot read browser acceptance response"))?;
    ensure!(
        bytes.len() <= 65536,
        "browser acceptance response exceeds limit"
    );
    let body = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|_| anyhow!("invalid browser acceptance response"))?
    };
    Ok(Reply {
        status,
        body,
        cookies_host_only_http_only,
    })
}

fn cookie_header(jar: &Jar, url: &str) -> Result<Option<String>> {
    let url = url
        .parse()
        .map_err(|_| anyhow!("invalid browser acceptance origin"))?;
    jar.cookies(&url)
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .map_err(|_| anyhow!("invalid session cookie"))
        })
        .transpose()
}

fn probe(
    scope: &str,
    token: &str,
    own: &str,
    other: &str,
    client: &Client,
    jar: &Jar,
) -> Result<Value> {
    let session_url = format!("{own}/auth/session");
    let logout_url = format!("{own}/auth/logout");
    let anonymous = request(client, &session_url, Method::GET, None, &[])?;
    let login = request(
        client,
        &format!("{own}/auth/login"),
        Method::POST,
        Some(&json!({"token":token})),
        &[("Origin", own)],
    )?;
    let csrf = login.body["csrf_token"].as_str().unwrap_or("");
    let revoked_cookie = cookie_header(jar, &session_url)?.unwrap_or_default();
    let host_only = !revoked_cookie.is_empty()
        && anonymous.cookies_host_only_http_only
        && login.cookies_host_only_http_only;
    let identity = request(client, &session_url, Method::GET, None, &[])?;
    let other_url = format!("{other}/auth/session");
    let withheld_from_other = cookie_header(jar, &other_url)?.is_none();
    let withheld_from_previews = [17330, 17430, 17431, 17432]
        .iter()
        .map(|port| cookie_header(jar, &format!("http://127.0.0.1:{port}/")))
        .collect::<Result<Vec<_>>>()?
        .iter()
        .all(Option::is_none);
    let other_session = request(client, &other_url, Method::GET, None, &[])?;
    let missing_csrf = request(client, &logout_url, Method::POST, None, &[("Origin", own)])?;
    let cross_origin = request(
        client,
        &logout_url,
        Method::POST,
        None,
        &[("Origin", other), ("X-Adam-CSRF", csrf)],
    )?;
    let logout = request(
        client,
        &logout_url,
        Method::POST,
        None,
        &[("Origin", own), ("X-Adam-CSRF", csrf)],
    )?;
    let revoked = request(
        client,
        &session_url,
        Method::GET,
        None,
        &[("Cookie", &revoked_cookie)],
    )?;
    let checks = json!({
        "anonymous_denied":anonymous.status == 401,
        "login_succeeded":login.status == 200 && !csrf.is_empty(),
        "host_only_cookie":host_only,
        "session_succeeded":identity.status == 200 && identity.body["subject"] == format!("{scope}-operator"),
        "cookie_withheld_from_other_installation":withheld_from_other,
        "cookie_withheld_from_previews":withheld_from_previews,
        "other_installation_denied":other_session.status == 401,
        "missing_csrf_denied":([401,403].contains(&missing_csrf.status)),
        "cross_origin_denied":([401,403].contains(&cross_origin.status)),
        "logout_succeeded":logout.status == 200,
        "revoked_session_denied":!revoked_cookie.is_empty() && revoked.status == 401,
    });
    let verified = checks
        .as_object()
        .expect("checks object")
        .values()
        .all(|value| value == &Value::Bool(true));
    Ok(json!({"schema_version":1,"scope":scope,"origin":own,"checks":checks,"verified":verified}))
}

#[cfg(test)]
#[path = "browser_tests.rs"]
mod tests;
