//! Process entry: configuration, logging, the database pool and the HTTP server.
use crate::{AppState, authz::Authorization, config::Config};
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use studio_db::MigrateMode;
use system_service_lifecycle::{
    listener,
    shutdown::{self, Shutdown},
};

/// Log target of the events below, kept as it was when they lived in the `studio` binary,
/// so log filters and error telemetry operations do not change.
const LOG_TARGET: &str = "studio";

const USAGE: &str = "usage: studio [migrate | db reset --confirm <database> | transcripts backfill | memory reindex | threads create <org> <project> <actor> <operation-id> <idea> | foundry cutover <org> <actor> [--keep-extra <project>] [--apply <confirmation>] | secrets keys | secrets move [--apply | --verify | --reverse] | storage check]";

/// Stack size of every runtime thread. Tokio's default is 2 MiB. An unoptimised build of
/// one System MCP call (a thread comment or join) nests several large dispatch frames that
/// come close to 2 MiB, so the first such call overflowed a debug Studio. 8 MiB leaves room
/// in every build; the memory is reserved, and only the pages a thread touches are used.
const THREAD_STACK_SIZE: usize = 8 << 20;

/// The multi-threaded Tokio runtime Studio serves on, with [`THREAD_STACK_SIZE`] stacks.
/// Every process that serves Studio, the local stack's fixture included, builds it here.
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(THREAD_STACK_SIZE)
        .build()
}

/// Runs the `studio` command: the server, or one of its maintenance subcommands.
///
/// The runtime and every task future are built here, in the library, so their generic
/// code (Tokio tasks, Hyper and Axum serving, the spawned loops) is compiled once with
/// the library rather than again in the binary.
pub fn main() -> anyhow::Result<()> {
    runtime()?.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    crate::platform_telemetry::resolve_source_revision();
    crate::logging::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => serve().await,
        ["migrate"] => {
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .connect(&std::env::var("DATABASE_URL")?)
                .await?;
            studio_db::migrate(&pool).await?;
            if studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET").is_ok() {
                let sealed = studio_core::column_seal::backfill(&pool, None).await?;
                if sealed.total() > 0 {
                    tracing::info!(
                        target: LOG_TARGET,
                        alert_destinations = sealed.alert_destinations,
                        mcp_event_subscriptions = sealed.mcp_event_subscriptions,
                        identity_login_flows = sealed.identity_login_flows,
                        "Encrypted existing plaintext credential rows at rest"
                    );
                }
            }
            tracing::info!(target: LOG_TARGET, "Studio schema is current");
            Ok(())
        }
        ["db", "reset", "--confirm", database] => {
            studio_db::reset_local(&std::env::var("DATABASE_URL")?, database).await?;
            tracing::info!(target: LOG_TARGET, database, "Local Studio database reset");
            Ok(())
        }
        ["transcripts", "backfill"] => backfill().await,
        ["memory", "reindex"] => reindex_memory().await,
        ["threads", "create", org, project, actor, operation, idea] => {
            create_thread(org, project, actor, operation, idea).await
        }
        ["foundry", "cutover", org, actor] => foundry_cutover(org, actor, None, None).await,
        ["foundry", "cutover", org, actor, "--keep-extra", project] => {
            foundry_cutover(org, actor, Some(project), None).await
        }
        ["foundry", "cutover", org, actor, "--apply", confirmation] => {
            foundry_cutover(org, actor, None, Some(confirmation)).await
        }
        [
            "foundry",
            "cutover",
            org,
            actor,
            "--keep-extra",
            project,
            "--apply",
            confirmation,
        ] => foundry_cutover(org, actor, Some(project), Some(confirmation)).await,
        ["secrets", "keys"] => secrets(None).await,
        ["secrets", "move"] => secrets(Some("check")).await,
        ["secrets", "move", "--apply"] => secrets(Some("apply")).await,
        ["secrets", "move", "--verify"] => secrets(Some("verify")).await,
        ["secrets", "move", "--reverse"] => secrets(Some("reverse")).await,
        ["storage", "check"] => check_storage().await,
        _ => anyhow::bail!(USAGE),
    }
}

/// Counts, for a workspace restored from another store, the stored files its database and
/// lists still name there and the copies found for them. It writes nothing: the database
/// session is read-only. It also counts the rows that open with the service secret and those
/// lost with an earlier one. It fails when a file does not have exactly one copy, or when a
/// row that Studio must open does not, and is not known to be lost.
async fn check_storage() -> anyhow::Result<()> {
    let options: sqlx::postgres::PgConnectOptions = std::env::var("DATABASE_URL")?.parse()?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options.options([("default_transaction_read_only", "on")]))
        .await?;
    let storage = crate::knowledge_files::Storage::configured()?;
    let report = crate::knowledge_files::storage::check::run(&pool, &storage).await?;
    let mut conn = pool.acquire().await?;
    let sealed = studio_core::restored::count(&mut conn, None).await?;
    let mut printed = serde_json::to_value(&report)?;
    printed["sealedRows"] = serde_json::to_value(&sealed)?;
    println!("{}", serde_json::to_string_pretty(&printed)?);
    anyhow::ensure!(
        report.sound(),
        "Some stored files do not have exactly one copy. Nothing was changed."
    );
    anyhow::ensure!(
        sealed.sound(),
        "Some messages, webhooks, alert destinations or pending sign-ins do not open, and nothing shows that their secret is lost. Nothing was changed. Check the service secret. In a restored workspace, set STUDIO_RESTORED_AT, and send a teammate a message if nobody has written one since."
    );
    Ok(())
}

/// Operator commands for app secrets. `secrets keys` prints how many secrets use each key ID;
/// `secrets move` checks (or with `--apply` runs) the one-time move from Google Secret Manager,
/// `--verify` compares every moved value with its Google copy, and `--reverse` puts the Google
/// references back. Every report holds kinds, counts and row IDs only, never a value.
async fn secrets(step: Option<&str>) -> anyhow::Result<()> {
    use crate::variables::{sealed, secret_move};
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&std::env::var("DATABASE_URL")?)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    sealed::register(&pool);
    let report = match step {
        None => sealed::key_report(&pool).await?,
        Some("reverse") => serde_json::to_value(secret_move::reverse(&pool).await?)?,
        Some(step) => {
            let (keys, _) = sealed::ready()?;
            let report = match step {
                "verify" => secret_move::verify(&pool, keys).await?,
                apply => secret_move::run(&pool, keys, apply == "apply").await?,
            };
            serde_json::to_value(report)?
        }
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn foundry_cutover(
    org: &str,
    actor: &str,
    retained_project: Option<&str>,
    confirmation: Option<&str>,
) -> anyhow::Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&std::env::var("DATABASE_URL")?)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    let result = crate::project_cutover::run(
        &pool,
        org.parse()?,
        actor.parse()?,
        retained_project.map(str::parse).transpose()?,
        confirmation,
    )
    .await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

/// Creates a thread record as a member, with that member's own create permission, and prints
/// it. An operator command for seeding fixtures (the permission eval): threads otherwise start
/// only from Chief, and Studio has no HTTP route that creates one. The same operation ID
/// returns the same thread.
async fn create_thread(
    org: &str,
    project: &str,
    actor: &str,
    operation: &str,
    idea: &str,
) -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env()?);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&config.database_url)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    let state = AppState {
        pool: pool.clone(),
        config,
        authz: Arc::new(Authorization::new(pool).await?),
    };
    let thread = crate::workspace::create_thread_as(
        &state,
        actor.parse()?,
        crate::workspace::CreateThread {
            org_id: org.parse()?,
            project_id: Some(project.parse()?),
            idea: idea.into(),
            operation_id: operation.into(),
            attachment_ids: vec![],
        },
    )
    .await
    .map_err(|error| anyhow::anyhow!("Studio did not create the thread: {error}"))?;
    println!("{}", serde_json::to_string_pretty(&thread)?);
    Ok(())
}

/// Rebuilds the derived private-memory recall projection from each owner's head manifest
/// (ADR 0011), as after a database restore.
async fn reindex_memory() -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env()?);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&config.database_url)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    let state = AppState {
        pool: pool.clone(),
        config,
        authz: Arc::new(Authorization::new(pool).await?),
    };
    let storage = crate::knowledge_files::Storage::configured()?;
    let (owners, facts) = crate::intelligence::memory::store::reindex_all(&state, &storage).await?;
    tracing::info!(target: LOG_TARGET, owners, facts, "Private memory recall projection rebuilt");
    Ok(())
}

/// Copies every live harness session into Studio once (ADR 0008), reporting the conversations
/// whose sandbox is already gone.
async fn backfill() -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env()?);
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&config.database_url)
        .await?;
    studio_db::prepare(&pool, MigrateMode::Verify).await?;
    let state = AppState {
        pool: pool.clone(),
        config,
        authz: Arc::new(Authorization::new(pool).await?),
    };
    let report = crate::integrations::backfill_transcripts(&state).await?;
    tracing::info!(target: LOG_TARGET,
        conversations = report.conversations,
        events = report.events,
        unrecoverable = report.lost.len(),
        "Transcript backfill complete"
    );
    for conversation in &report.lost {
        tracing::warn!(target: LOG_TARGET, %conversation, "Harness session is gone; earlier history is unrecoverable");
    }
    Ok(())
}

/// Runs one of Studio's loops, so a report of who holds its database connections can name it.
fn background<F>(part: &'static str, work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future<Output: Send + 'static> + Send + 'static,
{
    studio_core::db_pool::spawn(part, work)
}

async fn serve() -> anyhow::Result<()> {
    crate::telemetry::start_own_export();
    let config = Arc::new(Config::from_env()?);
    let db_pool = crate::db_watch::PoolConfig::from_env()?;
    studio_core::column_seal::require_secret(config.harness_service_secret.as_deref())?;
    // The proxy also carries Studio's own token checks to the identity service, so it
    // starts before anything that makes them.
    let (proxy_child, own_proxy) = crate::proxy_child::start(config.bind)?.unzip();
    studio_identity::sandbox_access::require()?;
    crate::github::start(config.origin())?;
    crate::team_work::capacity::require()?;
    let mode = match std::env::var("STUDIO_MIGRATE") {
        Ok(value) => value.parse()?,
        Err(_) => MigrateMode::default(),
    };
    let connect = crate::db_watch::connect_options_with(&config.database_url, &db_pool)?;
    let restart = crate::db_watch::Restart::default();
    let pool = restart
        .count(crate::db_watch::pool_options_with(
            db_pool.max_connections,
            &db_pool,
        ))
        .connect_with(connect.clone())
        .await?;
    studio_core::db_pool::register(&pool);
    // Model admission keeps its own few connections, so a full shared pool never fails an
    // agent's model call. Opened on first use.
    crate::model_access::admission_pool::register(
        crate::db_watch::pool_options_with(db_pool.admission_max_connections, &db_pool)
            .connect_lazy_with(connect.clone()),
    );
    // Background dreaming and vocabulary loops run on their own small pool so sweeps and
    // scans cannot take connections from live HTTP or Chief callback traffic, while keeping
    // total per-pod connections under the tiny native install ceiling (12 + 4 + 2 + 1 = 19 < 20).
    let background_pool =
        crate::db_watch::pool_options_with(db_pool.background_max_connections, &db_pool)
            .connect_lazy_with(connect.clone());
    tracing::info!(
        target: LOG_TARGET,
        max_connections = db_pool.max_connections,
        admission_max_connections = db_pool.admission_max_connections,
        background_max_connections = db_pool.background_max_connections,
        statement_cache_capacity = db_pool.statement_cache_capacity,
        idle_timeout_secs = db_pool.idle_timeout.as_secs(),
        max_lifetime_secs = db_pool.max_lifetime.as_secs(),
        "Configured Studio database pools"
    );
    crate::db_watch::start_with_restart(connect.clone(), pool.clone(), restart.clone());
    let startup = crate::db_watch::startup_pool_options()
        .connect_with(connect)
        .await?;
    studio_db::prepare(&startup, mode).await?;
    let sealed =
        studio_core::column_seal::backfill(&startup, config.harness_service_secret.as_deref())
            .await?;
    startup.close().await;
    if sealed.total() > 0 {
        tracing::info!(
            target: LOG_TARGET,
            alert_destinations = sealed.alert_destinations,
            mcp_event_subscriptions = sealed.mcp_event_subscriptions,
            identity_login_flows = sealed.identity_login_flows,
            "Encrypted existing plaintext credential rows at rest"
        );
    }
    match crate::chat::command::carry_over_dm_projects(&pool).await {
        Ok(0) => {}
        Ok(carried) => tracing::info!(
            target: LOG_TARGET,
            carried,
            "Carried earlier Slack /hamster project choices into DM projects"
        ),
        Err(error) => tracing::warn!(
            target: LOG_TARGET,
            %error,
            "Carrying earlier Slack /hamster project choices pending; the next start tries again"
        ),
    }
    crate::variables::start_app_secrets(&pool);
    if let Ok(Some(identity)) = studio_identity::auth::identity::IdentityConfig::from_env() {
        let role_sync = studio_identity::auth::role_sync();
        let studio_identity::auth::identity::RetiredOwners {
            installation_authority,
            bootstrap_grants,
        } = studio_identity::auth::identity::retire_former_owners(&pool, &identity, role_sync)
            .await?;
        if installation_authority > 0 || bootstrap_grants > 0 {
            tracing::info!(
                target: LOG_TARGET,
                installation_authority,
                bootstrap_grants,
                "Removed installation authority and first-owner Admin grants from former owners"
            );
        }
    }
    let state = AppState {
        pool: pool.clone(),
        config: config.clone(),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
    };
    let background_state = AppState {
        pool: background_pool.clone(),
        config: config.clone(),
        authz: Arc::new(state.authz.on_pool(background_pool)),
    };
    let tenant_activity = crate::tenant_activity::start(state.clone())?;
    let hosted_feedback = crate::tenant_activity::hosted_feedback::start(state.clone())?;
    let platform_telemetry = crate::platform_telemetry::start(pool.clone());
    crate::telemetry::retire_installation_projects(&state).await?;
    let team_state = state.clone();
    let team_dispatch = background("team dispatch", async move {
        loop {
            if let Err(error) = crate::team_work::dispatch_one(&team_state).await {
                tracing::warn!(target: LOG_TARGET, error = %error, "Team delivery awaits reconciliation");
            }
            if let Err(error) = crate::team_work::reconcile_one(&team_state).await {
                tracing::warn!(target: LOG_TARGET, %error, "Team lifecycle reconciliation pending");
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    let chat_worker = crate::chat::worker::start(state.clone());
    let chief_state = state.clone();
    let chief_dispatch = background("Chief dispatch", async move {
        loop {
            match crate::integrations::dispatch_chief_message(&chief_state).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "Chief message delivery awaits reconciliation");
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                _ = crate::integrations::chief_dispatch_wake().notified() => {}
            }
        }
    });
    // Catch-up copies of sessions nobody is reading live (a turn that runs on after its caller
    // left) run on their own, so a slow harness read never delays team dispatch.
    let transcript_state = state.clone();
    let transcript_sync = background("transcript sync", async move {
        loop {
            match crate::integrations::sync_conversation_transcripts(&transcript_state).await {
                Err(error) if crate::team_work::workspace::is_starting(&error) => {
                    tracing::debug!(target: LOG_TARGET, %error, "Conversation transcript sync pending");
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "Conversation transcript sync pending")
                }
                Ok(_) => {}
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    // Private memory dreaming and vocabulary dreaming claim work on the background pool.
    let dreaming = background(
        "memory review",
        crate::intelligence::memory::dreaming::run(background_state.clone(), state.clone()),
    );
    let signals_discovery = crate::signal_discovery::start(state.clone())?;
    let incident_notices = crate::signal_discovery::incident_reader::start(state.clone());
    let alerts = crate::alerts::start(state.clone());
    let workspace_state = state.clone();
    let workspace_sweep = background("workspace sweep", async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            crate::team_work::workspace::ENSURE_INTERVAL_SECONDS,
        ));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(error) = crate::team_work::workspace::ensure_all(&workspace_state).await {
                tracing::warn!(target: LOG_TARGET, %error, "Team workspace sweep pending");
            }
        }
    });
    // Idle conversations move to the organization's current Agent so retained owners drain.
    let owner_state = state.clone();
    let owner_move = background("owner move", async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            crate::integrations::current_owner::INTERVAL_SECONDS,
        ));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(error) = crate::integrations::current_owner::move_idle(&owner_state).await {
                tracing::warn!(target: LOG_TARGET, %error, "Moving conversations to the current Agent pending");
            }
        }
    });
    // Media nobody attached, and the stored files of deleted media.
    let media_sweep = background("media sweep", crate::media::run(state.clone()));
    // Delivery knowledge fetches past their retention window.
    let fetch_sweep = background(
        "knowledge fetch sweep",
        crate::team_work::knowledge_fetches::run(state.clone()),
    );
    // Provider revocations a request left waiting on a sandbox to detach the provider.
    let revocations = background(
        "provider revocations",
        crate::providers::finish_revocations(state.clone()),
    );
    // MCP Events: deliver stored Discovery and delivery-thread changes to subscribers.
    let event_sweep = background(
        "event delivery",
        crate::system_mcp::events::run(state.clone()),
    );
    // Merged changes Releases has published or deployed: told on their threads.
    let release_watch = background(
        "release watch",
        crate::telemetry::watch_releases(state.clone()),
    );
    // Applications added from Slack: their first batch, or what to check after 24 hours.
    let setup_watch = background("setup watch", crate::telemetry::watch_setups(state.clone()));
    // Thread holds past their backstop, or whose release check passed, end on their own.
    let thread_holds = background(
        "thread holds",
        crate::managed_releases::thread_holds::run(state.clone()),
    );
    // Every legacy coding sign-in becomes a provider connection before readers rely on it.
    if let Err(error) = crate::providers::import_all_legacy(&state.pool).await {
        tracing::warn!(target: LOG_TARGET, %error, "Importing legacy coding subscriptions pending");
    }
    // Installation tokens for project repositories, renewed before they expire.
    let github_rotation = background(
        "GitHub token rotation",
        crate::github::tokens::run(state.clone()),
    );
    // Warm the OpenRouter model catalog in the background so Settings → Inference is instant.
    crate::provider_models::catalog::warm();
    // Device codes members started for GitHub: any pod finishes them, so a release loses none.
    let github_devices = background(
        "GitHub device codes",
        crate::github::device::run(state.clone()),
    );
    let source_merges = background("source merges", crate::source::run(state.clone()));
    let dependency_preparations = background(
        "dependency preparations",
        crate::dependency_preparations::run(state.clone()),
    );
    // Product vocabulary: scan project code when it moves, for term anchors.
    let knowledge_maintenance = background(
        "knowledge review",
        crate::knowledge_files::maintenance::run(background_state.clone(), state.clone()),
    );
    let vocabulary_watch = background(
        "vocabulary scan",
        crate::vocabulary::watch(background_state.clone()),
    );
    // Continuations from before migration 0117 are linked to their recovery; the task
    // stops once none is left.
    let continuation_links = background(
        "continuation links",
        crate::team_work::link_continuations(state.clone()),
    );
    // Verdict checks an earlier Studio left waiting for a sandbox it never allows end once.
    let stranded_checks = background(
        "stranded checks",
        crate::team_work::settle_checks_without_sandbox(state.clone()),
    );
    // Our Git repositories created before migration 0121 get the base-branch rules
    // creation now sets; the task stops once none is left to check.
    let our_git_policies = background(
        "Our Git policies",
        crate::source::converge_policies(state.clone()),
    );
    // Organizations created before migration 0156 get the Read only, Contributor and Admin roles
    // new organizations are seeded with; each run adds only what is missing.
    let tier_roles = background(
        "role repair",
        crate::authz::converge_tier_roles(state.pool.clone()),
    );
    // Members who accepted an email invitation before recovery verified addresses can
    // still hold an unverified one, which Our Git refuses; verify them once.
    let member_emails = background(
        "email repair",
        crate::auth::email_verification::heal_at_startup(state.clone()),
    );
    // Changes and thread documents recorded before Studio kept what the thread page shows of
    // them (counts and subject, first publication) get it once, so no thread read reads Git or
    // published history for them.
    let change_counts = background(
        "change counts",
        crate::source::keep_change_counts(state.clone()),
    );
    // Which completed threads hold commits nobody sent for review, and which threads went idle.
    let status_facts = background(
        "status facts",
        crate::team_work::keep_status_facts(state.clone()),
    );
    let first_publications = background(
        "first publications",
        crate::knowledge_files::thread::keep_first_publications(state.clone()),
    );
    // Lessons and other reference documents brought to a thread as proposals become its artifacts.
    let reference_proposals = background(
        "reference proposals",
        crate::knowledge_files::thread::place_reference_proposals(state.clone()),
    );
    // Thread titles cut mid-word at 85 characters, from before titles ended at a word, are
    // rewritten once; the task stops after one pass.
    let cut_titles = background(
        "title repair",
        crate::workspace::end_cut_titles_at_a_word(state.pool.clone()),
    );
    // Proposal revision lines recorded for publications that did not change the proposal are
    // removed once, and the real ones get the two versions a reader compares.
    let revision_lines = background(
        "revision line repair",
        crate::knowledge_files::revision_lines::repair(state.clone()),
    );
    // Teammate messages sent before Studio recorded deliveries get a delivery time once, so
    // the session-start count does not tell an old backlog again; later runs change nothing.
    let delivered_messages = background(
        "message delivery repair",
        crate::team_messages::delivery::backfill(state.pool.clone()),
    );
    let update_poller = crate::system_updates::start_poller();
    let our_git_child = crate::our_git_child::start()?;
    crate::auth::check_our_git_delivery_credential();
    let shutdown = restart.or(Shutdown::on_signal()?);
    // A replacement Studio binds the same port before this one stops, so requests stay
    // answered during an update.
    let listener = listener::bind_shared(config.bind)?;
    crate::source::listening_on(config.bind);
    restart.serving();
    tracing::info!(target: LOG_TARGET, address = %config.bind, installation = %config.installation, "Studio listening");
    let mut app = crate::router(state);
    // Studio's own proxy replaces `X-Real-IP` and sends its secret, so the request limits
    // may count the header on requests that carry the secret.
    if let Some(own_proxy) = own_proxy {
        app = app.layer(axum::Extension(own_proxy));
    }
    // Thread sandboxes reach Our Git on the container bridge address, where only `/git/`
    // is served.
    let git_listener = crate::our_git_listener::start(app.clone(), shutdown.requested());
    // Open requests finish after a stop request, but a stream that never ends (an event
    // stream, a transcript) must not hold the process until the platform kills it: the
    // telemetry flush below would be lost and the port would stay shared for that long.
    let served = shutdown
        .bound(
            shutdown::grace(),
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown.requested()),
        )
        .await;
    match served {
        Some(result) => result?,
        None => {
            tracing::warn!(target: LOG_TARGET, "Requests were still open when the shutdown grace ended")
        }
    }
    if let Some(exporter) = platform_telemetry {
        // A pool that stands still has no connection for it, and the report would be lost.
        let flushed = if restart.is_asked() {
            crate::platform_telemetry::flush_beside(&pool).await
        } else {
            crate::platform_telemetry::flush(&pool).await
        };
        if let Err(error) = flushed {
            tracing::warn!(target: LOG_TARGET, %error, "Final telemetry flush unavailable");
        }
        exporter.abort();
    }
    if let Some(reporter) = tenant_activity {
        reporter.abort();
    }
    if let Some(sender) = hosted_feedback {
        sender.abort();
    }
    if let Some(listener) = git_listener {
        listener.abort();
    }
    team_dispatch.abort();
    chief_dispatch.abort();
    chat_worker.abort();
    transcript_sync.abort();
    dreaming.abort();
    alerts.abort();
    if let Some(worker) = signals_discovery {
        worker.abort();
    }
    incident_notices.abort();
    workspace_sweep.abort();
    owner_move.abort();
    event_sweep.abort();
    release_watch.abort();
    setup_watch.abort();
    thread_holds.abort();
    media_sweep.abort();
    fetch_sweep.abort();
    revocations.abort();
    github_rotation.abort();
    github_devices.abort();
    source_merges.abort();
    dependency_preparations.abort();
    knowledge_maintenance.abort();
    vocabulary_watch.abort();
    continuation_links.abort();
    stranded_checks.abort();
    cut_titles.abort();
    delivered_messages.abort();
    revision_lines.abort();
    our_git_policies.abort();
    tier_roles.abort();
    if let Some(child) = our_git_child {
        child.abort();
    }
    if let Some(child) = proxy_child {
        child.abort();
    }
    member_emails.abort();
    change_counts.abort();
    status_facts.abort();
    first_publications.abort();
    reference_proposals.abort();
    if let Some(poller) = update_poller {
        poller.abort();
    }
    anyhow::ensure!(
        !restart.is_asked(),
        "Studio stopped because its database pool handed out no connection"
    );
    Ok(())
}
