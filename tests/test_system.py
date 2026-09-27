import copy
import base64
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
import yaml

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("system", ROOT / "scripts/system.py")
system = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(system)
SNAPSHOT_SPEC = importlib.util.spec_from_file_location("snapshot", ROOT / "scripts/snapshot.py")
snapshot = importlib.util.module_from_spec(SNAPSHOT_SPEC)
SNAPSHOT_SPEC.loader.exec_module(snapshot)


def configured():
    stack = json.loads((ROOT / "stack.example.json").read_text())
    images = json.loads((ROOT / "images.lock.example.json").read_text())
    stack["cluster"].update({"gcp_project": "hamster-test", "name": "system-test",
                             "zone": "us-central1-a",
                             "system_node_pool": "system",
                             "kube_context": "gke_hamster-test_us-central1-a_system-test"})
    stack["public_adam"].update({
        "enabled": True, "full_conversation_host_ready": True,
        "host": "adam.example.test", "tls_secret": "adam-tls",
        "oidc_issuer": "https://identity.example.test", "oidc_audience": "adam",
        "invited_subjects": ["invited-subject"],
    })
    stack["dependencies"]["walgit"].update({
        "mode": "bundled", "namespace": "hamster-system", "service": "walgit",
        "bucket": "hamster-test-walgit", "gcp_service_account": "walgit@hamster-test.iam.gserviceaccount.com",
        "config_secret": "walgit-config", "env_secret": "walgit-env", "cache_gib": 50,
    })
    stack["dependencies"]["clickhouse"].update({"namespace": "signals", "service": "clickhouse"})
    for name in ("walgit", "clickhouse"):
        images["dependencies"][name].update({"image": f"registry.example.test/{name}@sha256:{'d' * 64}",
                                              "source_revision": "e" * 40})
    for name, config in stack["components"].items():
        config["existing_secret"] = f"{name}-env"
        images["components"][name].update({"image": f"registry.example.test/{name}@sha256:{'a' * 64}",
                                           "source_revision": "b" * 40})
    stack["components"]["horde"].update({
        "port": 7443, "config_secret": "horde-network",
        "config_mount": "/etc/horde-network",
    })
    stack["components"]["horde"]["registered_repositories"] = [
        {"path": "/repos/project", "remote": "https://git.example.test/project.git"}]
    stack["components"]["releases"]["config_secret"] = "releases-config"
    stack["components"]["releases"]["gcp_service_account"] = "releases@hamster-test.iam.gserviceaccount.com"
    for name in ("runner_image", "controller_image", "server_image", "worker_image"):
        images["ax"][name] = f"registry.example.test/{name}@sha256:{'c' * 64}"
    images["bridge"] = {"image": f"registry.example.test/bridge@sha256:{'f' * 64}",
                        "source_revision": "f" * 40,
                        "horde_image": images["components"]["horde"]["image"]}
    stack["bridge"]["config_secret"] = "bridge-config"
    return stack, images


class PublicAddressTests(unittest.TestCase):
    def fixture(self):
        stack, images = configured()
        stack["public_adam"]["static_ip_name"] = "adam-public"
        address = {"name": "adam-public", "address": "192.0.2.10",
                   "addressType": "EXTERNAL", "ipVersion": "IPV4",
                   "networkTier": "PREMIUM", "status": "RESERVED"}
        dns = [(2, 1, 6, "", ("192.0.2.10", 443))]
        return stack, images, address, dns

    def test_optional_static_name_and_tls_choice_render(self):
        stack, images, _, _ = self.fixture()
        values = system.validate(stack, images)["global"]["publicAdam"]
        self.assertEqual(values["staticIpName"], "adam-public")
        self.assertEqual(values["managedCertificateName"], "")
        stack["public_adam"].update(tls_secret="", managed_certificate_name="adam-public")
        values = system.validate(stack, images)["global"]["publicAdam"]
        self.assertEqual(values["managedCertificateName"], "adam-public")
        stack["public_adam"]["tls_secret"] = "adam-tls"
        with self.assertRaisesRegex(system.InvalidConfiguration, "exactly one"):
            system.validate(stack, images)
        stack["public_adam"].update(tls_secret="", managed_certificate_name="")
        with self.assertRaisesRegex(system.InvalidConfiguration, "exactly one"):
            system.validate(stack, images)
        for value in (None, True, 1, [], "bad.name", "UPPER", "bad-", "a" * 64):
            stack, images, _, _ = self.fixture()
            stack["public_adam"]["static_ip_name"] = value
            with self.subTest(value=value):
                with self.assertRaisesRegex(system.InvalidConfiguration, "static_ip_name"):
                    system.validate(stack, images)
        for value in (None, True, "bad.name", "a" * 64):
            stack, images, _, _ = self.fixture()
            stack["public_adam"].update(tls_secret="", managed_certificate_name=value)
            with self.subTest(certificate=value):
                with self.assertRaisesRegex(system.InvalidConfiguration, "managed_certificate_name"):
                    system.validate(stack, images)
        stack, images, _, _ = self.fixture()
        stack["public_adam"]["static_ip_name"] = "a"
        system.validate(stack, images)

    def test_reserved_and_used_global_address_match_dns(self):
        stack, _, address, dns = self.fixture()
        for status in ("RESERVED", "IN_USE"):
            with self.subTest(status=status), patch.object(system, "run", return_value=json.dumps(
                    {**address, "status": status})) as command, patch.object(
                    system.socket, "getaddrinfo", return_value=dns):
                system.check_public_address(stack)
                command.assert_called_once_with(
                    "gcloud", "compute", "addresses", "describe", "adam-public", "--global",
                    "--project=hamster-test", "--format=json", output=True)

    def test_tls_preflight_uses_secret_or_managed_certificate_api(self):
        stack, _, _, _ = self.fixture()
        with patch.object(system, "run") as command:
            system.check_public_tls(stack)
            command.assert_called_once_with(
                "kubectl", "--context", "gke_hamster-test_us-central1-a_system-test",
                "-n", "hamster-system", "get", "secret", "adam-tls", "-o", "name", output=True)
        stack["public_adam"].update(tls_secret="", managed_certificate_name="adam-public")
        with patch.object(system, "run") as command:
            system.check_public_tls(stack)
            command.assert_called_once_with(
                "kubectl", "--context", "gke_hamster-test_us-central1-a_system-test", "get", "crd",
                "managedcertificates.networking.gke.io", "-o", "name", output=True)

    def test_bad_address_or_dns_blocks_before_writes(self):
        stack, _, address, dns = self.fixture()
        changes = [{"name": "other"}, {"region": "regions/us-central1"},
                   {"ipVersion": "IPV6"}, {"addressType": "INTERNAL"},
                   {"networkTier": "STANDARD"}, {"address": "not-an-ip"},
                   {"address": "2001:db8::1"}, {"status": "RESERVING"}]
        for change in changes:
            with self.subTest(change=change), patch.object(system, "run", return_value=json.dumps(
                    {**address, **change})), patch.object(system.socket, "getaddrinfo", return_value=dns):
                with self.assertRaises(system.InvalidConfiguration):
                    system.check_public_address(stack)
        for entries in ([], [(2, 1, 6, "", ("192.0.2.11", 443))],
                        dns + [(10, 1, 6, "", ("2001:db8::1", 443, 0, 0))]):
            with self.subTest(dns=entries), patch.object(system, "run", return_value=json.dumps(address)), \
                    patch.object(system.socket, "getaddrinfo", return_value=entries):
                with self.assertRaisesRegex(system.InvalidConfiguration, "DNS"):
                    system.check_public_address(stack)
        stack["public_adam"].pop("static_ip_name")
        with patch.object(system, "run") as command:
            system.check_public_address(stack)
            command.assert_not_called()


class BrowserLoginTests(unittest.TestCase):
    def fixture(self):
        stack, images = configured()
        stack["public_adam"].update(browser_login_enabled=True,
                                     oidc_issuer="https://accounts.google.com",
                                     oidc_audience="web-client")
        env = {"ADAM_RUNS_OIDC_ISSUER": "https://accounts.google.com",
               "ADAM_RUNS_OIDC_AUDIENCE": "web-client",
               "ADAM_RUNS_OIDC_JWKS_URL": "https://www.googleapis.com/oauth2/v3/certs",
               "ADAM_BROWSER_PUBLIC_ORIGIN": "https://adam.example.test"}
        envs = {"adam": env.copy(), "adam-runs": {**env,
                "ADAM_BROWSER_GOOGLE_CLIENT_ID": "web-client",
                "ADAM_BROWSER_GOOGLE_CLIENT_SECRET": "not-a-real-secret"}}
        for name, keys in (("adam", ["ADAM_BROWSER_PUBLIC_ORIGIN"]),
                           ("adam-runs", ["ADAM_BROWSER_PUBLIC_ORIGIN",
                                          "ADAM_BROWSER_GOOGLE_CLIENT_ID",
                                          "ADAM_BROWSER_GOOGLE_CLIENT_SECRET"])):
            stack["components"][name]["required_secret_keys"].extend(keys)
        return stack, images, envs

    def test_enabled_login_requires_google_and_declared_keys(self):
        stack, images, _ = self.fixture()
        system.validate(stack, images)
        invalid = copy.deepcopy(stack)
        invalid["public_adam"]["oidc_issuer"] = "https://other.example.test"
        with self.assertRaisesRegex(system.InvalidConfiguration, "Google"):
            system.validate(invalid, images)
        invalid = copy.deepcopy(stack)
        invalid["components"]["adam-runs"]["required_secret_keys"].remove(
            "ADAM_BROWSER_GOOGLE_CLIENT_SECRET")
        with self.assertRaisesRegex(system.InvalidConfiguration, "browser"):
            system.validate(invalid, images)
        invalid = copy.deepcopy(stack)
        invalid["public_adam"]["browser_login_enabled"] = "true"
        with self.assertRaisesRegex(system.InvalidConfiguration, "boolean"):
            system.validate(invalid, images)

    def test_declared_browser_keys_fail_when_disabled_or_outside_runs(self):
        stack, images, _ = self.fixture()
        stack["public_adam"]["browser_login_enabled"] = False
        with self.assertRaisesRegex(system.InvalidConfiguration, "disabled"):
            system.validate(stack, images)
        for name in ("adam", "horde", "signals", "releases"):
            stack, images, _ = self.fixture()
            stack["components"][name]["required_secret_keys"].append(
                "ADAM_BROWSER_GOOGLE_CLIENT_SECRET")
            with self.subTest(component=name):
                with self.assertRaisesRegex(system.InvalidConfiguration, "only in Adam Runs"):
                    system.validate(stack, images)

    def test_exact_origin_provider_audience_and_secret_boundary(self):
        stack, _, envs = self.fixture()
        system.check_browser_login_contract(stack, envs)
        mutations = [
            ("adam", "ADAM_BROWSER_PUBLIC_ORIGIN", "http://adam.example.test"),
            ("adam-runs", "ADAM_BROWSER_PUBLIC_ORIGIN", "https://adam.example.test/"),
            ("adam-runs", "ADAM_RUNS_OIDC_JWKS_URL", "https://other.example.test/jwks"),
            ("adam-runs", "ADAM_RUNS_OIDC_ISSUER", "https://other.example.test"),
            ("adam-runs", "ADAM_RUNS_OIDC_AUDIENCE", "other-client"),
            ("adam-runs", "ADAM_BROWSER_GOOGLE_CLIENT_SECRET", ""),
            ("adam", "ADAM_BROWSER_GOOGLE_CLIENT_SECRET", "never-print-this-secret"),
            ("adam", "ADAM_BROWSER_GOOGLE_CLIENT_ID", "web-client"),
        ]
        for component, key, value in mutations:
            with self.subTest(component=component, key=key):
                invalid = copy.deepcopy(envs)
                invalid[component][key] = value
                with self.assertRaises(system.InvalidConfiguration) as error:
                    system.check_browser_login_contract(stack, invalid)
                self.assertNotIn("never-print-this-secret", str(error.exception))
        invalid = copy.deepcopy(envs)
        del invalid["adam-runs"]["ADAM_BROWSER_GOOGLE_CLIENT_SECRET"]
        with self.assertRaises(system.InvalidConfiguration):
            system.check_browser_login_contract(stack, invalid)

    def test_disabled_login_rejects_partial_or_complete_environment(self):
        stack, _, envs = self.fixture()
        stack["public_adam"]["browser_login_enabled"] = False
        with self.assertRaisesRegex(system.InvalidConfiguration, "disabled"):
            system.check_browser_login_contract(stack, envs)
        partial = {"adam": {"ADAM_BROWSER_PUBLIC_ORIGIN": ""}, "adam-runs": {}}
        with self.assertRaisesRegex(system.InvalidConfiguration, "disabled"):
            system.check_browser_login_contract(stack, partial)
        system.check_browser_login_contract(stack, {"adam": {}, "adam-runs": {}})


class ConfigurationTests(unittest.TestCase):
    def test_ax_tunnel_preflight_rejects_stale_pod_names(self):
        stack, _ = configured()
        stack["ax_management_tunnels"] = {
            "enabled": True, "api_pod": "api-pod", "router_pod": "router-pod"}
        def response(name):
            return json.dumps({"items": [{"ports": [{"port": 8080}], "endpoints": [
                {"conditions": {"ready": True}, "targetRef": {"kind": "Pod", "name": name}}]}]})
        with patch.object(system, "run", side_effect=[response("api-pod"), response("router-pod")]):
            system.check_ax_tunnel_targets(stack)
        with patch.object(system, "run", return_value=response("stale-pod")):
            with self.assertRaisesRegex(system.InvalidConfiguration, "ready ax-server endpoint"):
                system.check_ax_tunnel_targets(stack)

    @unittest.skipUnless(shutil.which("helm"), "Helm is unavailable")
    def test_ax_tunnels_use_exact_pod_grants_and_isolated_tokens(self):
        stack, images = configured()
        stack["ax_management_tunnels"] = {
            "enabled": True, "api_pod": "ax-server-test", "router_pod": "atenet-router-test"}
        values = system.validate(stack, images)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "values.json"
            path.write_text(json.dumps(values))
            result = subprocess.run(["helm", "template", "test", str(ROOT / "charts/system"),
                                     "-f", str(path)], check=True, capture_output=True, text=True)
        resources = [item for item in yaml.safe_load_all(result.stdout) if item]
        pod = next(item for item in resources if item["kind"] == "StatefulSet"
                   and item["metadata"]["name"] == "horde")["spec"]["template"]["spec"]
        self.assertFalse(pod["automountServiceAccountToken"])
        self.assertEqual(pod["serviceAccountName"], "horde-ax-tunnels")
        for name, port, target in (("ax-api-tunnel", "9090:8080", "ax-server-test"),
                                   ("ax-router-tunnel", "8001:8080", "atenet-router-test")):
            container = next(item for item in pod["containers"] if item["name"] == name)
            self.assertIn("--address=127.0.0.1", container["args"])
            self.assertIn(port, container["args"])
            self.assertIn("pod/" + target, container["args"])
            self.assertIn("@sha256:", container["image"])
        for name in ("horde", "horde-bridge"):
            container = next(item for item in pod["containers"] if item["name"] == name)
            self.assertNotIn("ax-tunnel-identity", {m["name"] for m in container["volumeMounts"]})
        roles = [item for item in resources if item["kind"] == "Role"]
        self.assertEqual(len(roles), 2)
        for role, target in zip(sorted(roles, key=lambda x: x["metadata"]["name"]),
                                ("ax-server-test", "atenet-router-test")):
            for rule in role["rules"]:
                self.assertEqual(rule["resourceNames"], [target])
                self.assertNotIn("list", rule["verbs"])
                self.assertNotIn("*", rule["resources"])
        stack["ax_management_tunnels"]["api_pod"] = "*"
        with self.assertRaises(system.InvalidConfiguration):
            system.validate(stack, images)

    @unittest.skipUnless(shutil.which("helm"), "Helm is unavailable")
    def test_clickhouse_chart_is_private_single_replica(self):
        result = subprocess.run(["helm", "template", "test", str(ROOT / "charts/clickhouse"),
                                 "--namespace", "hamster-observability"],
                                check=True, capture_output=True, text=True)
        resources = [item for item in yaml.safe_load_all(result.stdout) if item]
        by_kind = {item["kind"]: item for item in resources}
        statefulset = by_kind["StatefulSet"]
        self.assertEqual(statefulset["spec"]["replicas"], 1)
        images = json.loads((ROOT / "images.lock.example.json").read_text())
        self.assertEqual(statefulset["spec"]["template"]["spec"]["containers"][0]["image"],
                         images["dependencies"]["clickhouse"]["image"])
        self.assertEqual(statefulset["spec"]["volumeClaimTemplates"][0]
                         ["spec"]["resources"]["requests"]["storage"], "50Gi")
        self.assertEqual(by_kind["Service"]["spec"]["type"], "ClusterIP")
        self.assertEqual(by_kind["Service"]["spec"]["ports"][0]["port"], 8123)
        ingress = by_kind["NetworkPolicy"]["spec"]["ingress"]
        source = ingress[0]["from"][0]
        self.assertEqual(source["namespaceSelector"]["matchLabels"]
                         ["kubernetes.io/metadata.name"], "hamster-system")
        self.assertEqual(source["podSelector"]["matchLabels"]
                         ["app.kubernetes.io/name"], "signals")
        self.assertNotIn("Ingress", by_kind)

    @unittest.skipUnless(shutil.which("helm"), "Helm is unavailable")
    def test_horde_network_uses_pod_ip_and_private_key_copy(self):
        stack, images = configured()
        values = system.validate(stack, images)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "values.json"
            path.write_text(json.dumps(values))
            result = subprocess.run(["helm", "template", "test", str(ROOT / "charts/system"),
                                     "-f", str(path)], check=True, capture_output=True, text=True)
        statefulset = next(item for item in yaml.safe_load_all(result.stdout)
                           if item and item["kind"] == "StatefulSet"
                           and item["metadata"]["name"] == "horde")
        pod = statefulset["spec"]["template"]["spec"]
        horde = next(item for item in pod["containers"] if item["name"] == "horde")
        self.assertEqual(horde["command"], ["/bin/sh", "-ec"])
        self.assertIn("$POD_IP", horde["args"][0])
        self.assertIn("chmod 600", horde["args"][0])
        self.assertIn("/run/horde-network/tls/issuer.key", horde["args"][0])
        self.assertIn("install -d -m 700 /run/horde-network/tls /data/config/horde /data/horde", horde["args"][0])
        self.assertIn("getent ahostsv4 horde.hamster-system.svc.cluster.local", horde["args"][0])
        self.assertIn("s/@SERVICE_IP@/$SERVICE_IP/g", horde["args"][0])
        self.assertIn("exec /usr/local/bin/horde --data-dir /data/horde daemon", horde["args"][0])
        subprocess.run(["sh", "-n"], input=horde["args"][0], text=True, check=True)
        self.assertEqual(next(item for item in horde["env"] if item["name"] == "POD_IP")
                         ["valueFrom"]["fieldRef"]["fieldPath"], "status.podIP")
        self.assertEqual(next(item for item in pod["volumes"] if item["name"] == "config")
                         ["secret"]["secretName"], "horde-network")
        self.assertIn("horde-network-private", {mount["name"] for mount in horde["volumeMounts"]})
        self.assertEqual(next(item for item in pod["volumes"]
                              if item["name"] == "horde-network-private")["emptyDir"],
                         {"medium": "Memory"})
        bridge = next(item for item in pod["containers"] if item["name"] == "horde-bridge")
        self.assertEqual(next(item for item in bridge["env"] if item["name"] == "HORDE_BRIDGE_DATA_DIR")
                         ["value"], "/data/horde")
        self.assertNotIn("horde-network-private",
                         {mount["name"] for mount in bridge["volumeMounts"]})

    def test_horde_network_requires_secret_and_fixed_mount(self):
        stack, images = configured()
        stack["components"]["horde"]["config_secret"] = ""
        with self.assertRaisesRegex(system.InvalidConfiguration, "Horde network"):
            system.validate(stack, images)
        stack, images = configured()
        stack["components"]["horde"]["config_mount"] = "/other"
        with self.assertRaisesRegex(system.InvalidConfiguration, "Horde network"):
            system.validate(stack, images)

    def test_horde_network_secret_matches_private_service(self):
        files = {
            "network.toml": '''provider = "direct"
bind = "@POD_IP@"
port = 7443
ca_cert = "/run/horde-network/tls/ca.pem"
identity_cert = "/run/horde-network/tls/runtime.pem"
identity_key = "/run/horde-network/tls/runtime.key"
''',
            "runtimes.toml": '''issuer_key = "/run/horde-network/tls/issuer.key"
controller_address = "@SERVICE_IP@:7443"
controller_tls_name = "horde.hamster-system.svc.cluster.local"
[profiles.ax-worker]
provider = "ax"
''',
            "ca.pem": "test-ca", "runtime.pem": "test-cert",
            "runtime.key": "test-key", "issuer.key": "test-issuer",
        }
        encoded = {name: base64.b64encode(value.encode()).decode()
                   for name, value in files.items()}
        system.check_horde_network_secret(encoded, "hamster-system")
        files["runtimes.toml"] = files["runtimes.toml"].replace(
            "@SERVICE_IP@:7443", "horde.hamster-system.svc.cluster.local:7443")
        encoded["runtimes.toml"] = base64.b64encode(files["runtimes.toml"].encode()).decode()
        with self.assertRaisesRegex(system.InvalidConfiguration, "private Service address"):
            system.check_horde_network_secret(encoded, "hamster-system")
        invalid = copy.deepcopy(encoded)
        invalid["network.toml"] = base64.b64encode(
            files["network.toml"].replace('bind = "@POD_IP@"', 'bind = "0.0.0.0"').encode()
        ).decode()
        with self.assertRaisesRegex(system.InvalidConfiguration, "Pod IP"):
            system.check_horde_network_secret(invalid, "hamster-system")

    def test_ax_checks_running_images_against_lock(self):
        stack, images = configured()

        def cluster_result(*args, output=True):
            if "deployment" in args:
                name = args[args.index("deployment") + 1]
                pin = {"ax-controller": "controller_image", "ax-server": "server_image",
                       "horde-ax": "worker_image"}[name]
                return json.dumps({"status": {"availableReplicas": 1}, "spec": {"template": {
                    "spec": {"containers": [{"image": images["ax"][pin]}]}}}})
            return json.dumps({"spec": {"type": "ClusterIP"}})

        with patch.object(system, "run", side_effect=cluster_result):
            system.check_ax(stack, images)
            changed = copy.deepcopy(images)
            changed["ax"]["controller_image"] = f"registry.example.test/other@sha256:{'1' * 64}"
            with self.assertRaisesRegex(system.InvalidConfiguration, "AX controller image"):
                system.check_ax(stack, changed)

    def test_auth_canary_requires_401_on_protected_route(self):
        class Forward:
            def poll(self):
                return None

            def terminate(self):
                pass

            def wait(self, timeout=None):
                return 0

        with patch.object(system.subprocess, "Popen", return_value=Forward()):
            with patch.object(system, "urlopen", side_effect=HTTPError(
                    "http://127.0.0.1/", 401, "Unauthorized", {}, None)):
                system.check_anonymous_rejection("test", "hamster-system", "adam", 3000,
                                                 "/eve/v1/info")
            with patch.object(system, "urlopen", side_effect=HTTPError(
                    "http://127.0.0.1/", 404, "Not Found", {}, None)):
                with self.assertRaisesRegex(system.InvalidConfiguration, "expected 401"):
                    system.check_anonymous_rejection("test", "hamster-system", "adam", 3000,
                                                     "/eve/v1/info")

    def test_releases_targets_need_explicit_tenant_identities(self):
        target = {"projects": [{"tenant_id": "team", "project_id": "app",
                  "git_remote": "https://git.example.test/team/app.git",
                  "allowed_image_prefix": "us-central1-docker.pkg.dev/tenant/apps/",
                  "required_checks": [["cargo", "test"]],
                  "cloud_run": {"project": "tenant-project", "region": "us-central1",
                                "service": "app", "preview_service_prefix": "preview-app",
                                "health_url": "https://app.example.test/health",
                                "builder_service_account": "builder@tenant-project.iam.gserviceaccount.com",
                                "deployer_service_account": "deployer@tenant-project.iam.gserviceaccount.com",
                                "runtime_service_account": "runtime@tenant-project.iam.gserviceaccount.com",
                                "preview_runtime_service_account":
                                    "preview@tenant-project.iam.gserviceaccount.com"}}]}
        self.assertEqual(len(system.validate_releases_config(target)), 4)
        invalid = copy.deepcopy(target)
        invalid["projects"][0]["cloud_run"]["builder_service_account"] = ""
        with self.assertRaisesRegex(system.InvalidConfiguration, "builder_service_account"):
            system.validate_releases_config(invalid)
        invalid = copy.deepcopy(target)
        invalid["projects"].append(copy.deepcopy(invalid["projects"][0]))
        with self.assertRaisesRegex(system.InvalidConfiguration, "unique"):
            system.validate_releases_config(invalid)

    def test_examples_fail_closed(self):
        stack = json.loads((ROOT / "stack.example.json").read_text())
        images = json.loads((ROOT / "images.lock.example.json").read_text())
        with self.assertRaisesRegex(system.InvalidConfiguration, "cluster.gcp_project"):
            system.validate(stack, images)

    def test_private_dependencies_and_oidc_required(self):
        stack, images = configured()
        self.assertEqual(len(system.validate(stack, images)["components"]), 5)
        unreviewed_patch = copy.deepcopy(images)
        unreviewed_patch["ax"]["controller_patch_sha256"] = "0" * 64
        with self.assertRaisesRegex(system.InvalidConfiguration, "AX controller patch"):
            system.validate(stack, unreviewed_patch)
        for mutation, message in (
            (lambda s: s["public_adam"].update(full_conversation_host_ready=False), "conversational"),
            (lambda s: s["public_adam"].update(invited_subjects=[]), "OIDC subjects"),
            (lambda s: s["dependencies"]["walgit"].update(service=""), "walgit"),
        ):
            invalid = copy.deepcopy(stack)
            mutation(invalid)
            with self.assertRaisesRegex(system.InvalidConfiguration, message):
                system.validate(invalid, images)

    def test_rejects_mutable_images_and_bad_context(self):
        stack, images = configured()
        invalid = copy.deepcopy(images)
        invalid["components"]["adam"]["image"] = "registry.example.test/adam:latest"
        with self.assertRaisesRegex(system.InvalidConfiguration, "immutable OCI digest"):
            system.validate(stack, invalid)
        invalid = copy.deepcopy(stack)
        invalid["cluster"]["kube_context"] = "another-cluster"
        with self.assertRaisesRegex(system.InvalidConfiguration, "kube_context"):
            system.validate(invalid, images)

    @unittest.skipUnless(shutil.which("helm"), "Helm is unavailable")
    def test_chart_uses_private_services_and_only_adam_ingress(self):
        stack, images = configured()
        values = system.validate(stack, images)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "values.json"
            path.write_text(json.dumps(values))
            result = subprocess.run(["helm", "template", "test", str(ROOT / "charts/system"),
                                     "-f", str(path)], check=True, capture_output=True, text=True)
        manifest = result.stdout
        self.assertEqual(manifest.count("kind: StatefulSet"), 5)
        self.assertEqual(manifest.count("type: ClusterIP"), 7)
        self.assertEqual(manifest.count("kind: Ingress"), 1)
        self.assertIn("name: adam-runs", manifest)
        statefulsets = [item for item in yaml.safe_load_all(manifest)
                        if item and item["kind"] == "StatefulSet"]
        self.assertEqual({item["metadata"]["name"] for item in statefulsets},
                         {"adam", "horde", "releases", "signals", "walgit"})
        adam_set = next(item for item in statefulsets if item["metadata"]["name"] == "adam")
        horde_set = next(item for item in statefulsets if item["metadata"]["name"] == "horde")
        horde = next(container for container in
                     horde_set["spec"]["template"]["spec"]["containers"]
                     if container["name"] == "horde")
        probe = horde["readinessProbe"]["exec"]["command"]
        self.assertEqual(probe[:2], ["/bin/sh", "-ec"])
        self.assertIn("horde --data-dir /data/horde call project_list", probe[2])
        self.assertIn('"$POD_IP:7443"', probe[2])
        self.assertIn("-verify_hostname horde.hamster-system.svc.cluster.local", probe[2])
        self.assertIn("-verify_return_error", probe[2])
        self.assertIn("timeout 3 openssl", probe[2])
        subprocess.run(["sh", "-n"], input=probe[2], text=True, check=True)
        self.assertNotIn("tcpSocket", horde["readinessProbe"])
        self.assertEqual({container["name"] for container in
                          adam_set["spec"]["template"]["spec"]["containers"]},
                         {"adam", "adam-runs"})
        self.assertEqual({claim["metadata"]["name"] for claim in
                          adam_set["spec"]["volumeClaimTemplates"]}, {"data", "runs-data"})
        mounts = {container["name"]: container["volumeMounts"] for container in
                  adam_set["spec"]["template"]["spec"]["containers"]}
        self.assertEqual({mount["name"] for mount in mounts["adam"]}, {"data"})
        self.assertEqual(mounts["adam-runs"], [{"name": "runs-data", "mountPath": "/runs"}])
        self.assertEqual(sum(len(item["spec"]["volumeClaimTemplates"])
                             for item in statefulsets), 7)
        self.assertIn("secretName: releases-config", manifest)
        self.assertIn('iam.gke.io/gcp-service-account: "releases@hamster-test.iam.gserviceaccount.com"', manifest)
        self.assertIn("name: horde-bridge", manifest)
        self.assertIn("name: horde-bridge-ingress", manifest)
        self.assertIn("name: walgit", manifest)
        self.assertIn("iam.gke.io/gcp-service-account:", manifest)
        self.assertEqual(manifest.count('cloud.google.com/gke-nodepool: "system"'), 5)
        self.assertIn("kind: BackendConfig", manifest)
        self.assertIn('cloud.google.com/neg: \'{"ingress": true}\'', manifest)
        self.assertNotIn("kind: LoadBalancer", manifest)
        resources = [item for item in yaml.safe_load_all(manifest) if item]
        policy = next(item for item in resources if item["kind"] == "NetworkPolicy"
                      and item["metadata"]["name"] == "horde-bridge-ingress")
        adam_policy = next(item for item in resources if item["kind"] == "NetworkPolicy"
                           and item["metadata"]["name"] == "adam-ingress")
        self.assertEqual(adam_policy["spec"]["ingress"][1]["from"][0]["podSelector"]
                         ["matchLabels"]["app.kubernetes.io/name"], "signals")
        self.assertTrue(all(rule.get("from") for rule in policy["spec"]["ingress"]))
        control_sources = policy["spec"]["ingress"][0]["from"]
        self.assertEqual({source["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"]
                          for source in control_sources}, {"ax-system", "ate-system"})
        bridge_sources = policy["spec"]["ingress"][1]["from"]
        self.assertEqual({source["podSelector"]["matchLabels"]["app.kubernetes.io/name"]
                          for source in bridge_sources}, {"adam", "adam-runs"})
        releases_policy = next(item for item in resources if item["kind"] == "NetworkPolicy"
                               and item["metadata"]["name"] == "releases-ingress")
        self.assertEqual({source["podSelector"]["matchLabels"]["app.kubernetes.io/name"]
                          for source in releases_policy["spec"]["ingress"][0]["from"]},
                         {"adam", "adam-runs"})
        walgit_policy = next(item for item in resources if item["kind"] == "NetworkPolicy"
                              and item["metadata"]["name"] == "walgit-ingress")
        walgit_sources = walgit_policy["spec"]["ingress"][0]["from"]
        self.assertEqual({source["podSelector"]["matchLabels"].get("app.kubernetes.io/name")
                          for source in walgit_sources if "namespaceSelector" not in source},
                         {"adam", "adam-runs", "horde", "releases"})
        self.assertEqual({source["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"]
                          for source in walgit_sources if "namespaceSelector" in source},
                         {"ax-system", "ate-system"})

    def test_backup_covers_each_retained_product_volume(self):
        request = snapshot.manifest("hamster-system", "20260924120000")
        claims = {item["spec"]["source"]["persistentVolumeClaimName"]
                  for item in request["items"]}
        self.assertEqual(claims, set(snapshot.CLAIMS.values()))
        self.assertEqual(len(claims), 6)
        self.assertTrue(all(item["spec"]["volumeSnapshotClassName"] == "hamster-retain-pd"
                            for item in request["items"]))

    def test_cross_service_secrets_must_agree(self):
        stack, _ = configured()
        token = "t" * 32
        adam_key = base64.b64encode(bytes(range(32))).decode()
        horde_key = base64.b64encode(bytes(range(32, 64))).decode()
        grants = json.dumps([{"subject": "invited-subject", "tenant_id": "tenant",
                              "project_id": "project", "roles": ["reader", "approver"]}])
        envs = {
            "adam": {
                "ADAM_APP_ROOT": "/app",
                "ADAM_DB": "/data/adam.db",
                "ADAM_RUNS_API_URL": "http://127.0.0.1:8080",
                "ADAM_RUNS_AGENT_TOKEN": "a" * 32,
                "ADAM_RUNS_OIDC_ISSUER": "https://identity.example.test",
                "ADAM_RUNS_OIDC_AUDIENCE": "adam",
                "ADAM_RUNS_OIDC_JWKS_URL": "https://identity.example.test/jwks",
                "ADAM_RUNS_GRANTS_JSON": grants,
                "ANTHROPIC_API_KEY": "test-model-key",
            },
            "adam-runs": {
                "ADAM_RUNS_ACCEPTANCE_HMAC_KEY": adam_key,
                "ADAM_RUNS_OIDC_ISSUER": "https://identity.example.test",
                "ADAM_RUNS_OIDC_AUDIENCE": "adam",
                "ADAM_RUNS_OIDC_JWKS_URL": "https://identity.example.test/jwks",
                "ADAM_RUNS_DATABASE": "/runs/runs.db",
                "ADAM_RUNS_AGENT_TOKEN": "a" * 32,
                "ADAM_RUNS_GRANTS_JSON": grants,
                "ADAM_RUNS_HORDE_BRIDGE_URL": "http://horde-bridge.hamster-system.svc.cluster.local:8090",
                "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON": json.dumps({"project": token}),
                "ADAM_RUNS_RELEASES_API_TOKEN": "r" * 32,
                "ADAM_RUNS_RELEASES_API_URL": "http://releases.hamster-system.svc.cluster.local:8082",
            },
            "horde": {"HORDE_RUN_ATTESTATION_KEY": horde_key},
            "releases": {
                "RELEASES_ADAM_ACCEPTANCE_KEY": adam_key,
                "RELEASES_HORDE_ATTESTATION_KEY": horde_key,
                "RELEASES_CONFIG": "/etc/releases/config.json",
                "RELEASES_DB": "/var/lib/releases/releases.db",
                "RELEASES_BIND": "0.0.0.0:8082",
                "RELEASES_API_TOKEN": "r" * 32,
            },
            "signals": {"DATABASE_PATH": "/data/signals.sqlite"},
        }
        bridge_config = {"projects": [{"project_id": "project",
                                       "token_sha256": hashlib.sha256(token.encode()).hexdigest()}]}
        bridge = {"data": {"config.json": base64.b64encode(json.dumps(bridge_config).encode()).decode()}}
        system.check_secret_contract(stack, envs, bridge)
        partial = copy.deepcopy(envs)
        partial["adam-runs"]["ADAM_BROWSER_GOOGLE_CLIENT_ID"] = "web-client"
        with self.assertRaisesRegex(system.InvalidConfiguration, "disabled"):
            system.check_secret_contract(stack, partial, bridge)
        invalid = copy.deepcopy(envs)
        invalid["releases"]["RELEASES_ADAM_ACCEPTANCE_KEY"] = horde_key
        with self.assertRaisesRegex(system.InvalidConfiguration, "acceptance keys differ"):
            system.check_secret_contract(stack, invalid, bridge)
        invalid = copy.deepcopy(envs)
        invalid["adam-runs"]["ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON"] = json.dumps({"project": "x" * 32})
        with self.assertRaisesRegex(system.InvalidConfiguration, "bridge token differs"):
            system.check_secret_contract(stack, invalid, bridge)
        invalid = copy.deepcopy(envs)
        invalid["adam-runs"]["ADAM_RUNS_RELEASES_API_TOKEN"] = "x" * 32
        with self.assertRaisesRegex(system.InvalidConfiguration, "API tokens differ"):
            system.check_secret_contract(stack, invalid, bridge)
        invalid = copy.deepcopy(envs)
        invalid["adam-runs"]["ADAM_RUNS_GRANTS_JSON"] = "[]"
        invalid["adam"]["ADAM_RUNS_GRANTS_JSON"] = "[]"
        with self.assertRaisesRegex(system.InvalidConfiguration, "explicit subject"):
            system.check_secret_contract(stack, invalid, bridge)
        signals_tokens = json.dumps([{"tenant_id": "tenant", "project_id": "project",
                                      "token": "s" * 32}])
        intent_policy = {"tenant_id": "tenant", "project_id": "project",
                         "policy_id": "repair", "kind": "run", "repo": "/repos/project"}
        envs["signals"].update({
            "ADAM_INTENTS_BASE_URL": "http://adam-runs.hamster-system.svc.cluster.local:8080",
            "ADAM_PROJECT_TOKENS_JSON": signals_tokens,
            "POLICY_JSON": json.dumps({"dispatch_rules": [intent_policy]}),
        })
        envs["adam-runs"].update({
            "ADAM_RUNS_SIGNALS_PROJECT_TOKENS_JSON": signals_tokens,
            "ADAM_RUNS_ACTION_POLICIES_JSON": json.dumps([intent_policy]),
        })
        system.check_secret_contract(stack, envs, bridge)
        invalid = copy.deepcopy(envs)
        invalid["signals"]["ADAM_PROJECT_TOKENS_JSON"] = json.dumps([
            {"tenant_id": "tenant", "project_id": "project", "token": "x" * 32}])
        with self.assertRaisesRegex(system.InvalidConfiguration, "intent tokens differ"):
            system.check_secret_contract(stack, invalid, bridge)

    def test_walgit_config_requires_private_oidc_gcs_and_bounded_cache(self):
        stack, _ = configured()
        dependency = stack["dependencies"]["walgit"]
        config = '''
[server]
listen = "0.0.0.0:8080"
[server.auth]
mode = "oidc"
anonymous_read = false
issuer = "https://identity.example.test"
allowed_emails = ["operator@example.test"]
[store]
backend = "gcs"
bucket = "hamster-test-walgit"
[cache]
dir = "/var/lib/walgit"
mode = "budget"
max_bytes = "20GiB"
'''
        system.check_walgit_config(config, dependency)
        with self.assertRaisesRegex(system.InvalidConfiguration, "80%"):
            system.check_walgit_config(config.replace("20GiB", "45GiB"), dependency)
        with self.assertRaisesRegex(system.InvalidConfiguration, "OIDC"):
            system.check_walgit_config(config.replace('mode = "oidc"', 'mode = "none"'), dependency)


if __name__ == "__main__":
    unittest.main()
