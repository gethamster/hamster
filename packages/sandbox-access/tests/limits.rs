use std::time::Duration;
use system_sandbox_access::{
    ApiError,
    fences::Fences,
    limits::{LIFECYCLE_LIMIT, Limits, budget},
    store::Caller,
};
use tokio::sync::OwnedSemaphorePermit;

async fn admit_budget(
    limits: &Limits,
    tenant: &str,
    method: &str,
    caller: Caller,
) -> Result<OwnedSemaphorePermit, ApiError> {
    let (key, limit) = budget(tenant, method, caller);
    limits.admit(&key, limit).await
}
#[tokio::test]
async fn one_tenants_rate_limit_does_not_consume_anothers_budget() {
    let limits = Limits::default();
    for _ in 0..120 {
        drop(
            limits
                .admit("tenant-a", LIFECYCLE_LIMIT)
                .await
                .expect("allowed request"),
        );
    }
    assert!(limits.admit("tenant-a", LIFECYCLE_LIMIT).await.is_err());
    assert!(limits.admit("tenant-b", LIFECYCLE_LIMIT).await.is_ok());
}
#[test]
fn budgets_key_forwards_by_role_and_leave_lifecycle_at_120() {
    assert_eq!(
        budget("tenant-a", "ForwardTcp", Caller::Runtime),
        ("tenant-a:forward:runtime".to_owned(), 600)
    );
    assert_eq!(
        budget("tenant-a", "ForwardTcp", Caller::Owner),
        ("tenant-a:forward:owner".to_owned(), 600)
    );
    // Policy rejects ForwardTcp from Studio; only the key shape is pinned here.
    assert_eq!(
        budget("tenant-a", "ForwardTcp", Caller::Studio).0,
        "tenant-a:forward:studio"
    );
    for caller in [Caller::Runtime, Caller::Owner, Caller::Studio] {
        assert_eq!(
            budget("tenant-a", "CreateSandbox", caller),
            ("tenant-a".to_owned(), 120)
        );
    }
}
#[tokio::test]
async fn runtime_forwards_allow_600_and_the_601st_fails() {
    let limits = Limits::default();
    for _ in 0..600 {
        drop(
            admit_budget(&limits, "tenant-a", "ForwardTcp", Caller::Runtime)
                .await
                .expect("allowed forward"),
        );
    }
    assert!(
        admit_budget(&limits, "tenant-a", "ForwardTcp", Caller::Runtime)
            .await
            .is_err_and(|e| e.1 == "rate_limited")
    );
}
#[tokio::test]
async fn each_role_has_its_own_forward_window() {
    let limits = Limits::default();
    for _ in 0..600 {
        drop(
            admit_budget(&limits, "tenant-a", "ForwardTcp", Caller::Runtime)
                .await
                .expect("allowed forward"),
        );
    }
    assert!(
        admit_budget(&limits, "tenant-a", "ForwardTcp", Caller::Owner)
            .await
            .is_ok()
    );
    assert!(
        admit_budget(&limits, "tenant-b", "ForwardTcp", Caller::Runtime)
            .await
            .is_ok()
    );
}
#[tokio::test]
async fn forwards_do_not_starve_a_tenants_lifecycle_calls() {
    let limits = Limits::default();
    for _ in 0..600 {
        drop(
            admit_budget(&limits, "tenant-a", "ForwardTcp", Caller::Runtime)
                .await
                .expect("allowed forward"),
        );
    }
    for method in ["CreateSandbox", "ExecSandbox", "DeleteSandbox"] {
        assert!(
            admit_budget(&limits, "tenant-a", method, Caller::Runtime)
                .await
                .is_ok()
        );
    }
}
#[tokio::test]
async fn lifecycle_calls_stay_at_120() {
    let limits = Limits::default();
    for _ in 0..120 {
        drop(
            admit_budget(&limits, "tenant-a", "CreateSandbox", Caller::Runtime)
                .await
                .expect("allowed lifecycle call"),
        );
    }
    assert!(
        admit_budget(&limits, "tenant-a", "ExecSandbox", Caller::Runtime)
            .await
            .is_err_and(|e| e.1 == "rate_limited")
    );
}
#[tokio::test]
async fn the_129th_concurrent_permit_is_concurrency_limited() {
    let limits = Limits::default();
    let mut held = Vec::new();
    for _ in 0..128 {
        held.push(
            admit_budget(&limits, "tenant-a", "ForwardTcp", Caller::Runtime)
                .await
                .expect("permit"),
        );
    }
    assert!(
        admit_budget(&limits, "tenant-a", "ForwardTcp", Caller::Owner)
            .await
            .is_err_and(|e| e.1 == "concurrency_limited")
    );
}
#[tokio::test]
async fn replacement_waits_for_live_calls_and_other_tenants_continue() {
    let fences = Fences::default();
    let reader = fences.acquire("tenant-a", "job", "ExecSandbox").await;
    assert!(
        tokio::time::timeout(
            Duration::from_millis(10),
            fences.acquire("tenant-a", "job", "DeleteSandbox")
        )
        .await
        .is_err()
    );
    drop(fences.acquire("tenant-b", "job", "DeleteSandbox").await);
    drop(reader);
    assert!(
        tokio::time::timeout(
            Duration::from_secs(1),
            fences.acquire("tenant-a", "job", "DeleteSandbox")
        )
        .await
        .is_ok()
    );
}
