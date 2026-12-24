use super::*;
use std::{
    io::{BufRead, BufReader},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
};

const CHANGED: &str = "changed on the way";

fn fixture() -> Result<(Session, Job)> {
    fixture_with(&[])
}

/// The commit of `history` and a bundle of it. The bundle names HEAD, and `more` if given.
fn history(text: &str, more: Option<&str>) -> Result<(String, Vec<u8>)> {
    let folder = tempfile::tempdir()?;
    let git = |args: &[&str]| -> Result<String> {
        let out = Command::new("/usr/bin/git")
            .current_dir(folder.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .output()?;
        ensure!(out.status.success());
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    };
    git(&["init", "--quiet"])?;
    git(&["commit", "--quiet", "--allow-empty", "-m", text])?;
    let mut create = vec!["bundle", "create", "--quiet", "out.bundle", "HEAD"];
    if let Some(name) = more {
        git(&["branch", name])?;
        create.push(name);
    }
    git(&create)?;
    Ok((
        git(&["rev-parse", "HEAD"])?,
        fs::read(folder.path().join("out.bundle"))?,
    ))
}

/// A job with more signed files. Its build records the two input variables.
fn fixture_with(extra: &[(&str, Vec<u8>)]) -> Result<(Session, Job)> {
    let source = tempfile::tempdir()?;
    let dir = source.path();
    fs::create_dir(dir.join(".dagger"))?;
    fs::write(dir.join("main.c"), "int main(void) {return 0;}")?;
    fs::write(
        dir.join(".dagger/recipe.json"),
        json!({
            "schema_version":1,"module":".","build":"build","checks":{"test":"test"}
        })
        .to_string(),
    )?;
    fs::write(dir.join(".dagger/native.json"),json!({
        "schema_version":1,"artifacts":"out","checks":{"test":[
        // Nix comes last, so it never replaces a tool that builds find today.
        ["/bin/sh","-c","case \"$PATH\" in *:/sbin:/nix/var/nix/profiles/default/bin) ;; *) exit 1;; esac"],
        ["/bin/sh","-c","test -z \"$AWS_ACCESS_KEY_ID$AWS_SECRET_ACCESS_KEY$AWS_SESSION_TOKEN\""]]},
        "build":[["/bin/mkdir","out"],["/usr/bin/clang","main.c","-o","out/helper"],
        ["/bin/sh","-c","printf '%s\n%s\n' \"${RELEASE_ARTIFACT_INPUTS-unset}\" \"${RELEASE_SOURCE_INPUTS-unset}\" > out/inputs"]]
    }).to_string())?;
    let git = |args: &[&str]| -> Result<String> {
        let out = Command::new("/usr/bin/git")
            .current_dir(dir)
            .args(args)
            .output()?;
        ensure!(out.status.success());
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    };
    git(&["init", "--quiet"])?;
    git(&["add", "--all"])?;
    let tree = git(&["write-tree"])?;
    let mut tar = tar::Builder::new(Vec::new());
    tar.append_dir_all(".dagger", dir.join(".dagger"))?;
    tar.append_path_with_name(dir.join("main.c"), "main.c")?;
    let bytes = tar.into_inner()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut rows = vec![json!({"name":"source.tar","size":bytes.len(),
        "sha384":hex::encode(Sha384::digest(&bytes))})];
    let mut contents = BTreeMap::from([(rows[0]["sha384"].clone().to_string(), bytes)]);
    for (name, data) in extra {
        if *name == CHANGED {
            // Send other bytes, of the same size, for the file before this one.
            let last = rows.last().unwrap()["sha384"].to_string();
            contents.get_mut(&last).unwrap()[600] ^= 1;
            continue;
        }
        let digest = json!(hex::encode(Sha384::digest(data)));
        rows.push(json!({"name":name,"size":data.len(),"sha384":digest}));
        contents.insert(digest.to_string(), data.clone());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let active = stop.clone();
    listener.set_nonblocking(true)?;
    thread::spawn(move || {
        let mut disconnected = None;
        while !active.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(s) = line.to_lowercase().strip_prefix("content-length:") {
                    length = s.trim().parse().unwrap();
                }
                if line.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            let response = if request["type"] == "input" {
                if disconnected.is_none() {
                    // Lose the first response after reading the complete request.
                    disconnected = Some(request);
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: 32\r\nConnection: close\r\n\r\n{{"
                    )
                    .unwrap();
                    continue;
                }
                let first = disconnected.as_ref().unwrap();
                if request["sha384"] == first["sha384"] {
                    assert_eq!(first, &request);
                }
                let start = request["offset"].as_u64().unwrap() as usize;
                let data = &contents[&request["sha384"].to_string()];
                let end = data.len().min(start + CHUNK);
                json!({"data":STANDARD.encode(&data[start..end])})
            } else {
                json!({"active":true,"expires_at":now().unwrap()+120})
            };
            let bytes = response.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                bytes.len(),
                bytes
            )
            .unwrap();
        }
    });
    let operation = Uuid::new_v4();
    let session = Session {
        client: Client::builder().no_proxy().build()?,
        url,
        token: Arc::new(Mutex::new("fixture".into())),
        stop,
        executor: Uuid::new_v4(),
        operation: Some(operation),
        until: Some(now()? + 120),
    };
    let job = serde_json::from_value(
        json!({"runner_id":Uuid::new_v4(),"operation_id":operation,"build_id":"a".repeat(64),
        "source":history("approved", None)?.0,"manifest":{"recipe":".dagger/recipe.json","platform":platform(),
        "required_checks":["test"],"variables":{},"tree_sha":tree,"files":rows}}),
    )?;
    Ok((session, job))
}

#[test]
fn real_darwin_recipe_and_tampered_tree() -> Result<()> {
    let (mut session, mut job) = fixture()?;
    let root = tempfile::tempdir()?;
    let mut files = BTreeMap::new();
    let mut logs = vec![];
    let result = session.build(&job, root.path(), &mut files, &mut logs)?;
    let artifact = &result["artifacts"][0];
    assert_eq!(artifact["name"], "helper");
    let path = &files[text(artifact, "sha384")?];
    assert!(Command::new(path).status()?.success());
    assert_eq!(result["checks"][0]["evidence_sha384"], logs[0]["sha384"]);
    job.manifest.tree_sha = "0".repeat(40);
    let other = tempfile::tempdir()?;
    assert!(
        session
            .build(&job, other.path(), &mut files, &mut logs)
            .is_err()
    );
    assert!(!other.path().join("source/out").exists());
    session.stop.store(true, Ordering::Release);
    Ok(())
}

#[test]
fn the_build_folder_path_stays_short() {
    // What a temporary folder of its own would give a build, and a few bytes more.
    let own = std::env::temp_dir().join(".tmpXXXXXX/tmp/");
    let place = folder(Uuid::new_v4()).join("w/tmp/");
    assert!(place.as_os_str().len() <= own.as_os_str().len() + 4);
}

#[test]
fn only_a_real_process_group_is_stopped() {
    for damaged in [
        "",
        "0",
        "1",
        "-1",
        "-7",
        "1.5",
        "x",
        "2147483649",
        "4294967295",
        "4294967297",
    ] {
        assert!(
            !damaged.parse().is_ok_and(stoppable),
            "{damaged:?} must stop nothing"
        );
    }
    assert!(stoppable(std::process::id()));
}

#[test]
fn a_leftover_that_cannot_be_stopped_keeps_the_mac_out_and_is_named() -> Result<()> {
    let root = tempfile::tempdir()?;
    let work = root.path().join("w");
    fs::create_dir(&work)?;
    let log = File::create_new(work.join("build.log"))?;
    log.lock()?;
    let refused = Place::claim(root.path()).err().unwrap().to_string();
    assert!(refused.contains("w/build.log open"), "{refused}");
    drop(log);
    assert!(Place::claim(root.path()).is_ok());
    Ok(())
}

#[test]
fn a_new_attempt_stops_and_removes_what_a_crash_left() -> Result<()> {
    let root = tempfile::tempdir()?;
    let folder = root.path().join("runner");
    let place = Place::claim(&folder)?;
    assert!(
        Place::claim(&folder).is_err(),
        "a second copy gets no place"
    );
    drop(place);
    // A crash: the step's processes live on, and nothing is cleaned up.
    let work = folder.join("w");
    fs::create_dir(&work)?;
    let log = File::create_new(work.join("build.log"))?;
    log.lock()?;
    fs::create_dir_all(work.join("home/read-only/inner"))?;
    fs::set_permissions(
        work.join("home/read-only"),
        fs::Permissions::from_mode(0o500),
    )?;
    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 60 & echo $!; sleep 60"])
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .process_group(0)
        .spawn()?;
    fs::write(work.join("group"), child.id().to_string())?;
    let started = Instant::now();
    while fs::read(work.join("build.log"))?.is_empty() {
        ensure!(started.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(20));
    }
    let grandchild = fs::read_to_string(work.join("build.log"))?;
    drop(log);
    let place = Place::claim(&folder)?;
    assert!(!child.wait()?.success());
    assert!(
        !Command::new("/bin/kill")
            .args(["-0", grandchild.trim()])
            .stderr(Stdio::null())
            .status()?
            .success()
    );
    assert_eq!(fs::read_dir(&place.work)?.count(), 0);
    drop(place);
    assert!(!work.exists());
    Ok(())
}

#[test]
fn dropping_revoked_job_terminates_its_process_group() -> Result<()> {
    let child = Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .spawn()?;
    let id = child.id().to_string();
    drop(Process(child));
    assert!(
        !Command::new("/bin/kill")
            .args(["-0", &id])
            .stderr(Stdio::null())
            .status()?
            .success()
    );
    Ok(())
}

/// An archive of plain files, with names written as given, even unsafe ones.
fn archive(entries: &[(&str, &str)]) -> Result<Vec<u8>> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, text) in entries {
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append(&header, text.as_bytes())?;
    }
    Ok(tar.into_inner()?)
}

/// Runs the job in `root` and returns what its build saw in the two variables.
fn inputs(extra: &[(&str, Vec<u8>)], root: &Path) -> Result<[String; 2]> {
    let (mut session, job) = fixture_with(extra)?;
    let mut files = BTreeMap::new();
    let result = session.build(&job, root, &mut files, &mut vec![]);
    session.stop.store(true, Ordering::Release);
    let result = result?;
    let row = &result["artifacts"][1];
    assert_eq!(row["name"], "inputs");
    let seen = fs::read_to_string(&files[text(row, "sha384")?])?;
    let mut lines = seen.lines().map(str::to_owned);
    Ok([lines.next().unwrap(), lines.next().unwrap()])
}

#[test]
fn artifact_inputs_are_unpacked_for_the_build() -> Result<()> {
    // Longer than one transfer, so the digest covers several pieces.
    let long = "a".repeat(CHUNK + 1);
    let tar = archive(&[("worker/receipt.json", "{}"), ("worker/long", &long)])?;
    let root = tempfile::tempdir()?;
    let seen = inputs(&[("artifact-inputs.tar", tar.clone())], root.path())?;
    let folder = root.path().canonicalize()?.join("artifact-inputs");
    assert_eq!(seen, [folder.to_str().unwrap(), "unset"]);
    assert_eq!(
        fs::read_to_string(folder.join("worker/receipt.json"))?,
        "{}"
    );
    assert_eq!(fs::read_to_string(folder.join("worker/long"))?, long);

    let root = tempfile::tempdir()?;
    let seen = inputs(
        &[
            ("source.bundle", history("approved", None)?.1),
            ("artifact-inputs.tar", tar),
        ],
        root.path(),
    )?;
    let real = root.path().canonicalize()?;
    assert_eq!(
        seen,
        ["artifact-inputs", "bundles"].map(|name| real.join(name).to_str().unwrap().to_owned())
    );
    let bundles: Vec<_> = fs::read_dir(real.join("bundles"))?.collect::<Result<_, _>>()?;
    assert_eq!(bundles.len(), 1);
    Ok(())
}

#[test]
fn jobs_without_artifact_inputs_are_unchanged() -> Result<()> {
    let root = tempfile::tempdir()?;
    assert_eq!(inputs(&[], root.path())?, ["unset", "unset"]);
    assert!(!root.path().join("artifact-inputs").exists());

    let root = tempfile::tempdir()?;
    let seen = inputs(
        &[("source.bundle", history("approved", None)?.1)],
        root.path(),
    )?;
    let bundles = root.path().canonicalize()?.join("bundles");
    assert_eq!(seen, ["unset", bundles.to_str().unwrap()]);
    assert!(!root.path().join("artifact-inputs").exists());
    Ok(())
}

#[test]
fn a_bundle_with_any_other_history_fails_the_job() -> Result<()> {
    for bundle in [
        history("another", None)?.1,
        history("approved", Some("more"))?.1,
        b"bundle".to_vec(),
    ] {
        let root = tempfile::tempdir()?;
        assert!(inputs(&[("source.bundle", bundle)], root.path()).is_err());
        assert!(!root.path().join("source/out").exists());
    }
    Ok(())
}

#[test]
fn a_pinned_source_has_the_commit_that_the_job_names() -> Result<()> {
    let (commit, bundle) = history("pinned", None)?;
    for (sources, builds) in [
        (None, true), // From a Releases that does not name them yet.
        (Some(json!({"sdk": commit})), true),
        (Some(json!({"sdk": "b".repeat(40)})), false),
        (Some(json!({"other": commit})), false),
    ] {
        let (mut session, mut job) = fixture_with(&[("sdk.bundle", bundle.clone())])?;
        job.sources = sources.clone().map(serde_json::from_value).transpose()?;
        let root = tempfile::tempdir()?;
        let result = session.build(&job, root.path(), &mut BTreeMap::new(), &mut vec![]);
        session.stop.store(true, Ordering::Release);
        assert_eq!(result.is_ok(), builds, "{sources:?}");
        assert_eq!(root.path().join("source/out").exists(), builds);
    }
    Ok(())
}

#[test]
fn unknown_and_repeated_files_fail_the_job() -> Result<()> {
    let tar = archive(&[("a", "a")])?;
    for name in [
        "other.tar",
        "Artifact-inputs.tar",
        "sre.json",
        "folder/artifact-inputs.tar",
        "../artifact-inputs.tar",
    ] {
        let root = tempfile::tempdir()?;
        assert!(
            inputs(&[(name, tar.clone())], root.path()).is_err(),
            "{name}"
        );
        assert!(!root.path().join("source/out").exists(), "{name}");
    }
    let root = tempfile::tempdir()?;
    let twice = [
        ("artifact-inputs.tar", tar),
        ("artifact-inputs.tar", archive(&[("b", "b")])?),
    ];
    assert!(inputs(&twice, root.path()).is_err());
    assert!(!root.path().join("artifact-inputs").exists());
    Ok(())
}

#[test]
fn artifact_inputs_are_checked_before_they_are_unpacked() -> Result<()> {
    let tar = archive(&[("a", "a")])?;
    let (mut session, job) = fixture_with(&[("artifact-inputs.tar", tar), (CHANGED, vec![])])?;
    let root = tempfile::tempdir()?;
    let result = session.build(&job, root.path(), &mut BTreeMap::new(), &mut vec![]);
    session.stop.store(true, Ordering::Release);
    assert!(result.is_err());
    // It arrived whole, and was refused before anything was opened.
    assert!(root.path().join("artifact-inputs.tar").metadata()?.len() > 0);
    assert!(!root.path().join("artifact-inputs").exists());
    assert!(!root.path().join("source/main.c").exists());
    Ok(())
}

#[test]
fn archives_cannot_write_outside_their_folder() -> Result<()> {
    let root = tempfile::tempdir()?;
    let try_open = |data: Vec<u8>| -> Result<()> {
        let path = root.path().join("input.tar");
        fs::write(&path, data)?;
        let folder = tempfile::tempdir_in(root.path())?;
        extract(&path, folder.path())
    };
    try_open(archive(&[("folder/file", "x")])?)?;
    let absolute = root.path().join("escaped");
    for name in [
        "../escaped",
        "folder/../../escaped",
        absolute.to_str().unwrap(),
    ] {
        assert!(try_open(archive(&[(name, "x")])?).is_err(), "{name}");
    }
    assert!(!absolute.exists());
    Ok(())
}

#[test]
fn archives_cannot_replace_a_file_or_hold_special_entries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let try_open = |data: Vec<u8>| -> Result<PathBuf> {
        let path = root.path().join("input.tar");
        fs::write(&path, data)?;
        let folder = tempfile::tempdir_in(root.path())?.keep();
        extract(&path, &folder)?;
        Ok(folder)
    };
    let probe = root.path().join("Probe");
    fs::write(&probe, "")?;
    // The usual Mac file system also treats these pairs as one name.
    let mut pairs = vec![("folder/a", "folder/a")];
    if root.path().join("probe").exists() {
        pairs.extend([("folder/a", "folder/A"), ("caf\u{e9}", "cafe\u{301}")]);
    }
    for (first, second) in pairs {
        let data = archive(&[(first, "1"), (second, "2")])?;
        assert!(try_open(data).is_err(), "{first} {second}");
    }
    for name in [".git/config", "folder/.GIT/config"] {
        assert!(try_open(archive(&[(name, "x")])?).is_err(), "{name}");
    }
    let entry = |kind, mode| -> Result<Vec<u8>> {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(0);
        header.set_mode(mode);
        // The same folder twice, with a file inside, replaces nothing.
        tar.append_data(&mut header, "entry", &b""[..])?;
        if kind.is_dir() {
            tar.append_data(&mut header.clone(), "entry", &b""[..])?;
            let mut file = tar::Header::new_gnu();
            file.set_size(1);
            file.set_mode(0o644);
            tar.append_data(&mut file, "entry/file", &b"x"[..])?;
        }
        Ok(tar.into_inner()?)
    };
    for kind in [
        tar::EntryType::Fifo,
        tar::EntryType::Char,
        tar::EntryType::Block,
    ] {
        assert!(try_open(entry(kind, 0o644)?).is_err(), "{kind:?}");
    }
    // A folder that forbids writing would keep the job's files on the Mac.
    for mode in [0o555, 0o000] {
        let folder = try_open(entry(tar::EntryType::Directory, mode)?)?;
        assert_eq!(fs::read_to_string(folder.join("entry/file"))?, "x");
        fs::remove_dir_all(folder)?;
    }
    Ok(())
}

/// One entry: a file with its text, a folder, or a link with its target.
enum Item<'a> {
    File(&'a str),
    Folder,
    Link(&'a str),
    Hard(&'a str),
}
use Item::{File as Text, Folder, Hard, Link};

/// Unpacks the entries, in this order, into `root/job` beside a folder that must stay as it is.
fn unpack(root: &Path, entries: &[(&str, Item)]) -> Result<PathBuf> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, item) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o755);
        let (kind, target, text) = match item {
            Text(text) => (tar::EntryType::Regular, None, *text),
            Folder => (tar::EntryType::Directory, None, ""),
            Link(target) => (tar::EntryType::Symlink, Some(target), ""),
            Hard(target) => (tar::EntryType::Link, Some(target), ""),
        };
        header.set_entry_type(kind);
        if let Some(target) = target {
            // As written, because the library's own setter would refuse some of these.
            header.as_old_mut().linkname[..target.len()].copy_from_slice(target.as_bytes());
        }
        header.set_size(text.len() as u64);
        tar.append_data(&mut header, name, text.as_bytes())?;
    }
    fs::create_dir_all(root.join("outside"))?;
    fs::write(root.join("outside/file"), "kept")?;
    let folder = root.join("job");
    fs::create_dir(&folder)?;
    fs::write(root.join("input.tar"), tar.into_inner()?)?;
    let result = extract(&root.join("input.tar"), &folder);
    let outside: Vec<_> = fs::read_dir(root.join("outside"))?.collect();
    assert_eq!(outside.len(), 1);
    assert_eq!(fs::read_to_string(root.join("outside/file"))?, "kept");
    result.map(|()| folder)
}

#[test]
fn links_inside_the_folder_are_kept_as_written() -> Result<()> {
    let root = tempfile::tempdir()?;
    // Links come first here, so their targets do not exist yet.
    let folder = unpack(
        root.path(),
        &[
            ("a/skills", Link("../b/real/")),
            ("a/chain", Link("./skills/file")),
            ("a/around", Link("../b/../b/real/file")),
            ("new/top", Link("..")),
            ("b/real/file", Text("x")),
        ],
    )?;
    for (name, target) in [
        ("a/skills", "../b/real/"),
        ("a/chain", "./skills/file"),
        ("a/around", "../b/../b/real/file"),
        ("new/top", ".."),
    ] {
        assert_eq!(fs::read_link(folder.join(name))?, Path::new(target));
    }
    for name in ["a/skills/file", "a/chain", "a/around", "new/top/a/chain"] {
        assert_eq!(fs::read_to_string(folder.join(name))?, "x", "{name}");
    }
    Ok(())
}

#[test]
fn links_that_could_leave_the_folder_fail() -> Result<()> {
    let target = "x".repeat(8);
    let outside = tempfile::tempdir()?;
    let absolute = outside.path().to_str().unwrap();
    let cases: Vec<(&str, Vec<(&str, Item)>)> = vec![
        ("absolute", vec![("l", Link(absolute))]),
        (
            "absolute, inside a chain",
            vec![("l", Link("m")), ("m", Link("/etc"))],
        ),
        ("outside", vec![("l", Link("../outside/file"))]),
        (
            "outside from a folder",
            vec![("a/l", Link("../../outside/file"))],
        ),
        // The name of the job folder brings it back inside at the end.
        (
            "outside on the way",
            vec![("f", Text("")), ("l", Link("../job/f"))],
        ),
        (
            "outside on the way through a link",
            vec![
                ("top/f", Text("")),
                ("p/q/d", Link("../../top")),
                ("l", Link("p/q/d/../../job/top/f")),
            ],
        ),
        (
            "git folder",
            vec![("a/b", Text("")), ("l", Link(".git/config"))],
        ),
        (
            "git folder in another case",
            vec![("a/b", Text("")), ("l", Link("a/.GIT/../b"))],
        ),
        ("empty", vec![("l", Link(""))]),
        ("missing", vec![("l", Link("nothing"))]),
        (
            "missing at the end of a chain",
            vec![("l", Link("m")), ("m", Link("nothing"))],
        ),
        (
            "through a file",
            vec![("f", Text("")), ("g", Text("")), ("l", Link("f/../g"))],
        ),
        ("itself", vec![("l", Link("l"))]),
        ("loop", vec![("l", Link("m")), ("m", Link("l"))]),
        ("hard link", vec![("f", Text("")), ("l", Hard("f"))]),
        (
            "hard link to a link",
            vec![("f", Text("")), ("m", Link("f")), ("l", Hard("m"))],
        ),
        (
            "file through a link",
            vec![("d", Folder), ("l", Link("d")), ("l/f", Text(&target))],
        ),
        (
            "file through a later link",
            vec![("d", Folder), ("l/f", Text(&target)), ("l", Link("d"))],
        ),
        (
            "folder through a link",
            vec![("d", Folder), ("l", Link("d")), ("l/e", Folder)],
        ),
        (
            "link through a link",
            vec![("d/f", Text("")), ("l", Link("d")), ("l/m", Link("f"))],
        ),
        (
            "link through a later link",
            vec![("d/f", Text("")), ("l/m", Link("f")), ("l", Link("d"))],
        ),
        (
            "same name as a file",
            vec![("f", Text("")), ("l", Text("")), ("l", Link("f"))],
        ),
        (
            "same name as a later file",
            vec![("f", Text("")), ("l", Link("f")), ("l", Text(""))],
        ),
        (
            "same name as a folder",
            vec![("f", Text("")), ("l", Folder), ("l", Link("f"))],
        ),
        (
            "same name as a link",
            vec![("f", Text("")), ("l", Link("f")), ("l", Link("f"))],
        ),
    ];
    for (name, entries) in cases {
        let root = tempfile::tempdir()?;
        assert!(unpack(root.path(), &entries).is_err(), "{name}");
    }
    let probe = tempfile::tempdir()?;
    fs::write(probe.path().join("Probe"), "")?;
    if probe.path().join("probe").exists() {
        for (first, second) in [("l", "L"), ("caf\u{e9}", "cafe\u{301}")] {
            for entries in [
                [("f", Text("")), (first, Text("")), (second, Link("f"))],
                [("f", Text("")), (first, Link("f")), (second, Link("f"))],
            ] {
                let root = tempfile::tempdir()?;
                assert!(unpack(root.path(), &entries).is_err(), "{first} {second}");
            }
        }
    }
    Ok(())
}

#[test]
fn removing_the_job_removes_links_and_not_their_targets() -> Result<()> {
    let root = tempfile::tempdir()?;
    let folder = unpack(
        root.path(),
        &[("d/f", Text("x")), ("l", Link("d")), ("m", Link("l/f"))],
    )?;
    fs::remove_file(folder.join("l"))?;
    assert_eq!(fs::read_to_string(folder.join("d/f"))?, "x");
    // A build can make any link. Removing the job must not follow it.
    symlink(root.path().join("outside"), folder.join("out"))?;
    fs::remove_dir_all(&folder)?;
    assert_eq!(
        fs::read_to_string(root.path().join("outside/file"))?,
        "kept"
    );
    Ok(())
}
