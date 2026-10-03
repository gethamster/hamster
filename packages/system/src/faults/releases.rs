//! Real pinned Releases and application image, isolated Git and Docker daemon.
use super::{docker::Docker, release_support::*, *};
use base64::{Engine as _, engine::general_purpose::STANDARD};
pub(super) struct Fixture {
    pub directory: std::path::PathBuf,
    pub owner: String,
    pub network: String,
    pub registry: Docker,
    pub engine: Docker,
    pub release: Docker,
    pub commit: String,
    pub tree: String,
    pub main: String,
    pub artifact: String,
    pub checkpoint_key: Vec<u8>,
    pub acceptance_key: Vec<u8>,
    pub token: String,
    git_token: String,
    git_http: super::git_http::GitHttp,
}
impl Fixture {
    pub fn new(directory: &Path, owner: &str, source: &Value) -> Result<Self> {
        let directory = directory.join("release");
        fs::create_dir_all(&directory)?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        let name = |suffix: &str| format!("{owner}-{suffix}");
        let git_token = STANDARD.encode(secret());
        let git_http = super::git_http::GitHttp::start(&directory, &git_token)?;
        Ok(Self {
            directory,
            owner: owner.into(),
            network: name("release-net"),
            registry: Docker::new(&name("registry"), owner),
            engine: Docker::new(&name("engine"), owner),
            release: Docker::new(&name("release"), owner),
            commit: field(source, "commit_sha")?.into(),
            tree: field(source, "tree_sha")?.into(),
            main: field(source, "expected_main_head")?.into(),
            artifact: field(source, "artifact_digest")?.into(),
            checkpoint_key: secret(),
            acceptance_key: secret(),
            token: STANDARD.encode(secret()),
            git_token,
            git_http,
        })
    }
    pub fn cleanup(&self) -> Result<()> {
        self.release.cleanup()?;
        self.engine.cleanup()?;
        self.registry.cleanup()?;
        if Docker::command(&["network", "inspect", &self.network]).is_ok() {
            network_remove(&self.network, &self.owner)?;
        }
        Ok(())
    }
    pub fn topology(&self, foundations: &Value, repo: &Path) -> Result<Value> {
        self.cleanup()?;
        network_create(&self.network, &self.owner)?;
        let registry_root = self.directory.join("registry-data");
        fs::create_dir_all(&registry_root)?;
        ensure!(
            !fs::symlink_metadata(&registry_root)?
                .file_type()
                .is_symlink(),
            "fixture registry root unsafe"
        );
        let registry_mount = format!(
            "type=bind,source={},target=/var/lib/registry",
            registry_root.display()
        );
        for (key, docker, alias) in [
            ("registry", &self.registry, "registry"),
            ("sandbox-docker", &self.engine, "engine"),
        ] {
            let image = foundations["images"][key]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("fixture foundation digest missing"))?;
            pinned_image(image)?;
            let mut args = vec![
                "run",
                "-d",
                "--pull=never",
                "--name",
                &docker.name,
                "--label",
            ];
            let label = format!("{OWNER}={}", self.owner);
            args.extend([&label, "--network", &self.network, "--network-alias", alias]);
            if key == "registry" {
                args.extend([
                    "--memory=128m",
                    "--pids-limit=64",
                    "--publish",
                    "127.0.0.1::5000",
                    "--mount",
                    &registry_mount,
                    image,
                ]);
            } else {
                args.extend([
                    "--memory=1g",
                    "--pids-limit=256",
                    "--privileged",
                    "--env",
                    "DOCKER_TLS_CERTDIR=",
                    "--entrypoint",
                    "dockerd",
                    image,
                    "--host=tcp://0.0.0.0:2375",
                    "--insecure-registry=registry:5000",
                    "--storage-driver=vfs",
                ]);
            }
            Docker::command(&args)?;
        }
        let client = http()?;
        let registry = port(&self.registry, 5000)?;
        wait_ready(&client, &registry, "/v2/")?;
        let started = Instant::now();
        while self
            .engine
            .exec(&["docker", "--host", "tcp://127.0.0.1:2375", "info"])
            .is_err()
        {
            ensure!(
                started.elapsed() < Duration::from_secs(30),
                "fixture inner engine unavailable"
            );
            thread::sleep(Duration::from_millis(100));
        }
        let provenance =
            super::registry::copy(&registry, &self.artifact, &self.commit, &self.tree)?;
        ensure!(repo.is_dir(), "fixture source repository missing");
        Ok(provenance)
    }
    pub fn repo(&self, source: &Path, case: &str) -> Result<std::path::PathBuf> {
        let path = self.directory.join(format!("{case}.git"));
        for suffix in [".db", ".db-wal", ".db-shm"] {
            let database = self.directory.join(format!("{case}{suffix}"));
            if database.exists() {
                ensure!(
                    !fs::symlink_metadata(&database)?.file_type().is_symlink(),
                    "fixture database is unsafe"
                );
                fs::remove_file(database)?;
            }
        }
        if path.exists() {
            ensure!(
                path.is_dir() && !fs::symlink_metadata(&path)?.file_type().is_symlink(),
                "fixture Git path is unsafe"
            );
            fs::remove_dir_all(&path)?;
        }
        git(
            &self.directory,
            &[
                "clone",
                "--bare",
                "--no-hardlinks",
                source
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("fixture source path invalid"))?,
                path.to_str().unwrap(),
            ],
        )?;
        for (reference, sha) in [
            ("refs/heads/main", &self.main),
            ("refs/heads/horde/fault", &self.commit),
        ] {
            git(&path, &["fetch", source.to_str().unwrap(), sha])?;
            git(&path, &["update-ref", reference, sha])?;
        }
        git(&path, &["config", "http.receivepack", "true"])?;
        ensure!(
            git(&path, &["rev-parse", &format!("{}^{{tree}}", self.commit)])? == self.tree,
            "fixture Git tree differs from pinned app artifact"
        );
        Ok(path)
    }
    fn config(&self, case: &str, health: &str) -> Value {
        json!({"projects":[{"tenant_id":if case=="browser-run" {"default"}else{&self.owner},"project_id":if case=="browser-run" {"default"}else{"fault"},"git_remote":format!("{}/{case}.git",self.git_http.origin),"atomic_git_http":true,"git_bearer_token_env":"FAULT_GIT_TOKEN","main_branch":"main","required_checks":[["true"]],"allowed_image_prefix":"registry:5000/local/hello","docker_compose":{"daemon_url":"tcp://engine:2375","project_name":format!("{}-{case}",self.owner),"service":"app","port":18080,"preview_port":18081,"container_port":8080,"health_host":"engine","preview_url":"http://127.0.0.1:18081","health_path":health}}]})
    }
    pub fn start(&self, image: &str, case: &str, health: &str) -> Result<String> {
        self.release.cleanup()?;
        private_json(
            &self.directory.join("config.json"),
            &self.config(case, health),
        )?;
        let env = format!(
            "RELEASES_CONFIG=/fixture/config.json\nRELEASES_DB=/fixture/{case}.db\nRELEASES_HORDE_ATTESTATION_KEY={}\nRELEASES_ADAM_ACCEPTANCE_KEY={}\nRELEASES_API_TOKEN={}\nRELEASES_BIND=0.0.0.0:8082\nFAULT_GIT_TOKEN={}\n",
            STANDARD.encode(&self.checkpoint_key),
            STANDARD.encode(&self.acceptance_key),
            self.token,
            self.git_token
        );
        fs::write(self.directory.join("service.env"), env)?;
        fs::set_permissions(
            self.directory.join("service.env"),
            fs::Permissions::from_mode(0o600),
        )?;
        let mount = format!(
            "type=bind,source={},target=/fixture",
            self.directory.display()
        );
        ensure!(
            !self.directory.to_string_lossy().contains(','),
            "fixture path cannot contain comma"
        );
        Docker::command(&[
            "run",
            "-d",
            "--pull=never",
            "--name",
            &self.release.name,
            "--label",
            &format!("{OWNER}={}", self.owner),
            "--network",
            &self.network,
            "--network-alias",
            "release",
            "--user=0:0",
            "--memory=256m",
            "--pids-limit=128",
            "--publish",
            "127.0.0.1::8082",
            "--mount",
            &mount,
            "--env-file",
            self.directory.join("service.env").to_str().unwrap(),
            "--entrypoint",
            "/usr/local/bin/releases",
            image,
            "serve",
        ])?;
        let origin = port(&self.release, 8082)?;
        wait_ready(&http()?, &origin, "/healthz")?;
        Ok(origin)
    }
    fn checkpoint(&self, case: &str) -> Value {
        json!({"tenant_id":self.owner,"project_id":"fault","thread_id":format!("{}-{case}-thread",self.owner),"brief_id":format!("{}-{case}-brief",self.owner),"run_id":format!("{}-{case}-run",self.owner),"branch_ref":"refs/heads/horde/fault","commit_sha":self.commit,"validation_id":format!("{case}-validation"),"passed_checks":[["true"]],"tree_sha":self.tree,"expected_main_head":self.main,"artifact_digest":self.artifact,"build_id":format!("{case}-existing-build")})
    }
    pub(super) fn preview_request(&self, case: &str) -> Result<Value> {
        let (payload, signature) = signed(
            &self.checkpoint(case),
            &self.checkpoint_key,
            b"horde-run-checkpoint-v1\0",
        )?;
        Ok(json!({"checkpoint_payload_b64":payload,"checkpoint_signature_hex":signature}))
    }
    fn release_request(&self, case: &str, preview: &Value) -> Result<Value> {
        let mut request = self.preview_request(case)?;
        let checkpoint = self.checkpoint(case);
        let acceptance = json!({"tenant_id":checkpoint["tenant_id"],"project_id":checkpoint["project_id"],"thread_id":checkpoint["thread_id"],"brief_id":checkpoint["brief_id"],"run_id":checkpoint["run_id"],"branch_ref":checkpoint["branch_ref"],"commit_sha":self.commit,"validation_id":checkpoint["validation_id"],"preview_id":preview["preview_id"],"artifact_digest":self.artifact,"decision":"accept","actor_id":"fixture-operator","accepted_at":"2026-09-29T00:00:00Z"});
        let (payload, signature) = signed(
            &acceptance,
            &self.acceptance_key,
            b"adam-run-acceptance-v1\0",
        )?;
        request["acceptance_payload_b64"] = json!(payload);
        request["acceptance_signature_hex"] = json!(signature);
        request["idempotency_key"] = json!(format!("{}-{case}-release", self.owner));
        request["preview_id"] = preview["preview_id"].clone();
        request["artifact_digest"] = json!(self.artifact);
        request["expected_main_head"] = json!(self.main);
        Ok(request)
    }
    fn clean_target(&self, case: &str) -> Result<()> {
        for suffix in ["", "-preview"] {
            let name = format!("{}-{case}{suffix}", self.owner);
            let list = String::from_utf8(self.engine.exec(&[
                "docker",
                "--host",
                "tcp://127.0.0.1:2375",
                "ps",
                "-aq",
                "--filter",
                &format!("label=com.docker.compose.project={name}"),
            ])?)?;
            for id in list.lines().filter(|s| !s.is_empty()) {
                ensure!(
                    id.bytes().all(|b| b.is_ascii_hexdigit()),
                    "fixture inner resource invalid"
                );
                self.engine.exec(&[
                    "docker",
                    "--host",
                    "tcp://127.0.0.1:2375",
                    "rm",
                    "-f",
                    "-v",
                    id,
                ])?;
            }
        }
        Ok(())
    }
}
fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("fixture source identity missing"))
}
pub(super) fn exercise(
    state: &Path,
    directory: &Path,
    owner: &str,
    images: &Value,
    foundations: &Value,
) -> Result<Value> {
    let source: Value =
        serde_json::from_slice(&fs::read(state.join("acceptance/local-first.json"))?)?;
    let source = &source["projects"]["hello"];
    let fixture = Fixture::new(directory, owner, source)?;
    let image = images["images"]["release"]
        .as_str()
        .or(images["images"]["releases"].as_str())
        .ok_or_else(|| anyhow::anyhow!("Releases digest missing"))?;
    pinned_image(image)?;
    let repo = state.join("repositories/hello");
    let result = run_cases(&fixture, image, &repo, foundations);
    let cleanup = fixture.cleanup();
    cleanup?;
    result
}
fn run_cases(f: &Fixture, image: &str, source: &Path, foundations: &Value) -> Result<Value> {
    let provenance = f.topology(foundations, source)?;
    let client = http()?;
    let mut results = json!({"provenance":provenance});
    for case in ["stale-run", "stale-main", "lost-response", "failed-health"] {
        let repo = f.repo(source, case)?;
        let base = f.start(
            image,
            case,
            if case == "failed-health" {
                "/fault-unhealthy"
            } else {
                "/healthz"
            },
        )?;
        let preview_request = f.preview_request(case)?;
        let mut preview = post(&client, &base, &f.token, "/v1/previews", &preview_request)?;
        if case == "failed-health" {
            ensure!(
                preview["state"] == "retryable_failure" && preview["artifact_digest"] == f.artifact,
                "unhealthy fixture falsely reported ready"
            );
            private_json(&f.directory.join("failed-health-preview.json"), &preview)?;
            let healthy = f.start(image, case, "/healthz")?;
            preview = post(
                &client,
                &healthy,
                &f.token,
                "/v1/previews",
                &preview_request,
            )?;
            ensure!(
                preview["state"] == "ready" && preview["artifact_digest"] == f.artifact,
                "healthy retry changed artifact or failed recovery"
            );
        }
        ensure!(
            preview["state"] == "ready",
            "fixture healthy preview unavailable"
        );
        let mut base = port(&f.release, 8082)?;
        let request = f.release_request(case, &preview)?;
        if case.starts_with("stale-") {
            let reference = if case == "stale-run" {
                "refs/heads/horde/fault"
            } else {
                "refs/heads/main"
            };
            let parent = if case == "stale-run" {
                &f.commit
            } else {
                &f.main
            };
            let changed = git(
                &repo,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@localhost",
                    "commit-tree",
                    &f.tree,
                    "-p",
                    parent,
                    "-m",
                    "fixture-only-head-advance",
                ],
            )?;
            git(&repo, &["update-ref", reference, &changed, parent])?;
            let before = git(&repo, &["rev-parse", "refs/heads/main"])?;
            let held = post(&client, &base, &f.token, "/v1/releases", &request)?;
            private_json(&f.directory.join(format!("{case}-held.json")), &held)?;
            ensure!(
                held["state"] == "held" && git(&repo, &["rev-parse", "refs/heads/main"])? == before,
                "stale checkpoint moved protected fixture main"
            );
            results[case] = json!({"verified":true,"receipt":held,"protected_ref_unchanged":true});
        } else {
            if case == "failed-health" {
                base = f.start(image, case, "/fault-unhealthy")?;
                let failed = post(&client, &base, &f.token, "/v1/releases", &request)?;
                ensure!(
                    failed["state"] == "retryable_failure",
                    "unhealthy deployment reported success"
                );
                private_json(&f.directory.join("failed-health-release.json"), &failed)?;
                base = f.start(image, case, "/healthz")?;
            }
            let lost =
                super::lost_response::discard(&client, &base, &f.token, "/v1/releases", &request)?;
            private_json(
                &f.directory.join(format!("{case}-lost-response.json")),
                &lost,
            )?;
            ensure!(
                lost["state"] == "succeeded",
                "lost response was not successful release"
            );
            let repeated = post(&client, &base, &f.token, "/v1/releases", &request)?;
            ensure!(
                lost == repeated && repeated["artifact_digest"] == f.artifact,
                "replayed release changed durable identity"
            );
            let main = git(&repo, &["rev-parse", "refs/heads/main"])?;
            ensure!(
                repeated["merge_commit_sha"] == main
                    && git(&repo, &["rev-parse", &format!("{main}^{{tree}}")])? == f.tree,
                "fixture release Git tree differs from accepted artifact"
            );
            let mut changed = request.clone();
            let mut acceptance: Value = serde_json::from_slice(
                &STANDARD.decode(changed["acceptance_payload_b64"].as_str().unwrap())?,
            )?;
            acceptance["actor_id"] = json!("changed-actor");
            let (payload, signature) =
                signed(&acceptance, &f.acceptance_key, b"adam-run-acceptance-v1\0")?;
            changed["acceptance_payload_b64"] = json!(payload);
            changed["acceptance_signature_hex"] = json!(signature);
            ensure!(
                client
                    .post(format!("{base}/v1/releases"))
                    .bearer_auth(&f.token)
                    .json(&changed)
                    .send()?
                    .status()
                    .is_client_error(),
                "changed release replay accepted"
            );
            results[case] = json!({"verified":true,"receipt":repeated,"lost_success_response_reconciled":true,"changed_replay_rejected":true,"same_artifact_recovered":true});
        }
        private_json(
            &f.directory.join(format!("{case}-result.json")),
            &results[case],
        )?;
        f.clean_target(case)?;
    }
    results["verified"] = json!(true);
    Ok(results)
}
