use super::*;
use axum::routing::any;

fn config(address: std::net::SocketAddr) -> Config {
    Config {
        auth_url: auth_url_checked(&format!("http://{address}/_auth/me")).unwrap(),
        services: HashSet::from(["source".to_owned()]),
        merge_services: HashSet::new(),
        merge_authorization: None,
        read_authorization: None,
        member_authorization: None,
        delivery_authorizations: Vec::new(),
        organization: None,
    }
}

/// What is forwarded is exactly what was authorized, or nothing.
#[test]
fn the_forwarded_url_is_the_authorized_request_line() {
    let config = config("127.0.0.1:9".parse().unwrap());
    for (original, sent) in [
        ("/git", "/"),
        ("/git/", "/"),
        ("/git?x=1", "/?x=1"),
        (
            "/git/team/app.git/info/refs?service=git-upload-pack",
            "/team/app.git/info/refs?service=git-upload-pack",
        ),
        ("/git/team/app/", "/team/app/"),
    ] {
        let url = upstream(&config, original).unwrap();
        assert_eq!(url.origin(), config.auth_url.origin(), "{original}");
        assert_eq!(&url[url::Position::BeforePath..], sent, "{original}");
    }
    // Forms the parser would rewrite, or that leave the Git service's origin.
    for original in [
        "/git/team/../other/app.git/info/refs",
        "/git/team/./app.git",
        "/git/team/app.git/info/refs?service=a b",
        "/git/team\\app.git",
        "/gitx/team/app.git",
        "/other",
    ] {
        assert!(upstream(&config, original).is_err(), "{original}");
    }
    // `target` refuses these before any URL is built.
    for original in [
        "/git//team/app.git",
        "/git/team/%2e%2e/app.git",
        "/git@evil/x/y",
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("x-original-uri", HeaderValue::from_str(original).unwrap());
        headers.insert("x-original-method", HeaderValue::from_static("GET"));
        let refused = target(&headers).is_err()
            || upstream(&config, original)
                .is_ok_and(|url| url.origin() == config.auth_url.origin());
        assert!(refused, "{original}");
    }
}

#[tokio::test]
async fn a_read_is_authorized_then_streamed_and_a_bad_credential_is_challenged()
-> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let git = Router::new()
        .route(
            "/_auth/me",
            get(|headers: HeaderMap| async move {
                if headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    != Some("Bearer proof")
                {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                axum::Json(serde_json::json!({"principal":"source","write":true})).into_response()
            }),
        )
        .fallback(any(|request: Request| async move {
            let line = format!(
                "{} {} {} {}|",
                request.method(),
                request.uri(),
                request.headers()["x-forwarded-proto"].to_str().unwrap(),
                request.headers().contains_key("x-original-uri"),
            );
            let body = axum::body::to_bytes(request.into_body(), 1 << 20)
                .await
                .unwrap();
            (
                [(header::CONTENT_TYPE, "application/x-git-test")],
                [line.into_bytes(), body.to_vec()].concat(),
            )
        }));
    let task = tokio::spawn(async move { axum::serve(listener, git).await.unwrap() });
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let state = super::super::super::identity_tests::state(pool).await?;
    let config = config(address);
    let request = |method: &str, uri: &str, credential: &str, body: &'static str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, credential)
            // A caller cannot name another request line than the one it sent.
            .header("x-original-uri", "/git/api/v1")
            .header("x-original-method", "GET")
            .body(Body::from(body))
            .unwrap()
    };
    let text = |response: Response| async move {
        String::from_utf8(
            axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };

    let response = serve_request(
        &state,
        request(
            "GET",
            "/git/team/app.git/info/refs?service=git-upload-pack",
            "Bearer proof",
            "",
        ),
        &config,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/x-git-test"
    );
    assert_eq!(
        text(response).await,
        "GET /team/app.git/info/refs?service=git-upload-pack http false|"
    );

    let response = serve_request(
        &state,
        request(
            "POST",
            "/git/team/app.git/git-upload-pack",
            "Bearer proof",
            "0000",
        ),
        &config,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        text(response).await,
        "POST /team/app.git/git-upload-pack http false|0000"
    );

    let refused = serve_request(
        &state,
        request(
            "GET",
            "/git/team/app.git/info/refs?service=git-upload-pack",
            "Bearer forged",
            "",
        ),
        &config,
        None,
    )
    .await
    .map(|_| ())
    .unwrap_err();
    assert_eq!(refused, StatusCode::UNAUTHORIZED);
    assert!(
        refusal(refused).headers()[header::WWW_AUTHENTICATE]
            .to_str()?
            .starts_with("Basic")
    );

    // The forged header named a read; the request line is a delete, which is refused.
    let refused = serve_request(
        &state,
        request("DELETE", "/git/team/app.git/info/refs", "Bearer proof", ""),
        &config,
        None,
    )
    .await
    .map(|_| ())
    .unwrap_err();
    assert_eq!(refused, StatusCode::FORBIDDEN);
    task.abort();
    Ok(())
}
