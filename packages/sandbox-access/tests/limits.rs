use std::time::Duration;
use system_sandbox_access::{
    ApiError,
    fences::Fences,
    limits::{LIFECYCLE_LIMIT, Limits, OWNER_LIFECYCLE_LIMIT, budget, spender},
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
fn budgets_key_every_call_by_role() {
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
    assert_eq!(
        budget("tenant-a", "CreateSandbox", Caller::Runtime),
        ("tenant-a:lifecycle:runtime".to_owned(), 120)
    );
    assert_eq!(
        budget("tenant-a", "UpdateProvider", Caller::Studio),
        ("tenant-a:lifecycle:studio".to_owned(), 120)
    );
    // Sign-in sandbox calls never spend the window of Studio's provider writes.
    for method in ["CreateSandbox", "GetSandbox", "DeleteSandbox", "ExecSandboxInteractive"] {
        assert_eq!(
            budget("tenant-a", method, Caller::Studio),
            ("tenant-a:sign-in:studio".to_owned(), 120)
        );
    }
    assert_eq!(
        budget("tenant-a", "GetSandbox", Caller::Owner),
        ("tenant-a:lifecycle:owner".to_owned(), 600)
    );
}
#[tokio::test]
async fn one_roles_lifecycle_calls_do_not_spend_anothers() {
    let limits = Limits::default();
    for _ in 0..OWNER_LIFECYCLE_LIMIT {
        drop(
            admit_budget(&limits, "tenant-a", "GetSandbox", Caller::Owner)
                .await
                .expect("allowed owner call"),
        );
    }
    assert!(
        admit_budget(&limits, "tenant-a", "GetSandbox", Caller::Owner)
            .await
            .is_err_and(|e| e.1 == "rate_limited")
    );
    assert!(
        admit_budget(&limits, "tenant-a", "UpdateProvider", Caller::Studio)
            .await
            .is_ok()
    );
    assert!(
        admit_budget(&limits, "tenant-a", "CreateSandbox", Caller::Runtime)
            .await
            .is_ok()
    );
    assert!(
        admit_budget(&limits, "tenant-b", "GetSandbox", Caller::Owner)
            .await
            .is_ok()
    );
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
async fn a_runtimes_lifecycle_calls_stay_at_120() {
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
#[test]
fn a_call_is_counted_under_its_role_and_a_bounded_method_name() {
    assert_eq!(spender(Caller::Owner, "GetSandbox"), "owner:GetSandbox");
    assert_eq!(
        spender(Caller::Studio, "CreateProvider"),
        "studio:CreateProvider"
    );
    // Admission runs before policy, so the method is the caller's own text.
    assert_eq!(
        spender(Caller::Runtime, "Exec Sandbox=1\n"),
        "runtime:ExecSandbox1"
    );
    assert_eq!(
        spender(Caller::Runtime, &"a".repeat(500)).len(),
        "runtime:".len() + 48
    );
}
#[tokio::test]
async fn a_counted_call_spends_the_same_window_as_an_uncounted_one() {
    let limits = Limits::default();
    for call in 0..LIFECYCLE_LIMIT {
        let admitted = if call % 2 == 0 {
            limits
                .admit_as("tenant-a", LIFECYCLE_LIMIT, "owner:GetSandbox")
                .await
        } else {
            limits.admit("tenant-a", LIFECYCLE_LIMIT).await
        };
        drop(admitted.expect("allowed request"));
    }
    for _ in 0..2 {
        assert!(
            limits
                .admit_as("tenant-a", LIFECYCLE_LIMIT, "studio:CreateProvider")
                .await
                .is_err_and(|e| e.1 == "rate_limited")
        );
    }
    assert!(
        limits
            .admit_as("tenant-b", LIFECYCLE_LIMIT, "owner:GetSandbox")
            .await
            .is_ok()
    );
}
