use super::*;
#[test]
fn numeric_and_html_assertions_reject_bad_behavior() {
    assert!(number(200, "42\n", 42.0).is_ok());
    for (status, body) in [(400, "42"), (200, "NaN"), (200, "41")] {
        assert!(number(status, body, 42.0).is_err());
    }
    assert_eq!(
        items("<ul><li>one</li><li class=x>&lt;two&gt;</li></ul>").unwrap(),
        vec!["one", "&lt;two&gt;"]
    );
    assert_eq!(escape("<script>&\"'"), "&lt;script&gt;&amp;&quot;&#39;");
}
#[test]
fn notes_persistence_uses_private_hash_and_count_and_rejects_loss() {
    use super::super::super::core::write_private;
    use std::{cell::RefCell, collections::VecDeque};
    let directory = tempfile::tempdir().unwrap();
    write_private(
        &directory.path().join("credentials.json"),
        &json!({"scope":"local"}),
    )
    .unwrap();
    let mut driver = Acceptance::new_with_scenario(
        "local",
        "notes",
        directory.path(),
        "snapshot-test",
        SCENARIO,
    )
    .unwrap();
    let scripted = |body: &str| {
        Some(RefCell::new(VecDeque::from([(
            "GET".into(),
            "/notes".into(),
            json!({"status":200,"body":body}),
        )])))
    };
    driver.test_requests =
        scripted("<p>2 notes</p><ul><li>second private note</li><li>first private note</li></ul>");
    let baseline = driver.notes_snapshot("http://127.0.0.1:17422").unwrap();
    assert_eq!(baseline["total_count"], 2);
    assert!(
        !serde_json::to_string(&baseline)
            .unwrap()
            .contains("private note")
    );
    driver.receipt["browser_bindings"]["notes"]["notes_snapshot"] = baseline;
    driver.test_requests = scripted("<p>1 note</p><ul><li>first private note</li></ul>");
    assert!(
        driver
            .verify_notes_preserved("http://127.0.0.1:17422")
            .is_err()
    );
    driver.test_requests =
        scripted("<p>2 notes</p><ul><li>second private note</li><li>first private note</li></ul>");
    driver
        .verify_notes_preserved("http://127.0.0.1:17422")
        .unwrap();
}
#[test]
fn real_http_notes_fixture_covers_old_rows_case_rules_and_query_isolation() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    struct Docker {
        port: u16,
        restarted_port: u16,
        restarted: std::cell::Cell<bool>,
        calls: std::cell::RefCell<Vec<Vec<String>>>,
    }
    impl FixtureDocker for Docker {
        fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
            self.calls
                .borrow_mut()
                .push(args.iter().map(|arg| arg.to_string()).collect());
            Ok(match args[0] {
                "image" => serde_json::to_vec(&json!([args.last().unwrap()]))?,
                "create" => {
                    assert!(
                        args.contains(&"--read-only")
                            && args.contains(&"no-new-privileges")
                            && args.contains(&"never")
                            && args.contains(&"127.0.0.1::8080")
                    );
                    assert!(
                        args.iter().any(|arg| arg
                            .starts_with("type=volume,src=system-browser-v2-notes-")
                            && arg.ends_with(",dst=/data")),
                        "fixture must use its own persistent volume"
                    );
                    assert!(!args.contains(&"--tmpfs"));
                    b"fixture".to_vec()
                }
                "restart" => {
                    self.restarted.set(true);
                    vec![]
                }
                "start" | "rm" | "volume" => vec![],
                "inspect" => serde_json::to_vec(
                    &json!({"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":if self.restarted.get() {self.restarted_port} else {self.port}.to_string()}]}),
                )?,
                _ => panic!("unexpected Docker fixture command"),
            })
        }
    }
    for (revised, wrong_search, lost_after_restart, port_changes) in [
        (false, false, false, false),
        (true, false, false, false),
        (true, true, false, false),
        (true, false, true, false),
        (true, false, false, true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let restarted_listener = port_changes.then(|| TcpListener::bind("127.0.0.1:0").unwrap());
        let restarted_port = restarted_listener
            .as_ref()
            .map(|listener| listener.local_addr().unwrap().port())
            .unwrap_or(port);
        let worker = std::thread::spawn(move || {
            let requests = if wrong_search {
                107
            } else if lost_after_restart {
                111
            } else {
                113
            };
            let mut original_listener = Some(listener);
            for sequence in 0..requests {
                if port_changes && sequence == 109 {
                    original_listener.take();
                }
                let current = if port_changes && sequence >= 109 {
                    restarted_listener.as_ref().unwrap()
                } else {
                    original_listener.as_ref().unwrap()
                };
                current.set_nonblocking(true).unwrap();
                let started = Instant::now();
                let (mut stream, _) = loop {
                    match current.accept() {
                        Ok(connection) => break connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                started.elapsed() < Duration::from_secs(20),
                                "fixture request exceeded its bound"
                            );
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("fixture HTTP accept failed: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':')
                        && key.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let (status, reply) = if sequence == 0 || sequence == 109 {
                    assert!(first.starts_with("GET /healthz"));
                    (200, "healthy".to_owned())
                } else if sequence <= 105 {
                    assert!(first.starts_with("POST /notes HTTP/1.1"));
                    assert!(!body.is_empty());
                    (201, "Saved".to_owned())
                } else {
                    assert!(first.starts_with("GET /notes?q="));
                    (200,match if sequence >= 110 {sequence - 4} else {sequence} {
                            106 if wrong_search || (lost_after_restart && sequence >= 110) => "<p>0 notes</p><ul></ul>".to_owned(),
                            106 if revised => "<p>105 notes</p><ul><li>BROWSER-SENTINEL-NEEDLE</li><li>browser-sentinel-needle</li></ul>".to_owned(),
                            106 => "<p>105 notes</p><ul><li>browser-sentinel-needle</li></ul>".to_owned(),
                            107 => { assert!(first.contains("%27%20OR%201%3D1--")); "<p>105 notes</p><ul></ul>".to_owned() },
                            _=>format!("<p>105 notes</p><ul><li>&lt;script&gt;fixture&lt;/script&gt;</li>{}</ul>","<li>fixture note</li>".repeat(99)),
                        })
                };
                write!(stream,"HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).unwrap();
            }
        });
        let directory = tempfile::tempdir().unwrap();
        super::super::super::core::write_private(
            &directory.path().join("credentials.json"),
            &json!({"scope":"local"}),
        )
        .unwrap();
        let driver = Acceptance::new_with_scenario(
            "local",
            "notes",
            directory.path(),
            "fixture-test",
            SCENARIO,
        )
        .unwrap();
        let checkpoint = json!({"artifact_digest":format!("registry:5000/local/notes@sha256:{}","a".repeat(64)),"commit_sha":"a".repeat(40)});
        let docker = Docker {
            port,
            restarted_port,
            restarted: std::cell::Cell::new(false),
            calls: std::cell::RefCell::new(vec![]),
        };
        assert_eq!(
            driver
                .notes_disposable_features_with(&checkpoint, revised, &docker)
                .is_ok(),
            !wrong_search && !lost_after_restart
        );
        assert!(
            docker.calls.borrow().iter().any(|args| args[0] == "rm"),
            "fixture resources must be removed on success and failure"
        );
        assert!(
            docker
                .calls
                .borrow()
                .iter()
                .any(|args| args[0] == "volume" && args[1] == "rm"),
            "owned volume must be removed on success and failure"
        );
        if !wrong_search {
            assert!(
                docker
                    .calls
                    .borrow()
                    .iter()
                    .any(|args| args[0] == "restart"),
                "persistence must be checked after restart"
            );
            assert_eq!(
                docker
                    .calls
                    .borrow()
                    .iter()
                    .filter(|args| args[0] == "inspect")
                    .count(),
                2,
                "private port mapping must be reread after restart"
            );
        }
        worker.join().unwrap();
    }
}

#[test]
fn notes_fixture_origin_rejects_foreign_ambiguous_and_invalid_ports() {
    struct Docker(Vec<u8>);
    impl FixtureDocker for Docker {
        fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
            assert_eq!(
                args,
                [
                    "inspect",
                    "--format",
                    "{{json .NetworkSettings.Ports}}",
                    "fixture"
                ]
            );
            Ok(self.0.clone())
        }
    }
    let mapping = |host: &str, port: Value| json!({"8080/tcp":[{"HostIp":host,"HostPort":port}]});
    let valid = mapping("127.0.0.1", json!("65535"));
    assert_eq!(
        notes_fixture_origin(&Docker(serde_json::to_vec(&valid).unwrap()), "fixture").unwrap(),
        "http://127.0.0.1:65535"
    );
    for invalid in [
        json!({}),
        json!({"8080/tcp":null}),
        json!({"8080/tcp":[]}),
        json!({"8080/tcp":[valid["8080/tcp"][0].clone(),valid["8080/tcp"][0].clone()]}),
        mapping("0.0.0.0", json!("8080")),
        mapping("::1", json!("8080")),
        mapping("192.0.2.1", json!("8080")),
        mapping("127.0.0.1", json!("0")),
        mapping("127.0.0.1", json!("65536")),
        mapping("127.0.0.1", json!("-1")),
        mapping("127.0.0.1", json!("8080/path")),
        mapping("127.0.0.1", json!(8080)),
        json!({"8080/tcp":[{"HostIp":"127.0.0.1"}]}),
    ] {
        assert!(
            notes_fixture_origin(&Docker(serde_json::to_vec(&invalid).unwrap()), "fixture")
                .is_err(),
            "invalid mapping accepted: {invalid}"
        );
    }
    for invalid in [b"not-json".to_vec(), vec![b' '; 64 * 1024 + 1]] {
        assert!(notes_fixture_origin(&Docker(invalid), "fixture").is_err());
    }
}
