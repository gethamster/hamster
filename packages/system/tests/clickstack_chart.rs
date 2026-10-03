use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
fn chart() -> std::path::PathBuf {
    Path::new(env!("SYSTEM_REPOSITORY_ROOT")).join("signals/charts/clickstack")
}
fn values() -> Value {
    serde_yaml::from_slice(&fs::read(chart().join("values.example.yaml")).unwrap()).unwrap()
}
fn docs(s: &[u8]) -> Vec<Value> {
    serde_yaml::Deserializer::from_slice(s)
        .map(|d| Value::deserialize(d).unwrap())
        .filter(|v| !v.is_null())
        .collect()
}
fn render(value: Option<&Value>, ok: bool) -> Vec<Value> {
    let temp = tempfile::NamedTempFile::new().unwrap();
    let mut command = Command::new("helm");
    command
        .args(["template", "clickstack"])
        .arg(chart())
        .args(["--namespace", "hamster-observability"]);
    if let Some(v) = value {
        fs::write(temp.path(), serde_json::to_vec(v).unwrap()).unwrap();
        command.arg("-f").arg(temp.path());
    }
    let output = command
        .output()
        .expect("Helm is required for chart verification");
    assert_eq!(
        output.status.success(),
        ok,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    if ok { docs(&output.stdout) } else { vec![] }
}
#[test]
fn private_resources_match_reviewed_contract() {
    assert_eq!(
        render(Some(&values()), true),
        docs(include_bytes!("fixtures/clickstack-render.yaml"))
    );
}
#[test]
fn disabled_by_default() {
    assert!(render(None, true).is_empty());
}
#[test]
fn requires_all_secret_references_and_digest_pins() {
    for key in [
        "envSecret",
        "configSecret",
        "mongoSecret",
        "appImage",
        "mongoImage",
    ] {
        let mut v = values();
        v[key] = json!("");
        render(Some(&v), false);
    }
    for key in ["appImage", "mongoImage"] {
        let mut v = values();
        v[key] = json!("mongo:latest");
        render(Some(&v), false);
    }
}
#[test]
fn rejects_inline_credentials_and_public_frontend() {
    for (key, value) in [
        ("password", "inline-forbidden"),
        ("frontendUrl", "https://public.example.test"),
    ] {
        let mut v = values();
        v[key] = json!(value);
        render(Some(&v), false);
    }
}
#[test]
fn dns_allowance_is_exact() {
    let mut v = values();
    v["dnsServiceIp"] = json!("10.96.0.10");
    let rendered = render(Some(&v), true);
    let policy = rendered
        .iter()
        .find(|v| v["kind"] == "NetworkPolicy" && v["metadata"]["name"] == "clickstack")
        .unwrap();
    let rule = policy["spec"]["egress"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["to"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p.get("ipBlock").is_some())
        })
        .unwrap();
    assert_eq!(rule["to"], json!([{"ipBlock":{"cidr":"10.96.0.10/32"}}]));
    assert_eq!(
        rule["ports"],
        json!([{"protocol":"UDP","port":53},{"protocol":"TCP","port":53}])
    );
    for address in [
        "0.0.0.0/0",
        "10.96.0.10/24",
        "999.96.0.10",
        "dns.example.test",
    ] {
        v["dnsServiceIp"] = json!(address);
        render(Some(&v), false);
    }
}
