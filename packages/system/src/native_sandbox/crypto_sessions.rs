//! Resumeable local sandbox key rollover through the operator CLI.
use super::{GATEWAY_NAME, Options, docker, docker_cli, find_executable, private_file, root};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

struct Client {
    binary: PathBuf,
    endpoint: String,
    config: tempfile::TempDir,
}

impl Client {
    fn new(options: &Options) -> Result<Self> {
        let binary = find_executable(
            options
                .openshell
                .as_deref()
                .context("--openshell is required")?,
            "openshell",
        )?;
        let endpoint = format!("https://127.0.0.1:{}", options.gateway_port);
        let config = tempfile::tempdir_in(root(&options.state))?;
        let name: String = endpoint
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let mtls = config
            .path()
            .join("openshell/gateways")
            .join(name)
            .join("mtls");
        let tls = root(&options.state).join("tls");
        for (from, to) in [
            ("ca.crt", "ca.crt"),
            ("operator/tls.crt", "tls.crt"),
            ("operator/tls.key", "tls.key"),
        ] {
            private_file(&mtls.join(to), &fs::read(tls.join(from))?)?;
        }
        Ok(Self {
            binary,
            endpoint,
            config,
        })
    }

    fn call(&self, workspace: &str, args: &[&str]) -> Result<Vec<u8>> {
        let result = Command::new(&self.binary)
            .args([
                "--gateway-endpoint",
                &self.endpoint,
                "--workspace",
                workspace,
                "sandbox",
            ])
            .args(args)
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("OPENSHELL_TELEMETRY_ENABLED", "false")
            .env_remove("OPENSHELL_GATEWAY_INSECURE")
            .stdin(Stdio::null())
            .output()?;
        ensure!(
            result.status.success(),
            "local sandbox key migration {} failed: {}",
            args[0],
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(result.stdout)
    }

    fn stop_for_rotation(
        &self,
        row: &Value,
        stop_runtime: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut current = self.get(row)?;
        if reconnecting(&current) {
            // A supervisor with the retired signer cannot make this launch Ready.
            // Stop its verified workload, then let the gateway observe that exit.
            stop_runtime()?;
            let deadline = Instant::now() + Duration::from_secs(30);
            while reconnecting(&current) {
                ensure!(
                    Instant::now() < deadline,
                    "sandbox did not settle after its old runtime stopped; retry the update"
                );
                std::thread::sleep(Duration::from_millis(250));
                current = self.get(row)?;
            }
        }
        if current["phase"] != "Stopped" {
            self.call(
                workspace(row)?,
                &[
                    "stop",
                    row["name"].as_str().context("sandbox name missing")?,
                ],
            )?;
        }
        ensure!(
            self.get(row)?["phase"] == "Stopped",
            "local sandbox must be stopped for key replacement"
        );
        Ok(())
    }

    fn get(&self, row: &Value) -> Result<Value> {
        let value: Value = serde_json::from_slice(&self.call(
            workspace(row)?,
            &[
                "get",
                row["name"].as_str().context("sandbox name missing")?,
                "--output",
                "json",
            ],
        )?)?;
        ensure!(
            value["id"] == row["id"],
            "local sandbox identity changed during key migration"
        );
        Ok(value)
    }
}

// OpenShell's workspace-column migration backfills legacy rows to `default`,
// while their retained protobuf payload can still report an empty workspace.
// Select that established scope for calls without rewriting the saved identity.
fn workspace(row: &Value) -> Result<&str> {
    let name = row["workspace"]
        .as_str()
        .context("sandbox workspace missing")?;
    Ok(if name.is_empty() { "default" } else { name })
}

fn reconnecting(row: &Value) -> bool {
    matches!(row["phase"].as_str(), Some("Provisioning" | "Starting"))
}

// Docker's workload labels are immutable. Resolve by the authenticated sandbox
// identity, check the local gateway namespace, and stop by full container ID.
// The normal gateway Stop operation still owns session and supervisor cleanup.
fn stop_retained_runtime(options: &Options, row: &Value) -> Result<()> {
    let config: toml::Value = toml::from_str(&fs::read_to_string(
        root(&options.state).join("gateway.toml"),
    )?)?;
    let driver = config
        .get("openshell")
        .and_then(|value| value.get("drivers"))
        .and_then(|value| value.get("docker"))
        .context("local Docker driver configuration missing")?;
    let socket = driver
        .get("socket_path")
        .and_then(toml::Value::as_str)
        .context("local Docker socket missing")?;
    ensure!(
        Path::new(socket).is_absolute(),
        "local Docker socket must be an absolute path"
    );
    let namespace = driver
        .get("sandbox_label")
        .and_then(toml::Value::as_str)
        .context("local Docker sandbox namespace missing")?;
    ensure!(
        namespace == format!("{GATEWAY_NAME}-{}", options.gateway_port),
        "local Docker sandbox namespace differs from this gateway"
    );
    stop_docker_workload(
        &docker_cli().context("Docker is required to stop the old sandbox runtime")?,
        socket,
        namespace,
        row,
    )
}

fn stop_docker_workload(cli: &Path, socket: &str, namespace: &str, row: &Value) -> Result<()> {
    let id = row["id"].as_str().context("sandbox ID missing")?;
    uuid::Uuid::parse_str(id).context("sandbox ID must be a UUID")?;
    let name = row["name"].as_str().context("sandbox name missing")?;
    let scope = row["workspace"]
        .as_str()
        .context("sandbox workspace missing")?;
    let endpoint = format!("unix://{socket}");
    let filter = format!("label=openshell.ai/sandbox-id={id}");
    let found = docker(
        cli,
        &[
            "--host",
            &endpoint,
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--filter",
            &filter,
            "--filter",
            "label=openshell.ai/isolation-role=sandbox",
            "--format",
            "{{.ID}}",
        ],
    )?;
    let ids: Vec<_> = found.lines().filter(|line| !line.is_empty()).collect();
    ensure!(
        ids.len() == 1,
        "cannot identify one retained sandbox workload; retry the update"
    );
    let container = ids[0];
    ensure!(
        container.len() == 64 && container.bytes().all(|b| b.is_ascii_hexdigit()),
        "Docker returned an unsupported container identity"
    );
    let inspected: Value = serde_json::from_str(&docker(
        cli,
        &["--host", &endpoint, "container", "inspect", container],
    )?)?;
    let values = inspected
        .as_array()
        .context("Docker workload inspection missing")?;
    ensure!(
        values.len() == 1 && values[0]["Id"] == container,
        "Docker workload identity changed"
    );
    let labels = &values[0]["Config"]["Labels"];
    for (key, expected) in [
        ("openshell.ai/managed-by", "openshell"),
        ("openshell.ai/sandbox-id", id),
        ("openshell.ai/sandbox-name", name),
        ("openshell.ai/sandbox-workspace", scope),
        ("openshell.ai/sandbox-namespace", namespace),
        ("openshell.ai/isolation-role", "sandbox"),
    ] {
        ensure!(
            labels[key].as_str() == Some(expected),
            "Docker workload does not match the retained sandbox"
        );
    }
    if values[0]["State"]["Running"] == true {
        docker(
            cli,
            &[
                "--host",
                &endpoint,
                "container",
                "stop",
                "--time",
                "10",
                container,
            ],
        )?;
    }
    Ok(())
}

/// This initializer runs before the stopped local owner starts again. It retains
/// IDs, specs and disks, and records each completed step before continuing.
pub(super) fn migrate(options: &Options) -> Result<Value> {
    let path = root(&options.state).join("p384-key-migration.json");
    let client = Client::new(options)?;
    let mut state: Value = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        let mut rows = Vec::new();
        let mut token = String::new();
        for page in 0..100 {
            let result: Value = serde_json::from_slice(&client.call(
                "system-local",
                &[
                    "list",
                    "--all-workspaces",
                    "--page-size",
                    "100",
                    "--page-token",
                    &token,
                    "--output",
                    "json",
                ],
            )?)?;
            rows.extend(
                result["sandboxes"]
                    .as_array()
                    .context("sandbox inventory missing")?
                    .iter()
                    .cloned(),
            );
            token = result["next_page_token"]
                .as_str()
                .context("sandbox continuation missing")?
                .to_owned();
            if token.is_empty() {
                break;
            }
            ensure!(page < 99, "local sandbox inventory exceeds migration bound");
        }
        let state = json!({"schemaVersion": 1, "complete": false, "sandboxes": rows});
        private_file(&path, &serde_json::to_vec_pretty(&state)?)?;
        state
    };
    ensure!(
        state["schemaVersion"] == 1,
        "unknown local key migration record"
    );
    if state["complete"] == true {
        private_file(
            &root(&options.state).join("p384-key-migration-complete"),
            b"1\n",
        )?;
        return Ok(state);
    }
    let count = state["sandboxes"]
        .as_array()
        .context("invalid migration inventory")?
        .len();
    for index in 0..count {
        let row = state["sandboxes"][index].clone();
        let workspace = workspace(&row)?;
        let name = row["name"].as_str().context("sandbox name missing")?;
        if row["rotated"] != true {
            client.stop_for_rotation(&row, || stop_retained_runtime(options, &row))?;
            client.call(workspace, &["rotate-ssh-host-key", name])?;
            state["sandboxes"][index]["rotated"] = json!(true);
            private_file(&path, &serde_json::to_vec_pretty(&state)?)?;
        }
        if matches!(
            row["phase"].as_str(),
            Some("Ready" | "Starting" | "Provisioning")
        ) && row["restarted"] != true
        {
            client.get(&row)?;
            client.call(workspace, &["start", name])?;
            ensure!(
                client.get(&row)?["phase"] == "Ready",
                "local sandbox did not recover after key migration"
            );
            state["sandboxes"][index]["restarted"] = json!(true);
            private_file(&path, &serde_json::to_vec_pretty(&state)?)?;
        }
    }
    state["complete"] = json!(true);
    private_file(&path, &serde_json::to_vec_pretty(&state)?)?;
    private_file(
        &root(&options.state).join("p384-key-migration-complete"),
        b"1\n",
    )?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn interrupted_restart_resumes_without_rotating_again_or_starting_stopped_work() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let payload = temp.path().join("openshell");
        fs::create_dir_all(&payload).unwrap();
        let tracker = temp.path().join("tracker.json");
        private_file(&tracker, &serde_json::to_vec(&json!({
            "fail_start_once": true,
            "rows": [
                {"id":"id-a", "name":"a", "workspace":"system-local", "phase":"Ready", "rotations":0},
                {"id":"id-b", "name":"b", "workspace":"other", "phase":"Stopped", "rotations":0},
                {"id":"id-c", "name":"c", "workspace":"", "stored_workspace":"default", "phase":"Stopped", "rotations":0}
            ]
        })).unwrap()).unwrap();
        let script = format!(
            r#"#!/usr/bin/env python3
import json,pathlib,sys
p=pathlib.Path({tracker})
d=json.loads(p.read_text());args=sys.argv[sys.argv.index('sandbox')+1:];op=args[0]
if op=='list':
 print(json.dumps({{'sandboxes':d['rows'],'next_page_token':''}}));sys.exit(0)
w=sys.argv[sys.argv.index('--workspace')+1]
r=next(r for r in d['rows'] if r['name']==args[1] and r.get('stored_workspace',r['workspace'])==w)
if op=='get':print(json.dumps(r));sys.exit(0)
if op=='stop':r['phase']='Stopped'
elif op=='rotate-ssh-host-key':
 assert r['phase']=='Stopped';r['rotations']+=1
elif op=='start':
 if d['fail_start_once']:
  d['fail_start_once']=False;p.write_text(json.dumps(d));print('interrupted start',file=sys.stderr);sys.exit(1)
 r['phase']='Ready'
else:raise RuntimeError('unexpected command')
p.write_text(json.dumps(d))
"#,
            tracker = serde_json::to_string(&tracker.to_string_lossy()).unwrap()
        );
        let cli = payload.join("openshell");
        private_file(&cli, script.as_bytes()).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        for file in ["ca.crt", "operator/tls.crt", "operator/tls.key"] {
            private_file(&root(&state).join("tls").join(file), b"test fixture").unwrap();
        }
        let options = Options {
            state,
            openshell: Some(payload),
            images: None,
            access: None,
            gateway_port: 17452,
            access_port: 17453,
            studio_port: 17410,
        };
        assert!(
            migrate(&options)
                .unwrap_err()
                .to_string()
                .contains("interrupted start")
        );
        let journal: Value = serde_json::from_slice(
            &fs::read(root(&options.state).join("p384-key-migration.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(journal["complete"], false);
        assert_eq!(journal["sandboxes"][0]["rotated"], true);
        assert_eq!(migrate(&options).unwrap()["complete"], true);
        let observed: Value = serde_json::from_slice(&fs::read(tracker).unwrap()).unwrap();
        assert_eq!(observed["rows"][0]["phase"], "Ready");
        assert_eq!(observed["rows"][1]["phase"], "Stopped");
        assert_eq!(observed["rows"][2]["phase"], "Stopped");
        assert_eq!(observed["rows"][2]["workspace"], "");
        for (index, id) in [(0, "id-a"), (1, "id-b"), (2, "id-c")] {
            assert_eq!(observed["rows"][index]["id"], id);
            assert_eq!(observed["rows"][index]["rotations"], 1);
        }
        assert!(
            root(&options.state)
                .join("p384-key-migration-complete")
                .is_file()
        );
    }
    #[test]
    fn provisioning_runtime_exit_allows_normal_stop_without_replacing_the_sandbox() {
        let temp = tempfile::tempdir().unwrap();
        let tracker = temp.path().join("runtime.json");
        let id = "3a9c10fe-bc3e-42db-b4ef-1313303bd0e0";
        let row = json!({"id": id, "name": "retained", "workspace": "", "phase": "Provisioning"});
        let labels = json!({
            "openshell.ai/managed-by": "openshell",
            "openshell.ai/sandbox-id": id,
            "openshell.ai/sandbox-name": "retained",
            "openshell.ai/sandbox-workspace": "",
            "openshell.ai/sandbox-namespace": "system-local-17452",
            "openshell.ai/isolation-role": "sandbox"
        });
        private_file(
            &tracker,
            &serde_json::to_vec(
                &json!({"row": row, "labels": labels, "calls": [], "disk": "retained bytes"}),
            )
            .unwrap(),
        )
        .unwrap();
        let cli = temp.path().join("openshell");
        let docker = temp.path().join("docker");
        for (path, body) in [
            (
                &cli,
                r#"
args=sys.argv[sys.argv.index('sandbox')+1:];op=args[0]
assert sys.argv[sys.argv.index('--workspace')+1]=='default'
if op=='get':
 print(json.dumps(d['row']));sys.exit(0)
assert op=='stop' and d['row']['phase']=='Error', 'stop must follow observed runtime exit'
d['row']['phase']='Stopped';d['calls'].append('gateway-stop')
"#,
            ),
            (
                &docker,
                r#"
assert sys.argv[1:3]==['--host','unix:///owned/docker.sock']
args=sys.argv[3:];assert args[0]=='container'
if args[1]=='ls':
 assert 'label=openshell.ai/sandbox-id=3a9c10fe-bc3e-42db-b4ef-1313303bd0e0' in args
 print('a'*64);sys.exit(0)
if args[1]=='inspect':
 print(json.dumps([{'Id':'a'*64,'Config':{'Labels':d['labels']},'State':{'Running':True}}]));sys.exit(0)
assert args==['container','stop','--time','10','a'*64], 'only the immutable workload ID may be stopped'
d['row']['phase']='Error';d['calls'].append('docker-stop')
"#,
            ),
        ] {
            let script = format!(
                "#!/usr/bin/env python3\nimport json,pathlib,sys\np=pathlib.Path({})\nd=json.loads(p.read_text())\n{}\np.write_text(json.dumps(d))\n",
                serde_json::to_string(&tracker.to_string_lossy()).unwrap(),
                body
            );
            private_file(path, script.as_bytes()).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let client = Client {
            binary: cli,
            endpoint: "https://127.0.0.1:17452".into(),
            config: tempfile::tempdir().unwrap(),
        };
        client
            .stop_for_rotation(&row, || {
                stop_docker_workload(&docker, "/owned/docker.sock", "system-local-17452", &row)
            })
            .unwrap();
        let after: Value = serde_json::from_slice(&fs::read(&tracker).unwrap()).unwrap();
        assert_eq!(after["calls"], json!(["docker-stop", "gateway-stop"]));
        assert_eq!(after["row"]["id"], id);
        assert_eq!(after["row"]["workspace"], "");
        assert_eq!(after["row"]["phase"], "Stopped");
        assert_eq!(after["disk"], "retained bytes");
        for (label, wrong) in [
            ("openshell.ai/sandbox-id", "another-sandbox"),
            ("openshell.ai/sandbox-name", "another-name"),
            ("openshell.ai/sandbox-namespace", "another-installation"),
            ("openshell.ai/sandbox-workspace", "another-workspace"),
            ("openshell.ai/isolation-role", "supervisor"),
            ("openshell.ai/managed-by", "another-manager"),
        ] {
            let mut changed = after.clone();
            changed["labels"][label] = json!(wrong);
            changed["calls"] = json!([]);
            private_file(&tracker, &serde_json::to_vec(&changed).unwrap()).unwrap();
            assert!(
                stop_docker_workload(&docker, "/owned/docker.sock", "system-local-17452", &row)
                    .is_err(),
                "must reject wrong {label}"
            );
            let observed: Value = serde_json::from_slice(&fs::read(&tracker).unwrap()).unwrap();
            assert_eq!(observed["calls"], json!([]));
        }
    }
}
