//! Ports for tests that name a port first and listen on it later, as the owner does with the
//! ports in its records. A port the system hands out and gets back can go to another test in
//! between, so these come from below the range systems hand out, each with a lease.
use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};

const FIRST: u16 = 12_000;
/// Below 32768, where Linux starts to hand out ports; macOS starts higher.
const LAST: u16 = 31_999;
/// Ports in a row that belong to one lease, for an owner that counts up.
const RUN: u16 = 4;
/// A lease also holds the run this far above its own: the owner's workspace ports.
const OFFSET: u16 = super::workspace::WORKSPACE_PORT_OFFSET;
const RUNS_PER_BLOCK: u16 = OFFSET / RUN;
const BLOCKS: u16 = (LAST - FIRST + 1) / (2 * OFFSET);
const RUNS: usize = BLOCKS as usize * RUNS_PER_BLOCK as usize;

fn run(index: usize) -> u16 {
    let index = (index % RUNS) as u16;
    FIRST + index / RUNS_PER_BLOCK * 2 * OFFSET + index % RUNS_PER_BLOCK * RUN
}

fn lease(port: u16) -> Option<UdpSocket> {
    // The UDP port of the same number is the lease. It leaves the TCP port free to listen
    // on, no two processes can hold it, and it ends with its process.
    let lease = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).ok()?;
    let unused = (port..port + RUN)
        .chain(port + OFFSET..port + OFFSET + RUN)
        .all(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
    unused.then_some(lease)
}

/// A port nothing listens on, which no other test gets until this test ends, also when
/// each test runs in its own process. The next three, and the four from
/// `WORKSPACE_PORT_OFFSET` above it, are reserved with it.
pub(super) fn free_port() -> u16 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // Processes that start together begin at different places.
    let start = std::process::id() as usize * 7;
    let (port, lease) = (0..RUNS)
        .find_map(|_| {
            let port = run(start.wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed)));
            Some((port, lease(port)?))
        })
        .expect("a free test port");
    // Held by the test's own runtime, which ends with the test.
    tokio::spawn(async move {
        let _lease = lease;
        std::future::pending::<()>().await;
    });
    port
}

/// Runs the test `name` again in a process of its own and is true there. A program that is
/// just being started holds copies of the sockets of the process that starts it until it runs,
/// so among tests that start programs a port closed at that moment still reads as taken. The
/// owner's own process starts none.
pub(super) fn in_own_process(name: &str) -> bool {
    const CHILD: &str = "SYSTEM_TEST_OWN_PROCESS";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && output.contains("1 passed"),
        "{output}{}",
        String::from_utf8_lossy(&result.stderr)
    );
    false
}

#[test]
fn leases_share_no_port() {
    let mut ports: Vec<u16> = (0..RUNS)
        .map(run)
        .flat_map(|port| (port..port + RUN).chain(port + OFFSET..port + OFFSET + RUN))
        .collect();
    let count = ports.len();
    ports.sort_unstable();
    ports.dedup();
    assert_eq!(ports.len(), count);
    assert!(ports[0] >= FIRST && ports[count - 1] <= LAST);
}

#[test]
fn a_port_is_reserved_until_its_test_ends_and_can_be_listened_on() {
    if !in_own_process(
        "sandbox_owner::test_ports::a_port_is_reserved_until_its_test_ends_and_can_be_listened_on",
    ) {
        return;
    }
    let test = tokio::runtime::Runtime::new().unwrap();
    let port = test.block_on(async { free_port() });
    // Another process asks the same way: the system refuses the second lease.
    assert!(lease(port).is_none(), "reserved while the test runs");
    drop(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap());
    assert!(lease(port).is_none(), "a closed listener does not end it");
    drop(test);
    assert!(UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
}
