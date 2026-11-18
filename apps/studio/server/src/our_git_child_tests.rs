use super::*;
use std::os::unix::fs::PermissionsExt;

fn settings(directory: &Path, script: &str) -> Settings {
    let program = directory.join("our-git");
    std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A free loopback port: nothing answers there, so the supervisor starts the child.
    let listen = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    Settings {
        program,
        listen,
        cgroup: directory.join("cgroup"),
    }
}

fn lines(path: &Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

#[test]
fn memory_in_use_leaves_out_droppable_file_pages_and_needs_a_limit() {
    let directory = tempfile::tempdir().unwrap();
    let write =
        |name: &str, value: &str| std::fs::write(directory.path().join(name), value).unwrap();
    write("memory.current", "900\n");
    write(
        "memory.stat",
        "anon 500\nfile 400\nshmem 100\nfile_mapped 50\ninactive_file 300\n",
    );
    write("memory.max", "max\n");
    assert_eq!(usage(directory.path()), None, "no limit, no watchdog");
    write("memory.max", "1000\n");
    assert_eq!(usage(directory.path()), Some((600, 1000)));
}

#[tokio::test]
async fn a_child_that_stops_is_started_again_with_its_settings() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("starts");
    let script = format!(
        r#"echo "$1 $2 $3 $WALGIT__SERVER__LISTEN $WALGIT__SERVER__AUTH__MODE $WALGIT__SERVER__MAX_CONCURRENT_PER_REPO" >> {}"#,
        log.display()
    );
    let settings = settings(directory.path(), &script);
    let listen = settings.listen;
    let task = tokio::spawn(supervise(settings));
    for _ in 0..100 {
        if lines(&log) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    task.abort();
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.lines().count() >= 2, "restarted after exit: {text}");
    assert_eq!(
        text.lines().next().unwrap(),
        format!("serve --config /dev/null {listen} token 2")
    );
}

#[tokio::test]
async fn the_watchdog_stops_the_child_and_everything_it_started() {
    let directory = tempfile::tempdir().unwrap();
    let pids = directory.path().join("pids");
    // The child starts a grandchild, as the Git service starts Git.
    let script = format!(
        "sleep 600 &\necho $! >> {0}\necho $$ >> {0}\nwait",
        pids.display()
    );
    let settings = settings(directory.path(), &script);
    let cgroup = settings.cgroup.clone();
    std::fs::create_dir(&cgroup).unwrap();
    std::fs::write(cgroup.join("memory.max"), "1000").unwrap();
    std::fs::write(cgroup.join("memory.stat"), "file 0\nshmem 0\n").unwrap();
    std::fs::write(cgroup.join("memory.current"), "100").unwrap();
    let task = tokio::spawn(supervise(settings));
    for _ in 0..100 {
        if lines(&pids) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let first: Vec<String> = std::fs::read_to_string(&pids)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        first.len(),
        2,
        "one child and one grandchild while memory is low"
    );
    let alive = |pid: &str| {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    assert!(first.iter().all(|pid| alive(pid)));
    std::fs::write(cgroup.join("memory.current"), "850").unwrap();
    for _ in 0..100 {
        if !first.iter().any(|pid| alive(pid)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !first.iter().any(|pid| alive(pid)),
        "child and grandchild are both stopped"
    );
    task.abort();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let all: Vec<String> = std::fs::read_to_string(&pids)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        !all.iter().any(|pid| alive(pid)),
        "nothing outlives the supervisor"
    );
}

#[tokio::test]
async fn a_child_that_exits_leaves_no_process_it_started() {
    let directory = tempfile::tempdir().unwrap();
    let pids = directory.path().join("pids");
    // The child exits at once; the process it started would run on.
    let script = format!("sleep 600 &\necho $! >> {}", pids.display());
    let task = tokio::spawn(supervise(settings(directory.path(), &script)));
    for _ in 0..100 {
        if lines(&pids) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let first = std::fs::read_to_string(&pids)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let alive = std::process::Command::new("kill")
        .args(["-0", &first])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success();
    task.abort();
    assert!(!alive, "the orphaned process is stopped with its group");
}
