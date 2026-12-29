//! Presses on the "What's waiting on me?" table in Slack: from the button Slack was sent to the
//! decision Studio keeps, and what Slack is sent back.
use super::slack_fixture::{Member, on_large_stack, with_linked_member};
use super::*;
use crate::{
    chat::slack::views,
    integrations::conversations::fake_harness::Environment,
    source::changes::git_fixture::{commit, git, http_fixture},
    system_mcp::events::tests::{knowledge, propose},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering::Relaxed},
};

/// The Slack workspace: what it was sent, whether it calls the person a guest, and which
/// calls it refuses.
#[derive(Clone, Default)]
struct Slack {
    sent: Arc<Mutex<Vec<(String, Value)>>>,
    guest: Arc<AtomicBool>,
    refuses: Arc<Mutex<Option<&'static str>>>,
}

impl Slack {
    fn router(&self) -> axum::Router {
        let slack = self.clone();
        axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let slack = slack.clone();
            async move {
                let mut sent = serde_json::from_str::<Value>(&body).unwrap_or_else(|_| {
                    url::form_urlencoded::parse(body.as_bytes())
                        .map(|(key, value)| (key.into_owned(), json!(value)))
                        .collect::<serde_json::Map<_, _>>()
                        .into()
                });
                if let Some(blocks) = sent["blocks"].as_str() {
                    sent["blocks"] = serde_json::from_str(blocks).expect("blocks are JSON");
                }
                println!("{} {sent}", uri.path());
                slack
                    .sent
                    .lock()
                    .unwrap()
                    .push((uri.path().to_owned(), sent));
                let refuses = *slack.refuses.lock().unwrap();
                if refuses.is_some_and(|call| uri.path().starts_with(call)) {
                    return axum::Json(json!({"ok":false,"error":"fatal_error"}));
                }
                let guest = slack.guest.load(Relaxed);
                axum::Json(json!({"ok":true,"channel":"D_MEMBER","ts":"1.1",
                    "user":{"id":"U_MEMBER","team_id":"T_TEST","is_restricted":guest},
                    "view":{"id":"V_OPEN","hash":"1"}}))
            }
        })
    }

    /// The tables Slack was asked to show since the last look, and the replies it was sent, each
    /// in the table's thread.
    fn since(&self) -> (Vec<Vec<Value>>, Vec<String>) {
        let (mut tables, mut replies) = (Vec::new(), Vec::new());
        for (path, sent) in self.sent.lock().unwrap().drain(..) {
            if path == "/chat.update" {
                tables.push(sent["blocks"].as_array().cloned().unwrap_or_default());
            } else if path.starts_with("/chat.post") {
                assert_eq!(
                    (&sent["channel"], &sent["thread_ts"]),
                    (&json!("D_MEMBER"), &json!("1.0"))
                );
                let text = ["markdown_text", "text"]
                    .iter()
                    .find_map(|key| sent[key].as_str());
                replies.push(text.unwrap_or_default().to_owned());
            }
        }
        (tables, replies)
    }
}

struct World {
    member: Member,
    slack: Slack,
    install: Install,
    repo: std::path::PathBuf,
    proposals: Vec<Uuid>,
    changes: Vec<Uuid>,
    /// The table as it was posted.
    posted: Vec<Value>,
}

impl World {
    /// Presses the control for `id` on a message that shows `blocks`, as Slack sends it.
    async fn press(&self, blocks: &[Value], id: Uuid) -> anyhow::Result<()> {
        self.press_on(blocks, control(blocks, id).expect("a control for it"))
            .await
    }

    async fn press_on(&self, blocks: &[Value], action: Value) -> anyhow::Result<()> {
        self.press_in("D_MEMBER", blocks, action).await
    }

    async fn press_in(
        &self,
        channel: &str,
        blocks: &[Value],
        mut action: Value,
    ) -> anyhow::Result<()> {
        action["action_ts"] = json!(Uuid::new_v4().to_string());
        let (event, envelope) = self.sends(
            json!({"type":"block_actions","trigger_id":"trigger","channel":{"id":channel},
            "actions":[action],"message":{"ts":"1.1","thread_ts":"1.0","blocks":blocks}}),
        );
        let state = &self.member.state;
        if let Some(click) = ChiefCardActionClick::of(&envelope) {
            Box::pin(chief_card_action_click(state, &self.install, click, &event)).await?;
        } else {
            views::receive(state, self.member.install, "T_TEST", envelope).await?;
        }
        Ok(())
    }

    fn sends(&self, mut payload: Value) -> (String, Value) {
        payload["team"] = json!({"id":"T_TEST"});
        payload["user"] = json!({"id":"U_MEMBER","team_id":"T_TEST"});
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &payload.to_string())
            .finish();
        crate::chat::slack::action(body.as_bytes()).expect("an interaction")
    }

    /// The window a press opened, once it has loaded.
    async fn window(&self) -> anyhow::Result<Value> {
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let mut sent = self.slack.sent.lock().unwrap();
            let shown = sent.iter().rev().find_map(|(path, sent)| {
                let view = path.starts_with("/views.").then_some(&sent["view"])?;
                let view = match view.as_str() {
                    Some(text) => serde_json::from_str(text).expect("a view is JSON"),
                    None => view.clone(),
                };
                (!view.to_string().contains("Checking your access")).then_some(view)
            });
            if let Some(view) = shown {
                sent.retain(|(path, _)| !path.starts_with("/views."));
                return Ok(view);
            }
        }
        anyhow::bail!("no window opened; Slack was sent {:?}", self.slack.since())
    }

    /// Submits the window, and names the event that queued.
    async fn submit(&self, window: &Value) -> anyhow::Result<String> {
        let mut view = window.clone();
        view["id"] = json!(Uuid::new_v4().to_string());
        view["state"] = json!({"values":{}});
        let (_, envelope) = self.sends(json!({"type":"view_submission","view":view}));
        let state = &self.member.state;
        views::receive(state, self.member.install, "T_TEST", envelope).await?;
        Ok(format!("view:{}", view["id"].as_str().expect("its id")))
    }

    /// Runs a queued event as the worker does, and says whether it did anything.
    async fn run(&self, event: &str) -> anyhow::Result<bool> {
        let saved = sqlx::query_scalar("SELECT envelope FROM chat_events WHERE event_id=$1")
            .bind(event)
            .fetch_one(&self.member.pool)
            .await?;
        let state = &self.member.state;
        Ok(Box::pin(views::submit(state, &self.install, event, &saved)).await?)
    }

    async fn confirm(&self, window: &Value) -> anyhow::Result<()> {
        let event = self.submit(window).await?;
        anyhow::ensure!(self.run(&event).await?);
        Ok(())
    }

    /// Presses Approve on the row for `id` and confirms the window it opens.
    async fn approve(&self, blocks: &[Value], id: Uuid) -> anyhow::Result<()> {
        self.press(blocks, id).await?;
        self.confirm(&self.window().await?).await
    }

    /// The one reply under the table, when nothing was edited.
    fn replied(&self) -> String {
        let (tables, mut replies) = self.slack.since();
        assert_eq!((tables, replies.len()), (Vec::new(), 1), "{replies:?}");
        replies.remove(0)
    }

    /// The one edit a press made, when nothing else was said.
    fn edited(&self) -> Vec<Value> {
        let (mut tables, replies) = self.slack.since();
        assert_eq!((tables.len(), replies), (1, Vec::<String>::new()));
        tables.remove(0)
    }

    /// The state, who approved it, and how many approvals were recorded.
    async fn change(&self, id: Uuid) -> anyhow::Result<(String, Option<Uuid>, i64)> {
        Ok(sqlx::query_as("SELECT state,approved_by,(SELECT count(*) FROM audit_events WHERE action='source.approve' AND data->>'submissionId'=source_submissions.id::text) FROM source_submissions WHERE id=$1")
            .bind(id).fetch_one(&self.member.pool).await?)
    }

    async fn acceptances(&self, id: Uuid) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM knowledge_file_acceptances WHERE file_id=$1 AND action='accept'",
        )
        .bind(id)
        .fetch_one(&self.member.pool)
        .await?)
    }

    /// Another commit lands on the change's branch, and the change follows it.
    async fn moves(&self, index: usize) -> anyhow::Result<String> {
        let branch = format!("change-{index}");
        git(&self.repo, &["checkout", "-q", &branch])?;
        let head = commit(&self.repo, &format!("{branch} again"))?;
        let tree = git(&self.repo, &["rev-parse", "HEAD^{tree}"])?;
        git(&self.repo, &["checkout", "-q", "scratch"])?;
        sqlx::query("UPDATE source_submissions SET head_sha=$2,tree_sha=$3 WHERE id=$1")
            .bind(self.changes[index])
            .bind(&head)
            .bind(tree)
            .execute(&self.member.pool)
            .await?;
        Ok(head)
    }

    /// Main changes the file every branch changes, so none of them merges any more.
    fn main_moves(&self) -> anyhow::Result<()> {
        git(&self.repo, &["checkout", "-q", "main"])?;
        commit(&self.repo, "main edit")?;
        git(&self.repo, &["checkout", "-q", "scratch"])?;
        Ok(())
    }
}

/// What a press on the control for `id` sends: the menu with that option chosen, or the button.
fn control(blocks: &[Value], id: Uuid) -> Option<Value> {
    let holder = blocks.iter().find(|block| block["type"] == "actions")?;
    holder["elements"].as_array()?.iter().find_map(|element| {
        let mut action = element.clone();
        action["block_id"] = holder["block_id"].clone();
        match element["options"].as_array() {
            Some(options) => {
                let chosen = options
                    .iter()
                    .find(|o| o["value"].to_string().contains(&id.to_string()))?;
                action["selected_option"] = chosen.clone();
                Some(action)
            }
            None => element["value"]
                .to_string()
                .contains(&id.to_string())
                .then_some(action),
        }
    })
}

/// The last cell of the row for `title`.
fn cell(blocks: &[Value], title: &str) -> String {
    let table = blocks
        .iter()
        .find(|b| b["type"] == "table")
        .expect("a table");
    let rows = table["rows"].as_array().expect("rows");
    let row = rows
        .iter()
        .find(|row| row[1].to_string().contains(title))
        .expect("its row");
    row[2]["text"].as_str().unwrap_or_default().to_owned()
}

fn heading(blocks: &[Value]) -> &str {
    blocks[0]["text"]["text"].as_str().unwrap_or_default()
}

/// A table that lists `proposals` proposals and `changes` Our Git changes that wait on the member,
/// titled "proposal 0", "change 0" and so on, posted by asking for it.
fn with_table<F, Fut>(
    name: &'static str,
    proposals: usize,
    changes: usize,
    body: F,
) -> anyhow::Result<()>
where
    F: FnOnce(World) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send,
{
    on_large_stack(move || async move {
        let slack = Slack::default();
        with_linked_member(name, slack.router(), move |member| async move {
            let _environment =
                Environment::keys(&["STUDIO_OUR_GIT_MERGE_TOKEN", "SYSTEM_KNOWLEDGE_S3_BUCKET"]);
            // SAFETY: this isolated smoke owns the process's environment and restores it.
            unsafe { std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture") };
            let root = tempfile::tempdir()?;
            let repo = root.path().join("repo");
            std::fs::create_dir(&repo)?;
            git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
            let base = commit(&repo, "original")?;
            git(&repo, &["checkout", "-q", "-b", "scratch"])?;
            let (remote, server, _) =
                http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
            let repository = connect(&member, &remote).await?;
            let mut listed = (Vec::new(), Vec::new());
            for index in 0..proposals {
                let title = format!("proposal {index}");
                listed.0.push(
                    propose(
                        &member.state,
                        &member.grant,
                        &format!("proposal-{index}"),
                        &title,
                    )
                    .await?,
                );
            }
            for index in 0..changes {
                listed.1.push(
                    raise(
                        &member,
                        &repo,
                        repository,
                        &base,
                        &format!("change {index}"),
                    )
                    .await?,
                );
            }
            let mut install = working_reply_tests::test_slack_install();
            install.id = member.install;
            // The same token as the window's, so both read the same kept answers.
            install.token = crate::chat::install(&member.state, member.install)
                .await?
                .expect("the install")
                .token;
            let message = Message {
                user: "U_MEMBER".into(),
                conversation: "D_MEMBER".into(),
                thread: "1.0".into(),
                in_thread: true,
                text: "What's waiting on me?".into(),
                direct: true,
                mention: false,
                mentions_other: false,
                files: Vec::new(),
            };
            let active = ActiveLink {
                link: member.link,
                actor_id: member.actor,
                org_id: member.org,
                connection_id: member.grant.id,
                home_project_id: member.project,
            };
            let shortcut = crate::chat::slack::assistant::StatusShortcut::WaitingOnMe;
            handle_assistant_status_shortcut(
                &member.state,
                &install,
                &message,
                &active,
                None,
                shortcut,
            )
            .await?;
            let posted = slack
                .sent
                .lock()
                .unwrap()
                .drain(..)
                .find(|(path, _)| path == "/chat.postMessage")
                .and_then(|(_, sent)| sent["blocks"].as_array().cloned())
                .expect("the table");
            assert_eq!(
                heading(&posted),
                format!("*Waiting on you ({})*", proposals + changes)
            );
            let (proposals, changes) = listed;
            for id in proposals.iter().chain(&changes) {
                assert!(control(&posted, *id).is_some(), "{posted:?}");
            }
            let world = World {
                member,
                slack,
                install,
                repo,
                proposals,
                changes,
                posted,
            };
            let result = body(world).await;
            server.abort();
            result
        })
        .await
    })
}

/// The project's Our Git repository, served from `remote`.
async fn connect(member: &Member, remote: &str) -> anyhow::Result<Uuid> {
    let repository = Uuid::new_v4();
    let key = repository.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(member.org).bind(member.actor)
        .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key))
        .bind(json!({"remote":remote})).execute(&member.pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)")
        .bind(repository).bind(member.project).execute(&member.pool).await?;
    Ok(repository)
}

/// Points the connected repository at `remote`, and says where it pointed before.
async fn our_git_remote(member: &Member, remote: &str) -> anyhow::Result<String> {
    let mut tx = member.pool.begin().await?;
    let before = sqlx::query_scalar(
        "SELECT public_config->>'remote' FROM provider_connections WHERE library_id='our-git'",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("UPDATE provider_connections SET public_config=$1 WHERE library_id='our-git'")
        .bind(json!({"remote":remote}))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(before)
}

/// A member's change that waits for review, on a branch cut from `base`.
async fn raise(
    member: &Member,
    repo: &std::path::Path,
    repository: Uuid,
    base: &str,
    title: &str,
) -> anyhow::Result<Uuid> {
    let branch = title.replace(' ', "-");
    git(repo, &["checkout", "-q", "-b", &branch, base])?;
    let head = commit(repo, title)?;
    let tree = git(repo, &["rev-parse", "HEAD^{tree}"])?;
    git(repo, &["checkout", "-q", "scratch"])?;
    let (id, thread) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5)")
        .bind(thread).bind(member.org).bind(member.project).bind(member.actor).bind(json!({"title":title}))
        .execute(&member.pool).await?;
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch) VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,$9)")
        .bind(id).bind(member.project).bind(thread).bind(repository).bind(base).bind(head).bind(tree)
        .bind(member.actor).bind(branch).execute(&member.pool).await?;
    Ok(id)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_table_approve_reaches_the_change() -> anyhow::Result<()> {
    with_table("table_approve", 0, 3, |w| async move {
        // The press only asks. Nothing is approved until the window is confirmed.
        w.press(&w.posted, w.changes[0]).await?;
        let window = w.window().await?;
        assert_eq!(window["submit"]["text"], "Approve & merge");
        assert!(window.to_string().contains("change 0"), "{window}");
        assert_eq!(w.change(w.changes[0]).await?, ("pending".into(), None, 0));
        assert_eq!(w.slack.since(), (Vec::new(), Vec::new()));

        w.confirm(&window).await?;
        let reply = w.replied();
        assert!(reply.starts_with("Approved, not merged yet: "), "{reply}");
        assert!(reply.contains(&w.changes[0].to_string()), "{reply}");
        assert_eq!(
            w.change(w.changes[0]).await?,
            ("approved".into(), Some(w.member.actor), 1)
        );

        // The others now conflict with main: held, with no approval. A member who turned
        // direct messages off is still answered.
        w.main_moves()?;
        let mut conn = w.member.pool.acquire().await?;
        crate::system_mcp::events::updates::save_profile(
            &mut conn,
            w.member.org,
            w.member.actor,
            "slack",
            "none",
        )
        .await?;
        drop(conn);
        w.approve(&w.posted, w.changes[1]).await?;
        let reply = w.replied();
        assert!(reply.starts_with("Merge blocked: "), "{reply}");
        assert_eq!(w.change(w.changes[1]).await?, ("held".into(), None, 0));
        Ok(())
    })
}

#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_the_same_approve_twice_settles_once() -> anyhow::Result<()> {
    with_table("table_approve_twice", 0, 1, |w| async move {
        // The only row has a button, not a menu.
        let button = control(&w.posted, w.changes[0]).expect("a button");
        assert_eq!(button["type"], "button");
        w.approve(&w.posted, w.changes[0]).await?;
        let first = w.replied();
        assert!(first.starts_with("Approved, not merged yet: "), "{first}");

        w.press(&w.posted, w.changes[0]).await?;
        let window = w.window().await?;
        let (one, two) = tokio::join!(w.confirm(&window), w.confirm(&window));
        one.and(two)?;
        assert_eq!(w.slack.since(), (Vec::new(), vec![first.clone(), first]));
        let (state, by, _) = w.change(w.changes[0]).await?;
        assert_eq!((state.as_str(), by), ("approved", Some(w.member.actor)));
        Ok(())
    })
}

#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_a_press_on_a_moved_commit_approves_nothing() -> anyhow::Result<()> {
    with_table("table_moved_commit", 0, 2, |w| async move {
        // One moves before the press, the other while its window is open.
        let before = w.moves(0).await?;
        w.press(&w.posted, w.changes[0]).await?;
        let first = w.window().await?;
        w.press(&w.posted, w.changes[1]).await?;
        let second = w.window().await?;
        let during = w.moves(1).await?;
        for (window, id, head) in [
            (first, w.changes[0], before),
            (second, w.changes[1], during),
        ] {
            w.confirm(&window).await?;
            let reply = w.replied();
            assert!(
                reply.starts_with("Hamster couldn't merge this change: ") && reply.contains(&head),
                "{reply}"
            );
            assert_eq!(w.change(id).await?, ("pending".into(), None, 0));
        }
        Ok(())
    })
}

/// A button names one commit, so it never passes off a newer commit's approval as its own.
#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_an_old_button_never_shows_a_newer_approval() -> anyhow::Result<()> {
    with_table("table_newer_approved", 0, 1, |w| async move {
        let head = w.moves(0).await?;
        sqlx::query("UPDATE source_submissions SET state='approved',approved_by=$2,approved_at=now() WHERE id=$1")
            .bind(w.changes[0]).bind(w.member.actor).execute(&w.member.pool).await?;
        w.approve(&w.posted, w.changes[0]).await?;
        let reply = w.replied();
        assert!(
            reply.starts_with("Hamster couldn't merge this change: ") && reply.contains(&head),
            "{reply}"
        );
        assert_eq!(
            w.change(w.changes[0]).await?,
            ("approved".into(), Some(w.member.actor), 0)
        );
        Ok(())
    })
}

/// Both controls stay on one table, and neither press undoes what the other showed.
#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_accept_and_approve_from_one_copy_both_stay() -> anyhow::Result<()> {
    with_table("table_accept_approve", 3, 3, |w| async move {
        let mut shown = w.posted.clone();
        for pair in 0..3 {
            let (proposal, change) = (w.proposals[pair], w.changes[pair]);
            match pair {
                0 => {
                    w.press(&shown, proposal).await?;
                    w.approve(&shown, change).await?;
                }
                1 => {
                    w.approve(&shown, change).await?;
                    w.press(&shown, proposal).await?;
                }
                _ => {
                    let (accept, approve) =
                        tokio::join!(w.press(&shown, proposal), w.approve(&shown, change));
                    accept.and(approve)?;
                }
            }
            let (mut tables, replies) = w.slack.since();
            assert_eq!((tables.len(), replies.len()), (1, 1), "pair {pair}");
            assert!(
                replies[0].starts_with("Approved, not merged yet: "),
                "{replies:?}"
            );
            shown = tables.remove(0);
            for done in 0..=pair {
                assert_eq!(cell(&shown, &format!("proposal {done}")), "Accepted");
            }
            assert_eq!(cell(&shown, &format!("change {pair}")), "Code change");
            assert_eq!(heading(&shown), format!("*Waiting on you ({})*", 5 - pair));
            assert_eq!(w.acceptances(proposal).await?, 1);
            assert_eq!(
                w.change(change).await?,
                ("approved".into(), Some(w.member.actor), 1)
            );
        }
        Ok(())
    })
}

/// A push that lands after the approval and before Hamster reads the change again: the reply
/// says nothing about the newer commit, even when that one is approved too.
#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_a_push_during_the_approval_is_not_called_approved() -> anyhow::Result<()> {
    with_table("table_push_during", 0, 1, |w| async move {
        git(&w.repo, &["checkout", "-q", "-b", "next", "change-0"])?;
        let head = commit(&w.repo, "change 0 again")?;
        git(&w.repo, &["checkout", "-q", "scratch"])?;
        sqlx::raw_sql(&format!(
            "CREATE FUNCTION pushed() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
               UPDATE source_submissions SET head_sha='{head}',source_branch='next' WHERE id=NEW.id; RETURN NULL;
             END $$;
             CREATE TRIGGER pushed AFTER UPDATE OF state ON source_submissions
               FOR EACH ROW WHEN (NEW.state='approved') EXECUTE FUNCTION pushed();"
        ))
        .execute(&w.member.pool)
        .await?;
        w.approve(&w.posted, w.changes[0]).await?;
        let reply = w.replied();
        assert!(
            reply.starts_with("Hamster couldn't confirm the merge. Check the change: "),
            "{reply}"
        );
        assert_eq!(w.change(w.changes[0]).await?.0, "approved");
        Ok(())
    })
}

/// The window shows the change only to a full member, in the direct message the table was sent
/// to, and membership is asked again when it's confirmed.
#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_a_guest_or_a_channel_gets_no_approval() -> anyhow::Result<()> {
    with_table("table_guest", 0, 1, |w| async move {
        let refused = async |channel: &str, said: &str| {
            let action = control(&w.posted, w.changes[0]).expect("a button");
            w.press_in(channel, &w.posted, action).await?;
            let window = w.window().await?;
            let shown = window.to_string();
            assert!(window["submit"].is_null(), "{shown}");
            assert!(shown.contains(said), "{shown}");
            assert!(!shown.contains("change 0"), "{shown}");
            assert_eq!(w.slack.since(), (Vec::new(), Vec::new()));
            anyhow::Ok(())
        };
        refused("C_ROOM", "You can't open this item.").await?;

        w.press(&w.posted, w.changes[0]).await?;
        let window = w.window().await?;
        let denied = async || {
            w.confirm(&window).await?;
            let reply = w.replied();
            assert!(
                reply.starts_with("Hamster couldn't merge this change. Check your access: "),
                "{reply}"
            );
            let untouched = ("pending".into(), None, 0);
            assert_eq!(w.change(w.changes[0]).await?, untouched);
            anyhow::Ok(())
        };
        // Opening it kept Slack's answer that they're a full member. Nothing clears that here.
        w.slack.guest.store(true, Relaxed);
        denied().await?;
        // Slack can't say.
        w.slack.guest.store(false, Relaxed);
        *w.slack.refuses.lock().unwrap() = Some("/users.info");
        denied().await?;
        *w.slack.refuses.lock().unwrap() = None;

        w.slack.guest.store(true, Relaxed);
        let sentence = "Only full members of this Slack workspace can use inline card actions. Open it in Hamster instead.";
        refused("D_MEMBER", sentence).await?;
        Ok(())
    })
}

#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_an_approve_without_the_rights_never_reads_as_done() -> anyhow::Result<()> {
    with_table("table_no_rights", 0, 1, |w| async move {
        // They can still read the change, and no longer merge.
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2")
            .bind(w.member.org)
            .bind(w.member.actor)
            .execute(&w.member.pool)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(w.member.org).bind(w.member.project).bind(w.member.actor).execute(&w.member.pool).await?;
        w.press(&w.posted, w.changes[0]).await?;
        let window = w.window().await?;
        assert!(window.to_string().contains("change 0"), "{window}");
        w.confirm(&window).await?;
        let reply = w.replied();
        assert!(
            reply.starts_with("Hamster couldn't merge this change. Check your access: "),
            "{reply}"
        );

        // Unlinked while the window is open: nothing is done, and nothing is said.
        sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE id=$1")
            .bind(w.member.link)
            .execute(&w.member.pool)
            .await?;
        let event = w.submit(&window).await?;
        assert!(!w.run(&event).await?);
        assert_eq!(w.slack.since(), (Vec::new(), Vec::new()));
        assert_eq!(w.change(w.changes[0]).await?, ("pending".into(), None, 0));
        Ok(())
    })
}

/// Slack refuses the reply once. The retry sends the saved one and approves nothing again.
#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_a_reply_slack_refused_is_sent_on_the_retry() -> anyhow::Result<()> {
    with_table("table_reply_retry", 0, 1, |w| async move {
        w.press(&w.posted, w.changes[0]).await?;
        let event = w.submit(&w.window().await?).await?;
        *w.slack.refuses.lock().unwrap() = Some("/chat.post");
        assert!(w.run(&event).await.is_err());
        *w.slack.refuses.lock().unwrap() = None;
        w.slack.sent.lock().unwrap().clear();
        assert!(w.run(&event).await?);
        let reply = w.replied();
        assert!(reply.starts_with("Approved, not merged yet: "), "{reply}");
        assert_eq!(
            w.change(w.changes[0]).await?,
            ("approved".into(), Some(w.member.actor), 1)
        );
        Ok(())
    })
}

/// The one-change and one-proposal cards share the table's press code, which leaves them alone.
/// The change card's "not found" is a known fault, not wanted behaviour: its Approve and Reject cut
/// the change id short too. Nothing sends that card today, so the table's fix doesn't touch it.
#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_the_single_cards_answer_as_before() -> anyhow::Result<()> {
    with_table("table_single_cards", 1, 1, |w| async move {
        let button = |action: &str, value: String| {
            let button = json!({"type":"button","action_id":action,"block_id":"b1","value":value});
            let link =
                json!({"type":"button","action_id":"open_link","url":"https://studio.example/c"});
            let blocks = vec![
                json!({"type":"section","text":{"type":"mrkdwn","text":"*Show the tax*"}}),
                json!({"type":"actions","block_id":"b1","elements":[button.clone(), link]}),
            ];
            (blocks, button)
        };
        let project = w.member.project;
        let head: String =
            sqlx::query_scalar("SELECT head_sha FROM source_submissions WHERE id=$1")
                .bind(w.changes[0])
                .fetch_one(&w.member.pool)
                .await?;
        for action in [
            crate::chat::slack::CHIEF_CARD_CHANGE_APPROVE_ACTION_ID,
            crate::chat::slack::CHIEF_CARD_CHANGE_REJECT_ACTION_ID,
        ] {
            let (blocks, press) = button(
                action,
                format!("{project}:submission:{}:{head}", w.changes[0]),
            );
            w.press_on(&blocks, press).await?;
            let (tables, replies) = w.slack.since();
            assert!(tables.is_empty(), "{tables:?}");
            assert_eq!(
                replies,
                ["Could not update this change. The requested item was not found."]
            );
        }
        assert_eq!(w.change(w.changes[0]).await?, ("pending".into(), None, 0));

        let read = knowledge(
            &w.member.state,
            &w.member.grant,
            "knowledge.get",
            json!({"id": w.proposals[0]}),
        )
        .await?;
        let revision = read["revision"].as_str().expect("a revision");
        let (blocks, press) = button(
            crate::chat::slack::CHIEF_CARD_DECISION_ACCEPT_ACTION_ID,
            format!("{project}:{}:{revision}", w.proposals[0]),
        );
        w.press_on(&blocks, press.clone()).await?;
        let settled = w.edited();
        assert_eq!(
            settled[0]["text"]["text"],
            "*Show the tax* · ✓ *Accepted* by <@U_MEMBER>"
        );
        w.press_on(&blocks, press).await?;
        let (tables, replies) = w.slack.since();
        assert!(tables.is_empty(), "{tables:?}");
        assert_eq!(
            replies,
            ["Could not record your decision. This proposal is already decided."]
        );
        Ok(())
    })
}

/// A delivery that finished before Chief's reply linked it to the Slack thread still gets its
/// card there: where its change stands, with the link to that change.
#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack and Our Git fixtures"]
fn postgres_a_delivery_finished_before_the_link_shows_its_change() -> anyhow::Result<()> {
    use super::delivery_card_tests::{link, work};
    with_table("finished_delivery_card", 0, 1, |w| async move {
        let thread: Uuid =
            sqlx::query_scalar("SELECT thread_id FROM source_submissions WHERE id=$1")
                .bind(w.changes[0])
                .fetch_one(&w.member.pool)
                .await?;
        work(&w.member, thread, "change 0", "completed").await?;
        // While Git can't be read, no card calls the delivery done: its change waits for review.
        let remote = our_git_remote(&w.member, "http://127.0.0.1:1/repo").await?;
        link(&w.member, &[thread]).await?;
        assert!(
            !w.slack
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|(path, _)| path == "/chat.postMessage")
        );
        our_git_remote(&w.member, &remote).await?;
        link(&w.member, &[thread]).await?;
        link(&w.member, &[thread]).await?;
        let cards: Vec<String> = w
            .slack
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == "/chat.postMessage")
            .map(|(_, sent)| sent["blocks"].to_string())
            .filter(|blocks| blocks.contains("*In review*"))
            .collect();
        assert_eq!(cards.len(), 1, "{cards:?}");
        assert!(
            cards[0].contains("change 0")
                && cards[0].contains("Full change")
                && cards[0].contains(&w.changes[0].to_string()),
            "{cards:?}"
        );
        Ok(())
    })
}

/// Hands one connection on to `to`.
async fn forward(
    mut from: tokio::net::TcpStream,
    to: std::net::SocketAddr,
) -> std::io::Result<(u64, u64)> {
    let mut to = tokio::net::TcpStream::connect(to).await?;
    tokio::io::copy_bidirectional(&mut from, &mut to).await
}

/// Chief's answer goes out before the card, and never waits for the card to read the delivery's
/// change: here Git takes the request and stays silent until the answer is there.
#[test]
#[ignore = "requires TEST_DATABASE_URL and knowledge storage; local Slack, Adam and Our Git fixtures"]
fn postgres_the_answer_never_waits_for_the_deliverys_change() -> anyhow::Result<()> {
    with_table("answer_before_card", 0, 1, |w| async move {
        let m = &w.member;
        let thread: Uuid =
            sqlx::query_scalar("SELECT thread_id FROM source_submissions WHERE id=$1")
                .bind(w.changes[0])
                .fetch_one(&m.pool)
                .await?;
        super::delivery_card_tests::work(m, thread, "change 0", "completed").await?;
        let first = run(
            &m.state,
            &m.grant,
            "chief.start",
            json!({"idempotencyKey":"first","message":"Deliver change 0"}),
        )
        .await?;
        let invocation = Uuid::parse_str(first["invocationId"].as_str().expect("invocation"))?;
        let session: String =
            sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
                .bind(invocation)
                .fetch_one(&m.pool)
                .await?;
        m.harness.emit(
            &session,
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        );
        sqlx::query("INSERT INTO team_delegations(conversation_id,operation_id,request_sha256,thread_id) VALUES($1,'delegate','fixture',$2)")
            .bind(invocation).bind(thread).execute(&m.pool).await?;
        sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id) VALUES($1,'D_MEMBER','1850.1',$2,$3,'first')")
            .bind(m.install).bind(m.link).bind(invocation).execute(&m.pool).await?;
        let git = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let remote = our_git_remote(m, "").await?;
        let mut slow = url::Url::parse(&remote)?;
        let real = slow.socket_addrs(|| None)?[0];
        slow.set_port(Some(git.local_addr()?.port()))
            .expect("a port");
        our_git_remote(m, slow.as_str()).await?;
        w.slack.sent.lock().unwrap().clear();
        let posted = |text: &str| {
            let sent = w.slack.sent.lock().unwrap();
            sent.iter()
                .filter(|(path, sent)| {
                    path == "/chat.postMessage" && sent.to_string().contains(text)
                })
                .count()
        };

        let (answered, meanwhile) = tokio::join!(next_answer(&m.state), async {
            // The card's reading waits on Git, which answers nothing yet.
            let (first, _) = tokio::time::timeout(Duration::from_secs(20), git.accept()).await??;
            let state: String =
                sqlx::query_scalar("SELECT state FROM chat_asks WHERE invocation_id=$1")
                    .bind(invocation)
                    .fetch_one(&m.pool)
                    .await?;
            let meanwhile = (state, posted("Echo:"), posted("*In review*"));
            // From here on Git answers.
            tokio::spawn(async move {
                tokio::spawn(forward(first, real));
                while let Ok((next, _)) = git.accept().await {
                    tokio::spawn(forward(next, real));
                }
            });
            anyhow::Ok(meanwhile)
        });
        assert!(answered?);
        assert_eq!(meanwhile?, ("answered".into(), 1, 0));
        assert_eq!((posted("Echo:"), posted("*In review*")), (1, 1));
        // Another look at the same ask finds it answered.
        sqlx::query("UPDATE chat_asks SET next_check_at=now()")
            .execute(&m.pool)
            .await?;
        assert!(!next_answer(&m.state).await?);
        assert_eq!((posted("Echo:"), posted("*In review*")), (1, 1));
        Ok(())
    })
}
