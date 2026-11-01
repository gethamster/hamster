//! Repository registration through WALGIT's operator API.
use anyhow::{Result, bail};
use reqwest::{Method, blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path, time::Duration};

const MAX_BODY: u64 = 1024 * 1024;

pub fn register(scope: &str, state: &Path) -> Result<Value> {
    let port = match scope {
        "standalone" => 17305,
        "local" => 17405,
        _ => bail!("scope must be standalone or local"),
    };
    let file = fs::File::open(state.join("credentials.json"))
        .map_err(|_| anyhow::anyhow!("cannot read installation credentials"))?;
    let mut bytes = Vec::new();
    file.take(MAX_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("cannot read installation credentials"))?;
    if bytes.len() as u64 > MAX_BODY {
        bail!("installation credentials exceed size limit");
    }
    let credentials: Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid installation credentials"))?;
    if credentials.get("scope").and_then(Value::as_str) != Some(scope) {
        bail!("state directory belongs to another scope");
    }
    let token = credentials
        .get("git_operator")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty() && !token.chars().any(char::is_control))
        .ok_or_else(|| anyhow::anyhow!("missing or invalid Git operator credential"))?;
    register_at(scope, token, &format!("http://127.0.0.1:{port}"))
}

pub(crate) fn register_at(scope: &str, token: &str, endpoint: &str) -> Result<Value> {
    let projects: &[&str] = match scope {
        "standalone" => &["system"],
        "local" => &["hello", "calculator", "notes"],
        _ => bail!("scope must be standalone or local"),
    };
    let client = Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| anyhow::anyhow!("cannot initialize Git API client"))?;
    let mut results = Vec::new();
    for project in projects {
        let remote = format!("{endpoint}/{scope}/{project}/api");
        request(&client, token, Method::PUT, &remote, None, true)?;
        let policy = git_policy(project);
        let policy_url = format!("{remote}/policy");
        request(
            &client,
            token,
            Method::PUT,
            &policy_url,
            Some(&policy),
            false,
        )?;
        let bytes = request(&client, token, Method::GET, &policy_url, None, false)?;
        let saved: Value = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid Git policy response"))?;
        if normalize_policy(saved) != normalize_policy(policy) {
            bail!("Git policy verification failed for {project}");
        }
        results.push(json!({"project_id": project, "registered": true, "policy_verified": true}));
    }
    Ok(json!({"scope":scope, "projects":results}))
}

fn request(
    client: &Client,
    token: &str,
    method: Method,
    url: &str,
    payload: Option<&Value>,
    allow_conflict: bool,
) -> Result<Vec<u8>> {
    let message = client
        .request(method, url)
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "application/json");
    let message = match payload {
        Some(value) => message.json(value),
        None => message,
    };
    let response = message
        .send()
        .map_err(|_| anyhow::anyhow!("Git API request failed"))?;
    if allow_conflict && response.status() == reqwest::StatusCode::CONFLICT {
        return Ok(Vec::new());
    }
    if !response.status().is_success() {
        bail!(
            "Git initialization failed: HTTP {}",
            response.status().as_u16()
        );
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("cannot read Git API response"))?;
    if bytes.len() as u64 > MAX_BODY {
        bail!("Git API response exceeds size limit");
    }
    Ok(bytes)
}

pub fn git_policy(project: &str) -> Value {
    json!({"version":1, "groups":[], "rules":[
        {"name":"project-writers", "match":{"refs":["refs/**"]},
         "effect":{"protect":{"restricts":["create","update","delete"],
             "bypass":["operator",format!("release:{project}"),format!("worker:{project}")]}}},
        {"name":"main-promotion", "match":{"refs":["refs/heads/main"]},
         "effect":{"protect":{"restricts":["create","update","delete"],
             "bypass":["operator",format!("release:{project}")]}}},
        {"name":"no-force-push", "match":{"refs":["refs/**"]},
         "effect":{"protect":{"restricts":["force-push"],"bypass":[]}}}
    ]})
}

fn normalize_policy(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(key, value)| {
                    !value.is_null()
                        && !(["principals", "paths"].contains(&key.as_str())
                            && value.as_array().is_some_and(Vec::is_empty))
                })
                .map(|(key, value)| (key, normalize_policy(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize_policy).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    fn serve(responses: Vec<(u16, Value)>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            responses.into_iter().map(|(status, body)| {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" { break; }
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                    headers.push_str(&line);
                }
                let mut payload = vec![0; length];
                reader.read_exact(&mut payload).unwrap();
                headers.push_str(&String::from_utf8(payload).unwrap());
                let body = body.to_string();
                write!(stream, "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\nLocation: /must-not-follow\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                headers
            }).collect()
        });
        (endpoint, handle)
    }

    #[test]
    fn existing_repository_still_applies_and_verifies_policy() {
        let mut policy = git_policy("system");
        policy["rules"][0]["match"]["principals"] = json!([]);
        policy["rules"][0]["match"]["paths"] = json!([]);
        policy["rules"][0]["unused_optional"] = Value::Null;
        let (endpoint, server) = serve(vec![(409, json!({})), (200, json!({})), (200, policy)]);
        let result = register_at("standalone", "operator-secret", &endpoint).unwrap();
        assert_eq!(result["projects"][0]["policy_verified"], true);
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("PUT /standalone/system/api HTTP/1.1"));
        assert!(requests[1].starts_with("PUT /standalone/system/api/policy HTTP/1.1"));
        assert!(requests[2].starts_with("GET /standalone/system/api/policy HTTP/1.1"));
        assert!(
            requests
                .iter()
                .all(|request| request.contains("authorization: Bearer operator-secret"))
        );
        assert!(!result.to_string().contains("operator-secret"));
    }

    #[test]
    fn wrong_policy_is_rejected() {
        let (endpoint, server) = serve(vec![
            (201, json!({})),
            (200, json!({})),
            (200, json!({"secret":"server-secret"})),
        ]);
        let error = register_at("standalone", "operator-secret", &endpoint)
            .unwrap_err()
            .to_string();
        assert!(error.contains("verification"));
        assert!(!error.contains("secret"));
        server.join().unwrap();
    }

    #[test]
    fn redirect_or_policy_conflict_is_not_success() {
        for responses in [
            vec![(302, json!({"secret":"server-secret"}))],
            vec![(409, json!({})), (409, json!({"secret":"server-secret"}))],
        ] {
            let (endpoint, server) = serve(responses);
            let error = register_at("standalone", "operator-secret", &endpoint)
                .unwrap_err()
                .to_string();
            assert!(error.contains("HTTP"));
            assert!(!error.contains("secret"));
            server.join().unwrap();
        }
    }

    #[test]
    fn oversized_success_body_is_rejected() {
        let (endpoint, server) = serve(vec![(200, json!("x".repeat(MAX_BODY as usize + 1)))]);
        let error = register_at("standalone", "operator-secret", &endpoint)
            .unwrap_err()
            .to_string();
        assert!(error.contains("size limit"));
        server.join().unwrap();
    }

    #[test]
    fn local_registers_only_the_three_application_repositories() {
        let responses = ["hello", "calculator", "notes"]
            .into_iter()
            .flat_map(|project| {
                [
                    (201, json!({})),
                    (200, json!({})),
                    (200, git_policy(project)),
                ]
            })
            .collect();
        let (endpoint, server) = serve(responses);
        let result = register_at("local", "operator-secret", &endpoint).unwrap();
        assert_eq!(result["projects"].as_array().unwrap().len(), 3);
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 9);
        assert!(requests[0].starts_with("PUT /local/hello/api "));
        assert!(requests[3].starts_with("PUT /local/calculator/api "));
        assert!(requests[6].starts_with("PUT /local/notes/api "));
    }

    #[test]
    fn policy_does_not_grant_workers_main_promotion_or_force_push() {
        let policy = git_policy("hello");
        assert_eq!(
            policy["rules"][1]["effect"]["protect"]["bypass"],
            json!(["operator", "release:hello"])
        );
        assert_eq!(policy["rules"][2]["effect"]["protect"]["bypass"], json!([]));
        assert_ne!(
            normalize_policy(json!({"unknown":[]})),
            normalize_policy(json!({}))
        );
    }
}
