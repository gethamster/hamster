use super::*;
#[path = "postgres_smoke.rs"]
mod postgres;
#[tokio::test]
async fn shared_stream_redacts_split_and_coalesced_authorization_frames() {
    use futures::StreamExt;
    let input=json!({"type":"authorization.required","data":{"name":"outbound-1","attemptId":"attempt","authorization":{"url":"https://identity.invalid/?state=private"},"webhookUrl":"https://native.invalid/secret-hook"}}).to_string()+"\n";
    let midway = input.len() / 2;
    let second = json!({"type":"text.delta","data":{"delta":"ordinary work"}}).to_string() + "\n";
    let nested = json!({"type":"subagent.authorization", "data":{"event":{"type":"authorization.required","data":{"authorization":{"url":"nested-private"},"webhookUrl":"nested-hook"}}}});
    assert!(!redact_event(nested).to_string().contains("nested-private"));
    let input = futures::stream::iter(vec![
        Ok(input.as_bytes()[..midway].to_vec()),
        Ok([&input.as_bytes()[midway..], second.as_bytes()].concat()),
    ]);
    let output: Vec<_> = redacted_stream(input).collect().await;
    let bytes: Vec<_> = output.into_iter().flat_map(|x| x.unwrap()).collect();
    let text = String::from_utf8(bytes).unwrap();
    assert!(!text.contains("private") && !text.contains("secret-hook"));
    assert!(text.contains("attempt") && text.contains("ordinary work"));
}
/// The browser reads the agent's events live through this stream: a model server's own words
/// are not in it, and the page still learns that the key was refused.
#[tokio::test]
async fn shared_stream_takes_a_model_servers_answer_out() {
    use futures::StreamExt;
    let failed = json!({"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED",
        "message":"Incorrect API key provided: made-up-key",
        "details":{"errorId":"e1","statusCode":401,"upstreamMessage":"Incorrect API key provided: made-up-key",
            "responseBodySnippet":"{\"error\":\"made-up-key\"}"},
        "failure":{"success":false,"code":"model_configuration_invalid","effect":"none","retryable":false}}});
    let helper = json!({"type":"subagent.event","data":{"event":failed.clone()}});
    for (event, at) in [(failed, "/data"), (helper, "/data/event/data")] {
        let input = futures::stream::iter(vec![Ok(format!("{event}\n").into_bytes())]);
        let output: Vec<_> = redacted_stream(input).collect().await;
        let bytes: Vec<_> = output.into_iter().flat_map(|x| x.unwrap()).collect();
        let shown: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!shown.to_string().contains("made-up-key"), "{shown}");
        let data = shown.pointer(at).unwrap();
        assert_eq!(data["details"]["keyRefused"], true, "{shown}");
        assert_eq!(data["details"]["errorId"], "e1", "{shown}");
        assert_eq!(
            data["failure"]["code"], "model_configuration_invalid",
            "{shown}"
        );
    }
}
#[test]
fn synthetic_only_loopback_transport_and_exact_executor_audience() {
    assert!(provider_url("http://127.0.0.1:17514/resource", true).is_ok());
    assert!(provider_url("http://127.0.0.1:17514/resource", false).is_err());
    assert!(provider_url("http://example.com/resource", true).is_err());
    assert!(provider_url("https://user:secret@example.com/", false).is_err());
    let actor = Uuid::new_v4();
    let ctx = ExecutionContext {
        organization_id: Uuid::new_v4(),
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: Some(Uuid::new_v4()),
        audience: vec![actor],
        project_id: None,
        resource_id: None,
        policy_revision: 1,
        external_grant_id: None,
        capabilities: vec![],
    };
    let changed = ExecutionContext {
        actor_id: Uuid::new_v4(),
        ..ctx.clone()
    };
    assert!(same_execution(&ctx, &changed).is_err());
    let changed = ExecutionContext {
        audience: vec![actor, Uuid::new_v4()],
        ..ctx.clone()
    };
    assert!(same_execution(&ctx, &changed).is_err());
}

#[test]
fn omitted_personal_ownership_preserves_original_provider_hash() {
    let original = json!({"id":"personal","label":"Personal source","organizationId":Uuid::new_v4(),"resourceId":Uuid::new_v4(),"resourceUrl":"https://source.invalid/resource","authorizationOrigin":"https://source.invalid","readUrl":"https://source.invalid/read","synthetic":false});
    let provider: Provider = serde_json::from_value(original.clone()).unwrap();
    assert_eq!(provider.ownership, Ownership::Personal);
    assert_eq!(serde_json::to_value(&provider).unwrap(), original);
    assert_eq!(
        provider_digest(&provider).unwrap(),
        c::digest(&original).unwrap()
    );
    let mut claimed = original;
    claimed["ownership"] = json!("external-user");
    assert!(serde_json::from_value::<Provider>(claimed).is_err());
}

#[tokio::test]
async fn conversation_events_and_streams_redact_secrets_and_preserve_developer_text() {
    use futures::StreamExt;

    let gh = format!("ghp_{}", "A".repeat(36));
    let aws = concat!("AKIA", "IOSFODNN7EXAMPLE");
    let stripe = concat!("sk_live_", "51NxFixtureSecretKey1234");
    let slack = concat!("xoxb-", "1234567890-1234567890123-fixtureTokenABC");
    let openai = concat!("sk-", "proj-fixtureOpenAiKey1234567890");
    let whsec = concat!("whsec_", "fixtureWebhookSigningKey1234");
    let jwt = concat!(
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
        "eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
    );
    let aws_secret = concat!("wJalrXUtnFEMI/", "K7MDENG/bPxRfiCYEXAMPLEKEY");
    let pem = concat!(
        "-----BEGIN RSA PRIVATE",
        " KEY-----\nMIIEpAIBAAKCAQEAfixture\n-----END RSA PRIVATE KEY-----"
    );
    let stripe_test = concat!("sk_test_", "51NxDocFixture1234");
    let bearer = concat!("tok_", "9876543210");
    let test_jwt = concat!(
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
        "eyJzdWIiOiJ0ZXN0In0.sig"
    );

    let completed = json!({
        "type": "message.completed",
        "data": {
            "turnId": 1,
            "message": format!(
                "Leaked: {gh} {aws} AWS_SECRET_ACCESS_KEY={aws_secret} {stripe} {slack} {openai} {whsec} {jwt} Authorization: Bearer {bearer}\n{pem}\n\
                 Safe: commit 2bd39dd71f738416b9bc8f1ae140841a14aca8ff \
                 thread de486aa3-64a9-4015-a79f-2d18839b1993 \
                 https://foundry.tryhamster.com/#thread=de486aa3-64a9-4015-a79f-2d18839b1993 \
                 https://foundry.tryhamster.com/api/v1/threads?q=secret&limit=10 \
                 {stripe_test} \
                 {test_jwt} \
                 SGVsbG8gd29ybGQsIHRoaXMgaXMgYSBiYXNlNjQgc3RyaW5n \
                 `fn post(token: &str, session_id: Uuid)`"
            )
        }
    });
    let redacted = redact_event(completed.clone());
    let msg = redacted["data"]["message"].as_str().unwrap();
    for secret in [
        gh.as_str(),
        aws,
        aws_secret,
        stripe,
        slack,
        openai,
        whsec,
        jwt,
        bearer,
        concat!("MIIE", "pAIBAAKCAQEAfixture"),
    ] {
        assert!(!msg.contains(secret), "{secret} leaked in {msg}");
    }
    assert!(msg.contains("commit 2bd39dd71f738416b9bc8f1ae140841a14aca8ff"));
    assert!(msg.contains("thread de486aa3-64a9-4015-a79f-2d18839b1993"));
    assert!(
        msg.contains("https://foundry.tryhamster.com/#thread=de486aa3-64a9-4015-a79f-2d18839b1993")
    );
    assert!(msg.contains("https://foundry.tryhamster.com/api/v1/threads?q=secret&limit=10"));
    assert!(msg.contains(stripe_test));
    assert!(msg.contains(test_jwt));
    assert!(msg.contains("SGVsbG8gd29ybGQsIHRoaXMgaXMgYSBiYXNlNjQgc3RyaW5n"));
    assert!(msg.contains("`fn post(token: &str, session_id: Uuid)`"));

    // Streaming NDJSON frames redact secrets cleanly without mangling partial normal tokens.
    let delta1 =
        json!({"type": "text.delta", "data": {"delta": "Checking commit "}}).to_string() + "\n";
    let delta2 =
        json!({"type": "text.delta", "data": {"delta": "94f76d7 with key "}}).to_string() + "\n";
    let delta3 =
        json!({"type": "text.delta", "data": {"delta": format!("{slack} ok")}}).to_string() + "\n";
    let final_frame = completed.to_string() + "\n";
    let input = futures::stream::iter(vec![
        Ok(delta1.into_bytes()),
        Ok(delta2.into_bytes()),
        Ok(delta3.into_bytes()),
        Ok(final_frame.into_bytes()),
    ]);
    let output: Vec<_> = redacted_stream(input).collect().await;
    let bytes: Vec<_> = output
        .into_iter()
        .flat_map(|chunk| chunk.unwrap())
        .collect();
    let streamed = String::from_utf8(bytes).unwrap();
    assert!(!streamed.contains(slack));
    assert!(!streamed.contains(&gh));
    assert!(streamed.contains("Checking commit "));
    assert!(streamed.contains("94f76d7 with key "));
}
