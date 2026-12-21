use super::*;
use std::{
    io::{BufRead, BufReader},
    net::TcpListener,
};

fn fixture() -> Result<(Session, Job)> {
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
        "build":[["/bin/mkdir","out"],["/usr/bin/clang","main.c","-o","out/helper"]]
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
    let input = json!({"data":STANDARD.encode(&bytes)});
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
                assert_eq!(disconnected.as_ref(), Some(&request));
                input.clone()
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
        "required_checks":["test"],"variables":{},"tree_sha":tree,"files":[{"name":"source.tar","size":bytes.len(),
        "sha384":hex::encode(Sha384::digest(&bytes))}]}}),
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
