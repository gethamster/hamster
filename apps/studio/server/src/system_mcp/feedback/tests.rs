use super::*;

/// The first bytes of a PNG file: all the type check reads.
pub(in crate::system_mcp) const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";

pub(in crate::system_mcp) fn image(bytes: &[u8], mime_type: &str) -> Value {
    json!({"data": STANDARD.encode(bytes), "mimeType": mime_type})
}

fn accepted(arguments: Value) -> Report {
    match request(&arguments) {
        Ok(report) => report,
        Err(refused) => panic!("{arguments} refused: {refused}"),
    }
}

/// The refusal's message; every refusal is an `invalid_input` tool result.
fn refused(arguments: Value) -> String {
    let Err(refused) = request(&arguments) else {
        panic!("{arguments} was accepted");
    };
    assert_eq!(refused["isError"], true);
    let error = &refused["structuredContent"]["error"];
    assert_eq!(error["code"], "invalid_input", "{refused}");
    assert_eq!(error["retryable"], false);
    error["message"].as_str().unwrap().to_owned()
}

#[test]
fn the_definition_says_when_to_use_it_and_what_a_report_holds() {
    let tool = serde_json::to_value(definition()).unwrap();
    assert_eq!(tool["name"], "submit_feedback");
    assert_eq!(tool["title"], "Send feedback about Supabuild");
    let description = tool["description"].as_str().unwrap();
    for rule in [
        "Use this when a Supabuild tool problem blocks the task",
        "when the person asks to send feedback",
        "A report describes the tool call: what you sent, what came back and what you expected",
        "Keep the person's own conversation and any secrets out of the report",
        "One report covers one problem",
    ] {
        assert!(description.contains(rule), "{rule}");
    }
    let schema = &tool["inputSchema"];
    assert_eq!(schema["required"], json!(["kind", "body"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["image"]["required"],
        json!(["data", "mimeType"])
    );
    let hints = &tool["annotations"];
    assert_eq!(hints["readOnlyHint"], false);
    assert_eq!(hints["destructiveHint"], false);
    assert_eq!(hints["idempotentHint"], true);
    assert_eq!(hints["openWorldHint"], false);
    assert_eq!(tool["_meta"]["anthropic/alwaysLoad"], true);
}

#[test]
fn a_text_report_and_a_screenshot_are_accepted() {
    let text = accepted(
        json!({"kind":"broken","body":"read threads returned 500.","tool":"read threads","error":"internal"}),
    );
    assert!(text.image.is_none());
    assert_eq!(text.digest.len(), 64);
    let shot = accepted(
        json!({"kind":"confusing","body":"The card is empty.","image":image(PNG, "image/png")}),
    );
    let stored = shot.image.as_ref().unwrap();
    assert_eq!(
        (stored.bytes.as_slice(), stored.mime_type, stored.extension),
        (PNG, "image/png", "png")
    );
    // A data URL of the same type is the same screenshot.
    let url = format!("data:image/png;base64,{}", STANDARD.encode(PNG));
    let same = accepted(
        json!({"kind":"confusing","body":"The card is empty.","image":{"data":url,"mimeType":"image/png"}}),
    );
    assert_eq!(same.digest, shot.digest);
    for (bytes, mime_type) in [
        (&b"\xFF\xD8\xFF\xE0jfif"[..], "image/jpeg"),
        (b"GIF89a\x01\x00", "image/gif"),
        (b"RIFF\x10\0\0\0WEBPVP8 ", "image/webp"),
    ] {
        accepted(json!({"kind":"idea","body":"See this.","image":image(bytes, mime_type)}));
    }
}

#[test]
fn the_digest_covers_every_field_and_ignores_blank_ones() {
    let base = json!({"kind":"broken","body":"It failed."});
    let digest = |arguments: Value| accepted(arguments).digest;
    let plain = digest(base.clone());
    assert_eq!(plain, digest(base.clone()), "a retry is the same report");
    assert_eq!(
        plain,
        digest(json!({"kind":"broken","body":"It failed.","tool":" ","expected":"","error":"\n"})),
        "blank optional fields are absent"
    );
    for (field, value) in [
        ("kind", json!("missing")),
        ("body", json!("It failed again.")),
        ("tool", json!("read threads")),
        ("expected", json!("A list.")),
        ("error", json!("internal")),
        ("image", image(PNG, "image/png")),
    ] {
        let mut changed = base.clone();
        changed[field] = value;
        assert_ne!(plain, digest(changed), "{field}");
    }
}

#[test]
fn refusals_name_what_to_fix() {
    let body = |body: &str| json!({"kind":"broken","body":body});
    for empty in ["", "  \n\t"] {
        assert!(refused(body(empty)).contains("body"), "{empty:?}");
    }
    assert!(refused(json!({"body":"No kind."})).contains("kind"));
    assert!(refused(json!({"kind":"praise","body":"Nice."})).contains("broken"));
    assert!(refused(json!({"kind":"idea","body":"Hi","rating":5})).contains("rating"));
    assert!(refused(body(&"x".repeat(TEXT_MAX + 1))).contains("longer than 4000"));
    assert!(
        refused(json!({"kind":"broken","body":"It failed.","error":"bad\0byte"})).contains("NUL")
    );

    let with = |image: Value| json!({"kind":"broken","body":"See this.","image":image});
    let svg = refused(with(image(b"<svg/>", "image/svg+xml")));
    assert!(svg.contains("is not one of"), "{svg}");
    let mislabeled = refused(with(image(PNG, "image/jpeg")));
    assert!(
        mislabeled.contains("bytes are not image/jpeg"),
        "{mislabeled}"
    );
    let garbled = refused(with(json!({"data":"not base64!","mimeType":"image/png"})));
    assert!(garbled.contains("base64"), "{garbled}");
    let other_url = format!("data:image/gif;base64,{}", STANDARD.encode(PNG));
    let url = refused(with(json!({"data":other_url,"mimeType":"image/png"})));
    assert!(url.contains("data: URL"), "{url}");

    // Over the cap by one byte, and far over it: refused without echoing the image back.
    for size in [IMAGE_MAX_BYTES + 1, IMAGE_MAX_BYTES * 2] {
        let mut big = PNG.to_vec();
        big.resize(size, 0);
        let message = refused(with(image(&big, "image/png")));
        assert!(message.contains("512 KiB"), "{message}");
        assert!(message.len() < 200, "{size}: {message}");
    }
    let mut largest = PNG.to_vec();
    largest.resize(IMAGE_MAX_BYTES, 0);
    accepted(with(image(&largest, "image/png")));
}

#[test]
fn failures_say_whether_to_retry() {
    let error =
        |outcome: AppResult<Value>| super::outcome(outcome)["structuredContent"]["error"].clone();
    let limited = error(Err(AppError::TooMany("Too many.".into())));
    assert_eq!(
        (&limited["code"], &limited["status"], &limited["retryable"]),
        (&json!("rate_limited"), &json!(429), &json!(false))
    );
    let down = error(Err(AppError::Unavailable("Storage is down.".into())));
    assert_eq!(down["code"], "unavailable");
    assert_eq!(down["retryable"], true);
    assert!(
        down["recovery"]
            .as_str()
            .unwrap()
            .contains("identical report is recorded once")
    );
    let ok = super::outcome(Ok(receipt(Uuid::nil(), false)));
    assert_eq!(ok["isError"], false);
    assert_eq!(ok["structuredContent"]["replayed"], false);
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_studio_tool_feedback_routes_to_maintenance_project_once() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_feedback_maintenance", |pool| async move {
        use crate::system_mcp::events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let reporter = member(&state, "Reporter").await?;
        let maintenance = member(&state, "Maintenance").await?;
        let arguments = json!({
            "kind":"broken",
            "body":"The thread list failed.",
            "tool":"read threads/private",
            "expected":"A list",
            "error":"Origin project details"
        });
        let submit = |target| {
            record_tool_report(&state, &reporter, None, accepted(arguments.clone()), target)
        };
        let first = submit(Some(maintenance.project_id)).await?;
        let again = submit(Some(maintenance.project_id)).await?;
        assert_eq!(again["feedbackId"], first["feedbackId"]);
        assert_eq!(again["replayed"], true);

        let rows: Vec<(Uuid, Uuid, Value)> = sqlx::query_as(
            "SELECT org_id, resource_id, payload FROM intelligence_events WHERE producer=$1",
        )
        .bind(INTAKE_PRODUCER)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            rows,
            vec![(
                maintenance.org_id,
                maintenance.project_id,
                json!({
                    "title":"Supabuild tool feedback",
                    "summary":"A report about a Supabuild tool.",
                    "evidence":{"feedbackId":first["feedbackId"],"kind":"broken","body":"The thread list failed."}
                })
            )]
        );
        Ok(())
    })
    .await
}
