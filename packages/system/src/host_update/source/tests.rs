use super::*;
use std::{net::TcpListener, thread};
fn server(responses: Vec<(u16, String)>) -> (MetadataStorage, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
    let address = listener.local_addr().expect("address");
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let n = stream.read(&mut buffer).expect("request");
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..n]);
                if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|s| s.parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            requests.push(String::from_utf8(bytes).expect("UTF8 request"));
            write!(
                stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("response");
        }
        requests
    });
    let mut source = MetadataStorage::new().expect("client");
    source.endpoint = Some(Url::parse(&format!("http://{address}")).expect("url"));
    (source, handle)
}
fn token() -> (u16, String) {
    (
        200,
        r#"{"access_token":"fixture-token","expires_in":3600}"#.into(),
    )
}
#[test]
fn track_manifest_uses_existing_private_gcs_identity() -> Result<()> {
    let (source, handle) = server(vec![
        token(),
        (200, "signed-tracks".into()),
        (404, "".into()),
    ]);
    let mut bytes = Vec::new();
    assert!(source.fetch_tracks(
        "gs://system-test-system-artifacts/channels/stable.json",
        64,
        &mut bytes
    )?);
    assert_eq!(bytes, b"signed-tracks");
    assert!(!source.fetch_tracks(
        "gs://system-test-system-artifacts/channels/stable.json",
        64,
        &mut Vec::new()
    )?);
    let requests = handle.join().expect("requests");
    assert_eq!(requests.len(), 3);
    assert!(requests[0].contains("/computeMetadata/v1/instance/service-accounts/default/token"));
    for request in &requests[1..] {
        assert!(request.contains(
            "/storage/v1/b/system-test-system-artifacts/o/channels%2Ftracks.json?alt=media"
        ));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer fixture-token")
        );
        assert!(!request.contains("github.com"));
    }
    Ok(())
}

#[test]
fn private_track_authorization_failure_is_not_missing_public_metadata() {
    let (source, handle) = server(vec![token(), (403, "denied".into())]);
    assert!(
        source
            .fetch_tracks(
                "gs://system-test-system-artifacts/channels/stable.json",
                64,
                &mut Vec::new()
            )
            .is_err()
    );
    assert_eq!(handle.join().expect("requests").len(), 2);
}
#[test]
fn object_names_are_encoded_without_redirect_or_path_injection() {
    let url = object_url("system-test-system-artifacts", "r1/a b.tar.gz", false).expect("url");
    assert_eq!(
        url.as_str(),
        "https://storage.googleapis.com/storage/v1/b/system-test-system-artifacts/o/r1%2Fa%20b.tar.gz"
    );
    for key in ["../x", "a//b", "a/./b", "/x", "x\\y"] {
        assert!(object_url("system-test-system-artifacts", key, false).is_err())
    }
    assert!(object_url("../evil", "x", false).is_err());
}
#[test]
fn downloads_use_metadata_adc_cache_bound_and_no_redirects() {
    let (source, handle) = server(vec![
        token(),
        (200, "abc".into()),
        (404, "".into()),
        (302, "".into()),
        (200, "oversize".into()),
    ]);
    let mut bytes = Vec::new();
    assert!(
        source
            .fetch("system-test-system-artifacts", "r/a b", 3, &mut bytes)
            .expect("fetch")
    );
    assert_eq!(bytes, b"abc");
    assert!(
        !source
            .fetch(
                "system-test-system-artifacts",
                "missing",
                3,
                &mut Vec::new()
            )
            .expect("404")
    );
    assert!(
        source
            .fetch(
                "system-test-system-artifacts",
                "redirect",
                3,
                &mut Vec::new()
            )
            .is_err()
    );
    assert!(
        source
            .fetch(
                "system-test-system-artifacts",
                "oversize",
                3,
                &mut Vec::new()
            )
            .is_err()
    );
    let requests = handle.join().expect("join");
    assert!(
        requests[0]
            .to_lowercase()
            .contains("metadata-flavor: google")
    );
    assert!(requests[1].contains("r%2Fa%20b?alt=media"));
    assert!(
        requests[1]
            .to_lowercase()
            .contains("authorization: bearer fixture-token")
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.contains("service-accounts/default/token"))
            .count(),
        1
    );
}
#[test]
fn reports_are_conditional_and_conflicts_fail() {
    let (source, handle) = server(vec![
        token(),
        (404, "".into()),
        (200, "{}".into()),
        (200, r#"{"generation":"7"}"#.into()),
        (412, "".into()),
    ]);
    source
        .report(
            "system-test-tenant-state",
            "runtime-status/tenant/current.json",
            b"{}",
        )
        .expect("first");
    assert!(
        source
            .report(
                "system-test-tenant-state",
                "runtime-status/tenant/current.json",
                b"{}"
            )
            .is_err()
    );
    assert!(
        source
            .report(
                "system-test-system-artifacts",
                "channels/stable.json",
                b"{}"
            )
            .is_err()
    );
    let requests = handle.join().expect("join");
    assert!(requests[2].contains("ifGenerationMatch=0"));
    assert!(requests[4].contains("ifGenerationMatch=7"));
}
#[test]
fn invalid_metadata_is_rejected_and_instance_identity_is_read() {
    let (source, handle) = server(vec![(
        200,
        r#"{"access_token":"invalid token","expires_in":3600}"#.into(),
    )]);
    assert!(source.token(REQUEST_TIMEOUT).is_err());
    handle.join().expect("join");
    let (source, handle) = server(vec![
        (200, "12345".into()),
        (200, "projects/system-test/global/images/native-1".into()),
    ]);
    let (id, image) = source.instance().expect("identity");
    assert_eq!(id, "12345");
    assert_eq!(
        image,
        "https://www.googleapis.com/compute/v1/projects/system-test/global/images/native-1"
    );
    handle.join().expect("join");
}

#[test]
fn public_objects_stream_without_cloud_credentials() -> Result<()> {
    let (source, handle) = server(vec![(200, "artifact".into()), (404, "".into())]);
    let mut bytes = Vec::new();
    assert!(source.fetch_uri(
        "https://dl.tryhamster.dev/components/fixture",
        16,
        &mut bytes
    )?);
    assert_eq!(bytes, b"artifact");
    assert!(!source.fetch_tracks(
        "https://dl.tryhamster.dev/channels/stable.json",
        16,
        &mut Vec::new()
    )?);
    for request in handle.join().expect("requests") {
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
        assert!(!request.contains("computeMetadata"));
    }
    Ok(())
}

#[test]
fn public_release_locations_cannot_redirect_or_escape() {
    use super::super::model::{public_object, release_object};
    for invalid in [
        "https://dl.tryhamster.dev.evil.test/releases/x",
        "https://dl.tryhamster.dev/releases/../x",
        "https://dl.tryhamster.dev/releases/%2e%2e/x",
        "https://dl.tryhamster.dev/releases/x?q=1",
        "http://dl.tryhamster.dev/releases/x",
    ] {
        assert!(public_object(invalid).is_err());
    }
    assert_eq!(
        release_object(
            "https://dl.tryhamster.dev/channels/stable.json",
            "r1/manifest.json"
        )
        .unwrap(),
        "https://dl.tryhamster.dev/releases/r1/manifest.json"
    );
}

#[test]
fn public_tracks_assembles_the_detached_signature_into_a_verified_envelope() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use p256::{
        ecdsa::{Signature, SigningKey, signature::Signer},
        pkcs8::{EncodePublicKey, LineEnding},
    };
    use std::collections::HashMap;
    struct Origin(HashMap<String, Vec<u8>>);
    impl Storage for Origin {
        fn fetch_uri(&self, uri: &str, _: u64, output: &mut dyn Write) -> Result<bool> {
            let Some(bytes) = self.0.get(uri) else {
                return Ok(false);
            };
            output.write_all(bytes)?;
            Ok(true)
        }
        fn fetch(&self, _: &str, _: &str, _: u64, _: &mut dyn Write) -> Result<bool> {
            anyhow::bail!("public origin has no cloud objects")
        }
        fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
            anyhow::bail!("public origin does not accept reports")
        }
    }
    let key = SigningKey::from_bytes((&[7u8; 32]).into()).expect("fixture key");
    let pem = key
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)
        .expect("pem");
    let payload = br#"{"schema_version":1,"tracks":{}}"#.to_vec();
    let signature: Signature = key.sign(&payload);
    let uri = crate::host_update::model::PUBLIC_TRACKS_URI;
    let origin = Origin(HashMap::from([
        (uri.to_owned(), payload.clone()),
        (format!("{uri}.sig"), signature.to_der().as_bytes().to_vec()),
    ]));
    let mut envelope = Vec::new();
    assert!(public_tracks(&origin, uri, 1 << 20, &mut envelope).expect("tracks"));
    let verified = crate::host_update::verify::verify_payload(&envelope, &pem).expect("signed");
    assert_eq!(verified, payload);
    let value: serde_json::Value = serde_json::from_slice(&envelope).expect("json");
    assert_eq!(
        STANDARD.decode(value["payload"].as_str().unwrap()).unwrap(),
        payload
    );
    let mut unsigned = Origin(HashMap::new());
    unsigned.0.insert(uri.to_owned(), payload);
    assert!(public_tracks(&unsigned, uri, 1 << 20, &mut Vec::new()).is_err());
}

#[test]
fn platform_key_reads_only_its_tenant_prefix_with_vm_identity() -> Result<()> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let key = URL_SAFE_NO_PAD.encode([3; 32]);
    let (source, handle) = server(vec![token(), (200, key.clone()), (404, String::new())]);
    let timeout = Duration::from_secs(3);
    let object = "runtime-status/tenant/platform-telemetry-write-key";
    let bucket = "system-test-tenant-state";
    let fetched = source.fetch_small(bucket, object, 43, timeout)?;
    assert_eq!(fetched.as_deref(), Some(key.as_bytes()));
    assert!(source.fetch_small(bucket, object, 43, timeout)?.is_none());
    let requests = handle.join().expect("requests");
    assert!(requests[0].contains("/computeMetadata/v1/instance/service-accounts/default/token"));
    for request in &requests[1..] {
        assert!(request.contains(
            "/storage/v1/b/system-test-tenant-state/o/runtime-status%2Ftenant%2Fplatform-telemetry-write-key?alt=media"
        ));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer fixture-token")
        );
    }
    Ok(())
}

#[test]
fn a_download_that_cannot_connect_names_the_address_and_says_it_does_not_use_a_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
    let address = listener.local_addr().expect("address");
    drop(listener);
    let client = public_client().expect("client");
    let uri = Url::parse(&format!("http://{address}/system.tar.gz")).expect("uri");
    let mut sink: Vec<u8> = Vec::new();
    let error = format!(
        "{}",
        download_public_at(&client, uri, 1024, &mut sink).unwrap_err()
    );
    assert!(
        error.contains("public release download unavailable"),
        "{error}"
    );
    assert!(error.contains("does not use a proxy"), "{error}");
    assert!(error.contains(&address.to_string()), "{error}");
}
