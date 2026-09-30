use super::*;
use url::{Host, Url};
pub(super) fn origin(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| anyhow!("invalid canary origin"))?;
    let authority = value
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    let explicit_port = authority
        .rsplit_once(':')
        .is_some_and(|(_, port)| !port.is_empty() && port.parse::<u16>().is_ok());
    let local = match url.host() {
        Some(Host::Domain("localhost")) => true,
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    ensure!(
        local
            && url.scheme() == "http"
            && explicit_port
            && !authority.contains('@')
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "API origin must be an explicit loopback HTTP port"
    );
    Ok(url)
}
pub(super) fn parse(raw: &[u8], kind: &str) -> Result<Value> {
    let decode = |raw: &[u8]| {
        serde_json::from_slice::<Value>(raw).map_err(|_| anyhow!("invalid MCP response"))
    };
    let value = match kind.split(';').next().unwrap_or("") {
        "application/json" => decode(raw)?,
        "text/event-stream" => {
            let text = std::str::from_utf8(raw)
                .map_err(|_| anyhow!("invalid MCP response"))?
                .replace("\r\n", "\n");
            let mut replies = Vec::new();
            for event in text.split("\n\n") {
                let data = event
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<Vec<_>>()
                    .join("\n");
                if !data.is_empty() {
                    let v = decode(data.as_bytes())?;
                    if v.get("result").is_some() || v.get("error").is_some() {
                        replies.push(v);
                    }
                }
            }
            ensure!(replies.len() == 1, "invalid MCP response");
            replies.remove(0)
        }
        _ => return Err(anyhow!("invalid MCP response content type")),
    };
    ensure!(
        value.is_object() && value["jsonrpc"] == "2.0",
        "invalid MCP response"
    );
    Ok(value)
}
pub(super) struct Session {
    client: Client,
    origin: Url,
    cookie: Option<String>,
    id: u64,
}
impl Session {
    pub fn new(value: &str) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(15))
                .build()?,
            origin: origin(value)?,
            cookie: None,
            id: 0,
        })
    }
    pub fn request(
        &mut self,
        method: Method,
        path: &str,
        body: Option<Value>,
        key: Option<&str>,
    ) -> Result<(u16, Vec<u8>, String)> {
        let destination = self
            .origin
            .join(path)
            .map_err(|_| anyhow!("invalid private API path"))?;
        ensure!(
            path.starts_with('/')
                && !path.starts_with("//")
                && destination.origin() == self.origin.origin(),
            "private API path escaped origin"
        );
        let mut req = self
            .client
            .request(method, destination)
            .header("Accept", "application/json, text/event-stream");
        if let Some(body) = body {
            req = req.json(&body);
        }
        if let Some(key) = key {
            req = req
                .bearer_auth(key)
                .header("MCP-Protocol-Version", "2025-03-26");
        }
        if let Some(cookie) = &self.cookie {
            req = req.header("Cookie", format!("connect.sid={cookie}"));
        }
        let response = req
            .send()
            .map_err(|_| anyhow!("private API request failed"))?;
        for cookie in response.cookies().filter(|c| c.name() == "connect.sid") {
            ensure!(
                !cookie.secure()
                    && cookie
                        .domain()
                        .map(|d| d.trim_start_matches('.'))
                        .unwrap_or(self.origin.host_str().unwrap())
                        == self.origin.host_str().unwrap(),
                "session cookie does not match private API origin"
            );
            self.cookie = Some(cookie.value().into());
        }
        let status = response.status().as_u16();
        let kind = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let mut raw = Vec::new();
        response
            .take(1024 * 1024 + 1)
            .read_to_end(&mut raw)
            .map_err(|_| anyhow!("private API response failed"))?;
        ensure!(raw.len() <= 1024 * 1024, "response exceeded canary limit");
        Ok((status, raw, kind))
    }
    pub fn json(&mut self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let (status, raw, _) = self.request(method, path, body, None)?;
        ensure!(status == 200, "unexpected private API status");
        let v: Value =
            serde_json::from_slice(&raw).map_err(|_| anyhow!("invalid private API response"))?;
        ensure!(v.is_object(), "invalid private API response");
        Ok(v)
    }
    pub fn mcp(
        &mut self,
        key: Option<&str>,
        method: &str,
        params: Value,
        expected: u16,
    ) -> Result<Value> {
        self.id += 1;
        let (status, raw, kind) = self.request(
            Method::POST,
            "/mcp",
            Some(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})),
            key,
        )?;
        ensure!(status == expected, "unexpected MCP status");
        if expected != 200 {
            return Ok(Value::Null);
        }
        let reply = parse(&raw, &kind)?;
        ensure!(
            reply["id"] == self.id && reply.get("error").is_none() && reply.get("result").is_some(),
            "MCP request failed"
        );
        Ok(reply["result"].clone())
    }
    pub fn tool(&mut self, key: &str, name: &str, args: Value) -> Result<Value> {
        ensure!(TOOLS.contains(&name), "tool outside canary allowlist");
        self.mcp(
            Some(key),
            "tools/call",
            json!({"name":name,"arguments":args}),
            200,
        )
    }
}
