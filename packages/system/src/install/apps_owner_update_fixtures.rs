//! Complete installed provenance for owner-routing configuration tests.
use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::net::UnixListener;

pub(super) fn candidate(root: &Path) -> (PreparedInstall, UnixListener) {
    let canonical = root.canonicalize().unwrap();
    let root = canonical.as_path();
    let mut p = super::candidate(root);
    let release = root.join("releases/old");
    p.agent_root = release.join("native/agent");
    fs::create_dir_all(p.agent_root.join("bin")).unwrap();
    let deployment = format!("build:{}", "a".repeat(32));
    let native = json!({
        "platform":{"os":"Linux","architecture":"aarch64"},
        "application":{"revision":"source:fixture"},
        "source":{"gitCommit":"e".repeat(40)},
        "adamSdk":{"version":"fixture"},
        "artifacts":{"nativeDeploymentId":deployment,"binarySha256":"b".repeat(64),
            "compiledManifestSha256":"c".repeat(64),"sourceGraphSha256":"d".repeat(64)}
    });
    private_json(&p.agent_root.join("manifest.json"), &native).unwrap();
    fs::write(
        p.agent_root.join("bin/native_package.py"),
        "import sys\nassert sys.argv[1] == 'verify'\n",
    )
    .unwrap();
    let tar_path = release.join("package.tar");
    let mut tar = tar::Builder::new(fs::File::create(&tar_path).unwrap());
    tar.append_dir_all("agent", &p.agent_root).unwrap();
    tar.finish().unwrap();
    drop(tar);
    let compressed = std::process::Command::new("gzip")
        .arg("-c")
        .arg(&tar_path)
        .output()
        .unwrap();
    assert!(compressed.status.success());
    fs::write(release.join("package.tar.gz"), compressed.stdout).unwrap();
    fs::remove_file(tar_path).unwrap();
    fs::write(
        release.join("image.tar.gz"),
        b"synthetic image; never loaded",
    )
    .unwrap();
    let asset = |name: &str| {
        let bytes = fs::read(release.join(name)).unwrap();
        json!({"bytes":bytes.len(),"sha256":format!("{:x}", Sha256::digest(bytes))})
    };
    let manifest_hash = format!(
        "{:x}",
        Sha256::digest(fs::read(p.agent_root.join("manifest.json")).unwrap())
    );
    let app = json!({"asset":"package.tar.gz","sourceRevision":"source:fixture",
        "execution":{"modelProvider":"openai"},
        "sourceCommit":native["source"]["gitCommit"],"adamSdk":native["adamSdk"],
        "nativeDeploymentId":deployment,"binarySha256":native["artifacts"]["binarySha256"],
        "compiledManifestSha256":native["artifacts"]["compiledManifestSha256"],
        "sourceGraphSha256":native["artifacts"]["sourceGraphSha256"]});
    p.manifest["applications"]["agent"]["local"] = app.clone();
    private_json(&release.join("distribution-manifest.json"), &json!({
        "schemaVersion":1,"repository":"gethamster/system","compositionProfile":"host-docker",
        "applications":{"agent":{"local":app}},
        "images":{"local/core/discover":{"imageId":format!("sha256:{}", "f".repeat(64)),
            "nativePackageManifestSha256":manifest_hash,"nativeDeploymentId":deployment}},
        "imageArchives":[{"asset":"image.tar.gz","imageIds":[format!("sha256:{}", "f".repeat(64))]}],
        "assets":{"package.tar.gz":asset("package.tar.gz"),"image.tar.gz":asset("image.tar.gz")}
    })).unwrap();
    private_directory(&root.join("apps")).unwrap();
    private_directory(&root.join("apps/native")).unwrap();
    private_directory(&root.join("apps/observations")).unwrap();
    private_directory(&root.join("workspaces")).unwrap();
    let socket_path = root.join("docker.sock");
    let socket = UnixListener::bind(&socket_path).unwrap();
    private_json(
        &root.join("images.json"),
        &json!({"docker":{
            "socket":socket_path,"workspace_root":root.join("workspaces")
        }}),
    )
    .unwrap();
    (p, socket)
}
