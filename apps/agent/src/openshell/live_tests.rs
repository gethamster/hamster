//! Explicit product-backend gate; it never substitutes a fake gateway or guest.

use crate::openshell::{
    backend::OpenShellBackend,
    config::{Config, Context},
    rpc::Rpc,
};
use adam::{
    BoxError, SandboxBackend, SandboxBackendCreateInput, SandboxBackendPrewarmInput,
    SandboxBackendRuntimeContext, SandboxDeleteOptions, SandboxReadTextFileOptions,
    SandboxRemovePathOptions, SandboxSeedFile, SandboxSession, SandboxSpawnOptions,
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
#[ignore = "requires production sandbox-access, real OpenShell/Kata, scoped credentials and SYSTEM_TEST_OPENSHELL_SESSION_OPTIONS"]
async fn live_system_backend_uses_real_gateway_and_kata() -> Result<(), BoxError> {
    let config = Arc::new(Config::from_env()?);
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
            session_key: key,
            existing_metadata: None,
            tags: None,
            runtime_context,
        })
        .await?;
    let result: Result<(), BoxError> = async {
        let session = handle.use_session(Some(options.clone())).await?;
        exercise_files(session.as_ref()).await?;
        exercise_processes(session.as_ref()).await?;
        exercise_docker(session.as_ref()).await?;
        if config.network_profile.is_some() {
            network::exercise_managed_network(session.as_ref()).await?;
        }
        let state = handle.capture_state().await?;
        let name = state
            .metadata
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing sandbox name")?;
        let id = state
            .metadata
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing sandbox identity")?;
        exercise_preview(config.clone(), context.clone(), name, id).await?;
        let marker = uuid::Uuid::new_v4().to_string();
        session
            .write_text_file("dogfood/restart-marker", marker.clone())
            .await?;
        handle.stop().await?;
        let session = handle.use_session(Some(options)).await?;
        require(
            session
                .read_text_file(SandboxReadTextFileOptions {
                    path: "dogfood/restart-marker".into(),
                    ..Default::default()
                })
                .await?
                == Some(marker),
            "fresh restart marker did not persist",
        )?;
        passed("stop_start_fresh_file_persistence");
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
    let rpc = Rpc::connect(config, context).await?;
    tokio::time::timeout(Duration::from_secs(60), async {
        while rpc.find(name).await?.is_some() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok::<(), BoxError>(())
    })
    .await??;
    passed("delete_and_gateway_absence");
    Ok(())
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
) -> Result<(), BoxError> {
    let mut rpc = Rpc::connect(config, context).await?;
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
        preview.starts_with(b"HTTP/1.1 200 OK") && preview.ends_with(b"system-dogfood-preview"),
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
