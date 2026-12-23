use super::*;
use std::{
    io::{BufRead, BufReader},
    net::TcpListener,
};

const CHANGED: &str = "changed on the way";

fn fixture() -> Result<(Session, Job)> {
    fixture_with(&[])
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
        "schema_version":1,"artifacts":"out","checks":{"test":[["/bin/sh","-c","test -z \"$AWS_ACCESS_KEY_ID$AWS_SECRET_ACCESS_KEY$AWS_SESSION_TOKEN\""]]},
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
        "source":"b".repeat(40),"manifest":{"recipe":".dagger/recipe.json","platform":platform(),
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
            ("source.bundle", b"bundle".to_vec()),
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
    let seen = inputs(&[("source.bundle", b"bundle".to_vec())], root.path())?;
    let bundles = root.path().canonicalize()?.join("bundles");
    assert_eq!(seen, ["unset", bundles.to_str().unwrap()]);
    assert!(!root.path().join("artifact-inputs").exists());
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
    for kind in [tar::EntryType::Symlink, tar::EntryType::Link] {
        for target in ["..", "/etc", "folder"] {
            let mut tar = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(0);
            tar.append_link(&mut header, "link", target)?;
            let mut file = tar::Header::new_gnu();
            file.set_size(1);
            file.set_mode(0o644);
            tar.append_data(&mut file, "link/escaped", &b"x"[..])?;
            assert!(try_open(tar.into_inner()?).is_err(), "{kind:?} {target}");
        }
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
