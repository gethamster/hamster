use crate::{cluster, install::tracks::Selection};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

pub(super) fn configure(config: &mut Value, selection: &Selection) -> Result<()> {
    ensure!(
        selection.manifest["schema_version"] == 1
            && selection.manifest["platform"] == "linux-x86_64",
        "invalid Kubernetes image lock"
    );
    let pins = selection.manifest["components"]
        .as_object()
        .context("Kubernetes target components missing")?;
    let required = &selection.release.targets[&selection.target].components;
    ensure!(
        pins.keys().collect::<BTreeSet<_>>() == required.iter().collect(),
        "Kubernetes image lock component set differs from track"
    );
    for (id, pin) in pins {
        if id == "agent" {
            for (field, prefix, length) in [
                ("application_revision", "source:", 64),
                ("native_deployment_id", "build:", 32),
            ] {
                let identity = pin[field]
                    .as_str()
                    .and_then(|value| value.strip_prefix(prefix))
                    .with_context(|| format!("Kubernetes Agent {field} missing"))?;
                ensure!(
                    identity.len() == length
                        && identity
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
                    "invalid Kubernetes Agent {field}"
                );
            }
        } else {
            ensure!(
                pin.get("application_revision").is_none()
                    && pin.get("native_deployment_id").is_none(),
                "package identities are only supported for the Kubernetes Agent"
            );
        }
    }
    let mut configured = BTreeSet::new();
    for group in ["components", "dependencies", "applications"] {
        if let Some(values) = config["images"][group].as_object() {
            configured.extend(
                values
                    .iter()
                    .filter(|(_, value)| value["image"].is_string())
                    .map(|(id, _)| id.clone()),
            );
        }
    }
    if config["images"]["bridge"]["image"].is_string() {
        configured.insert("bridge".into());
    }
    for role in ["runner", "controller", "server", "worker"] {
        if config["images"]["ax"][format!("{role}_image")].is_string() {
            configured.insert(format!("ax-{role}"));
        }
    }
    ensure!(
        configured == selection.deployed().cloned().collect(),
        "track must select every configured Kubernetes image; partial component overrides are unsupported"
    );
    for id in selection.deployed() {
        let component = &selection.release.components[id];
        let artifact = &component.artifacts[&selection.target];
        let (version, source_commit) = component.revision_for(&selection.target);
        let pin = pins
            .get(id)
            .context("Kubernetes target omits a required component")?;
        ensure!(
            pin["version"] == version
                && pin["source_commit"] == source_commit
                && artifact.uri.strip_prefix("oci://") == pin["image"].as_str(),
            "Kubernetes component {id} differs from track"
        );
        if let Some(role) = id.strip_prefix("ax-") {
            ensure!(
                ["runner", "controller", "server", "worker"].contains(&role),
                "unknown AX artifact role"
            );
            config["images"]["ax"][format!("{role}_image")] = pin["image"].clone();
            continue;
        }
        let slot = match id.as_str() {
            "studio" | "agent" => &mut config["images"]["applications"][id],
            "bridge" => &mut config["images"]["bridge"],
            "walgit" | "clickhouse" => &mut config["images"]["dependencies"][id],
            _ => &mut config["images"]["components"][id],
        };
        ensure!(
            slot.is_object(),
            "Kubernetes component {id} has no configured placement"
        );
        slot["image"] = pin["image"].clone();
        slot["source_revision"] = json!(source_commit);
        if id == "agent" {
            slot["application_revision"] = pin["application_revision"].clone();
            slot["native_deployment_id"] = pin["native_deployment_id"].clone();
        }
    }
    config["stack"]["applications"]["studio"]["release_snapshot"] = json!(true);
    Ok(())
}

pub(super) fn verify_images(stack: &Value, selection: &Selection) -> Result<()> {
    let output = cluster::kube(
        stack,
        &[
            "get",
            "pods",
            "-l",
            "app.kubernetes.io/part-of=hamster-system",
            "-o",
            "json",
        ],
        None,
    )?;
    let workloads: Value = serde_json::from_str(&output)?;
    let observed: BTreeSet<_> = workloads["items"]
        .as_array()
        .context("workload readback missing")?
        .iter()
        .filter(|pod| pod["status"]["phase"] == "Running")
        .flat_map(|workload| {
            workload["status"]["containerStatuses"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .filter(|container| container["ready"] == true && container["state"]["running"].is_object())
        .filter_map(|container| container["imageID"].as_str())
        .collect();
    for id in selection.deployed() {
        let image = selection.manifest["components"][id]["image"]
            .as_str()
            .context("component image missing")?;
        let digest = image
            .rsplit_once("@sha256:")
            .context("selected image is not immutable")?
            .1;
        ensure!(
            observed
                .iter()
                .any(|observed| observed.ends_with(&format!("@sha256:{digest}"))
                    || **observed == format!("sha256:{digest}")),
            "ready Kubernetes workload does not run selected image for {id}"
        );
    }
    Ok(())
}

pub(super) fn apply_snapshot(stack: &Value, snapshot: &Value) -> Result<()> {
    apply_snapshot_with_timeout(stack, snapshot, Duration::from_secs(150))
}

fn apply_snapshot_with_timeout(stack: &Value, snapshot: &Value, timeout: Duration) -> Result<()> {
    let (_, namespace) = cluster::target(stack)?;
    let serialized = serde_json::to_string(snapshot)?;
    let configmap = json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{
        "name":"system-release-track","namespace":namespace,
        "labels":{"app.kubernetes.io/part-of":"hamster-system"}},"data":{"snapshot.json":serialized}});
    cluster::kube(
        stack,
        &["apply", "-f", "-"],
        Some(&serde_json::to_string(&configmap)?),
    )?;
    let deadline = Instant::now() + timeout;
    loop {
        if projection_matches(stack, snapshot)? {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Studio has not observed the selected release configuration"
        );
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn projection_matches(stack: &Value, snapshot: &Value) -> Result<bool> {
    let deployment: Value = serde_json::from_str(&cluster::kube(
        stack,
        &["get", "deployment", "studio", "-o", "json"],
        None,
    )?)?;
    let owner = deployment["metadata"]["uid"]
        .as_str()
        .context("Studio deployment identity is unavailable")?;
    let selector = "app.kubernetes.io/part-of=hamster-system,app.kubernetes.io/name=studio";
    let replicas: Value = serde_json::from_str(&cluster::kube(
        stack,
        &["get", "replicasets", "-l", selector, "-o", "json"],
        None,
    )?)?;
    let owned: BTreeSet<_> = replicas["items"]
        .as_array()
        .context("Studio ReplicaSet readback missing")?
        .iter()
        .filter(|replica| {
            replica["metadata"]["ownerReferences"]
                .as_array()
                .is_some_and(|owners| {
                    owners.iter().any(|reference| {
                        reference["kind"] == "Deployment"
                            && reference["uid"] == owner
                            && reference["controller"] == true
                    })
                })
        })
        .filter_map(|replica| replica["metadata"]["uid"].as_str())
        .collect();
    let pods: Value = serde_json::from_str(&cluster::kube(
        stack,
        &["get", "pods", "-l", selector, "-o", "json"],
        None,
    )?)?;
    let mut found = false;
    for pod in pods["items"]
        .as_array()
        .context("Studio pod readback missing")?
    {
        let owned = pod["metadata"]["ownerReferences"]
            .as_array()
            .is_some_and(|owners| {
                owners.iter().any(|reference| {
                    reference["kind"] == "ReplicaSet"
                        && reference["controller"] == true
                        && reference["uid"]
                            .as_str()
                            .is_some_and(|uid| owned.contains(uid))
                })
            });
        let ready = pod["status"]["phase"] == "Running"
            && pod["metadata"]["deletionTimestamp"].is_null()
            && pod["status"]["conditions"]
                .as_array()
                .is_some_and(|conditions| {
                    conditions.iter().any(|condition| {
                        condition["type"] == "Ready" && condition["status"] == "True"
                    })
                });
        if !owned || !ready {
            continue;
        }
        let name = pod["metadata"]["name"]
            .as_str()
            .context("Studio pod name missing")?;
        ensure!(cluster::name(name), "invalid Studio pod name");
        let expected = snapshot["manifest_digest"]
            .as_str()
            .context("release snapshot digest missing")?;
        let observed = cluster::with_pod_forward(stack, name, 8080, |origin| {
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(2))
                .build()?;
            let response = client
                .get(format!("{origin}/health"))
                .send()?
                .error_for_status()?;
            Ok(response
                .headers()
                .get("x-system-release-digest")
                .and_then(|header| header.to_str().ok())
                .is_some_and(|digest| digest == expected))
        })?;
        if !observed {
            return Ok(false);
        }
        found = true;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        install::tracks::TENANT_PREVIEW,
        release_tracks::{Track, TrackRelease},
    };

    fn selection() -> Selection {
        let image = format!("ghcr.io/gethamster/studio@sha256:{}", "a".repeat(64));
        let source = "b".repeat(40);
        let entry: TrackRelease = serde_json::from_value(json!({"generation":1,"release_id":"r1",
            "components":{"studio":{"version":"1.2.0","source_commit":source,"artifacts":{"kubernetes-linux-x86_64":{
                "uri":format!("oci://{image}"),"sha256":"a".repeat(64),"bytes":10}}}},
            "targets":{"kubernetes-linux-x86_64":{"manifest":{"uri":"https://github.com/gethamster/oss-system/releases/download/r1/images.json",
                "sha256":"c".repeat(64),"bytes":10},"components":["studio"]}},"feature_flags":{}})).unwrap();
        Selection {
            track: Track::GeneralRelease,
            release: entry,
            target: "kubernetes-linux-x86_64".into(),
            manifest: json!({"schema_version":1,"platform":"linux-x86_64",
                "components":{"studio":{"version":"1.2.0","source_commit":source,"image":image}}}),
        }
    }

    #[test]
    fn cloud_projection_changes_only_verified_image_pins() {
        let selected = selection();
        let original = json!({"images":{"applications":{"studio":{"image":"old","source_revision":"old"}}},
            "stack":{"applications":{"studio":{"existing_secret":"private-existing"}}}});
        let mut projected = original.clone();
        configure(&mut projected, &selected).unwrap();
        assert_eq!(
            projected["images"]["applications"]["studio"]["image"],
            selected.manifest["components"]["studio"]["image"]
        );
        assert_eq!(
            projected["stack"]["applications"]["studio"]["existing_secret"],
            "private-existing"
        );
        let mut invalid = selection();
        invalid.manifest["components"]["studio"]["source_commit"] = json!("d".repeat(40));
        assert!(configure(&mut original.clone(), &invalid).is_err());
    }

    #[test]
    fn cloud_projection_requires_and_applies_verified_agent_revision() {
        let mut selected = selection();
        let component = selected.release.components["studio"].clone();
        selected
            .release
            .components
            .insert("agent".into(), component);
        selected
            .release
            .targets
            .get_mut(&selected.target)
            .unwrap()
            .components
            .push("agent".into());
        selected.manifest["components"]["agent"] =
            selected.manifest["components"]["studio"].clone();
        let revision = format!("source:{}", "e".repeat(64));
        let deployment = format!("build:{}", "f".repeat(32));
        selected.manifest["components"]["agent"]["application_revision"] = json!(revision);
        selected.manifest["components"]["agent"]["native_deployment_id"] = json!(deployment);
        let original = json!({"images":{"applications":{
            "studio":{"image":"old"},
            "agent":{"image":"old","application_revision":"stale","native_deployment_id":"retained"}}}});
        let mut config = original.clone();
        configure(&mut config, &selected).unwrap();
        assert_eq!(
            config["images"]["applications"]["agent"]["application_revision"],
            revision
        );
        assert_eq!(
            config["images"]["applications"]["agent"]["native_deployment_id"],
            deployment
        );
        let verified_manifest = selected.manifest.clone();
        for field in ["application_revision", "native_deployment_id"] {
            for invalid in [Value::Null, json!("short"), json!("source:ABCDEF")] {
                selected.manifest = verified_manifest.clone();
                selected.manifest["components"]["agent"][field] = invalid;
                let mut config = original.clone();
                assert!(configure(&mut config, &selected).is_err());
                assert_eq!(config, original);
            }
            selected.manifest = verified_manifest.clone();
            selected.manifest["components"]["agent"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(configure(&mut original.clone(), &selected).is_err());
        }
    }

    #[test]
    fn cloud_projection_rejects_application_revision_on_other_components() {
        for field in ["application_revision", "native_deployment_id"] {
            let mut selected = selection();
            selected.manifest["components"]["studio"][field] = json!("unexpected");
            let mut config = json!({"images":{"applications":{"studio":{"image":"old"}}}});
            assert!(configure(&mut config, &selected).is_err());
        }
    }

    #[test]
    fn image_readback_requires_running_container_digest() {
        let selected = selection();
        let stack = json!({"cluster":{"gcp_project":"example","zone":"us-central1-a",
            "name":"cluster","namespace":"system","kube_context":"gke_example_us-central1-a_cluster"}});
        for (digest, accepted) in [("a".repeat(64), true), ("d".repeat(64), false)] {
            crate::cluster::COMMAND_HOOK.with(|hook| *hook.borrow_mut()=Some(Box::new(move |program,args,_| {
                assert_eq!(program,"kubectl");
                assert!(args.contains(&"pods"));
                Ok(json!({"items":[{"status":{"phase":"Running","containerStatuses":[{
                    "ready":true,"state":{"running":{}},"imageID":format!("docker-pullable://ghcr.io/gethamster/studio@sha256:{digest}")
                }]}}]}).to_string())
            })));
            let result = verify_images(&stack, &selected);
            crate::cluster::COMMAND_HOOK.with(|hook| *hook.borrow_mut() = None);
            assert_eq!(result.is_ok(), accepted);
        }
    }

    #[test]
    fn cloud_install_leaves_the_hosted_tenant_preview_out() {
        let mut selected = selection();
        let preview = format!(
            "ghcr.io/gethamster/sandbox-preview@sha256:{}",
            "e".repeat(64)
        );
        let mut component = selected.release.components["studio"].clone();
        component
            .artifacts
            .get_mut("kubernetes-linux-x86_64")
            .unwrap()
            .uri = format!("oci://{preview}");
        selected
            .release
            .components
            .insert(TENANT_PREVIEW.into(), component);
        selected
            .release
            .targets
            .get_mut("kubernetes-linux-x86_64")
            .unwrap()
            .components
            .push(TENANT_PREVIEW.into());
        selected.manifest["components"][TENANT_PREVIEW] = json!({"version":"1.2.0",
            "source_commit":"b".repeat(40),"image":preview});
        let mut projected = json!({"images":{"applications":{"studio":{"image":"old"}}}});
        configure(&mut projected, &selected).unwrap();
        assert_eq!(
            projected["images"]["applications"]["studio"]["image"],
            selected.manifest["components"]["studio"]["image"]
        );
        assert!(projected["images"].get("components").is_none());
        // A configured slot for the preview is still a partial override.
        let mut configured = json!({"images":{"applications":{"studio":{"image":"old"}},
            "components":{TENANT_PREVIEW:{"image":"old"}}}});
        assert!(configure(&mut configured, &selected).is_err());
        // The image lock still pins exactly the track's components, preview included.
        let pins = selected.manifest["components"].as_object_mut().unwrap();
        let pin = pins.remove(TENANT_PREVIEW).unwrap();
        let mut projected = json!({"images":{"applications":{"studio":{"image":"old"}}}});
        assert!(configure(&mut projected, &selected).is_err());
        selected.manifest["components"]["other"] = pin.clone();
        assert!(configure(&mut projected, &selected).is_err());
        let pins = selected.manifest["components"].as_object_mut().unwrap();
        pins.remove("other");
        pins.insert(TENANT_PREVIEW.into(), pin);
        // The installed snapshot records only what the cloud install runs, so a
        // track may later drop the preview without refusing the cloud update.
        let snapshot = selected.snapshot().unwrap();
        assert!(snapshot["component_versions"].get(TENANT_PREVIEW).is_none());
        assert!(snapshot["artifact_digests"].get(TENANT_PREVIEW).is_none());
        assert!(snapshot["component_versions"].get("studio").is_some());
        let stack = json!({"cluster":{"gcp_project":"example","zone":"us-central1-a",
            "name":"cluster","namespace":"system","kube_context":"gke_example_us-central1-a_cluster"}});
        crate::cluster::COMMAND_HOOK.with(|hook| *hook.borrow_mut()=Some(Box::new(|_,_,_| {
            Ok(json!({"items":[{"status":{"phase":"Running","containerStatuses":[{
                "ready":true,"state":{"running":{}},"imageID":format!("ghcr.io/gethamster/studio@sha256:{}","a".repeat(64))
            }]}}]}).to_string())
        })));
        let result = verify_images(&stack, &selected);
        crate::cluster::COMMAND_HOOK.with(|hook| *hook.borrow_mut() = None);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn snapshot_commit_waits_for_owned_ready_pod_projection() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let stack = json!({"cluster":{"gcp_project":"example","zone":"us-central1-a",
            "name":"cluster","namespace":"system","kube_context":"gke_example_us-central1-a_cluster"}});
        let selected = json!({"manifest_digest":"a".repeat(64),"feature_flags":{"studio.release-details":true}});
        for (case, accepted) in [("current", true), ("stale", false), ("denied", false)] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                let length = socket.read(&mut request).unwrap();
                assert!(String::from_utf8_lossy(&request[..length]).starts_with("GET /health "));
                let digest = if case == "stale" {
                    "b".repeat(64)
                } else {
                    "a".repeat(64)
                };
                let status = if case == "denied" { 403 } else { 200 };
                write!(socket,"HTTP/1.1 {status} Test\r\nX-System-Release-Digest: {digest}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            });
            crate::cluster::FORWARD_ORIGIN.with(|value| *value.borrow_mut() = Some(origin));
            crate::cluster::COMMAND_HOOK.with(|hook|*hook.borrow_mut()=Some(Box::new(move |program,args,_| {
                assert_eq!(program,"kubectl");
                assert!(!args.contains(&"exec"));
                if args.contains(&"apply") {return Ok("applied".into());}
                if args.contains(&"deployment") {return Ok(json!({"metadata":{"uid":"deployment-1"}}).to_string());}
                if args.contains(&"replicasets") {return Ok(json!({"items":[{"metadata":{"uid":"replicaset-1","ownerReferences":[{"kind":"Deployment","uid":"deployment-1","controller":true}]}}]}).to_string());}
                assert!(args.contains(&"pods"));
                Ok(json!({"items":[{"metadata":{"name":"studio-ready","ownerReferences":[{"kind":"ReplicaSet","uid":"replicaset-1","controller":true}]},"status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}]}}]}).to_string())
            })));
            let result = apply_snapshot_with_timeout(&stack, &selected, Duration::ZERO);
            crate::cluster::COMMAND_HOOK.with(|hook| *hook.borrow_mut() = None);
            crate::cluster::FORWARD_ORIGIN.with(|value| *value.borrow_mut() = None);
            server.join().unwrap();
            assert_eq!(result.is_ok(), accepted, "{case}: {result:?}");
        }
    }
}
