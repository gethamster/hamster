use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
#[derive(Default)]
pub struct State {
    pub existing: bool,
    pub cross_tenant: bool,
    pub sse: bool,
    pub key: String,
    pub writes: Vec<String>,
    pub calls: Vec<Value>,
    pub cookie: Option<String>,
}
pub struct Fixture {
    pub origin: String,
    pub state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Fixture {
    pub fn new(existing: bool, cross_tenant: bool, sse: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        let state = Arc::new(Mutex::new(State {
            existing,
            cross_tenant,
            sse,
            key: "private-key-original".into(),
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_state = state.clone();
        let worker_stop = stop.clone();
        let thread = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                let Ok((stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let parts = first.split_whitespace().collect::<Vec<_>>();
                if parts.len() != 3 {
                    continue;
                }
                let (method, path) = (parts[0].to_owned(), parts[1].to_owned());
                let mut headers = std::collections::HashMap::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.to_ascii_lowercase(), v.trim().to_owned());
                    }
                }
                let size = headers
                    .get("content-length")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut bytes = vec![0; size];
                reader.read_exact(&mut bytes).unwrap();
                let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let mut state = worker_state.lock().unwrap();
                let (status, value, extra) = respond(&method, &path, &headers, body, &mut state);
                let (raw, kind) = if state.sse && path == "/mcp" && status == 200 {
                    (
                        format!("event: message\ndata: {value}\n\n").into_bytes(),
                        "text/event-stream",
                    )
                } else {
                    (serde_json::to_vec(&value).unwrap(), "application/json")
                };
                drop(state);
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Fixture\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                    raw.len()
                );
                let _ = stream.write_all(&raw);
            }
        });
        Self {
            origin,
            state,
            stop,
            thread: Some(thread),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}
fn respond(
    method: &str,
    path: &str,
    headers: &std::collections::HashMap<String, String>,
    body: Value,
    state: &mut State,
) -> (u16, Value, String) {
    let response = |status, value| (status, value, String::new());
    if method == "GET" && path == "/oversized" {
        return response(
            200,
            json!({"payload":"x".repeat(1024*1024),"secret":"never-print"}),
        );
    }
    if method == "GET" && path == "/installation" {
        return response(200, json!({"isTeamExisting":state.existing}));
    }
    if method == "GET"
        && path == "/me"
        && headers
            .get("cookie")
            .is_some_and(|v| v == "connect.sid=private-cookie")
    {
        return response(200, json!({"accessKey":state.key}));
    }
    if method == "PATCH" && path == "/me/accessKey" {
        state.writes.push("rotate".into());
        state.key = "private-key-rotated".into();
        return response(200, json!({"newAccessKey":state.key}));
    }
    if method == "POST" && (path == "/register/password" || path == "/login/password") {
        let register = path == "/register/password";
        state
            .writes
            .push(if register { "register" } else { "login" }.into());
        state.existing = true;
        let cookie = state.cookie.as_deref().unwrap_or(
            "connect.sid=private-cookie; Domain=localhost; HttpOnly; Path=/; SameSite=Lax",
        );
        return (
            if register { 200 } else { 303 },
            json!({"status":"success"}),
            format!("Set-Cookie: {cookie}\r\nLocation: http://must-not-follow.invalid/\r\n"),
        );
    }
    if method != "POST" || path != "/mcp" {
        return response(404, json!({}));
    }
    if headers.get("authorization") != Some(&format!("Bearer {}", state.key)) {
        return response(401, json!({"sensitive":"do-not-print"}));
    }
    state.calls.push(body.clone());
    let method = body["method"].as_str().unwrap();
    let params = &body["params"];
    let tool = |value: Value| json!({"content":[{"type":"text","text":value.to_string()}]});
    let result = if method == "initialize" {
        json!({"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"fixture","version":"1"}})
    } else if method == "tools/list" {
        json!({"tools":[{"name":"clickstack_list_sources"},{"name":"clickstack_search"},{"name":"write_tool"}]})
    } else if params["name"] == "clickstack_list_sources" {
        tool(json!({"sources":[{"id":"source-a","name":"Signals","kind":"log"}],"connections":[]}))
    } else if params["arguments"]["sourceId"] == "000000000000000000000000" {
        json!({"isError":true,"content":[{"type":"text","text":"no source"}]})
    } else {
        let mut rows = if params["arguments"]["where"] == "id = 'other-observation'" {
            vec![]
        } else {
            vec![json!({"id":"known-observation","tenant_id":"tenant-a"})]
        };
        if state.cross_tenant {
            rows.push(json!({"id":"other-observation","tenant_id":"tenant-b"}));
        }
        tool(json!({"result":{"data":rows}}))
    };
    response(
        200,
        json!({"jsonrpc":"2.0","id":body["id"],"result":result}),
    )
}
