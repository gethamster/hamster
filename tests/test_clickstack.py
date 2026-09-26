"""Render contract for the private, explicitly enabled ClickStack operator canary."""
import copy
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[1]
CHART = ROOT / "charts/clickstack"


@unittest.skipUnless(shutil.which("helm"), "helm is required for render checks")
class ClickStackChartTests(unittest.TestCase):
    def values(self):
        return yaml.safe_load((CHART / "values.example.yaml").read_text())

    def render(self, values=None, ok=True):
        with tempfile.TemporaryDirectory() as directory:
            args = ["helm", "template", "clickstack", str(CHART), "--namespace", "hamster-observability"]
            if values is not None:
                path = Path(directory) / "values.yaml"
                path.write_text(yaml.safe_dump(values))
                args += ["-f", str(path)]
            result = subprocess.run(args, capture_output=True, text=True)
            if ok:
                self.assertEqual(result.returncode, 0, result.stderr)
                return [doc for doc in yaml.safe_load_all(result.stdout) if doc]
            self.assertNotEqual(result.returncode, 0)
            return result.stderr

    def test_disabled_by_default(self):
        self.assertEqual(self.render(), [])

    def test_enabled_requires_secret_references_and_digest_pins(self):
        original = self.values()
        for key in ("envSecret", "configSecret", "mongoSecret", "appImage", "mongoImage"):
            values = copy.deepcopy(original)
            values[key] = ""
            with self.subTest(key=key):
                self.render(values, ok=False)
        for key in ("appImage", "mongoImage"):
            values = copy.deepcopy(original)
            values[key] = "mongo:latest"
            self.assertIn("digest", self.render(values, ok=False))

    def test_rejects_inline_credentials_and_nonloopback_frontend(self):
        for settings in ({"password": "inline-forbidden"}, {"frontendUrl": "https://public.example.test"}):
            values = self.values()
            values.update(settings)
            self.render(values, ok=False)

    def test_private_resources_and_secret_only_configuration(self):
        values = self.values()
        docs = self.render(values)
        self.assertEqual(sorted(d["kind"] for d in docs), ["Deployment", "Deployment", "NetworkPolicy", "NetworkPolicy", "Service", "Service"])
        services = [d for d in docs if d["kind"] == "Service"]
        self.assertTrue(all(d["spec"]["type"] == "ClusterIP" for d in services))
        app = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == "clickstack")
        pod = app["spec"]["template"]["spec"]
        self.assertFalse(pod["automountServiceAccountToken"])
        container = pod["containers"][0]
        self.assertEqual(container["image"], values["appImage"])
        self.assertNotIn("envFrom", container)
        env = {item["name"]: item for item in container["env"]}
        for key, secret_key in (("DEFAULT_CONNECTIONS", "connections.json"), ("DEFAULT_SOURCES", "sources.json")):
            self.assertEqual(env[key]["valueFrom"]["secretKeyRef"], {"name": values["configSecret"], "key": secret_key})
        self.assertEqual(env["MONGO_URI"]["valueFrom"]["secretKeyRef"], {"name": values["envSecret"], "key": "MONGO_URI"})
        self.assertEqual(env["EXPRESS_SESSION_SECRET"]["valueFrom"]["secretKeyRef"], {"name": values["envSecret"], "key": "EXPRESS_SESSION_SECRET"})
        for key in ("FRONTEND_URL", "HYPERDX_APP_URL"):
            self.assertEqual(env[key]["value"], "http://localhost:3000")
        self.assertEqual(env["USAGE_STATS_ENABLED"]["value"], "false")
        self.assertEqual(env["OTEL_SDK_DISABLED"]["value"], "true")
        self.assertEqual({p["containerPort"] for p in container["ports"]}, {3000, 8000})
        mongo = next(d for d in docs if d["kind"] == "Deployment" and d["metadata"]["name"] == "clickstack-mongo")
        self.assertEqual(mongo["spec"]["template"]["spec"]["volumes"], [{"name": "data", "emptyDir": {"sizeLimit": "2Gi"}}])
        self.assertEqual(mongo["spec"]["template"]["spec"]["containers"][0]["image"], values["mongoImage"])
        self.assertEqual(mongo["spec"]["template"]["spec"]["containers"][0]["args"], ["--wiredTigerCacheSizeGB", "0.25"])
        self.assertNotIn("Secret", {d["kind"] for d in docs})

    def test_dns_service_allowance_is_optional_and_exact(self):
        values = self.values()
        values["dnsServiceIp"] = "10.96.0.10"
        docs = self.render(values)
        policy = next(d for d in docs if d["kind"] == "NetworkPolicy" and d["metadata"]["name"] == "clickstack")
        dns = next(rule for rule in policy["spec"]["egress"] if any("ipBlock" in peer for peer in rule["to"]))
        self.assertEqual(dns["to"], [{"ipBlock": {"cidr": "10.96.0.10/32"}}])
        self.assertEqual(dns["ports"], [{"protocol": "UDP", "port": 53}, {"protocol": "TCP", "port": 53}])
        for address in ("0.0.0.0/0", "10.96.0.10/24", "999.96.0.10", "dns.example.test"):
            values["dnsServiceIp"] = address
            self.render(values, ok=False)

    def test_network_policy_separates_operator_app_and_mongo(self):
        docs = self.render(self.values())
        policies = {d["metadata"]["name"]: d["spec"] for d in docs if d["kind"] == "NetworkPolicy"}
        app = policies["clickstack"]
        self.assertEqual(app["policyTypes"], ["Ingress", "Egress"])
        self.assertEqual(app["ingress"][0]["from"], [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "hamster-system"}}, "podSelector": {"matchLabels": {"hamster.system/clickstack-operator": "true"}}}])
        clickhouse = next(rule for rule in app["egress"] if rule["ports"][0]["port"] == 8123)
        self.assertEqual(clickhouse["to"], [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "hamster-observability"}}, "podSelector": {"matchLabels": {"app.kubernetes.io/name": "clickhouse"}}}])
        mongo = policies["clickstack-mongo"]
        self.assertEqual(mongo["egress"], [])
        self.assertEqual(mongo["ingress"][0]["ports"], [{"protocol": "TCP", "port": 27017}])
        self.assertEqual(mongo["ingress"][0]["from"], [{"podSelector": {"matchLabels": {"app.kubernetes.io/name": "clickstack", "app.kubernetes.io/instance": "clickstack"}}}])


if __name__ == "__main__":
    unittest.main()
