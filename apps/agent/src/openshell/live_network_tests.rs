//! Opt-in real-network assertions within the existing private local qualification.
use super::*;
use adam::SandboxNetworkPolicy;

const REGISTRY: &str = "registry.npmjs.org";

pub(super) async fn exercise_managed_network(session: &dyn SandboxSession) -> Result<(), BoxError> {
    let built = session
        .run(SandboxSpawnOptions {
            cmd: "/bin/bash".into(),
            args: vec!["-ec".into(), DEPENDENCY_BUILD.into()],
            timeout_ms: Some(300_000),
            ..Default::default()
        })
        .await?;
    require(
        built.exit_code == 0 && built.stdout.contains("SYSTEM_NETWORK_BUILD_OK"),
        "real dependency download or Docker software build failed",
    )?;
    passed("managed_dependency_download_docker_build");
    let forbidden = session
        .run(SandboxSpawnOptions {
            cmd: "curl".into(),
            args: vec![
                "--fail".into(),
                "--silent".into(),
                "--connect-timeout".into(),
                "3".into(),
                "--max-time".into(),
                "5".into(),
                "https://example.com".into(),
            ],
            timeout_ms: Some(10_000),
            ..Default::default()
        })
        .await?;
    require(
        forbidden.exit_code != 0,
        "an endpoint outside the native capability was admitted",
    )?;
    passed("managed_unlisted_endpoint_denied");

    let stream = session.spawn(SandboxSpawnOptions {
        cmd:"/bin/bash".into(), args:vec!["-ec".into(), r#"set -o pipefail
rm -f /sandbox/dogfood/network/stream-start
curl --fail --silent --show-error --limit-rate 1m --max-time 180 'https://cloud-images.ubuntu.com/minimal/releases/noble/release-20260716/ubuntu-24.04-minimal-cloudimg-arm64.img' | { dd bs=1 count=1 of=/sandbox/dogfood/network/stream-start 2>/dev/null; cat >/dev/null; }
"#.into()], timeout_ms:Some(190_000), ..Default::default()
    }).await?;
    stream.close_stdin().await?;
    let ready = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if session
                .read_binary_file("dogfood/network/stream-start")
                .await?
                .is_some_and(|bytes| !bytes.is_empty())
            {
                return Ok::<(), BoxError>(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await;
    if !matches!(ready, Ok(Ok(()))) {
        let _ = stream.kill().await;
        return Err("real public stream did not receive its first byte".into());
    }
    require(
        tokio::time::timeout(Duration::from_millis(20), stream.wait())
            .await
            .is_err(),
        "public stream completed before revocation probe",
    )?;
    let began = std::time::Instant::now();
    session
        .set_network_policy(SandboxNetworkPolicy::DENY_ALL)
        .await?;
    require(
        tokio::time::timeout(Duration::from_secs(20), stream.wait()).await?? != 0,
        "an active public stream survived deny-all revocation",
    )?;
    require(
        began.elapsed() < Duration::from_secs(30),
        "policy revocation exceeded the qualification deadline",
    )?;
    let denied = session
        .run(SandboxSpawnOptions {
            cmd: "curl".into(),
            args: vec![
                "--fail".into(),
                "--silent".into(),
                "--connect-timeout".into(),
                "3".into(),
                "--max-time".into(),
                "5".into(),
                format!("https://{REGISTRY}/is-number"),
            ],
            timeout_ms: Some(10_000),
            ..Default::default()
        })
        .await?;
    require(
        denied.exit_code != 0,
        "new dependency traffic survived loaded deny-all",
    )?;
    passed("sdk_loaded_deny_all_revokes_active_and_new_connections");
    Ok(())
}

#[tokio::test]
#[ignore = "requires the private production access fixture, managed operator profile and actual OpenShell/Kata"]
async fn live_initial_deny_all_cannot_gain_operator_network_capability() -> Result<(), BoxError> {
    let config = Config::from_env()?;
    require(
        config.network_profile.as_ref().is_some_and(|profile| {
            profile
                .tcp_allow
                .iter()
                .any(|endpoint| endpoint.host == REGISTRY && endpoint.port == 443)
        }),
        "qualification requires the explicit dependency operator profile",
    )?;
    let mut options: serde_json::Value =
        serde_json::from_str(&std::env::var("SYSTEM_TEST_OPENSHELL_SESSION_OPTIONS")?)?;
    options["networkPolicy"] = "deny-all".into();
    options
        .as_object_mut()
        .ok_or("session options object required")?
        .remove("networkProfileSha256");
    let handle = OpenShellBackend
        .create(SandboxBackendCreateInput {
            session_key: format!("deny-all-{}", uuid::Uuid::new_v4()),
            template_key: None,
            existing_metadata: None,
            tags: None,
            runtime_context: SandboxBackendRuntimeContext {
                app_root: std::env::current_dir()?.to_string_lossy().into_owned(),
            },
        })
        .await?;
    let result: Result<(), BoxError> = async {
        let session = handle.use_session(Some(options)).await?;
        let allow: SandboxNetworkPolicy =
            serde_json::from_value(serde_json::json!({"allow":{"registry.npmjs.org":[{}]}}))?;
        require(
            session.set_network_policy(allow).await.is_err(),
            "initial deny-all was widened to operator allowance",
        )?;
        let denied = session
            .run(SandboxSpawnOptions {
                cmd: "curl".into(),
                args: vec![
                    "--fail".into(),
                    "--silent".into(),
                    "--connect-timeout".into(),
                    "3".into(),
                    "--max-time".into(),
                    "5".into(),
                    format!("https://{REGISTRY}/is-number"),
                ],
                timeout_ms: Some(10_000),
                ..Default::default()
            })
            .await?;
        require(
            denied.exit_code != 0,
            "initial deny-all permitted dependency traffic",
        )?;
        passed("explicit_initial_deny_all_cannot_widen");
        Ok(())
    }
    .await;
    let cleanup = handle.delete(SandboxDeleteOptions::default()).await;
    match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error),
        (Err(error), Err(cleanup)) => Err(format!("{error}; cleanup failed: {cleanup}").into()),
    }
}

const DEPENDENCY_BUILD: &str = r#"
mkdir -p /sandbox/dogfood/network
cd /sandbox/dogfood/network
curl --fail --silent --show-error --max-time 60 https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz -o dependency.tgz
tar -tzf dependency.tgz >/dev/null
cat > package.json <<'PACKAGE'
{"private":true,"dependencies":{"is-number":"7.0.0"}}
PACKAGE
cat > Dockerfile <<'DOCKER'
FROM node:22-alpine
WORKDIR /app
COPY package.json .
RUN npm config set https-proxy "$HTTPS_PROXY" && npm install --ignore-scripts --no-audit --no-fund
RUN node -e "if (!require('is-number')(42)) process.exit(1)"
CMD ["node", "-e", "console.log(require('is-number')(42))"]
DOCKER
docker build --pull -t system-dependency-build:local .
test "$(docker run --rm system-dependency-build:local)" = true
printf SYSTEM_NETWORK_BUILD_OK
"#;
