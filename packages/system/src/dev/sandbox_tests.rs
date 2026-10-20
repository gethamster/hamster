use super::*;
use std::{fs, process::Command};

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "user.name=Sandbox Test",
            "-c",
            "user.email=sandbox@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("source");
    let volume = root.join("volume");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&volume).unwrap();
    git(&source, &["init", "-b", "main"]);
    fs::write(source.join("tracked"), "committed").unwrap();
    fs::write(source.join(".gitignore"), "ignored\n").unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-m", "initial"]);
    (temp, source, volume)
}

#[test]
fn checkout_is_independent_and_contains_only_requested_committed_state() {
    let (_temp, source, volume) = fixture();
    let first = git(&source, &["rev-parse", "HEAD"]);
    fs::write(source.join("tracked"), "later commit").unwrap();
    git(&source, &["commit", "-am", "second"]);
    let head = git(&source, &["rev-parse", "HEAD"]);
    fs::write(source.join("tracked"), "dirty").unwrap();
    fs::write(source.join("untracked"), "untracked").unwrap();
    fs::write(source.join("ignored"), "private").unwrap();
    let before = git(&source, &["status", "--porcelain"]);
    let report = create_checkout(&volume, "test-work", &source, &first).unwrap();
    let repo = Path::new(report["repository"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(repo.join("tracked")).unwrap(),
        "committed"
    );
    assert!(!repo.join("ignored").exists());
    assert!(!repo.join("untracked").exists());
    assert!(repo.join(".git").is_dir());
    assert!(!repo.join(".git/commondir").exists());
    assert!(!repo.join(".git/objects/info/alternates").exists());
    assert_eq!(git(repo, &["branch", "--show-current"]), "codex/test-work");
    assert!(git(repo, &["remote"]).is_empty());
    fs::write(repo.join("tracked"), "agent change").unwrap();
    git(repo, &["commit", "-am", "agent"]);
    assert_eq!(git(&source, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&source, &["status", "--porcelain"]), before);
    assert_eq!(fs::read_to_string(source.join("tracked")).unwrap(), "dirty");
    assert!(!git(&source, &["branch", "--list"]).contains("codex/test-work"));
    assert!(repo.parent().unwrap().join("tmp").is_dir());
    assert!(repo.parent().unwrap().join("cache").is_dir());
}

#[test]
fn refuses_invalid_names_revisions_and_occupied_destinations() {
    let (_temp, source, volume) = fixture();
    for name in [
        "",
        "../escape",
        "a/b",
        "-x",
        "with space",
        "UPPER",
        ".hidden",
    ] {
        assert!(
            create_checkout(&volume, name, &source, "HEAD").is_err(),
            "{name}"
        );
    }
    assert!(create_checkout(&volume, "bad-ref", &source, "--all").is_err());
    assert!(!volume.join("sandboxes/bad-ref").exists());
    create_checkout(&volume, "one", &source, "HEAD").unwrap();
    let sentinel = volume.join("sandboxes/one/keep");
    fs::write(&sentinel, "keep").unwrap();
    assert!(create_checkout(&volume, "one", &source, "HEAD").is_err());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep");
}

#[test]
fn refuses_symlinks_and_relative_paths() {
    let (_temp, source, volume) = fixture();
    assert!(create_checkout(Path::new("."), "one", &source, "HEAD").is_err());
    assert!(create_checkout(&volume, "one", Path::new("."), "HEAD").is_err());
    #[cfg(unix)]
    {
        let link = volume.join("sandboxes");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(create_checkout(&volume, "one", &source, "HEAD").is_err());
        assert!(!source.join("one").exists());
    }
}

#[test]
fn public_creation_rejects_an_ordinary_unmounted_directory() {
    let (_temp, source, volume) = fixture();
    assert!(create(&volume, "one", &source, "HEAD").is_err());
    assert!(!volume.join("sandboxes").exists());
}

#[test]
fn source_can_already_be_on_the_requested_branch() {
    let (_temp, source, volume) = fixture();
    let first = git(&source, &["rev-parse", "HEAD"]);
    git(&source, &["checkout", "-b", "codex/continued"]);
    fs::write(source.join("tracked"), "newer").unwrap();
    git(&source, &["commit", "-am", "newer"]);
    let report = create_checkout(&volume, "continued", &source, &first).unwrap();
    let repo = Path::new(report["repository"].as_str().unwrap());
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), first);
    assert_eq!(
        git(&source, &["branch", "--show-current"]),
        "codex/continued"
    );
    assert_eq!(fs::read_to_string(source.join("tracked")).unwrap(), "newer");
}
