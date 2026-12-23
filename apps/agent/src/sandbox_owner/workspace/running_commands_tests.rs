//! An update that waits for Chief's running command (`workspace/running_commands.rs`).
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A workspace whose agent is not the installed one and has been quiet for `seconds`.
/// Its agent gives `answers` in turn, the last one again and again.
struct Quiet {
    h: Harness,
    key: String,
    asked: Arc<AtomicUsize>,
    _agent: MockServer,
}

impl Quiet {
    async fn new(seconds: u64, answers: Vec<ResponseTemplate>) -> Self {
        let mut h =
            Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
        let key = serving_workspace(&mut h);
        let agent = MockServer::start().await;
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        Mock::given(method("GET"))
            .and(path(crate::minion::HEALTH_PATH))
            .respond_with(move |_: &wiremock::Request| {
                let nth = count.fetch_add(1, Ordering::SeqCst);
                answers[nth.min(answers.len() - 1)].clone()
            })
            .mount(&agent)
            .await;
        Mock::given(method("GET"))
            .and(path("/eve/v1/health"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&agent)
            .await;
        h.owner
            .store
            .update(&key, |record| Record {
                binding_id: Some(uuid::Uuid::new_v4().to_string()),
                agent_digest: Some("a".repeat(64)),
                port: agent.address().port(),
                ..record
            })
            .unwrap();
        h.owner.tunnels.insert(
            key.clone(),
            [tokio::spawn(async {}), tokio::spawn(async {})],
        );
        h.owner.config.sandbox_agent =
            Some(super::agent_bundle::SandboxAgent::fixture(&"b".repeat(64)));
        // The first pass opens the relay, which starts the quiet clock.
        h.owner.converge(&active_workspace()).await.unwrap();
        h.owner.activity[&key].idle_for(seconds);
        Self {
            h,
            key,
            asked,
            _agent: agent,
        }
    }

    /// One pass of the owner; whether it ended the generation.
    async fn updated(&mut self) -> bool {
        self.h.owner.converge(&active_workspace()).await.unwrap();
        !self.h.sent("workspace_lost").await.is_empty()
    }

    /// Lets the owner ask again now.
    fn later(&mut self) {
        self.h
            .owner
            .command_waits
            .get_mut(&self.key)
            .unwrap()
            .ask_now();
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }

    fn recorded(&self, event: &str) -> Vec<Value> {
        std::fs::read_to_string(self.h._root.path().join("owner-journal.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["event"] == event)
            .collect()
    }
}

fn running(count: u32) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"bindingId": uuid::Uuid::new_v4(),
        "generation": 3, "runningCommands": count}))
}

#[tokio::test]
async fn an_agent_update_waits_for_a_running_command_and_asks_now_and_then() {
    let mut quiet = Quiet::new(300, vec![running(1), running(1), running(0)]).await;
    for _ in 0..3 {
        assert!(!quiet.updated().await);
    }
    assert_eq!(quiet.asked(), 1, "not on every pass of the owner");
    quiet.later();
    assert!(!quiet.updated().await);
    assert_eq!(quiet.asked(), 2);
    assert_eq!(quiet.recorded("update_waits_for_command").len(), 1);
    quiet.later();
    assert!(quiet.updated().await);
    let over = quiet.recorded("update_wait_over");
    assert_eq!(over[0]["reason"], "no command running");
}

#[tokio::test]
async fn a_command_that_never_ends_holds_an_update_for_35_minutes() {
    let mut quiet = Quiet::new(34 * 60, vec![running(1)]).await;
    assert!(!quiet.updated().await);
    quiet.h.owner.activity[&quiet.key].idle_for(35 * 60);
    assert!(quiet.updated().await, "without waiting to ask again");
    assert_eq!(quiet.asked(), 1);
    assert_eq!(quiet.recorded("update_wait_over")[0]["reason"], "limit");
}

/// The first answer says none runs; one starts while the owner saves the update's mark.
#[tokio::test]
async fn a_command_that_starts_right_before_the_end_is_not_cut_off() {
    let mut quiet = Quiet::new(300, vec![running(0), running(1), running(0)]).await;
    assert!(!quiet.updated().await);
    assert_eq!(quiet.asked(), 2);
    assert!(!quiet.h.owner.store.get(&quiet.key).unwrap().agent_update);
    quiet.later();
    assert!(quiet.updated().await);
    assert!(quiet.h.owner.store.get(&quiet.key).unwrap().agent_update);
}

#[tokio::test]
async fn an_agent_that_does_not_say_holds_nothing() {
    let earlier = json!({"bindingId": uuid::Uuid::new_v4(), "generation": 3});
    for answer in [
        ResponseTemplate::new(200).set_body_json(earlier),
        ResponseTemplate::new(200).set_body_string("not JSON"),
        ResponseTemplate::new(404),
        ResponseTemplate::new(500),
        running(1).set_delay(Duration::from_secs(20)),
    ] {
        let mut quiet = Quiet::new(300, vec![answer]).await;
        assert!(quiet.updated().await);
        assert_eq!(quiet.asked(), 2);
        assert!(quiet.recorded("update_waits_for_command").is_empty());
    }
}

/// A new image brings the new agent with it, and ends the generation in the same way.
#[tokio::test]
async fn an_image_update_waits_for_a_running_command() {
    let mut quiet = Quiet::new(300, vec![running(1), running(0)]).await;
    quiet.h.owner.config.workspace_image_revision = Some("image-2".into());
    let image = |record: Record| Record {
        workspace_image_revision: Some("image-1".into()),
        ..record
    };
    quiet.h.owner.store.update(&quiet.key, image).unwrap();
    quiet.h.owner.next_check.remove(&quiet.key);
    assert!(!quiet.updated().await);
    assert_eq!(quiet.asked(), 1);
    quiet.later();
    quiet.h.owner.next_check.remove(&quiet.key);
    assert!(quiet.updated().await);
}
