//! The owner opens an environment's tunnels before it asks Studio to activate it. A port that
//! is taken at that moment ends the attempt, so Studio receives no activation request.
use super::*;
use test_ports::in_own_process;

const IN_USE: &str = "in use";

/// A created workspace whose first boot is still to come, and Studio refuses to activate it.
async fn never_booted() -> (Harness, String, Value) {
    let mocks = vec![lifecycle("workspace_activate", 409)];
    let mut h = Harness::thread(Some(Phase::Ready), mocks).await;
    let key = standard_workspace(&mut h);
    h.owner
        .store
        .update(&key, |r| Record {
            generation: None,
            ..r
        })
        .unwrap();
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    (h, key, work)
}

/// Another program holds the port. The sandbox stays, and the next attempt activates it.
#[tokio::test]
async fn a_port_someone_else_holds_delays_the_activation_and_keeps_the_sandbox() {
    if !in_own_process(
        "sandbox_owner::recovery_tests::tunnel_port_tests::a_port_someone_else_holds_delays_the_activation_and_keeps_the_sandbox",
    ) {
        return;
    }
    let (mut h, key, work) = never_booted().await;
    let port = free_port();
    let other = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    h.owner
        .store
        .update(&key, |r| Record { port, ..r })
        .unwrap();

    let error = h.owner.converge(&work).await.unwrap_err();
    assert!(format!("{error:#}").contains(IN_USE), "{error:#}");
    assert!(h.sent("workspace_activate").await.is_empty());

    drop(other);
    assert!(h.owner.converge(&work).await.is_err(), "Studio refuses it");
    let activations = h.sent("workspace_activate").await;
    assert_eq!(activations.len(), 1);
    assert_eq!(activations[0]["sandboxId"], SANDBOX);
    assert!(h.placement.calls().is_empty(), "{:?}", h.placement.calls());
}

/// Studio refused the first activation, so the tunnels of that attempt are still open. The
/// next attempt must reach Studio too: it must not find its own port taken.
#[tokio::test]
async fn an_attempt_after_a_refused_activation_reaches_studio_again() {
    if !in_own_process(
        "sandbox_owner::recovery_tests::tunnel_port_tests::an_attempt_after_a_refused_activation_reaches_studio_again",
    ) {
        return;
    }
    let (mut h, _, work) = never_booted().await;
    for attempt in 1..=3 {
        let error = h.owner.converge(&work).await.unwrap_err();
        assert!(
            !format!("{error:#}").contains(IN_USE),
            "attempt {attempt}: {error:#}"
        );
        assert_eq!(h.sent("workspace_activate").await.len(), attempt);
    }
}

/// The same on the runtime the owner runs on, where other threads close the old tunnels.
#[tokio::test(flavor = "multi_thread")]
async fn open_tunnels_reopen_on_their_own_ports() {
    if !in_own_process(
        "sandbox_owner::recovery_tests::tunnel_port_tests::open_tunnels_reopen_on_their_own_ports",
    ) {
        return;
    }
    const ROUNDS: usize = 200;
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let mut taken = 0;
    for _ in 0..ROUNDS {
        // A failed reopening leaves no tunnel: open them first.
        while !h.owner.tunnels.contains_key(THREAD) {
            let _ = h.owner.forward(THREAD).await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        if let Err(error) = h.owner.forward(THREAD).await {
            assert!(format!("{error:#}").contains(IN_USE), "{error:#}");
            taken += 1;
        }
    }
    assert_eq!(taken, 0, "of {ROUNDS} reopenings found their port taken");
}

/// A tunnel that does not end holds the owner up for a moment only. Its port then reads as
/// taken, as any other taken port does.
#[tokio::test]
async fn a_port_that_never_closes_holds_the_owner_up_for_a_moment_only() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let port = h.owner.store.get(THREAD).unwrap().port;
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (listens, listening) = tokio::sync::oneshot::channel();
    // A blocking task that has started cannot be aborted.
    let stuck = tokio::task::spawn_blocking(move || {
        let _listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        listens.send(()).unwrap();
        let _ = released.recv();
    });
    listening.await.unwrap();
    h.owner
        .tunnels
        .insert(THREAD.into(), [stuck, tokio::spawn(async {})]);
    let error = tokio::time::timeout(Duration::from_secs(30), h.owner.forward(THREAD))
        .await
        .expect("the owner goes on")
        .unwrap_err();
    assert!(format!("{error:#}").contains(IN_USE), "{error:#}");
    drop(release);
}
