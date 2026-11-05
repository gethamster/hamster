use std::time::Duration;
use system_sandbox_access::{
    fences::Fences,
    limits::{Limits, budget},
};

#[tokio::test]
async fn one_tenants_rate_limit_does_not_consume_anothers_budget() {
    let limits = Limits::default();
    for _ in 0..120 {
        drop(limits.admit("tenant-a").await.expect("allowed request"));
    }
    assert!(limits.admit("tenant-a").await.is_err());
    assert!(limits.admit("tenant-b").await.is_ok());
}
#[tokio::test]
async fn forwards_do_not_starve_a_tenants_lifecycle_calls() {
    let limits = Limits::default();
    for _ in 0..120 {
        drop(
            limits
                .admit(&budget("tenant-a", "ForwardTcp"))
                .await
                .expect("allowed forward"),
        );
    }
    assert!(
        limits
            .admit(&budget("tenant-a", "ForwardTcp"))
            .await
            .is_err()
    );
    for method in ["CreateSandbox", "ExecSandbox", "DeleteSandbox"] {
        assert!(limits.admit(&budget("tenant-a", method)).await.is_ok());
    }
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
