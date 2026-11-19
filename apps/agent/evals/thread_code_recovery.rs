//! Thread code recovery eval: work done in a lost sandbox comes back in its
//! replacement. Each case runs real git against a local bare "GitHub" remote:
//! generation 1 works and checkpoints, the replacement clones as the entry does,
//! the checkpoint is placed as the owner places it, and restore runs as the
//! entry runs it. Nothing is mocked except the network between them.
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
use system_agent::code_checkpoint::{self, Archive, MAX_BYTES, PART_BYTES};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Member",
            "-c",
            "user.email=member@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

struct World {
    _tmp: tempfile::TempDir,
    base: PathBuf,
}

impl World {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().to_path_buf();
        Self { _tmp: tmp, base }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }
    /// A bare remote seeded with `files` on `main`.
    fn remote(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let seed = self.path(&format!("seed-{name}"));
        std::fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-q", "-b", "main"]);
        for (file, content) in files {
            write(&seed.join(file), content);
        }
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "-qm", "initial"]);
        let bare = self.path(&format!("remote-{name}.git"));
        git(
            &self.base,
            &[
                "clone",
                "-q",
                "--bare",
                seed.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        bare
    }
    /// The entry's first-boot clone of `remote` into `<sandbox>/repos/<name>`.
    fn clone(&self, sandbox: &str, remote: &Path, name: &str) -> PathBuf {
        let dir = self.path(sandbox).join("repos").join(name);
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        git(
            &self.base,
            &[
                "clone",
                "-q",
                "--branch",
                "main",
                remote.to_str().unwrap(),
                dir.to_str().unwrap(),
            ],
        );
        dir
    }
    fn sandbox(&self, name: &str) -> PathBuf {
        let dir = self.path(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    /// What the owner uploads into `boot/code`, from System's receipt and parts.
    fn place(&self, name: &str, id: &str, archive: &Archive) -> PathBuf {
        let dir = self.path(name);
        std::fs::create_dir_all(&dir).unwrap();
        let parts: Vec<&[u8]> = archive.bytes.chunks(PART_BYTES).collect();
        for (index, part) in parts.iter().enumerate() {
            std::fs::write(dir.join(format!("part-{index:04}")), part).unwrap();
        }
        let receipt = json!({"id":id,"digest":archive.digest,"size":archive.bytes.len(),
            "parts":parts.len(),"generation":1,"savedAt":"2026-11-03T00:00:00Z"});
        std::fs::write(dir.join("checkpoint.json"), receipt.to_string()).unwrap();
        dir
    }
}

fn capture(sandbox: &Path) -> Archive {
    code_checkpoint::capture(sandbox)
        .unwrap()
        .expect("repositories to checkpoint")
}

fn repository<'a>(report: &'a Value, dir: &str) -> &'a Value {
    report["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["dir"] == dir)
        .unwrap_or_else(|| panic!("{dir} missing from {report}"))
}

/// Porcelain status, leading columns intact (staged and unstaged differ there).
fn status(dir: &Path) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn replacement_restores_branches_commits_and_uncommitted_work() {
    let world = World::new();
    let remote = world.remote(
        "web",
        &[
            ("app.txt", "v1\n"),
            ("old.txt", "old\n"),
            (".gitignore", "*.log\n"),
        ],
    );
    let first = world.sandbox("tm-thread");
    let web = world.clone("tm-thread", &remote, "web");
    git(&web, &["checkout", "-qb", "system/abc123-fix"]);
    write(&web.join("app.txt"), "v2 pushed\n");
    git(&web, &["commit", "-qam", "pushed work"]);
    git(&web, &["push", "-q", "-u", "origin", "system/abc123-fix"]);
    write(&web.join("app.txt"), "v3 committed\n");
    git(&web, &["commit", "-qam", "unpushed commit"]);
    let unpushed = git(&web, &["rev-parse", "HEAD"]);
    write(&web.join("app.txt"), "v4 uncommitted\n");
    write(&web.join("src/new.rs"), "fn new() {}\n");
    write(&web.join("staged.txt"), "staged\n");
    git(&web, &["add", "staged.txt"]);
    std::fs::remove_file(web.join("old.txt")).unwrap();
    write(&web.join("build.log"), "ignored\n");
    let before = status(&web);

    let archive = capture(&first);
    assert_eq!(
        status(&web),
        before,
        "capture must not touch the session's index or files"
    );

    // The sandbox is lost; the replacement clones fresh and restores.
    let second = world.sandbox("tm-thread-2");
    let fresh = world.clone("tm-thread-2", &remote, "web");
    // repository_checkout creates a delivery branch beside main, both still
    // at the remote base. This is just as pristine as the entry's clone.
    git(&fresh, &["checkout", "-qb", "threads/follow-up"]);
    assert_eq!(
        read(&fresh.join("app.txt")),
        "v1\n",
        "precondition: a fresh clone has none of the work"
    );
    let placed = world.place("boot-code", "checkpoint-1", &archive);
    let report = code_checkpoint::restore(&placed, &second);

    assert_eq!(report["status"], "restored", "{report}");
    let web_report = repository(&report, "repos/web");
    assert_eq!(web_report["status"], "restored", "{report}");
    assert_eq!(web_report["workingTreeRestored"], true);
    assert_eq!(
        git(&fresh, &["branch", "--show-current"]),
        "system/abc123-fix"
    );
    assert_eq!(
        git(&fresh, &["rev-parse", "HEAD"]),
        unpushed,
        "unpushed commit restored"
    );
    assert_eq!(read(&fresh.join("app.txt")), "v4 uncommitted\n");
    assert_eq!(read(&fresh.join("src/new.rs")), "fn new() {}\n");
    assert_eq!(read(&fresh.join("staged.txt")), "staged\n");
    assert!(!fresh.join("old.txt").exists(), "deletion restored");
    assert!(
        !fresh.join("build.log").exists(),
        "ignored files are not checkpointed"
    );
    assert_eq!(
        git(
            &fresh,
            &["rev-parse", "--abbrev-ref", "system/abc123-fix@{upstream}"]
        ),
        "origin/system/abc123-fix"
    );
    let restored = status(&fresh);
    for expected in [" M app.txt", " D old.txt", "?? src/new.rs", "?? staged.txt"] {
        assert!(
            restored.lines().any(|l| l == expected),
            "{expected} missing from\n{restored}"
        );
    }
    // The member can keep going: commit and push from the restored repository.
    git(&fresh, &["add", "-A"]);
    git(&fresh, &["commit", "-qm", "continue after restore"]);
    git(&fresh, &["push", "-q"]);
}

#[test]
fn repeat_boot_and_existing_work_are_never_overwritten() {
    let world = World::new();
    let remote = world.remote("web", &[("app.txt", "v1\n")]);
    let first = world.sandbox("one");
    let web = world.clone("one", &remote, "web");
    write(&web.join("app.txt"), "checkpointed\n");
    let archive = capture(&first);

    let second = world.sandbox("two");
    let fresh = world.clone("two", &remote, "web");
    let placed = world.place("boot", "checkpoint-1", &archive);
    assert_eq!(
        code_checkpoint::restore(&placed, &second)["status"],
        "restored"
    );
    // Work continues after restore, then the same sandbox boots again with the
    // same checkpoint (no newer one was saved yet).
    write(&fresh.join("app.txt"), "newer work\n");
    let again = code_checkpoint::restore(&placed, &second);
    assert_eq!(
        repository(&again, "repos/web")["status"],
        "already_restored",
        "{again}"
    );
    assert_eq!(read(&fresh.join("app.txt")), "newer work\n");
    // A different checkpoint never overwrites a repository that has work.
    let other = world.place("boot-other", "checkpoint-2", &archive);
    let kept = code_checkpoint::restore(&other, &second);
    assert_eq!(
        repository(&kept, "repos/web")["status"],
        "kept_existing",
        "{kept}"
    );
    assert_eq!(read(&fresh.join("app.txt")), "newer work\n");

    // A clean checkout is not pristine when another local branch holds work.
    let third = world.sandbox("three");
    let branched = world.clone("three", &remote, "web");
    git(&branched, &["checkout", "-qb", "local-work"]);
    write(&branched.join("app.txt"), "committed work\n");
    git(&branched, &["commit", "-qam", "keep local work"]);
    let tip = git(&branched, &["rev-parse", "HEAD"]);
    git(&branched, &["checkout", "-q", "main"]);
    let kept = code_checkpoint::restore(&other, &third);
    assert_eq!(repository(&kept, "repos/web")["status"], "kept_existing");
    assert_eq!(git(&branched, &["rev-parse", "local-work"]), tip);
}

#[test]
fn application_without_remote_is_restored_whole() {
    let world = World::new();
    let first = world.sandbox("one");
    let app = first.join("app");
    std::fs::create_dir_all(&app).unwrap();
    git(&app, &["init", "-q", "-b", "main"]);
    write(&app.join("index.js"), "console.log(1)\n");
    git(&app, &["add", "-A"]);
    git(&app, &["commit", "-qm", "Example application"]);
    git(&app, &["checkout", "-qb", "system/abc123-greeting"]);
    write(&app.join("index.js"), "console.log('hello')\n");
    git(&app, &["commit", "-qam", "greeting"]);
    write(&app.join("test.js"), "uncommitted test\n");
    let head = git(&app, &["rev-parse", "HEAD"]);
    let archive = capture(&first);

    let second = world.sandbox("two");
    let report = code_checkpoint::restore(&world.place("boot", "c1", &archive), &second);
    assert_eq!(repository(&report, "app")["status"], "restored", "{report}");
    let restored = second.join("app");
    assert_eq!(
        git(&restored, &["branch", "--show-current"]),
        "system/abc123-greeting"
    );
    assert_eq!(git(&restored, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(&restored, &["log", "--format=%s", "main", "-1"]),
        "Example application"
    );
    assert_eq!(read(&restored.join("test.js")), "uncommitted test\n");

    // A sandbox whose application already exists keeps it.
    let third = world.sandbox("three");
    std::fs::create_dir_all(third.join("app")).unwrap();
    write(&third.join("app/index.js"), "fresh copy\n");
    let kept = code_checkpoint::restore(&world.place("boot3", "c1", &archive), &third);
    assert_eq!(repository(&kept, "app")["status"], "kept_existing");
    assert_eq!(read(&third.join("app/index.js")), "fresh copy\n");
}

#[test]
fn work_pushed_after_the_checkpoint_is_kept() {
    let world = World::new();
    let remote = world.remote("web", &[("app.txt", "v1\n")]);
    let first = world.sandbox("one");
    let web = world.clone("one", &remote, "web");
    git(&web, &["checkout", "-qb", "system/t-fix"]);
    write(&web.join("app.txt"), "v2\n");
    git(&web, &["commit", "-qam", "v2"]);
    git(&web, &["push", "-q", "-u", "origin", "system/t-fix"]);
    write(&web.join("app.txt"), "v3 in progress\n");
    let archive = capture(&first);
    // The session commits and pushes after the checkpoint, then the sandbox is lost.
    write(&web.join("app.txt"), "v3 final\n");
    git(&web, &["commit", "-qam", "v3"]);
    git(&web, &["push", "-q"]);
    let pushed = git(&web, &["rev-parse", "HEAD"]);

    let second = world.sandbox("two");
    let fresh = world.clone("two", &remote, "web");
    let report = code_checkpoint::restore(&world.place("boot", "c1", &archive), &second);
    let web_report = repository(&report, "repos/web");
    assert_eq!(web_report["status"], "restored", "{report}");
    assert_eq!(
        git(&fresh, &["rev-parse", "HEAD"]),
        pushed,
        "newer pushed commit wins"
    );
    assert_eq!(read(&fresh.join("app.txt")), "v3 final\n");
    assert_eq!(web_report["workingTreeRestored"], false);
    assert!(
        web_report["notes"]
            .to_string()
            .contains("refs/system/checkpoint"),
        "{report}"
    );
    // The superseded uncommitted state is still reachable for the agent.
    assert_eq!(
        git(&fresh, &["show", "refs/system/checkpoint:app.txt"]),
        "v3 in progress"
    );
}

#[test]
fn default_branch_moving_on_does_not_block_restore() {
    let world = World::new();
    let remote = world.remote("web", &[("app.txt", "v1\n")]);
    let first = world.sandbox("one");
    let web = world.clone("one", &remote, "web");
    git(&web, &["checkout", "-qb", "system/t-fix"]);
    write(&web.join("feature.txt"), "feature\n");
    git(&web, &["add", "-A"]);
    git(&web, &["commit", "-qm", "feature"]);
    let feature = git(&web, &["rev-parse", "HEAD"]);
    let archive = capture(&first);
    // Someone else merges to main while the thread is away.
    let other = world.clone("other", &remote, "web");
    write(&other.join("other.txt"), "other\n");
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "other"]);
    git(&other, &["push", "-q", "origin", "main"]);
    let main = git(&other, &["rev-parse", "HEAD"]);

    let second = world.sandbox("two");
    let fresh = world.clone("two", &remote, "web");
    let report = code_checkpoint::restore(&world.place("boot", "c1", &archive), &second);
    assert_eq!(
        repository(&report, "repos/web")["status"],
        "restored",
        "{report}"
    );
    assert_eq!(git(&fresh, &["rev-parse", "HEAD"]), feature);
    assert_eq!(
        git(&fresh, &["rev-parse", "main"]),
        main,
        "newer main is kept, not rewound"
    );
}

#[test]
fn rewritten_history_and_corruption_fail_explicitly_without_damage() {
    let world = World::new();
    let remote = world.remote("web", &[("app.txt", "v1\n")]);
    let first = world.sandbox("one");
    let web = world.clone("one", &remote, "web");
    git(&web, &["checkout", "-qb", "system/t-fix"]);
    write(&web.join("app.txt"), "v2\n");
    git(&web, &["commit", "-qam", "v2"]);
    let archive = capture(&first);

    // Corrupted bytes: nothing is applied, and the report says why.
    let corrupt = world.place("corrupt", "c1", &archive);
    let mut bytes = std::fs::read(corrupt.join("part-0000")).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(corrupt.join("part-0000"), bytes).unwrap();
    let second = world.sandbox("two");
    let fresh = world.clone("two", &remote, "web");
    let report = code_checkpoint::restore(&corrupt, &second);
    assert_eq!(report["status"], "failed");
    assert!(
        report["error"].as_str().unwrap().contains("digest"),
        "{report}"
    );
    assert_eq!(git(&fresh, &["branch", "--show-current"]), "main");
    assert!(status(&fresh).is_empty());

    // main is force-rewritten so the checkpoint's base no longer exists.
    let rewrite = world.sandbox("rewrite");
    git(&rewrite, &["init", "-q", "-b", "main"]);
    write(&rewrite.join("app.txt"), "unrelated\n");
    git(&rewrite, &["add", "-A"]);
    git(&rewrite, &["commit", "-qm", "rewrite"]);
    git(
        &rewrite,
        &["push", "-q", "-f", remote.to_str().unwrap(), "main"],
    );
    git(&remote, &["gc", "-q", "--prune=now"]);
    let third = world.sandbox("three");
    let rewritten = world.clone("three", &remote, "web");
    let report = code_checkpoint::restore(&world.place("boot3", "c1", &archive), &third);
    let entry = repository(&report, "repos/web");
    assert_eq!(report["status"], "partial", "{report}");
    assert_eq!(entry["status"], "failed");
    assert!(
        entry["notes"]
            .to_string()
            .contains("commits this clone does not have"),
        "{report}"
    );
    assert_eq!(
        read(&rewritten.join("app.txt")),
        "unrelated\n",
        "clone left untouched"
    );
}

#[test]
fn unchanged_work_has_a_stable_state_digest() {
    let world = World::new();
    let remote = world.remote("web", &[("app.txt", "v1\n")]);
    let sandbox = world.sandbox("one");
    let web = world.clone("one", &remote, "web");
    write(&web.join("app.txt"), "dirty\n");
    let first = capture(&sandbox);
    let second = capture(&sandbox);
    assert_eq!(first.state_digest, second.state_digest);
    write(&web.join("app.txt"), "dirtier\n");
    assert_ne!(capture(&sandbox).state_digest, first.state_digest);
    assert!(
        code_checkpoint::capture(&world.sandbox("empty"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn oversized_checkpoint_is_refused_with_guidance() {
    let world = World::new();
    let remote = world.remote("web", &[("app.txt", "v1\n")]);
    let sandbox = world.sandbox("one");
    let web = world.clone("one", &remote, "web");
    std::fs::write(web.join("blob.bin"), noise(MAX_BYTES + 1024)).unwrap();
    let error = code_checkpoint::capture(&sandbox)
        .err()
        .expect("too large")
        .to_string();
    assert!(
        error.contains("limit") && error.contains(".gitignore"),
        "{error}"
    );
}

#[test]
fn large_archive_is_split_into_bounded_parts() {
    use base64::Engine;
    let world = World::new();
    let remote = world.remote("web", &[("app.txt", "v1\n")]);
    let sandbox = world.sandbox("one");
    let web = world.clone("one", &remote, "web");
    std::fs::write(web.join("asset.bin"), noise(PART_BYTES * 2 + 4096)).unwrap();
    let archive = capture(&sandbox);
    let bodies = code_checkpoint::requests(7, &archive);
    let (commit, parts) = bodies.split_last().unwrap();
    assert_eq!(parts.len(), 3);
    let mut joined = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        assert_eq!(part["action"], "part");
        assert_eq!(part["index"], index);
        assert_eq!(part["count"], 3);
        assert_eq!(part["generation"], 7);
        let data = base64::engine::general_purpose::STANDARD
            .decode(part["data"].as_str().unwrap())
            .unwrap();
        assert!(data.len() <= PART_BYTES);
        assert!(
            part.to_string().len() < 2 * 1024 * 1024,
            "fits the relay limit"
        );
        joined.extend(data);
    }
    assert_eq!(joined, archive.bytes);
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["digest"], archive.digest);
    assert_eq!(commit["size"], archive.bytes.len());
    // Restoring from those parts brings the asset back.
    let second = world.sandbox("two");
    let fresh = world.clone("two", &remote, "web");
    let report = code_checkpoint::restore(&world.place("boot", "c1", &archive), &second);
    assert_eq!(report["status"], "restored", "{report}");
    assert_eq!(
        std::fs::read(fresh.join("asset.bin")).unwrap(),
        std::fs::read(web.join("asset.bin")).unwrap()
    );
}

#[test]
fn unborn_and_detached_heads_restore() {
    let world = World::new();
    // An empty project repository: nothing committed yet.
    let empty = world.path("remote-empty.git");
    git(
        &world.base,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            empty.to_str().unwrap(),
        ],
    );
    let remote = world.remote("web", &[("app.txt", "v1\n")]);
    let first = world.sandbox("one");
    let fresh_empty = world.path("one/repos/empty");
    git(
        &world.base,
        &[
            "clone",
            "-q",
            empty.to_str().unwrap(),
            fresh_empty.to_str().unwrap(),
        ],
    );
    write(&fresh_empty.join("README.md"), "first file\n");
    let web = world.clone("one", &remote, "web");
    let head = git(&web, &["rev-parse", "HEAD"]);
    git(&web, &["checkout", "-q", "--detach", &head]);
    write(&web.join("app.txt"), "detached edit\n");
    let archive = capture(&first);

    let second = world.sandbox("two");
    let restored_empty = world.path("two/repos/empty");
    git(
        &world.base,
        &[
            "clone",
            "-q",
            empty.to_str().unwrap(),
            restored_empty.to_str().unwrap(),
        ],
    );
    let restored_web = world.clone("two", &remote, "web");
    let report = code_checkpoint::restore(&world.place("boot", "c1", &archive), &second);
    assert_eq!(report["status"], "restored", "{report}");
    assert_eq!(read(&restored_empty.join("README.md")), "first file\n");
    assert_eq!(git(&restored_web, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&restored_web, &["branch", "--show-current"]), "");
    assert_eq!(read(&restored_web.join("app.txt")), "detached edit\n");
}

#[test]
fn uncloned_repository_fails_while_others_restore() {
    let world = World::new();
    let web_remote = world.remote("web", &[("app.txt", "v1\n")]);
    let api_remote = world.remote("api", &[("api.txt", "v1\n")]);
    let first = world.sandbox("one");
    let web = world.clone("one", &web_remote, "web");
    let api = world.clone("one", &api_remote, "api");
    write(&web.join("app.txt"), "web work\n");
    write(&api.join("api.txt"), "api work\n");
    let archive = capture(&first);

    // In the replacement, the api clone failed (network), web cloned fine.
    let second = world.sandbox("two");
    let fresh_web = world.clone("two", &web_remote, "web");
    let report = code_checkpoint::restore(&world.place("boot", "c1", &archive), &second);
    assert_eq!(report["status"], "partial", "{report}");
    assert_eq!(repository(&report, "repos/web")["status"], "restored");
    assert_eq!(repository(&report, "repos/api")["status"], "failed");
    assert_eq!(read(&fresh_web.join("app.txt")), "web work\n");
    // The next boot clones api and retries; web is already restored.
    let fresh_api = world.clone("two", &api_remote, "api");
    let retry = code_checkpoint::restore(&world.place("boot", "c1", &archive), &second);
    assert_eq!(
        repository(&retry, "repos/web")["status"],
        "already_restored"
    );
    assert_eq!(
        repository(&retry, "repos/api")["status"],
        "restored",
        "{retry}"
    );
    assert_eq!(read(&fresh_api.join("api.txt")), "api work\n");
}

/// Incompressible bytes, so archive size tracks file size.
fn noise(length: usize) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}
