use super::*;

/// A blob: its `sha256:` digest and bytes.
fn blob(bytes: &[u8]) -> (String, Vec<u8>) {
    (format!("sha256:{}", sha256_hex(bytes)), bytes.to_vec())
}

struct Built {
    blobs: Vec<(String, Vec<u8>)>,
    manifest: String,
    config: String,
}

fn image(layers: &[&[u8]], entrypoint: &str) -> Built {
    let layers: Vec<_> = layers.iter().map(|layer| blob(layer)).collect();
    let config = blob(
        &serde_json::to_vec(&json!({
            "os": "linux", "architecture": "arm64",
            "config": {"WorkingDir": "/sandbox", "Entrypoint": [entrypoint]},
            "rootfs": {"type": "layers", "diff_ids": layers.iter().map(|(d, _)| d).collect::<Vec<_>>()},
        }))
        .expect("test fixture"),
    );
    let manifest = blob(
        &serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "config": {"digest": config.0},
            "layers": layers.iter().map(|(d, b)| json!({"digest": d, "size": b.len()})).collect::<Vec<_>>(),
        }))
        .expect("test fixture"),
    );
    let (manifest_digest, config_digest) = (manifest.0.clone(), config.0.clone());
    let mut blobs = layers;
    blobs.push(config);
    blobs.push(manifest);
    Built {
        blobs,
        manifest: manifest_digest,
        config: config_digest,
    }
}

fn archive(images: &[&Built], tamper: bool) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut add = |path: &str, bytes: &[u8]| {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, path, bytes)
            .expect("test fixture");
    };
    let index = json!({"manifests": images.iter().map(|i| json!({"digest": i.manifest})).collect::<Vec<_>>()});
    add(
        "index.json",
        &serde_json::to_vec(&index).expect("test fixture"),
    );
    add("oci-layout", b"{}");
    for image in images {
        for (digest, bytes) in &image.blobs {
            let mut bytes = bytes.clone();
            if tamper && digest == &image.blobs[0].0 {
                bytes.push(b'!');
            }
            add(&format!("blobs/sha256/{}", &digest[7..]), &bytes);
        }
    }
    builder.into_inner().expect("test fixture")
}

fn check(bytes: Vec<u8>, thread: &str) -> Result<Image> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("a.tar");
    std::fs::write(&path, bytes)?;
    let layout = directory.path().join("layout");
    unpack(&path, &layout)?;
    select(&layout, thread)
}

#[test]
fn accepts_a_snapshot_that_extends_the_current_thread_image() {
    let base = image(&[b"base"], "/entry");
    let snapshot = image(&[b"base", b"tools"], "/entry");
    // The pinned registry reference (manifest digest) and a local image ID (config digest).
    for thread in [
        format!("registry.example/thread-minion@{}", base.manifest),
        base.config.clone(),
    ] {
        let found = check(archive(&[&base, &snapshot], false), &thread).expect("test fixture");
        assert_eq!(found.config_digest, snapshot.config);
    }
    // Chained repository stages add many layers; still one image over the base.
    let chained = image(
        &[b"base", b"rust", b"verify-a", b"node", b"verify-b", b"env"],
        "/entry",
    );
    let thread = format!("registry.example/thread-minion@{}", base.manifest);
    let found = check(archive(&[&base, &chained], false), &thread).expect("test fixture");
    assert_eq!(found.config_digest, chained.config);
    // A daemon that loaded the thread image saves it under another manifest:
    // the registry's config digest still names it, and nothing else does.
    let directory = tempfile::tempdir().expect("test fixture");
    let path = directory.path().join("a.tar");
    std::fs::write(&path, archive(&[&base, &snapshot], false)).expect("test fixture");
    let layout = directory.path().join("layout");
    unpack(&path, &layout).expect("test fixture");
    let resaved = format!("registry.example/thread-minion@sha256:{}", "e".repeat(64));
    assert!(select(&layout, &resaved).is_err());
    let found = select_with(&layout, &resaved, Some(&base.config[7..])).expect("test fixture");
    assert_eq!(found.config_digest, snapshot.config);
    assert!(select_with(&layout, &resaved, Some(&"f".repeat(64))).is_err());
}

#[test]
fn refuses_archives_that_do_not_prove_their_base() {
    let base = image(&[b"base"], "/entry");
    let other = image(&[b"other"], "/entry");
    let thread = format!("registry.example/thread-minion@{}", base.manifest);
    let cases: [(&str, Vec<u8>); 6] = [
        (
            "an older thread image",
            archive(&[&other, &image(&[b"other", b"x"], "/entry")], false),
        ),
        (
            "layers that replace the base",
            archive(&[&base, &image(&[b"evil", b"x"], "/entry")], false),
        ),
        (
            "a changed entrypoint",
            archive(&[&base, &image(&[b"base", b"x"], "/evil")], false),
        ),
        ("no snapshot", archive(&[&base], false)),
        (
            "two snapshots",
            archive(
                &[
                    &base,
                    &image(&[b"base", b"x"], "/entry"),
                    &image(&[b"base", b"y"], "/entry"),
                ],
                false,
            ),
        ),
        (
            "a blob whose content does not match its digest",
            archive(&[&base, &image(&[b"base", b"x"], "/entry")], true),
        ),
    ];
    for (what, bytes) in cases {
        assert!(check(bytes, &thread).is_err(), "{what} was accepted");
    }
    assert!(check(b"not a tar archive".to_vec(), &thread).is_err());
}

/// A registry that keeps what is pushed, for the push protocol.
async fn registry() -> (
    String,
    std::sync::Arc<std::sync::Mutex<BTreeMap<String, Vec<u8>>>>,
) {
    use axum::{
        body::Bytes,
        extract::{Path as UrlPath, Query as UrlQuery},
        routing::{any, post},
    };
    let store = std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::<String, Vec<u8>>::new()));
    let blobs = store.clone();
    let manifests = store.clone();
    let app = axum::Router::new()
        .route(
            "/v2/{a}/{b}/{c}/blobs/uploads/",
            post(|| async {
                (
                    StatusCode::ACCEPTED,
                    [(axum::http::header::LOCATION, "/upload/1")],
                )
            }),
        )
        .route(
            "/upload/1",
            any(
                move |UrlQuery(query): UrlQuery<BTreeMap<String, String>>, body: Bytes| async move {
                    let digest = query["digest"].clone();
                    assert_eq!(digest[7..], sha256_hex(&body));
                    blobs
                        .lock()
                        .expect("test fixture")
                        .insert(digest, body.to_vec());
                    StatusCode::CREATED
                },
            ),
        )
        .route(
            "/v2/{a}/{b}/{c}/blobs/{digest}",
            any(|| async { StatusCode::NOT_FOUND }),
        )
        .route(
            "/v2/{a}/{b}/{c}/manifests/{digest}",
            any(
                move |UrlPath((a, b, c, digest)): UrlPath<(String, String, String, String)>,
                      body: Bytes| async move {
                    assert_eq!(digest[7..], sha256_hex(&body));
                    manifests
                        .lock()
                        .expect("test fixture")
                        .insert(format!("{a}/{b}/{c}@{digest}"), body.to_vec());
                    StatusCode::CREATED
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test fixture");
    let host = format!(
        "127.0.0.1:{}",
        listener.local_addr().expect("test fixture").port()
    );
    tokio::spawn(async move { axum::serve(listener, app).await.expect("test fixture") });
    (host, store)
}

#[tokio::test]
async fn pushes_only_the_snapshot_by_digest() {
    let base = image(&[b"base"], "/entry");
    let snapshot = image(&[b"base", b"tools"], "/entry");
    let directory = tempfile::tempdir().expect("test fixture");
    let path = directory.path().join("a.tar");
    std::fs::write(&path, archive(&[&base, &snapshot], false)).expect("test fixture");
    let layout = directory.path().join("layout");
    unpack(&path, &layout).expect("test fixture");
    let image = select(&layout, &base.config).expect("test fixture");
    let (host, store) = registry().await;
    let project = Uuid::new_v4();
    let repository = snapshot_repository(&format!("{host}/snapshots"), "tenant-a", project);
    let pushed = push(PushAuth::None, &repository, &layout, &image)
        .await
        .expect("test fixture");
    let (pushed_repository, digest) = pushed.split_once('@').expect("test fixture");
    assert_eq!(pushed_repository, repository);
    let store = store.lock().expect("test fixture");
    let manifest: Value = serde_json::from_slice(
        &store[&format!("snapshots/tenant-a/{}@{digest}", project.hyphenated())],
    )
    .expect("test fixture");
    assert_eq!(manifest["config"]["digest"], snapshot.config);
    assert_eq!(
        manifest["layers"].as_array().expect("test fixture").len(),
        2
    );
    // The snapshot's config and new layer were pushed; nothing of another image.
    assert!(store.contains_key(&snapshot.config));
    assert!(!store.contains_key(&base.manifest));
}
