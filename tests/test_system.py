import copy
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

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
                             "kube_context": "gke_hamster-test_us-central1-a_system-test"})
    stack["public_adam"].update({
        "enabled": True, "full_conversation_host_ready": True,
        "host": "adam.example.test", "tls_secret": "adam-tls",
        "oidc_issuer": "https://identity.example.test", "oidc_audience": "adam",
        "allowed_emails": ["operator@example.test"],
    })
    stack["dependencies"]["walgit"].update({"namespace": "source", "service": "walgit"})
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
        self.assertEqual(manifest.count("kind: StatefulSet"), 5)
        self.assertEqual(manifest.count("type: ClusterIP"), 6)
        self.assertEqual(manifest.count("kind: Ingress"), 1)
        self.assertIn("name: adam-runs", manifest)
        self.assertIn("secretName: releases-config", manifest)
        self.assertIn("name: horde-bridge", manifest)
        self.assertIn("name: horde-bridge-ingress", manifest)
        self.assertNotIn("kind: LoadBalancer", manifest)

    def test_backup_covers_each_retained_product_volume(self):
        request = snapshot.manifest("hamster-system", "20260924120000")
        claims = {item["spec"]["source"]["persistentVolumeClaimName"]
                  for item in request["items"]}
        self.assertEqual(claims, {f"data-{name}-0" for name in system.COMPONENTS})
        self.assertTrue(all(item["spec"]["volumeSnapshotClassName"] == "hamster-retain-pd"
                            for item in request["items"]))


if __name__ == "__main__":
    unittest.main()
