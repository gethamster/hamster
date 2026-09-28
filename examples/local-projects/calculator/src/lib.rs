use rusqlite::Connection;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

struct Response {
    status: u16,
    kind: &'static str,
    body: String,
}
impl Response {
    fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            kind: "text/plain; charset=utf-8",
            body: body.into(),
        }
    }
    fn html(body: String) -> Self {
        Self {
            status: 200,
            kind: "text/html; charset=utf-8",
            body,
        }
    }
}
fn database(path: &str) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.execute(
        "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)",
        [],
    )?;
    Ok(db)
}
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn page(title: &str, body: &str) -> String {
    format!("<!doctype html><html><head><meta charset=utf-8><title>{title}</title></head><body><h1>{title}</h1>{body}</body></html>")
}
fn handle(app: &str, method: &str, target: &str, body: &str, db: &Connection) -> Response {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method == "GET" && path == "/healthz" {
        return Response::text(200, "healthy\n");
    }
    if method == "GET" && path == "/identity" {
        return Response {
            status: 200,
            kind: "application/json",
            body: serde_json::json!({
                "project": app, "version": env!("CARGO_PKG_VERSION"),
                "built_commit": std::env::var("BUILT_COMMIT").unwrap_or_default(),
                "image_digest": std::env::var("IMAGE_DIGEST").unwrap_or_default()
            })
            .to_string(),
        };
    }
    match (app, method, path) {
        ("hello", "GET", "/") => Response::html(page("Hello", "<p>Hello from Local</p>")),
        ("calculator", "GET", "/") => Response::html(page("Calculator", "<form action=/calculate><input name=a type=number step=any required> + <input name=b type=number step=any required><button>Add</button></form>")),
        ("calculator", "GET", "/calculate") => {
            let value = |key: &str| query.split('&').filter_map(|pair| pair.split_once('=')).find(|(k, _)| *k == key).and_then(|(_, v)| v.parse::<f64>().ok()).filter(|v| v.is_finite());
            match (value("a"), value("b")) {
                (Some(a), Some(b)) if (a + b).is_finite() => Response::text(200, format!("{}\n", a + b)),
                _ => Response::text(400, "a and b must be finite numbers"),
            }
        }
        ("notes", "GET", "/" | "/notes") => match list_notes(db) {
            Ok(notes) => Response::html(page("Notes", &format!("<ul>{notes}</ul><form id=note><textarea id=body maxlength=4096 required></textarea><button>Save</button></form><script>document.getElementById('note').onsubmit=async(e)=>{{e.preventDefault();let r=await fetch('/notes',{{method:'POST',headers:{{'Content-Type':'text/plain'}},body:document.getElementById('body').value}});if(r.ok)location.reload();else alert(await r.text())}}</script>"))),
            Err(error) => { eprintln!("notes read failed: {error}"); Response::text(500, "Notes are temporarily unavailable") }
        },
        ("notes", "POST", "/notes") if !body.trim().is_empty() && body.len() <= 4096 => match db.execute("INSERT INTO notes(body) VALUES (?1)", [body]) {
            Ok(_) => Response::text(201, "Saved\n"),
            Err(error) => { eprintln!("notes write failed: {error}"); Response::text(500, "Note could not be saved") }
        },
        ("notes", "POST", "/notes") => Response::text(400, "Note must contain 1 to 4096 bytes"),
        _ => Response::text(404, "Not found"),
    }
}
fn list_notes(db: &Connection) -> rusqlite::Result<String> {
    let mut statement = db.prepare("SELECT body FROM notes ORDER BY id DESC LIMIT 100")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| row.map(|body| format!("<li>{}</li>", escape(&body))))
        .collect()
}
fn request(stream: &mut TcpStream) -> Result<(String, String, String), std::io::Error> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "Malformed request");
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.by_ref().take(8192).read_line(&mut first)?;
    let parts: Vec<_> = first.split_whitespace().collect();
    if parts.len() != 3 || parts[2] != "HTTP/1.1" {
        return Err(invalid());
    }
    let method = parts[0].to_string();
    let target = parts[1].to_string();
    let mut length = None;
    let mut total = first.len();
    loop {
        let mut line = String::new();
        reader.by_ref().take(8192).read_line(&mut line)?;
        total += line.len();
        if total > 16384 || line.is_empty() {
            return Err(invalid());
        }
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.split_once(':').ok_or_else(invalid)?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(invalid());
        }
        if key.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err(invalid());
            }
            length = Some(value.trim().parse::<usize>().map_err(|_| invalid())?);
        }
    }
    let size = length.unwrap_or(0);
    if size > 4096 {
        return Err(invalid());
    }
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    Ok((
        method,
        target,
        String::from_utf8(bytes).map_err(|_| invalid())?,
    ))
}
fn respond(stream: &mut TcpStream, response: Response) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    write!(stream, "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n{}", response.status, response.kind, response.body.len(), response.body)
}
pub fn serve(app: &str) -> Result<(), Box<dyn std::error::Error>> {
    let address = std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let path = if app == "notes" {
        std::env::var("SQLITE_PATH").unwrap_or_else(|_| "/data/notes.sqlite".into())
    } else {
        ":memory:".into()
    };
    let db = database(&path)?;
    let listener = TcpListener::bind(&address)?;
    eprintln!("{app} listening on {address}");
    for incoming in listener.incoming() {
        match incoming {
            Ok(mut stream) => {
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                stream.set_write_timeout(Some(Duration::from_secs(5)))?;
                let response = match request(&mut stream) {
                    Ok((method, target, body)) => handle(app, &method, &target, &body, &db),
                    Err(_) => Response::text(400, "Malformed request"),
                };
                if let Err(error) = respond(&mut stream, response) {
                    eprintln!("response failed: {error}");
                }
            }
            Err(error) => eprintln!("connection failed: {error}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn greeting_and_health() {
        let db = database(":memory:").unwrap();
        assert_eq!(handle("hello", "GET", "/healthz", "", &db).status, 200);
        assert!(handle("hello", "GET", "/", "", &db)
            .body
            .contains("Hello from Local"));
    }
    #[test]
    fn calculator_validates_and_adds() {
        let db = database(":memory:").unwrap();
        assert!(handle("calculator", "GET", "/calculate?a=2&b=3", "", &db)
            .body
            .contains("5"));
        assert_eq!(
            handle("calculator", "GET", "/calculate?a=no&b=3", "", &db).status,
            400
        );
        assert_eq!(
            handle("calculator", "GET", "/calculate?a=NaN&b=3", "", &db).status,
            400
        );
    }
    #[test]
    fn notes_survive_reopening_and_escape_markup() {
        let path = std::env::temp_dir().join(format!("local-notes-{}.sqlite", std::process::id()));
        {
            let db = database(path.to_str().unwrap()).unwrap();
            assert_eq!(
                handle("notes", "POST", "/notes", "<script>alert(1)</script>", &db).status,
                201
            );
        }
        let db = database(path.to_str().unwrap()).unwrap();
        let page = handle("notes", "GET", "/notes", "", &db);
        assert!(page.body.contains("&lt;script&gt;"));
        assert!(!page.body.contains("<script>alert(1)</script>"));
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn unknown_routes_and_oversized_notes_are_rejected() {
        let db = database(":memory:").unwrap();
        assert_eq!(handle("hello", "GET", "/missing", "", &db).status, 404);
        assert_eq!(
            handle("notes", "POST", "/notes", &"x".repeat(4097), &db).status,
            400
        );
    }
}
