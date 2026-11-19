use super::wire;
use bytes::Bytes;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
#[path = "transport_fixture.rs"]
mod fixture;
use fixture::{REFUSAL, Refusal, fixture, fixture_options, fixture_with_creation};

#[tokio::test]
async fn unread_exports_do_not_block_another_exec_acknowledgement_or_eof() {
    let (rpc, server) = fixture().await;
    let request = |command: &str| wire::Exec {
        sandbox: "system-test".into(),
        command: vec!["/bin/sh".into(), "-c".into(), command.into()],
        workspace_scope: rpc.scope(),
        request_id: uuid::Uuid::new_v4().to_string(),
        ..Default::default()
    };
    let mut exports = Vec::new();
    for _ in 0..3 {
        let (stdin, events) = rpc
            .exec(request("head -c 16777216 /dev/zero"))
            .await
            .unwrap();
        drop(stdin);
        exports.push(events);
    }
    // Let three 2 MiB response windows consume the shared 5 MiB connection
    // window, as concurrent owner transfers do while awaiting target progress.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let (stdin, mut events) = rpc
        .exec(request("head -c 4; cat >/dev/null; printf closed"))
        .await
        .unwrap();
    stdin
        .send(wire::Input {
            payload: Some(wire::input::Payload::Stdin(b"ping".to_vec())),
        })
        .await
        .unwrap();
    drop(stdin);
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut output = Vec::new();
        let mut exit = None;
        while let Some(event) = events.message().await.unwrap() {
            match event.payload {
                Some(wire::event::Payload::Stdout(bytes)) => output.extend(bytes.data),
                Some(wire::event::Payload::Exit(value)) => exit = Some(value.exit_code),
                _ => {}
            }
        }
        (output, exit)
    })
    .await;
    drop(exports);
    server.abort();
    assert_eq!(
        result.expect("unread exports must not starve target progress"),
        (b"pingclosed".to_vec(), Some(0))
    );
}

#[tokio::test]
async fn native_grpc_stream_roundtrips_binary_stdin_stdout_and_exit() {
    let (rpc, server) = fixture().await;
    let input = Bytes::from((0..512 * 1024).map(|i| (i % 251) as u8).collect::<Vec<_>>());
    let (sender, mut output) = rpc
        .exec(wire::Exec {
            sandbox: "system-test".into(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "cat; printf finished >&2; exit 7".into(),
            ],
            stdin: input.to_vec(),
            workspace_scope: rpc.scope(),
            request_id: uuid::Uuid::new_v4().to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let writer = tokio::spawn({
        async move {
            sender
                .send(wire::Input {
                    payload: Some(wire::input::Payload::Stdin(b"interactive-tail".to_vec())),
                })
                .await
                .unwrap();
        }
    });
    let mut actual = Vec::new();
    let mut stderr = Vec::new();
    let mut exit = None;
    while let Some(event) = output.message().await.unwrap() {
        match event.payload {
            Some(wire::event::Payload::Stdout(bytes)) => actual.extend(bytes.data),
            Some(wire::event::Payload::Stderr(bytes)) => stderr.extend(bytes.data),
            Some(wire::event::Payload::Exit(value)) => exit = Some(value.exit_code),
            None => {}
        }
    }
    writer.await.unwrap();
    assert_eq!(actual.len(), input.len() + b"interactive-tail".len());
    assert!(actual.starts_with(&input));
    assert!(actual.ends_with(b"interactive-tail"));
    assert_eq!(stderr, b"finished");
    assert_eq!(exit, Some(7));
    server.abort();
}
#[tokio::test]
async fn native_grpc_denial_does_not_return_a_live_stream() {
    let (rpc, server) = fixture().await;
    let mut request = wire::Exec {
        sandbox: "system-test".into(),
        command: vec!["true".into()],
        workspace_scope: Some(wire::Workspace {
            workspace: "other".into(),
        }),
        request_id: uuid::Uuid::new_v4().to_string(),
        ..Default::default()
    };
    assert!(rpc.exec(request.clone()).await.is_err());
    request.workspace_scope = rpc.scope();
    let mut bad = rpc.clone();
    bad.context.actor_id = "forged".into();
    assert!(bad.exec(request).await.is_err());
    server.abort();
}

#[tokio::test]
async fn resume_rejects_replaced_identity_and_changed_template() {
    let (rpc, server) = fixture().await;
    let observed = rpc.find("system-test").await.unwrap().unwrap();
    assert!(
        rpc.verify(
            &observed,
            "system-test",
            Some("00000000-0000-4000-8000-000000000099")
        )
        .is_ok()
    );
    assert!(
        rpc.verify(
            &observed,
            "system-test",
            Some("00000000-0000-4000-8000-000000000088")
        )
        .is_err()
    );
    let mut changed = observed.clone();
    changed.metadata.as_mut().unwrap().workspace = "other".into();
    assert!(rpc.verify(&changed, "system-test", None).is_err());
    changed = observed.clone();
    changed.provenance.as_mut().unwrap().resource_version = "2".into();
    assert!(rpc.verify(&changed, "system-test", None).is_err());
    let remote = super::session::Remote::new(
        rpc.config.clone(),
        "system-test".into(),
        Some("00000000-0000-4000-8000-000000000088".into()),
    );
    assert!(remote.admit(rpc.context.clone()).await.is_err());
    server.abort();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires the real Linux kata-workspace binary via SYSTEM_TEST_KATA_WORKSPACE_BINARY"]
async fn resumed_remote_transfers_binary_files_and_cancels_real_process_group() {
    use adam::{InternalSandboxSession, SandboxSpawnOptions};
    let (rpc, server) = fixture().await;
    let remote = Arc::new(super::session::Remote::new(
        rpc.config.clone(),
        "system-test".into(),
        Some("00000000-0000-4000-8000-000000000099".into()),
    ));
    remote.admit(rpc.context.clone()).await.unwrap();
    let mut other = rpc.context.clone();
    other.actor_id = "00000000-0000-4000-8000-000000000004".into();
    assert!(remote.admit(other).await.is_err());
    let session = adam_sandbox::build_sandbox_session(remote.clone());
    let bytes = Bytes::from(
        (0..1024 * 1024)
            .map(|i| (i % 239) as u8)
            .collect::<Vec<_>>(),
    );
    session
        .write_binary_file("file.bin", bytes.clone())
        .await
        .unwrap();
    assert_eq!(
        session.read_binary_file("file.bin").await.unwrap().unwrap(),
        bytes
    );
    assert!(
        session
            .read_binary_file("absent.bin")
            .await
            .unwrap()
            .is_none()
    );
    let broken = Box::pin(futures::stream::iter(vec![
        Ok(Bytes::from_static(b"incomplete")),
        Err(adam::BoxError::from("source read failed")),
    ]));
    assert!(session.write_file("file.bin", broken).await.is_err());
    assert_eq!(
        session.read_binary_file("file.bin").await.unwrap().unwrap(),
        bytes,
        "failed uploads cannot replace an existing file"
    );
    let link = session
        .run(SandboxSpawnOptions {
            cmd: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "ln -s /etc/passwd /sandbox/file-link; ln -s /tmp /sandbox/directory-link".into(),
            ],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(link.exit_code, 0);
    assert!(session.read_binary_file("file-link").await.is_err());
    assert!(
        session
            .write_binary_file("directory-link/outside", Bytes::from_static(b"blocked"))
            .await
            .is_err()
    );

    let process = remote
        .spawn(SandboxSpawnOptions {
            cmd: "/bin/sh".into(),
            args: vec!["-c".into(), "printf 'ready\n'; sleep 60".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let mut output = process.stdout();
    let ready = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        futures::StreamExt::next(&mut output),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(ready, b"ready\n"[..]);
    drop(output);
    process.kill().await.unwrap();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(10), process.wait())
            .await
            .unwrap()
            .unwrap(),
        137
    );
    drop(process);
    server.abort();
}

#[tokio::test]
async fn private_preview_forwards_tcp_through_gateway_with_immutable_identity() {
    use futures::TryStreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let target = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut input = Vec::new();
        stream.read_to_end(&mut input).await.unwrap();
        assert_eq!(input, b"GET / HTTP/1.0\r\n\r\n");
        stream
            .write_all(b"HTTP/1.0 200 OK\r\n\r\npreview")
            .await
            .unwrap();
    });
    let (mut rpc, server) = fixture().await;
    rpc.sandbox_id = Some("00000000-0000-4000-8000-000000000099".into());
    let input = Box::pin(futures::stream::once(async {
        Bytes::from_static(b"GET / HTTP/1.0\r\n\r\n")
    }));
    let response = rpc
        .forward("system-test", port, input)
        .await
        .unwrap()
        .try_fold(Vec::new(), |mut bytes, data| async move {
            bytes.extend(data);
            Ok(bytes)
        })
        .await
        .unwrap();
    assert!(response.ends_with(b"preview"));
    target.await.unwrap();
    server.abort();
}

/// A preview stream the gateway refuses after it has opened reports the refusal in the
/// shape of every other OpenShell call (`rpc::status_error`): the gateway's explanation,
/// over a source status with the gateway's code.
#[tokio::test]
async fn a_refused_preview_stream_keeps_the_gateway_status() {
    use futures::StreamExt;
    let (mut rpc, server) = fixture_options(
        None,
        None,
        "openshell-kata-workspace/1\n",
        Some(Refusal::Forward),
    )
    .await;
    rpc.sandbox_id = Some("00000000-0000-4000-8000-000000000099".into());
    let input = Box::pin(futures::stream::pending());
    let error = rpc
        .forward("system-test", 8080, input)
        .await
        .unwrap()
        .next()
        .await
        .expect("the refusal")
        .unwrap_err();
    assert!(error.to_string().contains(REFUSAL), "{error}");
    let code = std::iter::successors(Some(&*error as &(dyn std::error::Error + 'static)), |e| {
        e.source()
    })
    .find_map(|cause| cause.downcast_ref::<tonic::Status>())
    .map(tonic::Status::code);
    assert_eq!(code, Some(tonic::Code::ResourceExhausted), "{error:?}");
    server.abort();
}

#[tokio::test]
async fn create_sends_versioned_vm_policy_without_overriding_workload_template() {
    let creation = Arc::new(AtomicBool::new(false));
    let (rpc, server) = fixture_with_creation(Some(creation.clone())).await;
    let remote = super::session::Remote::new(rpc.config.clone(), "system-test".into(), None);
    let result = remote.admit(rpc.context.clone()).await;
    server.abort();
    result.expect("strict adapter must accept the encoded creation policy");
    assert!(creation.load(Ordering::SeqCst));
}

#[tokio::test]
async fn native_operations_use_the_pinned_rust_workspace_helper_contract() {
    use adam::{InternalSandboxSession, SandboxRemovePathOptions, SandboxSpawnOptions};
    let captured = Arc::new(Mutex::new(Vec::new()));
    let (rpc, server) = fixture_options(
        None,
        Some(captured.clone()),
        "openshell-kata-workspace/1\n",
        None,
    )
    .await;
    let remote = Arc::new(super::session::Remote::new(
        rpc.config.clone(),
        "system-test".into(),
        Some("00000000-0000-4000-8000-000000000099".into()),
    ));
    remote.admit(rpc.context.clone()).await.unwrap();
    let argument = "literal 'quoted'; $(not-a-shell)";
    let process = remote
        .spawn(SandboxSpawnOptions {
            cmd: "/bin/echo".into(),
            args: vec![argument.into()],
            ..Default::default()
        })
        .await
        .unwrap();
    process.kill().await.unwrap();
    process.close_stdin().await.unwrap();
    assert_eq!(process.wait().await.unwrap(), 0);
    let session = adam_sandbox::build_sandbox_session(remote);
    session
        .write_binary_file("src/data.bin", Bytes::from_static(b"binary\0data"))
        .await
        .unwrap();
    assert_eq!(
        session
            .read_binary_file("src/data.bin")
            .await
            .unwrap()
            .unwrap(),
        Bytes::new()
    );
    session
        .remove_path(SandboxRemovePathOptions {
            path: "src/data.bin".into(),
            recursive: false,
            force: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 6);
    assert_eq!(
        requests[0].command,
        ["/usr/local/bin/kata-workspace", "protocol"]
    );
    let requests = &requests[1..];
    for request in requests.iter() {
        assert_eq!(request.command[0], "/usr/local/bin/kata-workspace");
        assert!(request.no_login_shell);
        assert_eq!(request.workspace_scope.as_ref().unwrap().workspace, "test");
        assert!(request.command.iter().all(|arg| arg != "python3"));
    }
    assert_eq!(requests[0].command[1], "run");
    uuid::Uuid::parse_str(&requests[0].command[2]).unwrap();
    let command: Vec<String> = serde_json::from_str(&requests[0].command[3]).unwrap();
    assert_eq!(command, ["/bin/echo", argument]);
    assert_eq!(
        requests[1].command,
        [
            "/usr/local/bin/kata-workspace",
            "kill",
            &requests[0].command[2]
        ]
    );
    for (request, expected) in requests[2..].iter().zip([
        vec![
            "/usr/local/bin/kata-workspace",
            "write",
            "/sandbox/src/data.bin",
        ],
        vec![
            "/usr/local/bin/kata-workspace",
            "read",
            "/sandbox/src/data.bin",
        ],
        vec![
            "/usr/local/bin/kata-workspace",
            "remove",
            "/sandbox/src/data.bin",
            "false",
            "true",
        ],
    ]) {
        assert_eq!(request.command[1], "run");
        let command: Vec<String> = serde_json::from_str(&request.command[3]).unwrap();
        assert_eq!(command, expected);
    }
    server.abort();
}

#[tokio::test]
async fn an_incompatible_guest_helper_never_starts_user_commands() {
    use adam::{InternalSandboxSession, SandboxSpawnOptions};
    for protocol in [
        "",
        "openshell-kata-workspace/2\n",
        "openshell-kata-workspace/1\nextra",
    ] {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let (rpc, server) = fixture_options(None, Some(captured.clone()), protocol, None).await;
        let remote = super::session::Remote::new(
            rpc.config.clone(),
            "system-test".into(),
            Some("00000000-0000-4000-8000-000000000099".into()),
        );
        remote.admit(rpc.context.clone()).await.unwrap();
        let error = match remote
            .spawn(SandboxSpawnOptions {
                cmd: "/bin/true".into(),
                ..Default::default()
            })
            .await
        {
            Ok(_) => panic!("incompatible guest helper must not admit a process"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("workspace helper"));
        assert_eq!(captured.lock().unwrap().len(), 1);
        server.abort();
    }
}

#[tokio::test]
async fn exec_stream_refusals_keep_the_gateway_message() {
    use adam::{InternalSandboxSession, SandboxSpawnOptions};
    for refusal in [Refusal::Helper, Refusal::Command] {
        let (rpc, server) = fixture_options(
            None,
            Some(Arc::default()),
            "openshell-kata-workspace/1\n",
            Some(refusal),
        )
        .await;
        let remote = super::session::Remote::new(
            rpc.config.clone(),
            "system-test".into(),
            Some("00000000-0000-4000-8000-000000000099".into()),
        );
        remote.admit(rpc.context.clone()).await.unwrap();
        let error = match remote
            .spawn(SandboxSpawnOptions {
                cmd: "/bin/true".into(),
                ..Default::default()
            })
            .await
        {
            Ok(process) => {
                process.close_stdin().await.unwrap();
                process.wait().await.unwrap_err()
            }
            Err(error) => error,
        };
        assert!(error.to_string().contains(REFUSAL), "{error}");
        // A refused helper check says it was the helper check, not the user's command.
        assert_eq!(
            error.to_string().contains("workspace helper check"),
            matches!(refusal, Refusal::Helper),
            "{error}"
        );
        server.abort();
    }
}

#[tokio::test]
async fn a_refused_cancellation_keeps_the_gateway_message() {
    use adam::{InternalSandboxSession, SandboxSpawnOptions};
    let (rpc, server) = fixture_options(
        None,
        Some(Arc::default()),
        "openshell-kata-workspace/1\n",
        Some(Refusal::Kill),
    )
    .await;
    let remote = super::session::Remote::new(
        rpc.config.clone(),
        "system-test".into(),
        Some("00000000-0000-4000-8000-000000000099".into()),
    );
    remote.admit(rpc.context.clone()).await.unwrap();
    let process = match remote
        .spawn(SandboxSpawnOptions {
            cmd: "/bin/true".into(),
            ..Default::default()
        })
        .await
    {
        Ok(process) => process,
        Err(error) => panic!("spawn failed: {error}"),
    };
    let error = process.kill().await.unwrap_err();
    assert!(error.to_string().contains(REFUSAL), "{error}");
    server.abort();
}

#[test]
fn tls_client_selects_a_provider_in_a_fresh_process() {
    const CHILD: &str = "SYSTEM_TEST_OPENSHELL_TLS_PROVIDER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "openshell::transport_tests::tls_client_selects_a_provider_in_a_fresh_process",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(
            status.success(),
            "fresh-process TLS client regression failed"
        );
        return;
    }
    assert!(tokio_rustls::rustls::crypto::CryptoProvider::get_default().is_none());
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let (config, context, server, certificates) = fixture::tls_fixture().await;
        let rpc = super::rpc::Rpc::connect(Arc::new(config.clone()), context.clone())
            .await
            .unwrap();
        assert!(rpc.find("system-test").await.unwrap().is_some());
        let other = rcgen::generate_simple_self_signed(vec!["unrelated.invalid".into()]).unwrap();
        let wrong_ca = certificates.path().join("wrong-ca.pem");
        std::fs::write(&wrong_ca, other.cert.pem()).unwrap();
        let wrong = super::config::Config {
            ca_file: Some(wrong_ca),
            ..config
        };
        assert!(
            super::rpc::Rpc::connect(Arc::new(wrong), context)
                .await
                .is_err()
        );
        assert!(
            tokio_rustls::rustls::crypto::CryptoProvider::get_default().is_none(),
            "client must not install a global provider"
        );
        server.abort();
    });
}
