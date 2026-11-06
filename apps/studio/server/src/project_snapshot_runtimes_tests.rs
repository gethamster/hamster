//! The owner's reported runtimes and records without a recipe: no request is
//! copied to a runtime that would build nothing, a no-recipe result ends the
//! project's requests on every runtime, and members may only ask for a build on
//! a runtime the installation has.
use super::*;

const CLAIM: &str = "/internal/project-snapshots/claim";
const RECORD: &str = "/internal/project-snapshots/record";

/// Claim until the queue is empty; the claims of `project`, as (runtime, trigger).
async fn drain(app: &Router, owner: &str, runtimes: &Value, project: Uuid) -> Vec<(Value, Value)> {
    let mut ours = Vec::new();
    for _ in 0..50 {
        let next = body(http(app, CLAIM, runtimes.clone(), Some(owner), "", "").await).await;
        let snapshot = &next["claim"]["snapshot"];
        if snapshot.is_null() {
            return ours;
        }
        if snapshot["projectId"] == json!(project) {
            ours.push((
                snapshot["runtime"].clone(),
                snapshot["build"]["trigger"].clone(),
            ));
        }
    }
    panic!("the claim queue never emptied: {ours:?}");
}

pub(super) async fn exercise(
    app: &Router,
    pool: &sqlx::PgPool,
    owner: &str,
    cookie: &str,
    csrf: &str,
    org: Uuid,
    actor: Uuid,
) -> anyhow::Result<()> {
    let project = super::project(pool, org, actor, "snap-runtimes").await?;
    super::link(pool, org, project, 43).await?;
    let base = format!("registry.example/thread-minion@sha256:{}", digest('c'));
    let docker = json!({"runtimes":[{"runtime":"docker","baseImage":base}]});
    let none = json!({"projectId": project, "runtime": "docker", "status": "none"});
    drain(app, owner, &docker, project).await;

    // The live run: a standard request left on a docker-only installation was
    // copied to docker, which found no recipe and deleted the docker record;
    // the next claim copied it again, about every 20 seconds.
    sqlx::query(
        "INSERT INTO project_snapshots(project_id,runtime,build_status,build_trigger) VALUES($1,'standard','requested','manual')",
    )
    .bind(project)
    .execute(pool)
    .await?;
    assert_eq!(
        drain(app, owner, &docker, project).await,
        [],
        "a request without a snapshot is not copied to another runtime"
    );
    // A docker build that finds no recipe ends the project's records without a
    // snapshot on every runtime, so nothing is left to copy.
    let rebuild = format!("/api/v1/organizations/{org}/projects/{project}/snapshots/rebuild");
    let requested = http(
        app,
        &rebuild,
        json!({"runtime":"docker"}),
        None,
        cookie,
        csrf,
    )
    .await;
    assert_eq!(requested.status(), StatusCode::OK);
    assert_eq!(
        drain(app, owner, &docker, project).await,
        [(json!("docker"), json!("manual"))]
    );
    let ended = body(http(app, RECORD, none.clone(), Some(owner), "", "").await).await;
    assert!(ended["snapshot"].is_null(), "{ended}");
    assert!(snapshots(pool, project).await?.is_empty());
    for _ in 0..3 {
        assert_eq!(drain(app, owner, &docker, project).await, [], "no loop");
    }

    // A snapshot on standard is copied to docker once; no recipe there keeps a
    // failed docker record, so the next claims request nothing.
    let standard = http(
        app,
        RECORD,
        ready(project, "standard", '3'),
        Some(owner),
        "",
        "",
    )
    .await;
    assert_eq!(standard.status(), StatusCode::OK);
    assert_eq!(
        drain(app, owner, &docker, project).await,
        [(json!("docker"), json!("base"))]
    );
    let ended = body(http(app, RECORD, none, Some(owner), "", "").await).await;
    assert_eq!(ended["snapshot"]["build"]["status"], "failed");
    assert!(ended["snapshot"]["current"].is_null());
    for _ in 0..3 {
        assert_eq!(drain(app, owner, &docker, project).await, [], "no loop");
    }
    let kept = snapshots(pool, project).await?;
    assert_eq!(kept.len(), 2);
    assert!(
        kept.iter()
            .any(|row| row["runtime"] == "standard" && row["current"].is_object())
    );

    // Members see the reported runtimes and may not ask for another one.
    let listed = body(
        get(
            app,
            &format!("/api/v1/organizations/{org}/projects/{project}/snapshots"),
            cookie,
        )
        .await,
    )
    .await;
    assert_eq!(listed["runtimes"], json!(["docker"]));
    let refused = http(
        app,
        &rebuild,
        json!({"runtime":"standard"}),
        None,
        cookie,
        csrf,
    )
    .await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(
        drain(app, owner, &docker, project).await,
        [],
        "a refused request queues nothing"
    );
    Ok(())
}
