use super::*;
use std::{io::Read, path::PathBuf};

fn kit_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../agent-kit")
}

fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("kit folder") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "__pycache__") {
                walk(&path, out);
            }
        } else {
            out.push(path);
        }
    }
}

/// The embedded list is `build_kit.py`'s `source_files`: a file added to the kit folder and
/// not to `SOURCE` would ship from `build_kit.py` but not from Studio.
#[test]
fn embedded_files_are_the_kit_folder() {
    let root = kit_dir();
    let mut found = Vec::new();
    for part in ["skills", "claude", "codex"] {
        walk(&root.join(part), &mut found);
    }
    let mut names: Vec<String> = found
        .iter()
        .map(|path| {
            path.strip_prefix(&root)
                .expect("inside")
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    names.extend(
        [
            "scripts/design.py",
            "scripts/git_credential.py",
            "scripts/hooks.py",
            "scripts/kit.py",
        ]
        .map(str::to_owned),
    );
    names.sort();
    let embedded: Vec<String> = SOURCE.iter().map(|(name, _)| (*name).to_owned()).collect();
    assert_eq!(embedded, names, "update SOURCE in agent_kit.rs");
    for (name, data) in SOURCE {
        assert_eq!(
            std::fs::read(root.join(name)).expect("file"),
            *data,
            "{name}"
        );
    }
}

fn unpack(bundle: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bundle));
    let mut out = BTreeMap::new();
    for entry in archive.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let name = entry.path().expect("path").to_string_lossy().into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).expect("read");
        out.insert(name, data);
    }
    out
}

#[test]
fn the_bundle_is_the_built_kit_for_this_instance() {
    let acme = Instance::from_mcp_url("https://acme.tryhamster.dev/mcp");
    assert_eq!(acme.name, "acme");
    assert_eq!(acme.origin, "https://acme.tryhamster.dev");
    let kit = Kit::build("abc123", acme.clone());
    let other = Kit::build(
        "abc123",
        Instance::from_mcp_url("http://127.0.0.1:17310/mcp"),
    );
    // The address never changes the version; the same input builds the same bytes.
    assert_eq!(kit.version, other.version);
    assert!(kit.version.starts_with("abc123+"), "{}", kit.version);
    assert_eq!(kit.version.len(), "abc123+".len() + 8);
    assert_eq!(Kit::build("abc123", acme).sha256, kit.sha256);
    assert_eq!(other.instance.name, "127");

    let files = unpack(&kit.bundle);
    assert_eq!(files, kit.files);
    let instance: Value = serde_json::from_slice(&files["instance.json"]).expect("instance");
    assert_eq!(
        instance,
        json!({"name": "acme", "mcpUrl": "https://acme.tryhamster.dev/mcp", "origin": "https://acme.tryhamster.dev"})
    );
    let manifest: Value = serde_json::from_slice(&files["manifest.json"]).expect("manifest");
    assert_eq!(manifest["version"], kit.version.as_str());
    for (name, data) in &files {
        if name != "manifest.json" {
            assert_eq!(
                manifest["files"][name],
                hex::encode(Sha256::digest(data)),
                "{name}"
            );
        }
    }
    let plugin: Value =
        serde_json::from_slice(&files["claude/plugin/.claude-plugin/plugin.json"]).expect("plugin");
    assert_eq!(plugin["version"], kit.version.as_str());
    assert_eq!(
        files["claude/plugin/scripts/hooks.py"],
        files["scripts/hooks.py"]
    );
    assert!(files.contains_key("claude/plugin/skills/hamster-oss/SKILL.md"));
    // No secret: the only instance value is the public address.
    let text: String = files
        .values()
        .map(|data| String::from_utf8_lossy(data).into_owned())
        .collect();
    assert!(!text.contains("Bearer "));

    let served = kit.manifest();
    assert_eq!(
        served["bundle"],
        json!({"url": format!("https://acme.tryhamster.dev/agent-kit/{}/agent-kit.tar.gz", kit.version), "sha256": kit.sha256, "bytes": kit.bundle.len()})
    );
    assert_eq!(served["clients"], json!(["claude-code", "codex"]));
    assert!(served["minimumClient"]["claudeCode"].is_string());
}

#[test]
fn read_agent_kit_gives_every_client_each_flow_in_plain_words() {
    let kit = Kit::build(
        "dev",
        Instance::from_mcp_url("https://acme.tryhamster.dev/mcp"),
    );
    let both = steps::result(&kit, None);
    assert_eq!(both["version"], kit.version.as_str());
    for client in ["claude-code", "codex"] {
        let one = steps::result(&kit, Some(client));
        assert_eq!(one["steps"], both["steps"][client]);
        for flow in ["install", "update", "uninstall", "doctor"] {
            let flow = one["steps"][flow].as_array().expect(flow);
            assert!(!flow.is_empty());
        }
        let install = one["steps"]["install"].to_string();
        assert!(install.contains(&kit.sha256), "{install}");
        // Cloudflare refuses Python's default User-Agent on hosted instances (error 1010).
        assert!(
            install.contains("'User-Agent':'hamster-oss-agent-kit'"),
            "{install}"
        );
        assert!(install.contains(&kit.bundle_url()), "{install}");
        assert!(install.contains("https://acme.tryhamster.dev/mcp"));
        // The install points Git at the kit's helper for the instance's Git address only.
        assert!(
            install.contains("https://acme.tryhamster.dev/git only"),
            "{install}"
        );
        assert!(one["steps"]["doctor"].to_string().contains("git ls-remote"));
    }
    let text = both.to_string();
    // Words a person or agent reads say Hamster OSS. The MCP server's name keeps its
    // identifier, which the account MCP's connect steps give.
    assert!(
        !text
            .replace("supabuild-acme", "")
            .to_lowercase()
            .contains("supabuild"),
        "{text}"
    );
    assert!(!text.to_lowercase().contains("minion"), "{text}");
}
