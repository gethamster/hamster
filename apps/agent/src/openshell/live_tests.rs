//! Explicit product-backend gate; it never substitutes a fake gateway or guest.

use crate::openshell::{
    backend::OpenShellBackend,
    config::{Config, Context},
    rpc::Rpc,
    runtime::Runtime,
};
use adam::{
    BoxError, SandboxBackend, SandboxBackendCreateInput, SandboxBackendHandle,
    SandboxBackendPrewarmInput, SandboxBackendRuntimeContext, SandboxBackendSessionState,
    SandboxDeleteOptions, SandboxProcess, SandboxReadTextFileOptions, SandboxRemovePathOptions,
    SandboxSeedFile, SandboxSession, SandboxSpawnOptions,
};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use std::{sync::Arc, time::Duration};
#[path = "live_network_tests.rs"]
mod network;

fn passed(check: &str) {
    eprintln!(
        "{}",
        serde_json::json!({"gate":"system-openshell-live", "check":check, "passed":true})
    );
}
fn require(condition: bool, message: &str) -> Result<(), BoxError> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned().into())
    }
}

#[tokio::test]
#[ignore = "requires configured normal and Docker runtimes, real sandbox-access/OpenShell, scoped credentials and SYSTEM_TEST_OPENSHELL_SESSION_OPTIONS"]
async fn live_system_backend_uses_real_gateway_and_kata() -> Result<(), BoxError> {
    let config = Arc::new(Config::from_env()?);
    require(
        config.runtime == Runtime::Standard && config.docker.is_some(),
        "the dual-runtime smoke requires a configured normal default and Docker catalog",
    )?;
    let options: serde_json::Value =
        serde_json::from_str(&std::env::var("SYSTEM_TEST_OPENSHELL_SESSION_OPTIONS")?)?;
    let context = Context::parse(&options)?;
    let key = format!("dogfood-{}", uuid::Uuid::new_v4());
    let runtime_context = SandboxBackendRuntimeContext {
        app_root: std::env::current_dir()?.to_string_lossy().into_owned(),
    };
    let backend = OpenShellBackend;
    backend
        .prewarm(SandboxBackendPrewarmInput {
            template_key: key.clone(),
            bootstrap: None,
            log: None,
            runtime_context: runtime_context.clone(),
            seed_files: vec![SandboxSeedFile {
                path: "dogfood/seed.txt".into(),
                content: Bytes::from_static(b"system-seed\n"),
            }],
        })
        .await?;
    let handle = backend
        .create(SandboxBackendCreateInput {
            template_key: Some(key.clone()),
            session_key: key.clone(),
            existing_metadata: None,
            tags: None,
            runtime_context: runtime_context.clone(),
        })
        .await?;
    let mut source_name = None;
    let result: Result<(), BoxError> = async {
        let session = handle.use_session(Some(options.clone())).await?;
        let normal = handle.capture_state().await?;
        require(normal.metadata.get("runtime") == Some(&serde_json::json!("standard")), "new sandbox did not select the normal runtime")?;
        require(normal.metadata.get("image") == Some(&serde_json::json!(config.image)), "normal sandbox used another image")?;
        source_name = Some(identity(&normal)?.0.to_owned());
        exercise_files(session.as_ref()).await?;
        exercise_processes(session.as_ref()).await?;
        let help = session.run(SandboxSpawnOptions::shell("echo docker && docker --help >/dev/null && docker --version && docker compose version && docker-compose --version && test ! -S /var/run/docker.sock")).await?;
        require(help.exit_code == 0, "Docker help/version needs a daemon or normal sandbox has a Docker socket")?;
        same_sandbox(handle.as_ref(), &normal).await?;
        passed("normal_files_shell_and_docker_help_without_promotion");
        if config.network_profile.is_none() {
            exercise_denied_network(session.as_ref()).await?;
            same_sandbox(handle.as_ref(), &normal).await?;
            passed("normal_denies_unapproved_network_without_promotion");
        }

        let preview_process = normal_preview(session.as_ref()).await?;
        let (name, id) = identity(&normal)?;
        exercise_preview(config.clone(), context.clone(), name, id, b"system-normal-preview").await?;
        same_sandbox(handle.as_ref(), &normal).await?;
        passed("normal_preview_without_promotion");
        prepare_transfer(session.as_ref()).await?;

        let interrupted = session.run(SandboxSpawnOptions::shell(
            "/sandbox/dogfood/promotion-probe.sh"
        )).await?;
        require(interrupted.exit_code == 125 && interrupted.stdout.contains("BEFORE_DOCKER") && interrupted.stderr.contains("not replayed"), "first daemon command was not reported interrupted after promotion")?;
        let promoted = handle.capture_state().await?;
        require(promoted.metadata.get("runtime") == Some(&serde_json::json!("docker")), &format!("Docker request did not switch runtime: {}", interrupted.stderr))?;
        let (target_name, target_id) = identity(&promoted)?;
        require((target_name, target_id) != identity(&normal)?, "promotion retained the source sandbox identity")?;
        require(session.read_binary_file("dogfood/promotion-attempts").await? == Some(Bytes::from_static(b"before\n")), "interrupted command was replayed or continued past Docker")?;
        verify_transfer(session.as_ref()).await?;
        passed("docker_request_interrupts_once_and_preserves_workspace");
        let _ = tokio::time::timeout(Duration::from_secs(15), preview_process.wait()).await;
        require(exercise_preview(config.clone(), context.clone(), name, id, b"system-normal-preview").await.is_err(), "stale source preview still accepts connections")?;

        // This is a fresh command chosen after the interruption, never an automatic replay.
        exercise_docker(session.as_ref()).await?;
        let docker_config = Arc::new(config.for_runtime(Runtime::Docker)?);
        exercise_preview(docker_config, context.clone(), target_name, target_id, b"system-dogfood-preview").await?;
        same_sandbox(handle.as_ref(), &promoted).await?;
        if config.network_profile.is_some() {
            network::exercise_managed_network(session.as_ref()).await?;
        } else {
            exercise_denied_network(session.as_ref()).await?;
            passed("docker_denies_unapproved_network");
        }
        let marker = uuid::Uuid::new_v4().to_string();
        session.write_text_file("dogfood/restart-marker", marker.clone()).await?;
        handle.stop().await?;
        let restored = backend.create(SandboxBackendCreateInput {
            template_key: Some(key.clone()), session_key: key.clone(),
            existing_metadata: Some(promoted.metadata.clone()), tags: None,
            runtime_context: runtime_context.clone(),
        }).await?;
        let resumed = restored.use_session(Some(options.clone())).await?;
        require(resumed.read_text_file(SandboxReadTextFileOptions {
            path: "dogfood/restart-marker".into(), ..Default::default()
        }).await? == Some(marker), "fresh restart marker did not persist")?;
        verify_transfer(resumed.as_ref()).await?;
        same_sandbox(restored.as_ref(), &promoted).await?;
        passed("captured_docker_runtime_restores_same_generation");
        Ok(())
    }
    .await;
    let state = handle.capture_state().await;
    // Always attempt cleanup; do not hide cleanup failure behind a workload failure.
    let cleanup = handle.delete(SandboxDeleteOptions::default()).await;
    match (result, cleanup) {
        (Err(error), Err(cleanup)) => {
            return Err(
                format!("live flow failed: {error}; sandbox cleanup failed: {cleanup}").into(),
            );
        }
        (Err(error), _) | (_, Err(error)) => return Err(error),
        _ => {}
    }
    let state = state?;
    let name = state
        .metadata
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing deleted sandbox name")?;
    let mut rpc = Rpc::connect(config, context).await?;
    rpc.runtime = None;
    tokio::time::timeout(Duration::from_secs(60), async {
        while rpc.find(name).await?.is_some()
            || match source_name.as_deref() {
                Some(source) if source != name => rpc.find(source).await?.is_some(),
                _ => false,
            }
        {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok::<(), BoxError>(())
    })
    .await??;
    passed("delete_source_and_destination_gateway_absence");
    Ok(())
}

fn identity(state: &SandboxBackendSessionState) -> Result<(&str, &str), BoxError> {
    Ok((
        state
            .metadata
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or("sandbox name missing")?,
        state
            .metadata
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or("sandbox identity missing")?,
    ))
}

async fn same_sandbox(
    handle: &dyn SandboxBackendHandle,
    expected: &SandboxBackendSessionState,
) -> Result<(), BoxError> {
    let observed = handle.capture_state().await?;
    require(
        identity(&observed)? == identity(expected)?
            && observed.metadata.get("runtime") == expected.metadata.get("runtime"),
        "operation unexpectedly changed sandbox runtime or generation",
    )
}

async fn normal_preview(session: &dyn SandboxSession) -> Result<Box<dyn SandboxProcess>, BoxError> {
    let process = session.spawn(SandboxSpawnOptions {
        cmd: "python3".into(), args: vec!["-u".into(), "-c".into(), r#"
import socket
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(('127.0.0.1', 8080))
server.listen()
print('SYSTEM_NORMAL_PREVIEW_READY', flush=True)
while True:
    client, _ = server.accept()
    client.recv(4096)
    body = b'system-normal-preview'
    client.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: ' + str(len(body)).encode() + b'\r\nConnection: close\r\n\r\n' + body)
    client.close()
"#.into()], ..Default::default()
    }).await?;
    process.close_stdin().await?;
    let mut output = process.stdout();
    let ready = tokio::time::timeout(Duration::from_secs(15), async {
        let mut bytes = Vec::new();
        while let Some(chunk) = output.next().await {
            bytes.extend(chunk?);
            require(
                bytes.len() <= 4096,
                "normal preview returned unexpected output",
            )?;
            if bytes.ends_with(b"SYSTEM_NORMAL_PREVIEW_READY\n") {
                return Ok::<(), BoxError>(());
            }
        }
        Err("normal preview stopped before readiness".into())
    })
    .await?;
    drop(output);
    ready?;
    Ok(process)
}

async fn prepare_transfer(session: &dyn SandboxSession) -> Result<(), BoxError> {
    let prepared = session
        .run(SandboxSpawnOptions::shell(
            r#"
set -eu
mkdir -p /sandbox/dogfood/repository
cd /sandbox/dogfood/repository
git init --quiet
printf 'committed\n' > tracked.txt
git add tracked.txt
git -c user.name='Smoke' -c user.email='smoke@example.invalid' commit --quiet -m initial
printf 'uncommitted\n' > tracked.txt
printf 'hidden\n' > .hidden
printf '#!/bin/sh\nprintf executable-preserved\n' > executable.sh
chmod 755 executable.sh
git rev-parse HEAD > /sandbox/dogfood/expected-head
git status --porcelain --untracked-files=all > /sandbox/dogfood/expected-status
cat > /sandbox/dogfood/promotion-probe.sh <<'PROBE'
#!/bin/sh
printf 'before\n' >> /sandbox/dogfood/promotion-attempts
printf BEFORE_DOCKER
docker info
printf 'after\n' >> /sandbox/dogfood/promotion-attempts
PROBE
chmod 755 /sandbox/dogfood/promotion-probe.sh
"#,
        ))
        .await?;
    require(
        prepared.exit_code == 0,
        "could not prepare Git/workspace preservation probe",
    )
}

async fn verify_transfer(session: &dyn SandboxSession) -> Result<(), BoxError> {
    require(
        session.read_binary_file("dogfood/seed.txt").await?
            == Some(Bytes::from_static(b"system-seed\n")),
        "seed was lost during promotion",
    )?;
    require(
        session
            .read_binary_file("dogfood/repository/.hidden")
            .await?
            == Some(Bytes::from_static(b"hidden\n")),
        "hidden file was lost during promotion",
    )?;
    let verified = session
        .run(SandboxSpawnOptions::shell(
            r#"
set -eu
cd /sandbox/dogfood/repository
test "$(git rev-parse HEAD)" = "$(cat /sandbox/dogfood/expected-head)"
git status --porcelain --untracked-files=all > /sandbox/dogfood/actual-status
cmp /sandbox/dogfood/expected-status /sandbox/dogfood/actual-status
test "$(cat tracked.txt)" = uncommitted
test "$(stat -c %a executable.sh)" = 755
test "$(./executable.sh)" = executable-preserved
printf SYSTEM_TRANSFER_OK
"#,
        ))
        .await?;
    require(
        verified.exit_code == 0 && verified.stdout.contains("SYSTEM_TRANSFER_OK"),
        "Git state, uncommitted files or executable modes changed during promotion",
    )
}

async fn exercise_denied_network(session: &dyn SandboxSession) -> Result<(), BoxError> {
    // Exercise direct sockets as well as proxy-aware traffic. Neither public
    // endpoints nor the host metadata service belong to a deny-all session.
    let result = session
        .run(SandboxSpawnOptions {
            cmd: "python3".into(),
            args: vec![
                "-c".into(),
                r#"
import socket
for endpoint in [('1.1.1.1', 443), ('169.254.169.254', 80)]:
    try:
        connection = socket.create_connection(endpoint, timeout=3)
    except OSError:
        continue
    connection.close()
    raise SystemExit(f'direct network connection escaped deny-all: {endpoint}')
print('SYSTEM_DIRECT_NETWORK_DENIED')
"#
                .into(),
            ],
            // Include VM command startup and helper drain around the bounded socket probe.
            timeout_ms: Some(30_000),
            ..Default::default()
        })
        .await?;
    require(
        result.exit_code == 0 && result.stdout.contains("SYSTEM_DIRECT_NETWORK_DENIED"),
        &format!(
            "direct network check failed (exit {}): stdout={} stderr={}",
            result.exit_code,
            result.stdout.chars().take(4096).collect::<String>(),
            result.stderr.chars().take(4096).collect::<String>(),
        ),
    )?;
    let result = session
        .run(SandboxSpawnOptions {
            cmd: "curl".into(),
            args: [
                "--fail",
                "--silent",
                "--connect-timeout",
                "3",
                "--max-time",
                "5",
                "https://example.com",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            // Include VM command startup and helper drain around the bounded socket probe.
            timeout_ms: Some(30_000),
            ..Default::default()
        })
        .await?;
    require(result.exit_code != 0, "proxy traffic escaped deny-all")
}

async fn exercise_files(session: &dyn SandboxSession) -> Result<(), BoxError> {
    require(
        session.read_binary_file("dogfood/seed.txt").await?
            == Some(Bytes::from_static(b"system-seed\n")),
        "backend seed mismatch",
    )?;
    passed("backend_creation_and_seed");
    let bytes = Bytes::from(
        (0..1024 * 1024)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>(),
    );
    session
        .write_binary_file("dogfood/data.bin", bytes.clone())
        .await?;
    require(
        session.read_binary_file("dogfood/data.bin").await? == Some(bytes),
        "binary roundtrip mismatch",
    )?;
    session
        .remove_path(SandboxRemovePathOptions {
            path: "dogfood/data.bin".into(),
            ..Default::default()
        })
        .await?;
    require(
        session
            .read_binary_file("dogfood/data.bin")
            .await?
            .is_none(),
        "removed file still exists",
    )?;
    passed("binary_write_read_remove");
    Ok(())
}

async fn exercise_processes(session: &dyn SandboxSession) -> Result<(), BoxError> {
    let command = session
        .spawn(SandboxSpawnOptions {
            cmd: "/bin/sh".into(),
            args: vec!["-ec".into(), "cat; printf diagnostic >&2; exit 7".into()],
            stdin: Some(Bytes::from_static(b"stdin-roundtrip\n")),
            ..Default::default()
        })
        .await?;
    command.close_stdin().await?;
    let (stdout, stderr, exit_code) = tokio::time::timeout(Duration::from_secs(30), async {
        futures::try_join!(
            command.stdout().try_collect::<Vec<_>>(),
            command.stderr().try_collect::<Vec<_>>(),
            command.wait()
        )
    })
    .await??;
    require(
        stdout.concat() == b"stdin-roundtrip\n"
            && stderr.concat() == b"diagnostic"
            && exit_code == 7,
        "stdin/stdout/stderr/exit mismatch",
    )?;
    passed("stdin_stdout_stderr_exit");
    let process = session
        .spawn(SandboxSpawnOptions {
            cmd: "/bin/sh".into(),
            args: vec!["-ec".into(), "printf 'ready\n'; sleep 300".into()],
            ..Default::default()
        })
        .await?;
    let mut output = process.stdout();
    let mut ready = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(chunk) = output.next().await {
            ready.extend(chunk?);
            if ready.ends_with(b"ready\n") {
                return Ok::<(), BoxError>(());
            }
            require(ready.len() <= 64, "unexpected process output")?;
        }
        Err("process exited before cancellation probe".into())
    })
    .await??;
    drop(output);
    process.kill().await?;
    require(
        tokio::time::timeout(Duration::from_secs(15), process.wait()).await?? == 137,
        "process group was not cancelled",
    )?;
    passed("real_process_group_cancellation");
    Ok(())
}

async fn exercise_docker(session: &dyn SandboxSession) -> Result<(), BoxError> {
    let command = session
        .run(SandboxSpawnOptions {
            cmd: "/bin/sh".into(),
            args: vec!["-ec".into(), DOCKER.into()],
            timeout_ms: Some(180_000),
            ..Default::default()
        })
        .await?;
    require(
        command.exit_code == 0 && command.stdout.contains("SYSTEM_DOCKER_COMPOSE_OK"),
        "offline Docker build/run/Compose failed",
    )?;
    passed("offline_docker_run_build_compose");
    Ok(())
}

async fn exercise_preview(
    config: Arc<Config>,
    context: Context,
    name: &str,
    id: &str,
    expected: &[u8],
) -> Result<(), BoxError> {
    let mut rpc = Rpc::connect(config, context).await?;
    rpc.runtime = None;
    let observed = rpc.find(name).await?.ok_or("live sandbox missing")?;
    rpc.verify(&observed, name, Some(id))?;
    rpc.sandbox_id = Some(id.into());
    let request = Box::pin(futures::stream::once(async {
        Bytes::from_static(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
    }));
    let preview = tokio::time::timeout(Duration::from_secs(20), async {
        rpc.forward(name, 8080, request)
            .await?
            .try_fold(Vec::new(), |mut output, bytes| async move {
                if output.len() + bytes.len() > 65536 {
                    return Err(BoxError::from("preview output limit exceeded"));
                }
                output.extend(bytes);
                Ok(output)
            })
            .await
    })
    .await??;
    require(
        preview.starts_with(b"HTTP/1.1 200 OK") && preview.ends_with(expected),
        "preview response mismatch",
    )?;
    passed("authorized_gateway_preview");
    Ok(())
}

const DOCKER: &str = r#"
mkdir -p /sandbox/dogfood/docker/bin /sandbox/dogfood/docker/lib
cp /bin/busybox /sandbox/dogfood/docker/bin/busybox
cp /lib/ld-musl-*.so.1 /sandbox/dogfood/docker/lib/
cat > /sandbox/dogfood/docker/serve <<'SERVER'
while true; do
  printf 'HTTP/1.1 200 OK\r\nContent-Length: 22\r\nConnection: close\r\n\r\nsystem-dogfood-preview' | /bin/busybox nc -l -p 8080
done
SERVER
printf 'FROM scratch\nCOPY bin /bin\nCOPY lib /lib\nCOPY serve /serve\nRUN ["/bin/busybox","true"]\nCMD ["/bin/busybox","sh","/serve"]\n' > /sandbox/dogfood/docker/Dockerfile
cat > /sandbox/dogfood/docker/compose.yaml <<'COMPOSE'
services:
  web:
    image: system-dogfood:local
    pull_policy: never
    ports: ["127.0.0.1:8080:8080"]
  worker:
    image: system-dogfood:local
    pull_policy: never
    command: ["/bin/busybox", "sleep", "300"]
COMPOSE
docker build --network=none -t system-dogfood:local /sandbox/dogfood/docker
docker run --rm --network=none --entrypoint /bin/busybox system-dogfood:local true
docker compose -f /sandbox/dogfood/docker/compose.yaml up -d
printf SYSTEM_DOCKER_COMPOSE_OK
"#;
