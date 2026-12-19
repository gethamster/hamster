//! Delivery questions are their own message under the status card (older cards carry
//! them on the card itself). Slack carries an option index only. Resolve its text from
//! the unanswered question in Studio.
use super::*;
use adam_channel_slack::card::{ActionsChild, ButtonElement, CardChild, CardElement};

pub(super) const CLOSED: &str =
    "This question is no longer open for you. Your answer was not sent.";
pub(super) const TYPE: &str = "hamster_write_answer";
const CHOICES: [&str; 4] = [
    "hamster_answer_0",
    "hamster_answer_1",
    "hamster_answer_2",
    "hamster_answer_3",
];

pub(super) fn index(key: &str) -> Option<usize> {
    CHOICES.iter().position(|k| *k == key)
}

fn parts(text: &str) -> (String, Vec<&str>) {
    let mut body = Vec::new();
    let mut choices = vec![];
    for line in text.lines() {
        let line = line.trim();
        if choices.is_empty()
            && !body.is_empty()
            && let Some(answers) = line
                .strip_prefix("Answers:")
                .or_else(|| line.strip_prefix("Options:"))
        {
            let options: Vec<_> = answers.split(" · ").map(str::trim).collect();
            if (2..=CHOICES.len()).contains(&options.len())
                && options.iter().all(|v| {
                    !v.is_empty()
                        && v.encode_utf16().count() <= 75
                        && system_secret_redact::redact_secrets(v).as_ref() == *v
                })
            {
                choices = options;
                continue;
            }
        }
        if !line.is_empty() {
            body.push(line);
        }
    }
    (body.join("\n\n"), choices)
}

// Keep the complete question in the private form, including choices that
// would exceed Slack's button limits. Never put a long label on a control.
/// A part of the question in the answer form. Text with a link to this Studio (`origin`) is
/// Slack mrkdwn so the link works; anything else stays plain text, as before.
fn detail_section(text: &str, origin: &str) -> Value {
    let linked = crate::chat::Provider::Slack.escape_keeping_studio_links(text, Some(origin));
    if linked == crate::chat::Provider::Slack.escape(text) {
        return section(text);
    }
    json!({"type":"section","text":{"type":"mrkdwn","text":linked,"verbatim":true}})
}

fn question_detail(text: &str) -> String {
    text.lines()
        .map(|line| {
            let Some(answers) = line
                .strip_prefix("Answers:")
                .or_else(|| line.strip_prefix("Options:"))
            else {
                return line.to_owned();
            };
            answers
                .split(" · ")
                .map(|answer| format!("• {}", answer.trim()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Keep the shared timeline and title. Details that require Studio get a small
/// secondary link. A question with an ID can be answered entirely in Slack.
pub(in crate::chat) fn render(install: &Install, data: &Value, card: &mut CardElement) -> bool {
    if install.app_version < super::super::MANIFEST_VERSION_ACTIONS {
        return false;
    }
    let question = &data["questions"][0];
    if let Some((key, text)) = id(&question["id"]).zip(word(&question["question"])) {
        // The answer controls replace the fallback link on this message.
        card.children
            .retain(|c| !matches!(c, CardChild::Link { .. }));
        let questions = data["questions"].as_array().unwrap();
        let (body, choices) = parts(text);
        let simple = questions.len() == 1
            && body.encode_utf16().count() <= 1000
            && install.provider.escape(&body).encode_utf16().count() <= 1750
            && !body
                .lines()
                .any(|l| l.starts_with("Answers:") || l.starts_with("Options:"));
        let body = if simple {
            body
        } else if questions.len() > 1 {
            format!("{} questions need answers", questions.len())
        } else {
            "Review the question and its choices privately.".to_owned()
        };
        if let Some(CardChild::Text { content, .. }) = card.children.first_mut() {
            content.truncate(content.find('\n').unwrap_or(content.len()));
            content.push('\n');
            let origin = word(&data["studioUrl"]).and_then(crate::chat::Provider::studio_origin);
            content.push_str(
                &install
                    .provider
                    .escape_keeping_studio_links(&cut(&body, 2300), origin.as_deref()),
            );
        }
        let make = |action: &str, label: &str| {
            ActionsChild::Button(ButtonElement {
                id: action.into(),
                label: label.into(),
                value: Some(key.to_string()),
                style: None,
                visible_to: None,
            })
        };
        if questions.len() > 1 {
            let buttons = questions
                .iter()
                .filter_map(|q| id(&q["id"]))
                .enumerate()
                .map(|(i, key)| {
                    ActionsChild::Button(ButtonElement {
                        id: TYPE.into(),
                        label: format!("Answer question {}", i + 1),
                        value: Some(key.to_string()),
                        style: None,
                        visible_to: None,
                    })
                });
            for (i, button) in buttons.take(45).enumerate() {
                card.children.insert(
                    i + 1,
                    CardChild::Actions {
                        children: vec![button],
                    },
                );
            }
            if questions.len() > 45
                && let Some(url) = word(&data["studioUrl"])
            {
                card.children.push(CardChild::Link {
                    url: url.to_owned(),
                    label: "All questions".into(),
                });
            }
        } else {
            let mut answers = Vec::new();
            if simple {
                answers.extend(
                    choices
                        .into_iter()
                        .enumerate()
                        .map(|(i, v)| make(CHOICES[i], v)),
                );
            }
            answers.push(make(
                TYPE,
                if simple {
                    "Write an answer"
                } else {
                    "Review and answer"
                },
            ));
            card.children
                .insert(1, CardChild::Actions { children: answers });
        }
        return true;
    }
    false
}

#[derive(Serialize, Deserialize)]
pub(super) struct Target {
    question: Uuid,
    channel: String,
    ts: String,
}

impl Target {
    pub(super) fn from_click(raw: &Value) -> AppResult<Self> {
        Ok(Self {
            question: id(&raw["actions"][0]["value"]).ok_or(AppError::Forbidden)?,
            channel: word(&raw["channel"]["id"])
                .ok_or(AppError::Forbidden)?
                .into(),
            ts: word(&raw["message"]["ts"])
                .ok_or(AppError::Forbidden)?
                .into(),
        })
    }

    async fn current(
        &self,
        state: &AppState,
        install: Uuid,
        user: &str,
        connection: Uuid,
    ) -> AppResult<(Grant, Uuid, String)> {
        let (thread,project,text):(Uuid,Uuid,String)=sqlx::query_as(
          "SELECT t.resource_id,r.project_id,q.question FROM intelligence_channel_threads t
           JOIN resources r ON r.id=t.resource_id AND r.org_id=t.org_id
           JOIN team_questions q ON q.thread_id=t.resource_id AND t.notice_card->'questions' @> jsonb_build_array(q.id)
           JOIN team_work w ON w.thread_id=q.thread_id AND w.state NOT IN ('stopped','failed','completed')
           JOIN chat_links l ON l.install_id=t.connection_id AND l.actor_id=q.respondent_id
           WHERE t.connection_id=$1 AND t.origin_channel=$2 AND $3 IN (t.notice_card->>'ts', t.notice_card->'asked'->>'ts')
             AND q.id=$4 AND q.answer IS NULL AND l.external_user_id=$5
             AND l.connection_id=$6 AND l.revoked_at IS NULL")
            .bind(install).bind(&self.channel).bind(&self.ts).bind(self.question).bind(user).bind(connection)
            .fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
        let grant = grant(state, install, user, project, connection).await?;
        for permission in ["read", "comment"] {
            state
                .authz
                .check(grant.actor_id, grant.org_id, thread, permission)
                .await?;
        }
        Ok((grant, thread, text))
    }

    pub(super) async fn form(
        self,
        state: &AppState,
        install: &Install,
        user: &str,
        connection: Uuid,
    ) -> AppResult<Value> {
        let (_, _, text) = self.current(state, install.id, user, connection).await?;
        let origin = state.config.origin();
        let mut blocks: Vec<_> = question_detail(&text)
            .chars()
            .collect::<Vec<_>>()
            .chunks(1400)
            .map(|chunk| detail_section(&chunk.iter().collect::<String>(), origin))
            .collect();
        blocks.push(input("Your answer",json!({"type":"plain_text_input","action_id":"answer","multiline":true,"max_length":2400}),false));
        modal(
            Form {
                user: user.to_owned(),
                connection,
                request: Request::Answer(self),
            },
            "Answer question",
            "Send answer",
            blocks,
        )
    }

    pub(super) async fn validate(
        &self,
        state: &AppState,
        install: Uuid,
        user: &str,
        connection: Uuid,
        values: &Value,
    ) -> AppResult<Fields> {
        let Some(answer) = word(&values["answer"]["answer"]["value"]) else {
            return Ok(Err(("answer", "Enter your answer.")));
        };
        match self.current(state, install, user, connection).await {
            Ok(_) => Ok(Ok(json!({"answer":answer}))),
            Err(AppError::Forbidden | AppError::NotFound | AppError::Unauthorized) => {
                Ok(Err(("answer", CLOSED)))
            }
            Err(e) => Err(e),
        }
    }

    pub(super) async fn submit(
        &self,
        state: &AppState,
        install: &Install,
        user: &str,
        connection: Uuid,
        event_id: &str,
        fields: &Value,
    ) -> AppResult<bool> {
        let result = self
            .answer(state, install, user, connection, event_id, fields)
            .await;
        match result {
            Ok(()) => Ok(true),
            Err(AppError::NotFound | AppError::Conflict(_)) => {
                super::super::post_direct(&install.token, user, CLOSED).await?;
                Ok(true)
            }
            Err(AppError::Forbidden | AppError::Unauthorized | AppError::Invalid(_)) => {
                super::super::post_direct(&install.token,user,"Hamster couldn't use that answer. Check that the question is still open and assigned to you.").await?;
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }

    async fn answer(
        &self,
        state: &AppState,
        install: &Install,
        user: &str,
        connection: Uuid,
        event_id: &str,
        fields: &Value,
    ) -> AppResult<()> {
        let (grant, thread, text) = self.current(state, install.id, user, connection).await?;
        let answer = if let Some(i) = fields["index"].as_u64() {
            parts(&text).1.get(i as usize).copied()
        } else {
            word(&fields["answer"])
        }
        .ok_or(AppError::Forbidden)?;
        worker::run(
            state,
            &grant,
            "team.answer",
            json!({"threadId":thread,"questionId":self.question,
            "operationId":format!("chat:{event_id}"),"answer":answer}),
        )
        .await?;
        // The normal answered event edits this same card, including when a
        // teammate answered from Studio while the modal was open.
        sqlx::query("UPDATE intelligence_channel_threads SET open_question=NULL WHERE connection_id=$1 AND resource_id=$2 AND open_question=$3")
            .bind(install.id).bind(thread).bind(self.question).execute(&state.pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{Provider, notice, slack};
    #[test]
    fn the_answer_form_keeps_a_studio_link_and_plain_text_otherwise() {
        let origin = "https://acme.example";
        let linked = super::detail_section(
            "Fix it in [the project's Source settings](https://acme.example/#settings/projects/p/source).",
            origin,
        );
        assert_eq!(linked["text"]["type"], "mrkdwn");
        assert_eq!(
            linked["text"]["text"],
            "Fix it in <https://acme.example/#settings/projects/p/source|the project's Source settings>."
        );
        let plain = super::detail_section("See [x](https://elsewhere.example/a) *now*", origin);
        assert_eq!(plain["text"]["type"], "plain_text");
    }

    #[test]
    fn big_or_multiple_questions_use_private_forms_with_complete_options() {
        let install = Install {
            id: Uuid::new_v4(),
            provider: Provider::Slack,
            token: "unused".into(),
            app_user_id: "BOT".into(),
            project_id: None,
            app_version: slack::MANIFEST_VERSION_ACTIONS,
            managed: true,
        };
        let question = |text: String| json!({"id":Uuid::new_v4(),"question":text});
        let render_case = |questions: Value| {
            let data = json!({"title":"Delivery","questions":questions});
            let mut card = notice::card(
                Provider::Slack,
                "question",
                &data,
                &notice::CardState::default(),
                None,
                false,
            );
            assert!(render(&install, &data, &mut card));
            json!(slack::card_blocks(&card, install.app_version)).to_string()
        };
        for choices in ["x".repeat(76) + " · no", "a · b · c · d · e".into()] {
            let full = format!("Choose\n\nAnswers: {choices}");
            let one = render_case(json!([question(full.clone())]));
            assert!(
                one.contains("Review and answer") && !one.contains("hamster_answer_0"),
                "{one}"
            );
            assert!(parts(&full).0.contains(&choices));
            assert_eq!(
                question_detail(&full),
                format!("Choose\n\n• {}", choices.replace(" · ", "\n• "))
            );
        }
        let many = render_case(json!([
            question("First?".into()),
            question("Second?".into())
        ]));
        assert!(many.contains("Answer question 1") && many.contains("Answer question 2"));
        assert!(!many.contains("First?") && !many.contains("Second?"));
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_assigned_button_answer_wins_over_a_late_modal() -> anyhow::Result<()> {
    use crate::{chat::Provider, system_mcp::events::tests as events};
    studio_db::test_util::isolated("question_submit",|pool|async move {
        let state=events::state_for(pool.clone()).await?;
        let (owner,editor)=events::decider_and_editor(&state).await?;
        let (thread,conversation,qid)=(Uuid::new_v4(),Uuid::new_v4(),Uuid::new_v4());
        let install=Install{id:Uuid::new_v4(),provider:Provider::Slack,token:"unused".into(),
            app_user_id:"BOT".into(),project_id:Some(owner.project_id),app_version:super::super::MANIFEST_VERSION_ACTIONS,managed:true};
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,project_id)
                VALUES($1,$2,'slack','T1','BOT','unused',$3)").bind(install.id).bind(owner.org_id).bind(owner.project_id).execute(&pool).await?;
        for (user, grant) in [("U1", &owner), ("U2", &editor)] {
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
                    .bind(Uuid::new_v4()).bind(install.id).bind(user).bind(grant.actor_id).bind(grant.id).execute(&pool).await?;
        }
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).bind(conversation).execute(&pool).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Delivery','Question')")
            .bind(thread).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,isolated,application_id) VALUES($1,$2,$3,$4,$5,true,'system-agent')")
            .bind(conversation).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).bind(format!("team:{thread}")).execute(&pool).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','ready')")
            .bind(thread).bind(owner.org_id).bind(owner.project_id).bind(conversation).bind(owner.actor_id).bind(owner.id).execute(&pool).await?;
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask',$3,$4)")
            .bind(qid).bind(thread).bind("Which?\n\nAnswers: A · B").bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,origin_channel,origin_thread,notice_card,open_question)
            VALUES($1,$2,'T1','C1:1.1',$3,$4,ARRAY[$4],'C1','1.1',$5,$6)")
            .bind(owner.org_id).bind(install.id).bind(thread).bind(owner.actor_id).bind(json!({"ts":"1.2","questions":[qid]})).bind(qid).execute(&pool).await?;
        let raw=json!({"type":"block_actions","team":{"id":"T1"},"user":{"id":"U1"},"channel":{"id":"C1"},"message":{"ts":"1.2"},"actions":[{"action_id":CHOICES[1],"value":qid,"action_ts":"100.2"}]});
        assert!(load(&state,&install,"U2",TYPE,&raw).await.is_err());
        let mut stale=load(&state,&install,"U1",TYPE,&raw).await?;
        assert!(stale["blocks"][0]["text"]["text"].as_str().unwrap().contains("• A\n• B"));
        stale["id"]=json!("V2");
        stale["state"]=json!({"values":{"answer":{"answer":{"value":"Late answer"}}}});
        for _ in 0..2 {
            let (_,event)=interaction(raw.clone()).unwrap();
            assert_eq!(receive(&state,install.id,"T1",event).await?.status(),StatusCode::OK);
        }
        let events:Vec<Value>=sqlx::query_scalar("SELECT envelope FROM chat_events").fetch_all(&pool).await?;
        assert_eq!(events.len(),1);
        let form:Form=serde_json::from_value(events[0]["form"].clone())?;
        let Request::Answer(target)=form.request else {panic!("expected answer")};
        target.answer(&state,&install,"U1",owner.id,"choice:100.2:U1",&events[0]["fields"]).await?;
        let response=enqueue(&state,install.id,"U1",&stale).await?;
        let body=axum::body::to_bytes(response.into_body(),4096).await?;
        assert_eq!(serde_json::from_slice::<Value>(&body)?["errors"]["answer"],CLOSED);
        let result:(String,Uuid,i64)=sqlx::query_as("SELECT answer,answered_by,(SELECT count(*) FROM chat_events) FROM team_questions WHERE id=$1")
            .bind(qid).fetch_one(&pool).await?;
        assert_eq!(result,("B".into(),owner.actor_id,1));
        Ok(())
    }).await
}
