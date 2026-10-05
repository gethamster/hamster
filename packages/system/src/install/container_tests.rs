use super::container::*;
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn container_routes_preserve_organization_revision_and_public_origins() {
    let route = json!({"org": {"runtimeUrl":"http://127.0.0.1:17416/", "revision":"source:abc", "tenantId":"org", "projectId":"system", "applicationId":"system-agent"}}).to_string();
    let input = BTreeMap::from([
        (
            "DATABASE_URL".into(),
            "postgres://system:opaque@127.0.0.1:17413/studio".into(),
        ),
        (
            "FOUNDRY_PUBLIC_ORIGIN".into(),
            "http://127.0.0.1:17410".into(),
        ),
        ("FOUNDRY_ORGANIZATION_EXECUTION_JSON".into(), route),
        ("FOUNDRY_ADAM_URL".into(), "http://127.0.0.1:17400/".into()),
    ]);
    let output = studio_environment(&input).unwrap();
    assert_eq!(
        output["DATABASE_URL"],
        "postgres://system:opaque@postgres:5432/studio"
    );
    assert_eq!(
        output["FOUNDRY_ADAM_URL"],
        "http://discover.system.svc.cluster.local:3000/"
    );
    assert_eq!(
        output["FOUNDRY_PUBLIC_ORIGIN"],
        input["FOUNDRY_PUBLIC_ORIGIN"]
    );
    let routes: serde_json::Value =
        serde_json::from_str(&output["FOUNDRY_ORGANIZATION_EXECUTION_JSON"]).unwrap();
    assert_eq!(
        routes["org"]["runtimeUrl"],
        "http://discover.system.svc.cluster.local:17510/"
    );
    assert_eq!(routes["org"]["revision"], "source:abc");
    assert_eq!(routes["org"]["tenantId"], "org");
    assert_eq!(
        input["DATABASE_URL"],
        "postgres://system:opaque@127.0.0.1:17413/studio"
    );
}

#[test]
fn raw_environment_preserves_json_and_rejects_line_injection() {
    let values = BTreeMap::from([
        ("TOKEN".into(), "a$'\"b".into()),
        ("JSON".into(), json!({"x":"$y"}).to_string()),
    ]);
    let text = raw_environment(&values).unwrap();
    assert!(text.contains("TOKEN=a$'\"b\n"));
    assert!(text.contains("JSON={\"x\":\"$y\"}\n"));
    assert!(raw_environment(&BTreeMap::from([("TOKEN".into(), "a\nOTHER=b".into())])).is_err());
    assert!(raw_environment(&BTreeMap::from([("BAD=KEY".into(), "x".into())])).is_err());
}

#[test]
fn container_status_reads_application_endpoints_without_starting_processes() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for path in ["/healthz", "/"] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&mut socket).read_line(&mut request).unwrap();
            assert_eq!(request, format!("GET {path} HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        }
    });
    let origin = format!("http://{address}");
    let result = status(&origin, &origin, "organization").unwrap();
    assert_eq!(result["managedBy"], "compose");
    assert_eq!(result["organizationId"], "organization");
    assert_eq!(result["ready"], true);
    server.join().unwrap();
    assert_eq!(
        status(&origin, &origin, "organization").unwrap()["ready"],
        false
    );
}
