use super::*;
use crate::config::{THREAD_TEMPLATE, test_project_placement};
use uuid::Uuid;

const TENANT: &str = "tenant-a";
const PROJECT: Uuid = Uuid::from_u128(0x0123_4567_89ab_4def_8123_4567_89ab_cdef);

fn hex(digit: char) -> String {
    digit.to_string().repeat(64)
}

async fn config() -> Config {
    crate::test_fixture::fixture()
        .await
        .app
        .config
        .as_ref()
        .clone()
}

fn thread_image(config: &Config) -> String {
    config.thread_image().expect("thread image").to_owned()
}

/// A record access serves: in the tenant's project repository, built on the
/// current thread image.
fn ready(config: &Config) -> StudioSnapshot {
    StudioSnapshot {
        project: PROJECT,
        image: format!(
            "registry.example/team/snapshots/{TENANT}/{PROJECT}@sha256:{}",
            hex('1')
        ),
        base_image: thread_image(config),
    }
}

fn own_template() -> String {
    ProjectPlacement::template_for(PROJECT)
}

fn fallback(config: &Config, snapshot: Option<&StudioSnapshot>) -> Fallback {
    match decide(config, &own_template(), TENANT, snapshot) {
        Some(StartImage::ThreadImage { image, reason }) => {
            assert_eq!(image, thread_image(config), "{reason:?}");
            reason
        }
        other => panic!("expected the thread image, got {other:?}"),
    }
}

#[tokio::test]
async fn a_served_record_names_the_snapshot_image_the_template_got() {
    let config = config().await;
    let snapshot = ready(&config);
    let decided = decide(&config, &own_template(), TENANT, Some(&snapshot));
    assert_eq!(
        decided,
        Some(StartImage::Snapshot {
            image: snapshot.image.clone()
        })
    );
    assert_eq!(
        config
            .placement_with(&own_template(), TENANT, Some(&snapshot))
            .map(|placement| placement.image),
        Some(snapshot.image.as_str())
    );
}

#[tokio::test]
async fn no_record_starts_on_the_thread_image() {
    let config = config().await;
    assert_eq!(fallback(&config, None), Fallback::NoSnapshot);
}

#[tokio::test]
async fn a_record_built_on_an_earlier_thread_image_is_stale() {
    let config = config().await;
    let stale = StudioSnapshot {
        base_image: format!("registry.example/thread-minion@sha256:{}", hex('9')),
        ..ready(&config)
    };
    assert_eq!(fallback(&config, Some(&stale)), Fallback::StaleBase);
}

#[tokio::test]
async fn refused_records_name_the_failed_check() {
    let config = config().await;
    let snapshot = ready(&config);
    let repository = format!("registry.example/team/snapshots/{TENANT}/{PROJECT}");
    for (image, base, reason) in [
        (
            format!("{repository}:latest"),
            snapshot.base_image.clone(),
            Fallback::NotDigestPinned,
        ),
        (
            format!("{repository}@sha256:{}", "1".repeat(63)),
            snapshot.base_image.clone(),
            Fallback::NotDigestPinned,
        ),
        (
            format!(
                "registry.example/team/snapshots/tenant-b/{PROJECT}@sha256:{}",
                hex('1')
            ),
            snapshot.base_image.clone(),
            Fallback::OutsideRepository,
        ),
        (
            format!(
                "evil.example/snapshots/{TENANT}/{PROJECT}@sha256:{}",
                hex('1')
            ),
            snapshot.base_image.clone(),
            Fallback::OutsideRepository,
        ),
        (
            snapshot.image.clone(),
            "registry.example/thread-minion:latest".to_owned(),
            Fallback::BaseNotPinned,
        ),
    ] {
        let record = StudioSnapshot {
            image: image.clone(),
            base_image: base,
            ..snapshot.clone()
        };
        assert!(!config.accepts_snapshot(TENANT, &record), "{image}");
        assert_eq!(fallback(&config, Some(&record)), reason, "{image}");
    }
    // A record for another project never serves this project's template.
    let foreign = StudioSnapshot {
        project: Uuid::from_u128(7),
        ..snapshot.clone()
    };
    assert_eq!(fallback(&config, Some(&foreign)), Fallback::OtherProject);
}

#[tokio::test]
async fn a_runtime_without_a_snapshot_repository_refuses_records() {
    let mut config = config().await;
    let local = format!("sha256:{}", hex('c'));
    config.owner_placements[0].image = local.clone();
    let snapshot = StudioSnapshot {
        base_image: local,
        ..ready(&config)
    };
    assert_eq!(
        fallback(&config, Some(&snapshot)),
        Fallback::NoSnapshotRepository
    );
}

#[tokio::test]
async fn an_operator_placement_wins_and_says_so() {
    let config = config().await;
    let operator = test_project_placement(PROJECT);
    let config = config.with_project_placements(vec![operator.clone()]);
    let snapshot = ready(&config);
    for record in [None, Some(&snapshot)] {
        assert_eq!(
            decide(&config, &operator.template, TENANT, record),
            Some(StartImage::Operator {
                image: operator.image.clone()
            })
        );
    }
}

#[tokio::test]
async fn owner_and_unknown_templates_have_no_start_image() {
    let config = config().await;
    let snapshot = ready(&config);
    for template in [THREAD_TEMPLATE, "team-workspace", "snap-zz"] {
        assert_eq!(decide(&config, template, TENANT, Some(&snapshot)), None);
    }
}

#[test]
fn the_header_is_compact_json_the_owner_forwards() {
    let image = format!("registry.example/thread-minion@sha256:{}", hex('c'));
    let start = StartImage::ThreadImage {
        image: image.clone(),
        reason: Fallback::StaleBase,
    };
    let value = start.header_value().expect("header value");
    let json: serde_json::Value = serde_json::from_slice(value.as_bytes()).expect("JSON header");
    assert_eq!(
        json,
        serde_json::json!({"source": "thread-image", "image": image, "reason": "stale-base"})
    );
    assert_eq!(
        serde_json::from_value::<StartImage>(json).expect("round trip"),
        start
    );
}
