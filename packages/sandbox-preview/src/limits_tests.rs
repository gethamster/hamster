use super::*;
#[tokio::test(start_paused = true)]
async fn rate_and_stream_limits_stay_finite_and_expire_without_credential_rotation() {
    let limits = Limits::default();
    for _ in 0..120 {
        drop(limits.admit("tenant").await.expect("within rate"));
    }
    assert!(limits.admit("tenant").await.is_err());
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(limits.admit("tenant").await.is_ok());
    let mut permits = Vec::new();
    for key in 0..128 {
        permits.push(
            limits
                .admit(&format!("preview-{key}"))
                .await
                .expect("within concurrency"),
        );
    }
    assert!(limits.admit("next").await.is_err());
    drop(permits);
    assert!(limits.admit("next").await.is_ok());
    for key in 128..300 {
        drop(limits.admit(&format!("preview-{key}")).await.ok());
    }
    assert!(limits.admit("new-key").await.is_err());
}
