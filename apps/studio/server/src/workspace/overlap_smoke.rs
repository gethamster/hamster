//! The overlap check against real Pg (decision 144ffc24), replaying 30 November 2026: Max's
//! thread "Every knowledge document links to the thread it came from" had a local session and
//! a decision on it when Edwin's session joined "Slack decision cards and Knowledge show the
//! decision's thread…". The join names Max's thread, both threads record the overlap once for
//! both people, and the on-demand search finds it from Edwin's title alone.
use crate::{
    AppState, agent_access::Grant, integrations::external_agents,
    thread_conversation::readers::fixture,
};
use serde_json::{Value, json};
use uuid::Uuid;

const OURS: &str = "Every knowledge document links to the thread it came from";
const EDWINS: &str = "Slack decision cards and Knowledge show the decision's thread and link to the decision in thread context";
const OTHERS: [&str; 6] = [
    "Studio UI on shadcn: Threads list and Knowledge",
    "Knowledge a local session contributes shows on its thread",
    "The OpenShell gateway never refuses work with 'database is locked'",
    "Studio UX follow-up for continued local review of Threads, Knowledge and Chief",
    "Thread timeline collapses runs of revisions",
    "Delivery sandboxes fetch knowledge on demand",
];

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
async fn postgres_tonights_two_threads_overlap_on_join_and_both_owners_hear() -> anyhow::Result<()>
{
    let scratch = studio_db::test_util::TestSchema::create("thread_overlap", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(90), exercise(pool.clone())).await?;
    scratch.drop().await?;
    result
}

pub(super) async fn thread(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    (org, project, owner): (Uuid, Uuid, Uuid),
    title: &str,
    private: bool,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',$4,$5)").bind(id).bind(org).bind(project).bind(private).bind(owner).execute(&mut **tx).await?;
    state.authz.grant_owner_in_tx(tx, org, id, owner).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$2)")
        .bind(id)
        .bind(title)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
    )
    .bind(id)
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

pub(super) async fn overlap_entries(
    pool: &sqlx::PgPool,
    thread: Uuid,
) -> anyhow::Result<Vec<(Value, Vec<Uuid>)>> {
    Ok(sqlx::query_as("SELECT data,addressed FROM thread_activity WHERE thread_id=$1 AND kind='overlap' ORDER BY created_at")
        .bind(thread)
        .fetch_all(pool)
        .await?)
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::join_smoke::state(pool.clone()).await?;
    let (max, edwin, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Max Tuzzolino'),($2,'Edwin Chow')")
        .bind(max)
        .bind(edwin)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, max).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(edwin)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
        .bind(Uuid::new_v4()).bind(org).bind(edwin).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(max).execute(&mut *tx).await?;
    let ours = thread(&state, &mut tx, (org, project, max), OURS, false).await?;
    for title in OTHERS {
        thread(&state, &mut tx, (org, project, max), title, false).await?;
    }
    let theirs = thread(&state, &mut tx, (org, project, edwin), EDWINS, false).await?;
    // The decision accepted on Max's thread at 01:24.
    sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,data,operation_id) VALUES($1,$2,$3,$4,'decision','document',$5,$6,$7)")
        .bind(org).bind(project).bind(ours).bind(max).bind(Uuid::new_v4().to_string())
        .bind(json!({"title":"A knowledge document names the threads that contributed it, read from the records that already link them","action":"accept"}))
        .bind(format!("decision:{ours}"))
        .execute(&mut *tx).await?;
    tx.commit().await?;
    let grant = |actor: Uuid| Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "local-session".into(),
    };

    // A second decision on Max's thread, in a document that is closed to Edwin.
    let closed = fixture::document(&state, &grant(max), ours).await?;
    fixture::deny(&state, &grant(edwin), closed).await?;
    sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,data,operation_id) VALUES($1,$2,$3,$4,'decision','document',$5,$6,$7)")
        .bind(org).bind(project).bind(ours).bind(max).bind(closed.to_string())
        .bind(json!({"title":"Pay bands stay as they are","action":"accept"}))
        .bind(format!("decision:{closed}"))
        .execute(&pool).await?;

    // 01:17: Max's session joins his thread with what it builds.
    external_agents::execute(&state, &grant(max), "threads.join", &json!({"threadId":ours,"operationId":"max-join","repository":"oss-system","branch":"maxtuzz/knowledge-doc-thread","note":"Max's local session builds the document-to-thread links: the MCP document read, decision events, Slack decision cards and the Studio document page."})).await?;

    // 01:24: Edwin's session joins his thread. The join names Max's thread before any code.
    let joined = external_agents::execute(&state, &grant(edwin), "threads.join", &json!({"threadId":theirs,"operationId":"edwin-join","repository":"gethamster/oss-system","branch":"chowed/slack-decision-thread-link","note":"Working on Slack decision cards (showing thread title + link and linking to the decision in thread context across pending and resolved states) and Hamster web UI (deep-linking a decision in thread context + showing the source thread on Knowledge document view)."})).await?;
    let overlaps = joined["overlap"]["overlaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(overlaps.len(), 1, "{joined}");
    assert_eq!(overlaps[0]["threadId"], json!(ours), "{joined}");
    assert_eq!(overlaps[0]["owner"]["name"], "Max Tuzzolino");
    let decisions = overlaps[0]["decisions"].as_array().unwrap();
    assert_eq!(decisions.len(), 1, "only what Edwin may read: {joined}");
    assert!(!joined.to_string().contains("Pay bands"), "{joined}");
    assert_eq!(overlaps[0]["state"], "in progress in a local session");
    assert_eq!(
        overlaps[0]["sessions"][0]["branch"],
        "maxtuzz/knowledge-doc-thread"
    );
    assert!(
        joined["overlap"]["notice"]
            .as_str()
            .unwrap()
            .starts_with(&format!("This overlaps “{OURS}” (Max Tuzzolino"))
    );

    // Both threads record it once, for both people.
    for (on, other) in [(theirs, ours), (ours, theirs)] {
        let entries = overlap_entries(&pool, on).await?;
        assert_eq!(entries.len(), 1, "{on}");
        assert_eq!(entries[0].0["threadId"], json!(other));
        let mut told = entries[0].1.clone();
        told.sort();
        let mut both = vec![max, edwin];
        both.sort();
        assert_eq!(told, both);
    }
    // Joining again, from either side, records nothing more.
    external_agents::execute(
        &state,
        &grant(max),
        "threads.join",
        &json!({"threadId":ours,"operationId":"max-join-2"}),
    )
    .await?;
    external_agents::execute(
        &state,
        &grant(edwin),
        "threads.join",
        &json!({"threadId":theirs,"operationId":"edwin-join-2"}),
    )
    .await?;
    assert_eq!(overlap_entries(&pool, ours).await?.len(), 1);
    assert_eq!(overlap_entries(&pool, theirs).await?.len(), 1);

    // The conversation reads the entry in plain words on both threads.
    let read = external_agents::execute(
        &state,
        &grant(max),
        "threads.conversation",
        &json!({"threadId":ours}),
    )
    .await?;
    let lines: Vec<&str> = read["conversation"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["summary"].as_str())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with(&format!("This thread overlaps “{EDWINS}”"))),
        "{lines:?}"
    );
    // A join shows on the timeline at once, as its own line.
    assert!(
        lines.contains(
            &"Max Tuzzolino joined from a local session on oss-system maxtuzz/knowledge-doc-thread"
        ),
        "{lines:?}"
    );

    // On demand, before any thread: the idea as the kit sends it (its title and what it
    // changes) finds Max's thread, even matched on words alone.
    let searched = external_agents::execute(
        &state,
        &grant(edwin),
        "threads.overlaps",
        &json!({"idea": format!("{EDWINS}\nSlack decision cards link to the decision in its thread, and the Knowledge document view links to the thread it came from.")}),
    )
    .await?;
    let ids: Vec<&Value> = searched["overlaps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| &o["threadId"])
        .collect();
    assert!(ids.contains(&&json!(ours)), "{searched}");
    assert!(!searched.to_string().contains("Pay bands"), "{searched}");
    // Max may read that decision, so his own search names it.
    let named = external_agents::execute(
        &state,
        &grant(max),
        "threads.overlaps",
        &json!({"idea": format!("{EDWINS}\nSlack decision cards link to the decision in its thread, and the Knowledge document view links to the thread it came from.")}),
    )
    .await?;
    assert!(named.to_string().contains("Pay bands"), "{named}");
    assert_eq!(
        searched["matchedBy"], "words",
        "no decision model in this test"
    );
    // An unrelated idea overlaps nothing.
    let none = external_agents::execute(
        &state,
        &grant(edwin),
        "threads.overlaps",
        &json!({"idea":"Billing page shows the invoice total in euros"}),
    )
    .await?;
    assert_eq!(none["overlaps"], json!([]));
    assert!(none["notice"].is_null());
    Ok(())
}

/// Decision 144ffc24 as revised on 1 Dec 2026, replaying the noise of 30 Nov: follow-up fixes
/// to threads Max had finished (a change merged, or closed out Done) are related work, with no
/// overlap entry and nobody alerted, and the answer names the finished thread to join. Joining it
/// reopens it, so it is active work again. Two active threads on one idea still alert both owners.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
async fn postgres_follow_ups_to_finished_threads_are_related_work_and_alert_nobody()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_related", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(90), follow_ups(pool.clone())).await?;
    scratch.drop().await?;
    result
}

const GIT_ACCESS: &str =
    "Our Git access: members push branches and raise changes with their own Git credential";
const GIT_FOLLOW_UP: &str = "Fix Our Git access: a member's own Git credential is refused when they push branches and raise changes after it expires";
const MEDIA: &str =
    "Media on threads, changes and releases: images and short videos attach to threads";
const MEDIA_FOLLOW_UP: &str =
    "Media fix: images and short videos on threads, changes and releases keep their orientation";
const NOTICES: &str = "Overlapping work is caught before anyone codes: one check when a thread opens or a session joins";
const NOTICES_FOLLOW_UP: &str = "Overlapping work is caught before anyone codes: the overlap check when a thread opens or a session joins stops saying Done on rejoin";
const DUPLICATE: &str = "Slack decision cards show the decision's thread title and link to the decision in thread context";

async fn follow_ups(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::join_smoke::state(pool.clone()).await?;
    let (max, jeremiah, edwin, project, repository) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO users(id,name) VALUES($1,'Max Tuzzolino'),($2,'Jeremiah'),($3,'Edwin Chow')",
    )
    .bind(max)
    .bind(jeremiah)
    .bind(edwin)
    .execute(&mut *tx)
    .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, max).await?;
    for member in [jeremiah, edwin] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(member)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(Uuid::new_v4()).bind(org).bind(member).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(max).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'overlap','our-git','token','overlap','organization',$2,'overlap','overlap','overlap','active')")
        .bind(repository).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'gethamster/oss-system','main',true)")
        .bind(repository).bind(project).execute(&mut *tx).await?;
    let git = thread(&state, &mut tx, (org, project, max), GIT_ACCESS, false).await?;
    let media = thread(&state, &mut tx, (org, project, max), MEDIA, false).await?;
    for title in OTHERS {
        thread(&state, &mut tx, (org, project, max), title, false).await?;
    }
    let edwins = thread(&state, &mut tx, (org, project, edwin), DUPLICATE, false).await?;
    let jeremiahs = thread(&state, &mut tx, (org, project, jeremiah), DUPLICATE, false).await?;
    tx.commit().await?;
    let grant = |actor: Uuid| Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "local-session".into(),
    };
    let join = |actor: Uuid, thread: Uuid, key: &str, branch: &str, note: &str| {
        let args = json!({"threadId":thread,"operationId":key,"repository":"gethamster/oss-system","branch":branch,"note":note});
        let grant = grant(actor);
        let state = state.clone();
        async move { external_agents::execute(&state, &grant, "threads.join", &args).await }
    };

    // Max built both threads in local sessions. The Git access change merged; the media thread
    // was closed out Done.
    join(max, git, "max-git", "maxtuzz/our-git-access", "Members push branches and raise changes on threads with their own Git credential, approved once in the browser.").await?;
    join(
        max,
        media,
        "max-media",
        "maxtuzz/media",
        "Images and short videos attach to threads, changes and releases.",
    )
    .await?;
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,created_at,updated_at) VALUES($1,$2,$3,$4,'a','b','c','merged',$5,'maxtuzz/our-git-access',clock_timestamp(),clock_timestamp())")
        .bind(Uuid::new_v4()).bind(project).bind(git).bind(repository).bind(max).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO thread_closeouts(thread_id,kind,set_at) VALUES($1,'done',clock_timestamp())",
    )
    .bind(media)
    .execute(&pool)
    .await?;

    // The next day Jeremiah opens his follow-up fixes.
    let mut tx = pool.begin().await?;
    let git_follow_up = thread(
        &state,
        &mut tx,
        (org, project, jeremiah),
        GIT_FOLLOW_UP,
        false,
    )
    .await?;
    let media_follow_up = thread(
        &state,
        &mut tx,
        (org, project, jeremiah),
        MEDIA_FOLLOW_UP,
        false,
    )
    .await?;
    tx.commit().await?;

    // Jeremiah's follow-up fixes: each names Max's thread as related work, to join, and alerts nobody.
    for (follow_up, finished, branch, note) in [
        (
            git_follow_up,
            git,
            "jeremiah/git-credential-expiry",
            "A member's own Git credential is refused after it expires; push branches and raise changes again.",
        ),
        (
            media_follow_up,
            media,
            "jeremiah/media-orientation",
            "Images and short videos keep their orientation on threads, changes and releases.",
        ),
    ] {
        let joined = join(
            jeremiah,
            follow_up,
            &format!("join-{follow_up}"),
            branch,
            note,
        )
        .await?;
        let overlap = &joined["overlap"];
        assert_eq!(overlap["overlaps"], json!([]), "{joined}");
        assert!(overlap["notice"].is_null(), "{joined}");
        let related: Vec<&Value> = overlap["related"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| &r["threadId"])
            .collect();
        assert!(related.contains(&&json!(finished)), "{joined}");
        assert_eq!(overlap["join"]["threadId"], json!(finished), "{joined}");
        assert_eq!(overlap["join"]["finished"], true);
        assert!(
            overlap["relatedNotice"]
                .as_str()
                .unwrap()
                .contains("reopens it"),
            "{joined}"
        );
        let on_follow_up = overlap_entries(&pool, follow_up).await?;
        assert!(
            on_follow_up.is_empty(),
            "nothing on the follow-up: {on_follow_up:?} {joined}"
        );
        let on_finished = overlap_entries(&pool, finished).await?;
        assert!(
            on_finished.is_empty(),
            "nothing on Max's thread: {on_finished:?} {joined}"
        );
    }
    // On demand, before any thread: the same follow-up reads as related work too.
    let searched = external_agents::execute(
        &state,
        &grant(jeremiah),
        "threads.overlaps",
        &json!({"idea": GIT_FOLLOW_UP}),
    )
    .await?;
    assert!(
        searched["overlaps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["threadId"] != json!(git)),
        "{searched}"
    );
    assert!(
        searched["related"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["threadId"] == json!(git)),
        "{searched}"
    );

    // Jeremiah follows the steer and joins Max's Git access thread: that reopens it, so it is
    // active work again and the same idea now overlaps it.
    join(
        jeremiah,
        git,
        "jeremiah-joins-git",
        "jeremiah/git-credential-expiry",
        "Fixing the expired Git credential here, as a follow-up.",
    )
    .await?;
    let again = external_agents::execute(
        &state,
        &grant(edwin),
        "threads.overlaps",
        &json!({"idea": GIT_FOLLOW_UP}),
    )
    .await?;
    assert!(
        again["overlaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["threadId"] == json!(git)),
        "{again}"
    );

    // A declared follow-up is not an overlap, in either direction: the child of a thread that is
    // still active alerts nobody and is not even listed, and neither is its parent.
    let mut tx = pool.begin().await?;
    let parent = thread(&state, &mut tx, (org, project, max), NOTICES, false).await?;
    let child = thread(
        &state,
        &mut tx,
        (org, project, jeremiah),
        NOTICES_FOLLOW_UP,
        false,
    )
    .await?;
    sqlx::query("UPDATE workspace_threads SET follows_from=$2 WHERE id=$1")
        .bind(child)
        .bind(parent)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for (actor, on, key, branch) in [
        (max, parent, "max-notices", "maxtuzz/overlap-notices"),
        (
            jeremiah,
            child,
            "jeremiah-notices",
            "jeremiah/overlap-notices",
        ),
        (max, parent, "max-notices-again", "maxtuzz/overlap-notices"),
    ] {
        let joined = join(actor, on, key, branch, NOTICES_FOLLOW_UP).await?;
        let listed = |kind: &str| {
            joined["overlap"][kind]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["threadId"] == json!(parent) || o["threadId"] == json!(child))
        };
        assert!(!listed("overlaps") && !listed("related"), "{joined}");
        assert!(overlap_entries(&pool, parent).await?.is_empty());
        assert!(overlap_entries(&pool, child).await?.is_empty());
    }

    // Two active threads on one idea still alert both owners, once per pair.
    join(
        edwin,
        edwins,
        "edwin-dup",
        "chowed/slack-decision-thread",
        "Slack decision cards show the thread title and link to the decision in thread context.",
    )
    .await?;
    let joined = join(
        jeremiah,
        jeremiahs,
        "jeremiah-dup",
        "jeremiah/slack-decision-thread",
        "Slack decision cards link to the decision in its thread context, with the thread title.",
    )
    .await?;
    let overlaps = joined["overlap"]["overlaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        overlaps.iter().any(|o| o["threadId"] == json!(edwins)),
        "{joined}"
    );
    for (on, other) in [(jeremiahs, edwins), (edwins, jeremiahs)] {
        let entries = overlap_entries(&pool, on).await?;
        assert_eq!(entries.len(), 1, "{on}");
        assert_eq!(entries[0].0["threadId"], json!(other));
        let mut told = entries[0].1.clone();
        told.sort();
        let mut both = vec![edwin, jeremiah];
        both.sort();
        assert_eq!(told, both);
    }
    Ok(())
}
