use super::{kube, name, public_address, target, text};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
const NS: &str = "hamster-system";
fn resource(kind: &str, name: &str, version: &str, spec: Value, annotations: Value) -> Value {
    let mut metadata = json!({"name":name,"namespace":NS,"labels":{"app.kubernetes.io/part-of":NS,"app.kubernetes.io/managed-by":"Helm"},"annotations":{"meta.helm.sh/release-name":NS,"meta.helm.sh/release-namespace":NS}});
    if let Some(entries) = annotations.as_object() {
        for (k, v) in entries {
            metadata["annotations"][k] = v.clone();
        }
    }
    json!({"apiVersion":version,"kind":kind,"metadata":metadata,"spec":spec})
}
pub fn render(stack: &Value) -> Result<Value> {
    let (_, ns) = target(stack)?;
    if ns != NS {
        bail!("edge namespace must be hamster-system");
    }
    let p = &stack["public_adam"];
    let host = text(p, "host")?;
    if host.len() > 253
        || !host.contains('.')
        || !host.bytes().any(|b| b.is_ascii_alphabetic())
        || !host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
    {
        bail!("edge requires a DNS hostname");
    }
    for key in ["static_ip_name", "managed_certificate_name"] {
        if !name(text(p, key)?) {
            bail!("edge requires a named address and managed certificate");
        }
    }
    if p["tls_secret"].as_str().is_some_and(|s| !s.is_empty()) {
        bail!("edge bootstrap requires managed certificate without TLS Secret");
    }
    Ok(json!({"apiVersion":"v1","kind":"List","items":[
        resource("ManagedCertificate",text(p,"managed_certificate_name")?,"networking.gke.io/v1",json!({"domains":[host]}),json!({})),
        resource("Ingress","adam","networking.k8s.io/v1",json!({"ingressClassName":"gce","rules":[{"host":host,"http":{"paths":[{"path":"/","pathType":"Prefix","backend":{"service":{"name":"adam","port":{"name":"http"}}}}]}}]}),json!({"kubernetes.io/ingress.class":"gce","networking.gke.io/managed-certificates":p["managed_certificate_name"],"kubernetes.io/ingress.global-static-ip-name":p["static_ip_name"]})),
        resource("BackendConfig","adam-health","cloud.google.com/v1",json!({"timeoutSec":3600,"healthCheck":{"type":"HTTP","requestPath":"/","port":3000}}),json!({})),
        resource("Service","adam","v1",json!({"type":"ClusterIP","selector":{"hamster.system/adam-edge-bootstrap":"closed"},"ports":[{"name":"http","port":3000,"targetPort":"http","protocol":"TCP"}]}),json!({"cloud.google.com/neg":"{\"ingress\": true}","cloud.google.com/backend-config":"{\"default\": \"adam-health\"}"}))]}))
}
pub fn identical(existing: &Value, desired: &Value) -> bool {
    if existing["apiVersion"] != desired["apiVersion"] || existing["kind"] != desired["kind"] {
        return false;
    }
    for key in ["name", "namespace"] {
        if existing["metadata"][key] != desired["metadata"][key] {
            return false;
        }
    }
    for group in ["labels", "annotations"] {
        let Some(actual) = existing["metadata"][group].as_object() else {
            return false;
        };
        let Some(expected) = desired["metadata"][group].as_object() else {
            return false;
        };
        if expected.iter().any(|(k, v)| actual.get(k) != Some(v)) {
            return false;
        }
    }
    let Some(mut spec) = existing["spec"].as_object().cloned() else {
        return false;
    };
    if desired["kind"] == "Service" {
        for (key, default) in [
            ("sessionAffinity", json!("None")),
            ("internalTrafficPolicy", json!("Cluster")),
            ("ipFamilyPolicy", json!("SingleStack")),
            ("ipFamilies", json!(["IPv4"])),
        ] {
            if let Some(value) = spec.remove(key)
                && value != default
            {
                return false;
            }
        }
        for key in ["clusterIP", "clusterIPs"] {
            if let Some(value) = spec.remove(key) {
                let values = if let Some(s) = value.as_str() {
                    vec![json!(s)]
                } else if let Some(a) = value.as_array() {
                    a.clone()
                } else {
                    return false;
                };
                if values.len() != 1
                    || values[0]
                        .as_str()
                        .is_none_or(|s| s.parse::<Ipv4Addr>().is_err())
                {
                    return false;
                }
            }
        }
    }
    Value::Object(spec) == desired["spec"]
}
pub fn prepare(stack: &Value) -> Result<Value> {
    let manifest = render(stack)?;
    public_address(stack)?;
    let mut missing = Vec::new();
    for desired in manifest["items"].as_array().expect("constructed manifest") {
        let identity = format!(
            "{}/{}",
            text(desired, "kind")?.to_lowercase(),
            text(&desired["metadata"], "name")?
        );
        let raw = kube(
            stack,
            &["get", &identity, "--ignore-not-found", "-o", "json"],
            None,
        )?;
        if raw.is_empty() {
            missing.push(desired.clone());
            continue;
        }
        let current: Value = serde_json::from_str(&raw)?;
        if !identical(&current, desired) {
            bail!(
                "existing edge resource is unowned or differs from closed bootstrap; refusing changes"
            );
        }
    }
    if !missing.is_empty() {
        kube(
            stack,
            &["create", "-f", "-"],
            Some(&serde_json::to_string(
                &json!({"apiVersion":"v1","kind":"List","items":missing}),
            )?),
        )?;
    }
    Ok(json!({"created":missing.len(),"applications_installed":false,"edge_closed":true}))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn stack() -> Value {
        json!({"cluster":{"gcp_project":"proj","zone":"us-central1-a","name":"cluster","namespace":NS,"kube_context":"gke_proj_us-central1-a_cluster"},"public_adam":{"host":"example.test","static_ip_name":"adam-ip","managed_certificate_name":"adam-cert"}})
    }
    #[test]
    fn edge_stays_closed() {
        let m = render(&stack()).unwrap();
        assert_eq!(
            m["items"][3]["spec"]["selector"]["hamster.system/adam-edge-bootstrap"],
            "closed"
        );
        let mut current = m["items"][3].clone();
        current["spec"]["clusterIP"] = json!("10.0.0.1");
        assert!(identical(&current, &m["items"][3]));
        current["spec"]["selector"] = json!({"app":"adam"});
        assert!(!identical(&current, &m["items"][3]));
    }
    #[test]
    fn reject_mismatched_context() {
        let mut s = stack();
        s["cluster"]["kube_context"] = json!("default");
        assert!(render(&s).is_err());
    }
}
