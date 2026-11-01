use super::*;
use reqwest::cookie::{CookieStore, Jar};

#[test]
fn cookie_jar_separates_installations_and_preview_hosts() {
    let jar = Jar::default();
    let own = "http://standalone.localhost:17300/auth/login"
        .parse()
        .unwrap();
    jar.add_cookie_str("session=private; Path=/; HttpOnly", &own);
    assert!(jar.cookies(&own).is_some());
    for url in [
        "http://local.localhost:17400/auth/session",
        "http://127.0.0.1:17330/",
        "http://127.0.0.1:17430/",
        "http://127.0.0.1:17431/",
        "http://127.0.0.1:17432/",
    ] {
        assert!(jar.cookies(&url.parse().unwrap()).is_none());
    }
}

#[test]
fn scopes_use_distinct_browser_hostnames() {
    assert_eq!(
        origin("standalone").unwrap(),
        "http://standalone.localhost:17300"
    );
    assert_eq!(origin("local").unwrap(), "http://local.localhost:17400");
    assert!(origin("cloud").is_err());
}

fn fixture(
    responses: Vec<(u16, String, String)>,
) -> (
    String,
    String,
    Client,
    Arc<Jar>,
    std::thread::JoinHandle<Vec<String>>,
) {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpListener},
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let own = format!("http://standalone.localhost:{}", addr.port());
    let other = format!("http://local.localhost:{}", addr.port());
    let jar = Arc::new(Jar::default());
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(3))
        .resolve("standalone.localhost", SocketAddr::new(addr.ip(), 0))
        .resolve("local.localhost", SocketAddr::new(addr.ip(), 0))
        .cookie_provider(jar.clone())
        .build()
        .unwrap();
    let handle = std::thread::spawn(move || {
        responses.into_iter().map(|(status,headers,body)| {
        let (mut stream,_) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request = String::new(); let mut length = 0;
        loop {
            let mut line = String::new(); reader.read_line(&mut line).unwrap();
            if line == "\r\n" {break;}
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") { length = value.trim().parse::<usize>().unwrap(); }
            request.push_str(&line);
        }
        let mut body_bytes = vec![0;length]; reader.read_exact(&mut body_bytes).unwrap();
        request.push_str(&String::from_utf8(body_bytes).unwrap());
        write!(stream,"HTTP/1.1 {status} Reply\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        request
    }).collect()
    });
    (own, other, client, jar, handle)
}

fn good_responses() -> Vec<(u16, String, String)> {
    vec![
        (401, "".into(), "{}".into()),
        (
            200,
            "Set-Cookie: session=private-cookie; Path=/; HttpOnly\r\n".into(),
            r#"{"csrf_token":"private-csrf"}"#.into(),
        ),
        (
            200,
            "".into(),
            r#"{"subject":"standalone-operator"}"#.into(),
        ),
        (401, "".into(), "{}".into()),
        (403, "".into(), "{}".into()),
        (403, "".into(), "{}".into()),
        (
            200,
            "Set-Cookie: session=; Max-Age=0; Path=/; HttpOnly\r\n".into(),
            "{}".into(),
        ),
        (401, "".into(), "{}".into()),
    ]
}

#[test]
fn full_browser_protocol_checks_isolation_csrf_logout_and_revocation() {
    let (own, other, client, jar, handle) = fixture(good_responses());
    let result = probe("standalone", "private-login", &own, &other, &client, &jar).unwrap();
    assert_eq!(result["verified"], true);
    assert_eq!(result["checks"].as_object().unwrap().len(), 11);
    let requests = handle.join().unwrap();
    assert!(requests[1].contains("private-login"));
    assert!(!requests[3].to_lowercase().contains("cookie:"));
    assert!(!requests[4].to_lowercase().contains("x-adam-csrf:"));
    assert!(requests[5].contains(&format!("origin: {other}")));
    assert!(requests[6].contains("x-adam-csrf: private-csrf"));
    assert!(requests[7].contains("cookie: session=private-cookie"));
    assert!(!result.to_string().contains("private-"));
}

#[test]
fn every_security_denial_is_required_to_pass() {
    for index in [0, 3, 4, 5, 7] {
        let mut replies = good_responses();
        replies[index].0 = 200;
        let (own, other, client, jar, handle) = fixture(replies);
        assert_eq!(
            probe("standalone", "private-login", &own, &other, &client, &jar).unwrap()["verified"],
            false
        );
        handle.join().unwrap();
    }
}

#[test]
fn insecure_cookie_or_wrong_subject_cannot_pass() {
    for (index, body, headers) in [
        (
            1,
            r#"{"csrf_token":"private-csrf"}"#,
            "Set-Cookie: session=private-cookie; Path=/\r\n",
        ),
        (
            1,
            r#"{"csrf_token":"private-csrf"}"#,
            "Set-Cookie: session=private-cookie; Path=/; HttpOnly; Domain=standalone.localhost\r\n",
        ),
        (
            1,
            r#"{}"#,
            "Set-Cookie: session=private-cookie; Path=/; HttpOnly\r\n",
        ),
        (2, r#"{"subject":"local-operator"}"#, ""),
    ] {
        let mut replies = good_responses();
        replies[index].1 = headers.into();
        replies[index].2 = body.into();
        let (own, other, client, jar, handle) = fixture(replies);
        assert_eq!(
            probe("standalone", "private-login", &own, &other, &client, &jar).unwrap()["verified"],
            false
        );
        handle.join().unwrap();
    }
}

#[test]
fn redirects_are_not_followed_and_response_size_is_bounded() {
    let (own, _, client, _, handle) =
        fixture(vec![(302, "Location: /secret\r\n".into(), "".into())]);
    assert_eq!(
        request(&client, &own, Method::GET, None, &[])
            .unwrap()
            .status,
        302
    );
    assert_eq!(handle.join().unwrap().len(), 1);
    let (own, _, client, _, handle) = fixture(vec![(200, "".into(), "x".repeat(65537))]);
    assert!(
        request(&client, &own, Method::GET, None, &[])
            .err()
            .unwrap()
            .to_string()
            .contains("limit")
    );
    handle.join().unwrap();
}
