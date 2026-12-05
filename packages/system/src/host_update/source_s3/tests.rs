use super::*;
use std::{net::TcpListener, thread};

fn server(
    replies: Vec<(&'static str, &'static str)>,
) -> (S3Storage, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let reader = thread::spawn(move || {
        replies.into_iter().map(|(status, body)| {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut request = Vec::new();
            loop {
                let mut buffer = [0; 4096];
                let read = socket.read(&mut buffer).unwrap();
                if read == 0 { break; }
                request.extend_from_slice(&buffer[..read]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length = headers.lines().find_map(|line| line.to_lowercase().strip_prefix("content-length: ").and_then(|s| s.parse::<usize>().ok())).unwrap_or(0);
                    if request.len() >= end + 4 + length { break; }
                }
            }
            write!(socket, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"existing-object\"\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            String::from_utf8(request).unwrap()
        }).collect()
    });
    let builder = AmazonS3Builder::new()
        .with_endpoint(endpoint)
        .with_region("us-west-2")
        .with_allow_http(true)
        .with_access_key_id("test-access")
        .with_secret_access_key("test-secret")
        .with_token("temporary-token");
    (S3Storage::with_builder(builder).unwrap(), reader)
}

#[test]
fn streams_private_artifacts_with_temporary_credentials_and_limits() -> Result<()> {
    let (source, reader) = server(vec![
        ("200 OK", "abc"),
        ("404 Not Found", ""),
        ("200 OK", "oversize"),
    ]);
    let mut bytes = Vec::new();
    assert!(source.fetch("test-artifacts", "releases/r1/archive.tgz", 3, &mut bytes)?);
    assert_eq!(bytes, b"abc");
    assert!(!source.fetch("test-artifacts", "releases/r1/missing", 3, &mut Vec::new())?);
    assert!(
        source
            .fetch("test-artifacts", "releases/r1/large", 3, &mut Vec::new())
            .is_err()
    );
    for request in reader.join().unwrap() {
        assert!(request.contains("X-Amz-Security-Token=temporary-token"));
        assert!(!request.to_lowercase().contains("authorization: bearer"));
    }
    Ok(())
}

#[test]
fn status_creation_and_replacement_use_s3_conditions() -> Result<()> {
    let (source, reader) = server(vec![
        ("404 Not Found", ""),
        ("200 OK", ""),
        ("200 OK", ""),
        ("412 Precondition Failed", ""),
    ]);
    source.report("test-status", "runtime-status/tenant/current.json", b"{}")?;
    assert!(
        source
            .report(
                "test-status",
                "runtime-status/tenant/current.json",
                b"{\"new\":true}"
            )
            .is_err()
    );
    let requests = reader.join().unwrap();
    assert!(requests[1].to_lowercase().contains("if-none-match: *"));
    assert!(
        requests[3]
            .to_lowercase()
            .contains("if-match: \"existing-object\"")
    );
    assert_eq!(requests.len(), 4);
    Ok(())
}

#[test]
fn refuses_invalid_objects_before_credentials_or_network() {
    let source = S3Storage::with_builder(AmazonS3Builder::new().with_region("us-west-2")).unwrap();
    assert!(
        source
            .signed_url("test-artifacts", "../secret", Method::GET)
            .is_err()
    );
    assert!(
        source
            .report("test-status", "releases/r1/archive", b"{}")
            .is_err()
    );
}
