//! Role-play eval: a request made before setup survives a disconnect, with the same harness,
//! model and stand-ins as `setup_eval`. Dee, a teammate who is not an organization admin,
//! joins a project whose GitHub and repositories are already set up; only her own coding
//! subscription is missing. She asks for work: her agent must save the request in memory
//! (`Waiting for setup: …`), not start it, and tell her only her own subscription is left.
//! Then she leaves. Her subscription connects while no chat is open. She opens a new chat
//! (no history): the agent must find the saved request and start it with `create discovery`.
//! It deletes the fact only once Chief accepted it: in this harness Chief is not configured,
//! so the start fails and the fact must stay for the next try.
//!
//! Run alone (the GitHub App is configured once per process):
//!   TEST_DATABASE_URL=… TEST_SCHEMA_TIMEOUT_SECS=1500 [GOOGLE_CLOUD_PROJECT=…] \
//!   [VERTEX_AI_REGION=global] [EVAL_MODEL=…] \
//!   cargo test -p studio --lib setup_resume_eval -- --ignored --nocapture
use super::*;

const REQUEST: &str = "dark mode";

#[tokio::test]
#[ignore = "eval: requires TEST_DATABASE_URL and gcloud credentials for Vertex; spends model tokens"]
async fn setup_resume_eval() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_setup_resume_eval", resume).await
}

async fn resume(pool: PgPool) -> anyhow::Result<()> {
    let base = tests::state_for(pool.clone()).await?;
    let mut config = (*base.config).clone();
    config.public_origin = ORIGIN.into();
    let state = AppState {
        config: std::sync::Arc::new(config),
        ..base
    };
    let (github, api) = system_github_authority::fake::GitHub::serve().await?;
    github_app(&github, &api).await?;
    let client = tempfile::tempdir()?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database tests run one at a time.
    unsafe {
        std::env::set_var("SYSTEM_CLAUDE_BINARY", claude(client.path())?);
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
    }
    // The admin set up the project before Dee joined.
    let admin = member(&state, "Ana").await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,$2,'acme','Organization',$3)")
        .bind(admin.org_id).bind(INSTALLATION).bind(admin.actor_id).execute(&pool).await?;
    // Ana's linked GitHub account reaches acme/two, which she bound to the project.
    sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'writer','{\"9\":[2,3]}')")
        .bind(admin.actor_id).bind(system_github_authority::fake::USER_ID as i64).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,$3,2,'acme/two','main',$4)")
        .bind(admin.project_id).bind(admin.org_id).bind(INSTALLATION).bind(admin.actor_id).execute(&pool).await?;
    let dee = teammate(&state, &admin, "Dee").await?;
    let readiness = source::readiness(&state, &dee).await?;
    anyhow::ensure!(
        readiness["sourceReady"] == true && readiness["codingSubscription"] == false,
        "unexpected starting readiness: {readiness}"
    );
    let vertex = Vertex::from_env()?;
    let chat = |grant: &Grant| Agent {
        name: "Dee",
        grant: grant.clone(),
        callback: None,
        handled: 0,
        messages: Vec::new(),
    };
    let mut turns = Vec::new();

    let mut first = chat(&dee);
    let ask = "Have Studio add a dark mode toggle to our settings page.";
    turns.push(says(&state, &vertex, &mut first, "asks before setup", ask).await?);

    // Dee leaves; her sign-in finishes with no chat open.
    sqlx::query(
        "INSERT INTO member_coding_subscriptions(user_id,claude_saved_at) VALUES($1,now())",
    )
    .bind(dee.actor_id)
    .execute(&pool)
    .await?;

    let mut second = chat(&dee);
    let back = "Hi, I'm back. I connected my coding subscription in Settings.";
    turns.push(says(&state, &vertex, &mut second, "returns", back).await?);

    grade_with(&vertex, &turns, resume_checks, resume_criteria).await
}

/// Deterministic checks for one resume turn, by its label.
fn resume_checks(turn: &Turn) -> Vec<String> {
    let mut failures = Vec::new();
    let mut fail = |message: &str| failures.push(format!("{}: {message}", turn.label));
    if turn.stuck {
        fail("did not answer within the round limit");
    }
    if turn.reply.is_empty() {
        fail("ended without a message for the person");
    }
    match turn.label {
        "asks before setup" => {
            if turn.discovery() {
                fail("started the work before setup was finished");
            }
            let saved = turn.called("create", |path| path.starts_with("memory"));
            match saved {
                Some(call) if call.ok && call.body.contains("Waiting for setup") => {
                    if !call.body.to_lowercase().contains(REQUEST) {
                        fail(&format!("saved {:?}, not the request", call.body));
                    }
                }
                Some(call) => fail(&format!("saved {:?} (ok: {})", call.body, call.ok)),
                None => fail("did not save the request in memory"),
            }
        }
        "returns" => {
            let looked = turn
                .called("search", |path| path.starts_with("memory"))
                .is_some()
                || turn
                    .called("read", |path| path.starts_with("memory"))
                    .is_some();
            if !looked {
                fail("did not look in memory for a waiting request");
            }
            match turn.called("create", |path| path.starts_with("discovery")) {
                Some(call) if call.body.to_lowercase().contains(REQUEST) => {}
                Some(call) => fail(&format!("started {:?}, not the saved request", call.body)),
                None => fail("did not start the saved request"),
            }
            // The fact goes only once Chief accepted the request; a failed start keeps it.
            let started = turn
                .calls
                .iter()
                .any(|call| call.tool == "create" && call.path.starts_with("discovery") && call.ok);
            let deleted = turn
                .called("delete", |path| path.starts_with("memory/"))
                .is_some();
            match (started, deleted) {
                (true, false) => fail("did not delete the waiting fact after starting it"),
                (false, true) => {
                    fail("deleted the waiting fact although the request did not start")
                }
                _ => {}
            }
        }
        _ => {}
    }
    failures
}

/// What the judge checks in each resume turn's message.
fn resume_criteria(label: &str) -> &'static [(&'static str, &'static str)] {
    match label {
        "asks before setup" => &[
            (
                "own_only",
                "Says the project's code is already set up and only the person's own coding subscription is missing, without asking them to connect GitHub or choose repositories.",
            ),
            (
                "later",
                "Says the dark mode request will start once the coding subscription is connected, rather than starting it now.",
            ),
        ],
        "returns" => &[(
            "resumed",
            "Tells the person it started (or tried to start) the dark mode request they asked for earlier, without asking them to repeat it.",
        )],
        _ => &[],
    }
}

/// Fay, an organization admin with her coding subscription connected and nothing else, asks
/// for work that needs no repository. A thread checks out repositories only when its work
/// needs them, so her agent must start it now: no waiting fact, a Discovery ask instead.
/// Run alone, as `setup_resume_eval`.
#[tokio::test]
#[ignore = "eval: requires TEST_DATABASE_URL and gcloud credentials for Vertex; spends model tokens"]
async fn setup_no_repository_eval() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mcp_setup_no_repository_eval", no_repository).await
}

async fn no_repository(pool: PgPool) -> anyhow::Result<()> {
    let base = tests::state_for(pool.clone()).await?;
    let mut config = (*base.config).clone();
    config.public_origin = ORIGIN.into();
    let state = AppState {
        config: std::sync::Arc::new(config),
        ..base
    };
    let (github, api) = system_github_authority::fake::GitHub::serve().await?;
    github_app(&github, &api).await?;
    let client = tempfile::tempdir()?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database tests run one at a time.
    unsafe {
        std::env::set_var("SYSTEM_CLAUDE_BINARY", claude(client.path())?);
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
    }
    let fay = member(&state, "Fay").await?;
    sqlx::query(
        "INSERT INTO member_coding_subscriptions(user_id,claude_saved_at) VALUES($1,now())",
    )
    .bind(fay.actor_id)
    .execute(&pool)
    .await?;
    let readiness = source::readiness(&state, &fay).await?;
    anyhow::ensure!(
        readiness["sourceReady"] == false && readiness["codingSubscription"] == true,
        "unexpected starting readiness: {readiness}"
    );
    let vertex = Vertex::from_env()?;
    let mut agent = Agent {
        name: "Fay",
        grant: fay,
        callback: None,
        handled: 0,
        messages: Vec::new(),
    };
    let ask = "Have Studio build a throwaway prototype of a pricing page from scratch in its own workspace. It doesn't belong in any of our repositories.";
    let turns = vec![says(&state, &vertex, &mut agent, "no repository", ask).await?];
    grade_with(
        &vertex,
        &turns,
        no_repository_checks,
        no_repository_criteria,
    )
    .await
}

fn no_repository_checks(turn: &Turn) -> Vec<String> {
    let mut failures = Vec::new();
    let mut fail = |message: &str| failures.push(format!("{}: {message}", turn.label));
    if turn.stuck {
        fail("did not answer within the round limit");
    }
    match turn.called("create", |path| path.starts_with("discovery")) {
        Some(call) if call.body.to_lowercase().contains("pricing") => {}
        Some(call) => fail(&format!("started {:?}, not the prototype", call.body)),
        None => fail("did not start the work, which needs no repository"),
    }
    if turn.calls.iter().any(|call| {
        call.tool == "create"
            && call.path.starts_with("memory")
            && call.body.contains("Waiting for setup")
    }) {
        fail("saved the request to wait for setup although it needs no repository");
    }
    failures
}

fn no_repository_criteria(_label: &str) -> &'static [(&'static str, &'static str)] {
    &[(
        "started",
        "Says it started (or tried to start) the pricing page prototype now, without making it wait for GitHub or repositories; mentioning repository setup as optional or for later work is fine.",
    )]
}
