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
        "allowed_emails": ["operator@example.test"],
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
    stack["components"]["horde"]["port"] = 8081
    stack["components"]["releases"]["config_secret"] = "releases-config"
    for name in ("runner_image", "controller_image", "server_image", "worker_image"):
        images["ax"][name] = f"registry.example.test/{name}@sha256:{'c' * 64}"
    images["bridge"] = {"image": f"registry.example.test/bridge@sha256:{'f' * 64}",
                        "source_revision": "f" * 40,
                        "horde_image": images["components"]["horde"]["image"]}
    stack["bridge"]["config_secret"] = "bridge-config"
    return stack, images


class ConfigurationTests(unittest.TestCase):
    def test_examples_fail_closed(self):
        stack = json.loads((ROOT / "stack.example.json").read_text())
        images = json.loads((ROOT / "images.lock.example.json").read_text())
        with self.assertRaisesRegex(system.InvalidConfiguration, "cluster.gcp_project"):
            system.validate(stack, images)

    def test_private_dependencies_and_oidc_required(self):
        stack, images = configured()
        self.assertEqual(len(system.validate(stack, images)["components"]), 5)
        for mutation, message in (
            (lambda s: s["public_adam"].update(full_conversation_host_ready=False), "conversational"),
            (lambda s: s["public_adam"].update(allowed_emails=[]), "allowed email"),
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
        self.assertEqual(manifest.count("kind: StatefulSet"), 6)
        self.assertEqual(manifest.count("type: ClusterIP"), 7)
        self.assertEqual(manifest.count("kind: Ingress"), 1)
        self.assertIn("name: adam-runs", manifest)
        self.assertIn("secretName: releases-config", manifest)
        self.assertIn("name: horde-bridge", manifest)
        self.assertIn("name: horde-bridge-ingress", manifest)
        self.assertIn("name: walgit", manifest)
        self.assertIn("iam.gke.io/gcp-service-account:", manifest)
        self.assertEqual(manifest.count('cloud.google.com/gke-nodepool: "system"'), 6)
        self.assertIn("kind: BackendConfig", manifest)
        self.assertIn('cloud.google.com/neg: \'{"ingress": true}\'', manifest)
        self.assertNotIn("kind: LoadBalancer", manifest)
        resources = [item for item in yaml.safe_load_all(manifest) if item]
        policy = next(item for item in resources if item["kind"] == "NetworkPolicy"
                      and item["metadata"]["name"] == "horde-bridge-ingress")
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
        self.assertEqual(claims, {f"data-{name}-0" for name in system.COMPONENTS})
        self.assertTrue(all(item["spec"]["volumeSnapshotClassName"] == "hamster-retain-pd"
                            for item in request["items"]))

    def test_cross_service_secrets_must_agree(self):
        stack, _ = configured()
        token = "t" * 32
        adam_key = base64.b64encode(bytes(range(32))).decode()
        horde_key = base64.b64encode(bytes(range(32, 64))).decode()
        envs = {
            "adam-runs": {
                "ADAM_RUNS_ACCEPTANCE_HMAC_KEY": adam_key,
                "ADAM_RUNS_OIDC_ISSUER": "https://identity.example.test",
                "ADAM_RUNS_OIDC_AUDIENCE": "adam",
                "ADAM_RUNS_OIDC_JWKS_URL": "https://identity.example.test/jwks",
                "ADAM_RUNS_DATABASE": "/data/runs.db",
                "ADAM_RUNS_HORDE_BRIDGE_URL": "http://horde-bridge.hamster-system.svc.cluster.local:8090",
                "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON": json.dumps({"project": token}),
                "ADAM_RELEASES_API_TOKEN": "r" * 32,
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
        invalid = copy.deepcopy(envs)
        invalid["releases"]["RELEASES_ADAM_ACCEPTANCE_KEY"] = horde_key
        with self.assertRaisesRegex(system.InvalidConfiguration, "acceptance keys differ"):
            system.check_secret_contract(stack, invalid, bridge)
        invalid = copy.deepcopy(envs)
        invalid["adam-runs"]["ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON"] = json.dumps({"project": "x" * 32})
        with self.assertRaisesRegex(system.InvalidConfiguration, "bridge token differs"):
            system.check_secret_contract(stack, invalid, bridge)
        invalid = copy.deepcopy(envs)
        invalid["adam-runs"]["ADAM_RELEASES_API_TOKEN"] = "x" * 32
        with self.assertRaisesRegex(system.InvalidConfiguration, "API tokens differ"):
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
