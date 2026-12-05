use super::*;

fn credentials() -> Credentials {
    Credentials::new(
        "fixture-access",
        "fixture-secret",
        Some("fixture-session".into()),
        None,
        "fixture",
    )
}
fn response(host: &str, expiry: f64, token: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({"authorizationData": [{
        "authorizationToken": token, "expiresAt": expiry, "proxyEndpoint": format!("https://{host}")
    }]}))
    .unwrap()
}
const HOST: &str = "123456789012.dkr.ecr.us-west-2.amazonaws.com";

#[test]
fn private_registry_pins_account_region_and_service_domain() {
    let identity = Identity::parse(HOST).unwrap();
    assert_eq!(identity.account, "123456789012");
    assert_eq!(identity.region, "us-west-2");
    assert_eq!(
        identity.endpoint(),
        "https://api.ecr.us-west-2.amazonaws.com/"
    );
    assert!(Identity::parse("123456789012.dkr.ecr.cn-north-1.amazonaws.com.cn").is_ok());
    for host in [
        "public.ecr.aws",
        "localhost:5000",
        "123.dkr.ecr.us-west-2.amazonaws.com",
        "123456789012.dkr.ecr.us-west-2.amazonaws.com.evil.test",
        "123456789012.dkr.ecr.us-west-2.amazonaws.com:443",
        "123456789012.dkr.ecr.us-west-2.amazonaws.com@evil.test",
        "123456789012.dkr.ecr.us-west-2.amazonaws.com.cn",
    ] {
        assert!(Identity::parse(host).is_err(), "{host}");
    }
    assert_eq!(
        serde_json::from_str::<super::super::ReadAuth>("\"aws_ecr\"").unwrap(),
        super::super::ReadAuth::AwsEcr
    );
}

#[test]
fn authorization_request_signs_account_and_temporary_session() {
    let identity = Identity::parse(HOST).unwrap();
    let request = signed_request(
        &reqwest::Client::new(),
        &identity,
        credentials(),
        &identity.endpoint(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1700000000),
    )
    .unwrap();
    assert_eq!(request.headers()["x-amz-target"], TARGET);
    assert_eq!(request.headers()["x-amz-security-token"], "fixture-session");
    assert!(
        request.headers()["authorization"]
            .to_str()
            .unwrap()
            .contains("/us-west-2/ecr/aws4_request")
    );
    assert!(request.headers()["authorization"].is_sensitive());
    assert!(request.headers()["x-amz-security-token"].is_sensitive());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(request.body().unwrap().as_bytes().unwrap())
            .unwrap(),
        serde_json::json!({"registryIds":["123456789012"]})
    );
}

#[test]
fn token_must_belong_to_pinned_registry_and_be_unexpired() {
    let identity = Identity::parse(HOST).unwrap();
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1700000000);
    let encoded = STANDARD.encode("AWS:temporary-password");
    assert_eq!(
        token(&identity, &response(HOST, 1700043200.0, &encoded), now).unwrap(),
        format!("Basic {encoded}")
    );
    assert!(
        token(
            &identity,
            &response(
                "987654321012.dkr.ecr.us-west-2.amazonaws.com",
                1700043200.0,
                &encoded
            ),
            now
        )
        .is_err()
    );
    assert!(token(&identity, &response(HOST, 1700000001.0, &encoded), now).is_err());
    assert!(
        token(
            &identity,
            &response(HOST, 1700043200.0, &STANDARD.encode("someone:password")),
            now
        )
        .is_err()
    );
    assert!(token(&identity, &response(HOST, 1700043200.0, "not-base64"), now).is_err());
}

#[tokio::test]
async fn exchange_uses_signed_api_then_returns_only_registry_authorization() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let identity = Identity::parse(HOST).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let response = response(
        HOST,
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
            + 43200.0,
        &STANDARD.encode("AWS:temporary-password"),
    );
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        loop {
            let mut chunk = [0; 4096];
            let count = socket.read(&mut chunk).await.unwrap();
            request.extend_from_slice(&chunk[..count]);
            if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..end]);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|n| n.parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if request.len() >= end + 4 + length {
                    break;
                }
            }
        }
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        socket.write_all(&response).await.unwrap();
        String::from_utf8(request).unwrap()
    });
    let authorization = exchange(&reqwest::Client::new(), &identity, credentials(), &endpoint)
        .await
        .unwrap();
    assert_eq!(
        authorization,
        format!("Basic {}", STANDARD.encode("AWS:temporary-password"))
    );
    let request = server.await.unwrap().to_lowercase();
    assert!(request.contains("x-amz-security-token: fixture-session"));
    assert!(request.contains("authorization: aws4-hmac-sha256"));
    assert!(!request.contains("temporary-password"));
}
