use super::*;
use std::{cell::RefCell, os::unix::fs::PermissionsExt, rc::Rc};

fn configuration() -> Value {
    let mut stack: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/cluster/stack.json")).unwrap();
    let mut images: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/cluster/images.json")).unwrap();
    stack["applications"] = json!({"studio":{"enabled":true,"existing_secret":"studio-env","database_secret":"studio-db","public_origin":"https://studio.private.example","native_origin":"http://native-agent.hamster-system.svc.cluster.local:8080","installation":"cloud"}});
    images["applications"] = json!({"studio":{"image":format!("registry.example/studio@sha256:{}","a".repeat(64)),"source_revision":"b".repeat(40)}});
    stack["applications"]["agent"] = json!({"enabled":true,"existing_secret":"native-env","owner_secret":"native-owner","atespace":"system-native-test","storage_gib":10});
    stack["ax_management_tunnels"] =
        json!({"enabled":true,"api_pod":"ax-server-test","router_pod":"atenet-router-test"});
    images["applications"]["agent"] = json!({"image":format!("registry.example/native@sha256:{}","c".repeat(64)),"source_revision":"d".repeat(40),"application_revision":format!("source:{}","e".repeat(64)),"native_deployment_id":format!("build:{}","f".repeat(32)),"sandbox_backend":"ax"});
    images["dependencies"]["native_actor"] = json!({"image":format!("registry.example/actor@sha256:{}","a".repeat(64)),"source_revision":"d".repeat(40),"ax_revision":"d8ed0fe38bceb7842d3c47817d53d16ccdfcb601"});
    json!({"schemaVersion":1,"profile":"cloud","stack":stack,"images":images})
}
#[test]
fn cloud_receipt_remains_private_and_rejects_checkout_state() {
    let temp = tempfile::tempdir().unwrap();
    let state = state::directory(temp.path()).unwrap();
    let config = configuration();
    validate(&config).unwrap();
    let receipt = json!({"schemaVersion":1,"profile":"cloud","configuration":config});
    let path = state.join("installation.json");
    state::write_receipt(&path, &receipt).unwrap();
    assert_eq!(state::read_receipt(&path).unwrap(), receipt);
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        state::directory(
            std::path::Path::new(env!("SYSTEM_REPOSITORY_ROOT"))
                .join("apps/agent/private-state")
                .as_path()
        )
        .is_err()
    );
}
#[test]
fn cloud_stop_checks_all_owners_before_scaling_and_preserves_infrastructure() {
    let configuration = configuration();
    let (stack, images) = validate(&configuration).unwrap();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let recorded = calls.clone();
    let namespace = stack["cluster"]["namespace"].clone();
    let images = images.clone();
    crate::cluster::COMMAND_HOOK.with(|hook|*hook.borrow_mut()=Some(Box::new(move|program,args,_|{
        assert_eq!(program,"kubectl");
        assert_eq!(args[0],"--context");
        assert_eq!(args[1],"gke_example-project_us-central1-a_example-cluster");
        recorded.borrow_mut().push(args.join(" "));
        if args.contains(&"scale") {return Ok(String::new());}
        let name=args[5].split('/').nth(1).unwrap();
        let image=if name=="native-agent" {&images["applications"]["agent"]["image"]} else if name=="studio" {&images["applications"]["studio"]["image"]} else if name=="walgit"{&images["dependencies"]["walgit"]["image"]}else{&images["components"][name]["image"]};
        Ok(json!({"metadata":{"namespace":namespace,"annotations":{"meta.helm.sh/release-name":"hamster-system"}},"spec":{"template":{"spec":{"containers":[{"image":image}]}}}}).to_string())
    })));
    let result = lifecycle::stop(stack, &configuration["images"]).unwrap();
    crate::cluster::COMMAND_HOOK.with(|hook| *hook.borrow_mut() = None);
    assert_eq!(result["infrastructurePreserved"], true);
    let calls = calls.borrow();
    assert!(calls.last().unwrap().contains("scale --replicas=0"));
    assert!(
        calls
            .iter()
            .all(|call| !call.contains("delete") && !call.contains("ax-workers"))
    );
}
