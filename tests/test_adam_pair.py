"""Private Adam deployment cannot open the prepared public Service."""
import copy
import base64
import io
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch, Mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
SPEC = importlib.util.spec_from_file_location("adam_pair", ROOT / "scripts/adam_pair.py")
pair = importlib.util.module_from_spec(SPEC); SPEC.loader.exec_module(pair)


def fixture():
    stack = json.loads((ROOT / "stack.example.json").read_text())
    stack["cluster"].update(gcp_project="horde-fleet", name="horde-workers", zone="us-central1-a", kube_context="gke_horde-fleet_us-central1-a_horde-workers", system_node_pool="system-workloads")
    stack["public_adam"].update(host="adam.example.test", static_ip_name="adam-public", managed_certificate_name="adam-public", browser_login_enabled=True, oidc_issuer="https://accounts.google.com", oidc_audience="web-client", invited_subjects=["106713377561047102298"])
    for name in ("adam", "adam-runs"): stack["components"][name]["existing_secret"] = name+"-env"
    shared = {"ADAM_RUNS_OIDC_ISSUER":"https://accounts.google.com", "ADAM_RUNS_OIDC_AUDIENCE":"web-client", "ADAM_RUNS_OIDC_JWKS_URL":"https://www.googleapis.com/oauth2/v3/certs", "ADAM_RUNS_GRANTS_JSON":json.dumps([{"subject":"106713377561047102298","tenant_id":"test-tenant","project_id":"test-project","roles":["reader","contributor","operator"]}]), "ADAM_RUNS_AGENT_TOKEN":"mock-internal-token-"*3, "ADAM_BROWSER_PUBLIC_ORIGIN":"https://adam.example.test"}
    envs = {"adam":{**shared,"ADAM_APP_ROOT":"/app","ADAM_DB":"/data/adam.db","ADAM_RUNS_API_URL":"http://127.0.0.1:8080","ANTHROPIC_API_KEY":"mock-model-key-"*4}, "adam-runs":{**shared,"ADAM_RUNS_DATABASE":"/runs/runs.db","ADAM_RUNS_BIND":"0.0.0.0:8080","ADAM_RUNS_ACCEPTANCE_HMAC_KEY":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=","ADAM_BROWSER_GOOGLE_CLIENT_ID":"web-client","ADAM_BROWSER_GOOGLE_CLIENT_SECRET":"mock-oauth-secret"}}
    return stack, json.loads((ROOT / "images.lock.example.json").read_text()), envs


class PairTests(unittest.TestCase):
    def test_render_uses_real_pins_volumes_uid_nodepool_and_only_private_resources(self):
        stack, images, envs = fixture(); before=copy.deepcopy(stack)
        docs=pair.render(stack,images,envs)["items"]
        self.assertEqual(stack,before)
        self.assertEqual(sorted(d["kind"] for d in docs),["NetworkPolicy","Service","StatefulSet"])
        self.assertNotIn("adam",[d["metadata"]["name"] for d in docs if d["kind"]=="Service"])
        service=next(d for d in docs if d["kind"]=="Service")
        self.assertEqual(service["metadata"]["name"],"adam-private");self.assertEqual(service["spec"]["type"],"ClusterIP")
        state=next(d for d in docs if d["kind"]=="StatefulSet");pod=state["spec"]["template"]["spec"]
        self.assertFalse(pod["automountServiceAccountToken"])
        self.assertEqual(pod["nodeSelector"],{"cloud.google.com/gke-nodepool":"system-workloads"})
        self.assertEqual(pod["securityContext"]["runAsUser"],10001)
        self.assertEqual(len(state["spec"]["volumeClaimTemplates"]),2)
        for container in pod["containers"]:
            self.assertEqual(container["image"],images["components"][container["name"]]["image"])
            self.assertFalse(container["securityContext"]["allowPrivilegeEscalation"])
            self.assertNotIn("env",container)
        encoded=json.dumps(docs)
        for env in envs.values():
            for key in ("ANTHROPIC_API_KEY","ADAM_BROWSER_GOOGLE_CLIENT_SECRET","ADAM_RUNS_AGENT_TOKEN"):
                if key in env:self.assertNotIn(env[key],encoded)

    def test_invalid_auth_grants_secret_boundaries_and_storage_rejected(self):
        cases=[("adam","ANTHROPIC_API_KEY",""),("adam","ADAM_DB","/tmp/adam.db"),("adam","ADAM_RUNS_AGENT_TOKEN","wrong"),("adam","ADAM_BROWSER_GOOGLE_CLIENT_SECRET","not-allowed"),("adam-runs","ADAM_RUNS_GRANTS_JSON","[]"),("adam-runs","ADAM_RUNS_BIND","127.0.0.1:8080"),("adam-runs","ADAM_RUNS_ACCEPTANCE_HMAC_KEY","bad"),("adam-runs","ADAM_RUNS_RELEASES_API_TOKEN","fake-downstream")]
        for name,key,value in cases:
            stack,images,envs=fixture();envs[name][key]=value
            with self.subTest(key=key),self.assertRaises(pair.system.InvalidConfiguration):pair.render(stack,images,envs)
        stack,images,envs=fixture();images["components"]["adam"]["image"]="image:latest"
        with self.assertRaises(pair.system.InvalidConfiguration):pair.render(stack,images,envs)

    def delivery_fixture(self):
        stack, images, envs = fixture()
        stack["components"]["horde"]["registered_repositories"] = [{"path": "/repos/test", "remote": "https://git.example.test/test.git"}]
        envs["adam-runs"].update({
            "ADAM_RUNS_HORDE_BRIDGE_URL": "https://horde-bridge.hamster-system.svc.cluster.local:8090",
            "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON": json.dumps({"test-project": "mock-delivery-token-" * 3}),
            "ADAM_RUNS_PROJECT_REPOSITORIES_JSON": json.dumps([{"tenant_id": "test-tenant", "project_id": "test-project", "repo": "/repos/test"}]),
        })
        return stack, images, envs

    def test_delivery_config_is_optional_complete_and_secret_reference_only(self):
        stack, images, envs = self.delivery_fixture()
        with patch.object(pair, "RUN_SUBMISSION_SOURCES", frozenset({images["components"]["adam-runs"]["source_revision"]})):
            docs = pair.render(stack, images, envs)
        self.assertNotIn("mock-delivery-token", json.dumps(docs))
        self.assertFalse(stack["public_adam"]["full_conversation_host_ready"])
        for key in pair.DELIVERY:
            changed = copy.deepcopy(envs)
            del changed["adam-runs"][key]
            with self.subTest(key=key), self.assertRaises(pair.system.InvalidConfiguration):
                pair.validate(stack, images, changed)

    def test_delivery_scope_transport_and_repository_fail_closed(self):
        cases = [
            ("ADAM_RUNS_HORDE_BRIDGE_URL", "http://horde-bridge.hamster-system.svc.cluster.local:8090"),
            ("ADAM_RUNS_HORDE_BRIDGE_URL", "https://evil.example:8090"),
            ("ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON", '{"test-project":"short"}'),
            ("ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON", '{"other":"' + "x" * 32 + '"}'),
            ("ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON", '{"test-project":"' + "x" * 32 + '","test-project":"' + "y" * 32 + '"}'),
            ("ADAM_RUNS_PROJECT_REPOSITORIES_JSON", '[{"tenant_id":"other","project_id":"test-project","repo":"/repos/test"}]'),
            ("ADAM_RUNS_PROJECT_REPOSITORIES_JSON", '[{"tenant_id":"test-tenant","project_id":"test-project","repo":"/repos/../secret"}]'),
            ("ADAM_RUNS_PROJECT_REPOSITORIES_JSON", '[{"tenant_id":"test-tenant","project_id":"test-project","repo":"/unregistered"}]'),
        ]
        for key, value in cases:
            stack, images, envs = self.delivery_fixture()
            envs["adam-runs"][key] = value
            with self.subTest(key=key, value=value), patch.object(pair, "RUN_SUBMISSION_SOURCES", frozenset({images["components"]["adam-runs"]["source_revision"]})), self.assertRaises(pair.system.InvalidConfiguration):
                pair.validate(stack, images, envs)
        stack, images, envs = self.delivery_fixture()
        envs["adam"]["ADAM_RUNS_HORDE_BRIDGE_URL"] = envs["adam-runs"]["ADAM_RUNS_HORDE_BRIDGE_URL"]
        with self.assertRaises(pair.system.InvalidConfiguration):
            pair.validate(stack, images, envs)

    def test_delivery_rejects_incapable_images_and_malformed_registered_entries(self):
        stack, images, envs = self.delivery_fixture()
        with self.assertRaisesRegex(pair.system.InvalidConfiguration, "capable Runs image"):
            pair.validate(stack, images, envs)
        for value in (None, {}, [{"path": []}], [{"path": None}], ["repo"]):
            stack, images, envs = self.delivery_fixture()
            stack["components"]["horde"]["registered_repositories"] = value
            with self.subTest(value=value), patch.object(pair, "RUN_SUBMISSION_SOURCES", frozenset({images["components"]["adam-runs"]["source_revision"]})), self.assertRaises(pair.system.InvalidConfiguration):
                pair.validate(stack, images, envs)
        for token in ("x" * 16 + "\n" + "y" * 16, "x" * 16 + " " + "y" * 16, "x" * 32 + "\ud800", "é" * 32):
            stack, images, envs = self.delivery_fixture()
            envs["adam-runs"]["ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON"] = json.dumps({"test-project": token})
            with self.subTest(token=repr(token)), patch.object(pair, "RUN_SUBMISSION_SOURCES", frozenset({images["components"]["adam-runs"]["source_revision"]})), self.assertRaises(pair.system.InvalidConfiguration):
                pair.validate(stack, images, envs)

    def test_private_file_permissions_shape_and_redaction(self):
        with tempfile.TemporaryDirectory() as directory:
            path=Path(directory)/"env.json";path.write_text('{"KEY":"value"}');os.chmod(path,0o600)
            self.assertEqual(pair.read_private(path),{"KEY":"value"})
            os.chmod(path,0o644)
            with self.assertRaises(pair.system.InvalidConfiguration):pair.read_private(path)
            os.chmod(path,0o600);path.write_text('{"KEY":"private-marker",bad}')
            with self.assertRaises(pair.system.InvalidConfiguration) as error:pair.read_private(path)
            self.assertNotIn("private-marker",str(error.exception))
            path.write_text('{"KEY":"first","KEY":"second"}')
            with self.assertRaises(pair.system.InvalidConfiguration):pair.read_private(path)

    def test_edge_must_be_owned_exact_closed_and_active_for_attach(self):
        stack,_,_=fixture();docs=pair.adam_edge.render(stack)["items"]
        for d in docs:d["metadata"]["resourceVersion"]="1"
        docs[0]["status"]={"certificateStatus":"Active"};docs[1]["status"]={"loadBalancer":{"ingress":[{"ip":"34.120.5.209"}]}}
        with patch.object(pair,"get",side_effect=copy.deepcopy(docs)):
            self.assertEqual(pair.check_edge(stack,active=True)["metadata"]["resourceVersion"],"1")
        docs[-1]["spec"]["selector"]={"app.kubernetes.io/name":"adam"}
        with patch.object(pair,"get",side_effect=docs),self.assertRaises(pair.system.InvalidConfiguration):pair.check_edge(stack)

    def test_attach_checks_private_canary_then_atomic_patch_only_selector(self):
        stack,images,envs=fixture();svc=pair.adam_edge.render(stack)["items"][-1];svc["metadata"]["resourceVersion"]="7"
        events=[]
        with patch.object(pair,"check_edge",side_effect=lambda *a,**k:(events.append("edge") or svc)),patch.object(pair,"check_env_secrets",side_effect=lambda *a:events.append("secrets")),patch.object(pair,"check_runtime",side_effect=lambda *a:events.append("runtime")),patch.object(pair,"private_canary",side_effect=lambda *a:events.append("canary")),patch.object(pair,"command",side_effect=lambda args,payload=None:events.append((args,payload))),patch.object(pair.system,"check_public_address"):
            pair.attach(stack,images,envs)
        self.assertEqual(events[:4],["edge","secrets","runtime","canary"])
        args,payload=events[-1];self.assertIn("--type=json",args)
        ops=json.loads(payload);self.assertEqual([o["op"] for o in ops],["test","test","replace"])
        self.assertEqual(ops[0]["path"],"/metadata/resourceVersion")
        self.assertEqual(ops[1]["value"],{"hamster.system/adam-edge-bootstrap":"closed"})
        self.assertEqual(ops[2]["path"],"/spec/selector")
        self.assertFalse(stack["public_adam"]["full_conversation_host_ready"])

    def test_failed_canary_never_opens_public_service(self):
        stack,images,envs=fixture()
        with patch.object(pair,"check_edge"),patch.object(pair,"check_env_secrets"),patch.object(pair,"check_runtime"),patch.object(pair,"private_canary",side_effect=pair.system.InvalidConfiguration("401 required")),patch.object(pair,"command") as command,patch.object(pair.system,"check_public_address"):
            with self.assertRaises(pair.system.InvalidConfiguration):pair.attach(stack,images,envs)
            command.assert_not_called()

    def runtime_fixture(self):
        stack, images, envs = fixture()
        docs = pair.render(stack, images, envs)["items"]
        state = copy.deepcopy(next(d for d in docs if d["kind"] == "StatefulSet"))
        service = copy.deepcopy(next(d for d in docs if d["kind"] == "Service"))
        state["metadata"].update(uid="state-uid", generation=2)
        state["status"] = {"readyReplicas":1,"observedGeneration":2,"currentRevision":"revision","updateRevision":"revision"}
        pod = {"metadata":{"ownerReferences":[{"apiVersion":"apps/v1","kind":"StatefulSet","name":"adam","uid":"state-uid","controller":True,"blockOwnerDeletion":True}],"labels":{"controller-revision-hash":"revision"}},"spec":copy.deepcopy(state["spec"]["template"]["spec"]),"status":{"phase":"Running","containerStatuses":[{"name":n,"ready":True,"imageID":images["components"][n]["image"]} for n in pair.PAIR]}}
        pod["spec"]["volumes"] = [{"name":n,"persistentVolumeClaim":{"claimName":n+"-adam-0"}} for n in ("data","runs-data")]
        return stack, images, envs, service, state, pod

    def test_runtime_accepts_only_reviewed_actual_service_state_and_ready_pod(self):
        stack,images,envs,service,state,pod=self.runtime_fixture()
        with patch.object(pair,"get",side_effect=[service,state,pod]): pair.check_runtime(stack,images,envs)
        mutations = [
            ("service", lambda d:d["spec"].update(selector={"app":"other"})),
            ("service", lambda d:d["spec"]["ports"][0].update(targetPort=8080)),
            ("state", lambda d:d["spec"]["template"]["spec"]["containers"][0].update(image="unreviewed:latest")),
            ("state", lambda d:d["spec"]["template"]["spec"]["containers"][0].update(envFrom=[{"secretRef":{"name":"other"}}])),
            ("state", lambda d:d["status"].update(currentRevision="old")),
            ("pod", lambda d:d["metadata"]["ownerReferences"][0].update(uid="other")),
            ("pod", lambda d:d["metadata"]["labels"].update({"controller-revision-hash":"old"})),
            ("pod", lambda d:d["spec"]["containers"][0].update(command=["evil"])),
            ("pod", lambda d:d["spec"]["containers"][0].update(env=[{"name":"KEY","value":"override"}])),
            ("pod", lambda d:d["spec"].update(nodeSelector={"pool":"other"})),
            ("pod", lambda d:d["spec"].update(hostNetwork=True)),
            ("pod", lambda d:d["spec"]["volumes"][0]["persistentVolumeClaim"].update(claimName="other")),
            ("pod", lambda d:d["status"]["containerStatuses"][0].update(imageID="sha256:wrong")),
            ("pod", lambda d:d["status"]["containerStatuses"][0].update(ready=False)),
        ]
        for name, mutate in mutations:
            objects={"service":copy.deepcopy(service),"state":copy.deepcopy(state),"pod":copy.deepcopy(pod)};mutate(objects[name])
            with self.subTest(name=name, mutation=mutate),patch.object(pair,"get",side_effect=list(objects.values())),self.assertRaises(pair.system.InvalidConfiguration): pair.check_runtime(stack,images,envs)

    def test_private_http_denials_and_exact_pkce_redirect(self):
        from urllib.parse import urlencode
        stack,_,_=fixture()
        query={"client_id":"web-client","redirect_uri":"https://adam.example.test/auth/callback","response_type":"code","scope":"openid","code_challenge_method":"S256","state":"s"*32,"nonce":"n"*32,"code_challenge":"c"*43}
        location="https://accounts.google.com/o/oauth2/v2/auth?"+urlencode(query)
        replies=[(401,{})]*4+[(303,{"location":location})]
        request=Mock(side_effect=replies);pair.verify_http(request,stack)
        self.assertEqual(request.call_count,5)
        for denied in [200,403]:
            with self.subTest(status=denied),self.assertRaises(pair.system.InvalidConfiguration): pair.verify_http(Mock(return_value=(denied,{})),stack)
        for bad in [location.replace("accounts.google.com","evil.test"),location.replace("S256","plain"),location.replace("web-client","other")]:
            with self.assertRaises(pair.system.InvalidConfiguration):pair.verify_http(Mock(side_effect=[(401,{})]*4+[(303,{"location":bad})]),stack)

    def test_actual_secret_equality_and_deploy_never_writes_public_service(self):
        stack,images,envs=fixture()
        secrets=[{"data":{k:base64.b64encode(v.encode()).decode() for k,v in envs[n].items()}} for n in pair.PAIR]
        with patch.object(pair,"get",side_effect=secrets):pair.check_env_secrets(stack,envs)
        secrets[0]["data"]["ANTHROPIC_API_KEY"]=base64.b64encode(b"wrong-private-marker").decode()
        with patch.object(pair,"get",side_effect=secrets),self.assertRaises(pair.system.InvalidConfiguration) as error:pair.check_env_secrets(stack,envs)
        self.assertNotIn("private-marker",str(error.exception))
        manifest=pair.render(stack,images,envs)
        with patch.object(pair,"render",return_value=manifest),patch.object(pair,"check_edge"),patch.object(pair,"check_env_secrets"),patch.object(pair,"command",return_value="") as command:
            pair.deploy(stack,images,envs)
        writes=[call for call in command.call_args_list if "apply" in call.args[0]]
        self.assertEqual(len(writes),1)
        self.assertEqual({d["metadata"]["name"] for d in json.loads(writes[0].args[1])["items"]},{"adam","adam-private","adam-private-ingress"})
        with patch.object(pair,"render",return_value=manifest),patch.object(pair,"check_edge"),patch.object(pair,"check_env_secrets"),patch.object(pair,"command",return_value='{"metadata":{}}') as command,self.assertRaises(pair.system.InvalidConfiguration):pair.deploy(stack,images,envs)
        self.assertFalse(any("apply" in c.args[0] for c in command.call_args_list))

    def test_port_forward_cleanup_even_when_private_canary_fails(self):
        stack,_,_=fixture();process=Mock();process.poll.return_value=None
        state={"metadata":{"generation":1},"status":{"readyReplicas":1,"observedGeneration":1}}
        connection=Mock();connection.__enter__=Mock(return_value=connection);connection.__exit__=Mock(return_value=False)
        with patch.object(pair,"get",return_value=state),patch.object(pair.subprocess,"Popen",return_value=process) as spawn,patch.object(pair.socket,"create_connection",return_value=connection),patch.object(pair,"verify_http",side_effect=pair.system.InvalidConfiguration("denied")),self.assertRaises(pair.system.InvalidConfiguration):pair.private_canary(stack)
        process.terminate.assert_called_once();process.wait.assert_called_once_with(timeout=3)
        self.assertIn("--address=127.0.0.1",spawn.call_args.args[0])

    def test_command_and_cli_errors_never_print_private_diagnostics(self):
        with patch.object(pair.subprocess,"run",return_value=Mock(returncode=1,stdout="private-output",stderr="private-secret")),self.assertRaises(pair.system.InvalidConfiguration) as error:pair.command(["mock"])
        self.assertNotIn("private",str(error.exception))
        argv=["adam_pair.py","render","--stack","unused","--conversation-env","unused","--runs-env","unused"]
        with patch.object(sys,"argv",argv),patch.object(pair.system,"read_json",side_effect=ValueError("private-secret")),patch.object(sys,"stderr",new_callable=io.StringIO) as err:
            self.assertEqual(pair.main(),1)
        self.assertNotIn("private-secret",err.getvalue())

if __name__=="__main__":unittest.main()
