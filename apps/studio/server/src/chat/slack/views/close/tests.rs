use super::super::home::home_only_tests::{environment, install as installed, link, thread};
use super::*;
use crate::{
    system_mcp::events::{roleplay_eval::teammate, tests as events},
    variables::sealed,
};
use std::sync::{Arc, Mutex};

const NOTE_TEXT: &str = "The export works for every customer.";

fn chosen(reason: &str, replaced_by: Option<Uuid>, listed: bool) -> Value {
    let mut values = json!({
        REASON: {REASON: {"selected_option": {"value": reason}}},
        NOTE: {NOTE: {"value": NOTE_TEXT}},
    });
    if listed {
        let option = replaced_by.map(|id| json!({"value": id}));
        values[REPLACED_BY] = json!({REPLACED_BY: {"selected_option": option}});
    }
    values
}

#[test]
fn the_payload_is_the_one_studio_sends() {
    let other = Uuid::new_v4();
    let note = NOTE_TEXT;
    assert_eq!(
        payload(&chosen("dropped", Some(other), true)).unwrap(),
        json!({"reason":"dropped","note":note}),
        "a thread chosen before another reason is left out"
    );
    assert_eq!(
        payload(&chosen("replaced", Some(other), true)).unwrap(),
        json!({"reason":"replaced","note":note,"replacedBy":other})
    );
    assert_eq!(
        payload(&chosen("replaced", None, true)).unwrap_err().0,
        REPLACED_BY
    );
    // Slack shows an error only on a field the form has.
    assert_eq!(
        payload(&chosen("replaced", None, false)).unwrap_err().0,
        REASON
    );
}

async fn answer(response: Response) -> anyhow::Result<Value> {
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
    Ok(serde_json::from_slice(&body)?)
}

/// Every place in Slack opens the same form, each reason is saved with its note, and a refusal
/// stays in the form.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_closing_from_slack_asks_why() -> anyhow::Result<()> {
    environment();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    // SAFETY: isolated database tests run in a separate process.
    unsafe {
        std::env::set_var(
            "STUDIO_SLACK_API_URL",
            format!("http://{}", listener.local_addr()?),
        );
        std::env::set_var(
            "STUDIO_SECRETS_KEYS",
            "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        );
    };
    let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let seen = calls.clone();
    // Slack refuses a view update that holds this text.
    let refused: Arc<Mutex<Option<&str>>> = Arc::default();
    let refuse = refused.clone();
    let stub = axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let conflict = uri.path() == "/views.update"
            && refuse
                .lock()
                .unwrap()
                .is_some_and(|text| body.contains(text));
        seen.lock().unwrap().push((uri.path().to_owned(), body));
        let reply = json!({"ok":true,"user":{"team_id":"T1"},"channel":"C1","ts":"9.000100",
            "view":{"id":"V1","hash":"H2"}});
        let reply = if conflict {
            json!({"ok":false,"error":"hash_conflict"})
        } else {
            reply
        };
        async move { Json(reply) }
    });
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });
    studio_db::test_util::isolated("slack_close_form", |pool| async move {
        sealed::register(&pool);
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = teammate(&state, &ana, "Bob").await?;
        // Bob reads and comments, and owns no thread here.
        let reader = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Reader',ARRAY['read','comment'])")
            .bind(reader).bind(ana.org_id).execute(&pool).await?;
        sqlx::query("DELETE FROM authz_grants WHERE subject_id=$1")
            .bind(bob.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(Uuid::new_v4()).bind(bob.org_id).bind(bob.project_id).bind(bob.actor_id).bind(reader).execute(&pool).await?;
        let install = installed(&pool, &ana).await?;
        let token = sealed::store(install.id, Uuid::new_v4(), "xoxb-test").await?;
        sqlx::query("UPDATE chat_installs SET token_reference=$2 WHERE id=$1")
            .bind(install.id).bind(token).execute(&pool).await?;
        link(&pool, &install, "U1", &ana).await?;
        link(&pool, &install, "U2", &bob).await?;
        let newer = thread(&state, &ana, "The newer thread").await?;

        let panel = |thread: Uuid| json!({"team":{"id":"T1"},"trigger_id":"TR",
            "actions":[{"action_id":crate::chat::slack::FLEXPANE_THREAD_CLOSE_ACTION_ID,"value":thread}]});
        let submit = |user: &'static str, view: &Value, view_id: &str, values: Value| {
            let mut view = view.clone();
            view["id"] = json!(view_id);
            view["state"] = json!({"values": values});
            let event = json!({"team":"T1","user":user,"action":FORM,
                "raw":{"team":{"id":"T1"},"trigger_id":"TR2","view":view}});
            let (state, install) = (state.clone(), install.id);
            async move { answer(receive(&state, install, "T1", event).await?).await }
        };
        let state_of = |thread: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (String, Option<String>, Option<Uuid>)>(
                    "SELECT reason,note,replaced_by FROM thread_closures WHERE thread_id=$1 AND state='closed'",
                )
                .bind(thread)
                .fetch_optional(&pool)
                .await
            }
        };

        for (reason, label) in [("finished", "Finished"), ("replaced", "Replaced"), ("dropped", "Dropped")] {
            for place in ["home", "panel", "card"] {
                let target = thread(&state, &ana, &format!("{reason} from {place}")).await?;
                let ts = format!("{}.000100", target.as_u128() % 1_000_000_000);
                let (action, raw) = match place {
                    "home" => (home::blocks::ROW, json!({"team":{"id":"T1"},"trigger_id":"TR",
                        "view":{"type":"home","private_metadata":json!({"connection":ana.id,"project":ana.project_id}).to_string()},
                        "actions":[{"action_id":home::blocks::ROW,"selected_option":{"value":format!("close:t:{target}")}}]})),
                    "panel" => (crate::chat::slack::FLEXPANE_THREAD_CLOSE_ACTION_ID, panel(target)),
                    _ => {
                        let token = Uuid::new_v4();
                        sqlx::query("INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread,notice_card,external) VALUES($1,$2,'T1',$3,$4,$5,ARRAY[$5],'C1','1.1',$6,true)")
                            .bind(ana.org_id).bind(install.id).bind(target.to_string()).bind(target).bind(ana.actor_id)
                            .bind(json!({"ts":ts,"lifecycle":{"token":token,"stage":"completed","title":"Export"}}))
                            .execute(&pool).await?;
                        (review::CLOSE, json!({"team":{"id":"T1"},"trigger_id":"TR","channel":{"id":"C1"},
                            "message":{"ts":ts},"actions":[{"action_id":review::CLOSE,"value":token}]}))
                    }
                };
                assert!(opens(action, &raw), "{place}");
                let view = load(&state, &install, "U1", action, &raw).await?;
                let blocks = view["blocks"].as_array().expect("a form");
                let why = blocks.iter().find(|b| b["block_id"] == REASON).expect("reasons");
                assert_eq!(why["element"]["initial_option"]["value"], "finished");
                assert_eq!(why["element"]["options"].as_array().map(Vec::len), Some(3));
                assert!(!blocks.iter().any(|b| b["block_id"] == REPLACED_BY));

                let replaced = reason == "replaced";
                if replaced {
                    // Choosing Replaced adds the list; saving with no thread chosen is refused.
                    calls.lock().unwrap().clear();
                    let mut open = view.clone();
                    open["id"] = json!("V1");
                    open["hash"] = json!("H1");
                    let choice = |value: &str| json!({"team":{"id":"T1"},"view":open,
                        "actions":[{"action_id":REASON,"selected_option":{"value":value}}]});
                    let updates = || -> Vec<Value> {
                        std::mem::take(&mut *calls.lock().unwrap()).iter()
                            .filter(|(path, _)| path == "/views.update")
                            .map(|(_, body)| serde_json::from_str(body).expect("JSON"))
                            .collect()
                    };
                    choose_reason(&state, &install, "U1", &choice("replaced")).await?;
                    let sent = updates();
                    assert_eq!(sent.len(), 2);
                    assert_eq!(sent[0]["hash"], "H1");
                    assert!(sent[0]["view"]["blocks"][3].to_string().contains(LOADING));
                    assert_eq!(sent[1]["hash"], "H2", "the list replaces only the loading form");
                    let list = &sent[1]["view"]["blocks"][3];
                    assert_eq!(list["block_id"], REPLACED_BY);
                    let list = list.to_string();
                    assert!(list.contains(&newer.to_string()) && list.contains("The newer thread"));
                    assert!(!list.contains(&target.to_string()));

                    // A list Slack refuses says so instead of loading forever.
                    *refused.lock().unwrap() = Some("static_select");
                    choose_reason(&state, &install, "U1", &choice("replaced")).await?;
                    let sent = updates();
                    assert_eq!(sent.len(), 3);
                    assert!(sent[2]["view"]["blocks"][3].to_string().contains(NOT_LISTED));

                    // Another reason updates the form with no list in it, also when the form
                    // changed since the click, so a list still loading finds an old hash.
                    *refused.lock().unwrap() = Some("\"hash\"");
                    choose_reason(&state, &install, "U1", &choice("dropped")).await?;
                    *refused.lock().unwrap() = None;
                    let sent = updates();
                    assert_eq!(sent.len(), 2);
                    assert!(sent[1]["hash"].is_null());
                    assert!(!sent[1].to_string().contains(REPLACED_BY));

                    let refused = submit("U1", &view, "VR", chosen(reason, None, true)).await?;
                    assert_eq!(refused["response_action"], "errors");
                    assert!(refused["errors"][REPLACED_BY].is_string(), "{refused}");
                    assert!(state_of(target).await?.is_none());
                }
                let view_id = format!("V-{reason}-{place}");
                let values = chosen(reason, replaced.then_some(newer), replaced);
                calls.lock().unwrap().clear();
                let saved = submit("U1", &view, &view_id, values.clone()).await?;
                assert_eq!(saved, json!({"response_action":"clear"}), "{reason} from {place}");
                let expected = (reason.to_owned(), Some(NOTE_TEXT.to_owned()), replaced.then_some(newer));
                assert_eq!(state_of(target).await?, Some(expected.clone()));
                let entry: Value = sqlx::query_scalar(
                    "SELECT data FROM thread_activity WHERE thread_id=$1 AND kind='outcome' AND data->>'state'='closed'",
                )
                .bind(target).fetch_one(&pool).await?;
                assert_eq!((&entry["closedAs"], &entry["reason"]), (&json!(reason), &json!(NOTE_TEXT)));

                // The place it was closed from shows it.
                let shown = match place {
                    "panel" => Some("/entity.presentDetails"),
                    "card" => Some("/chat.update"),
                    _ => None,
                };
                if let Some(method) = shown {
                    let mut found = false;
                    for _ in 0..100 {
                        found = calls.lock().unwrap().iter()
                            .any(|(path, body)| path == method && body.contains(label));
                        if found {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                    assert!(found, "{method} does not say {label}: {:?}", calls.lock().unwrap());
                }

                // Somebody else's form for the same thread: the first close stands.
                let late = submit("U1", &view, "V-late", chosen("dropped", None, false)).await?;
                assert!(late["errors"][REASON].as_str().is_some_and(|e| e.contains("already closed")), "{late}");
                assert_eq!(state_of(target).await?, Some(expected));
            }
        }

        // A person without permission gets the reason instead of the form, and a form cannot be
        // submitted around it.
        let target = thread(&state, &ana, "Not Bob's").await?;
        let action = crate::chat::slack::FLEXPANE_THREAD_CLOSE_ACTION_ID;
        let refused = load(&state, &install, "U2", action, &panel(target)).await?;
        assert!(refused.to_string().contains(lifecycle::NOT_ALLOWED), "{refused}");
        assert!(refused["callback_id"].is_null());
        let mut forged = load(&state, &install, "U1", action, &panel(target)).await?;
        let metadata = forged["private_metadata"].as_str().expect("metadata");
        let mut metadata: Value = serde_json::from_str(metadata)?;
        metadata["user"] = json!("U2");
        metadata["connection"] = json!(bob.id);
        forged["private_metadata"] = json!(metadata.to_string());
        let refused = submit("U2", &forged, "V-bob", chosen("finished", None, false)).await?;
        assert_eq!(refused["errors"][REASON], lifecycle::NOT_ALLOWED);
        assert!(state_of(target).await?.is_none());
        Ok(())
    })
    .await?;
    server.abort();
    Ok(())
}
