"""The certificate bootstrap creates only closed network resources."""
import copy
from contextlib import redirect_stdout, redirect_stderr
import importlib.util
import json
import io
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
SPEC = importlib.util.spec_from_file_location("adam_edge", ROOT / "scripts/adam_edge.py")
edge = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(edge)


def stack():
    return {"cluster": {"gcp_project": "horde-fleet", "name": "horde-workers",
            "zone": "us-central1-a", "namespace": "hamster-system",
            "kube_context": "gke_horde-fleet_us-central1-a_horde-workers"},
            "public_adam": {"host": "adam.example.test", "managed_certificate_name": "adam-public",
                            "static_ip_name": "adam-public", "tls_secret": ""}}


class BootstrapTests(unittest.TestCase):
    def test_render_is_exact_network_only_and_closed(self):
        resources = edge.render(stack())["items"]
        self.assertEqual([r["kind"] for r in resources], ["ManagedCertificate", "Ingress", "BackendConfig", "Service"])
        for resource in resources:
            metadata = resource["metadata"]
            self.assertEqual(metadata["namespace"], "hamster-system")
            self.assertEqual(metadata["labels"]["app.kubernetes.io/managed-by"], "Helm")
            self.assertEqual(metadata["annotations"]["meta.helm.sh/release-name"], "hamster-system")
            self.assertEqual(metadata["annotations"]["meta.helm.sh/release-namespace"], "hamster-system")
        certificate, ingress, backend, service = resources
        self.assertEqual(certificate["spec"], {"domains": ["adam.example.test"]})
        self.assertEqual(ingress["metadata"]["name"], "adam")
        self.assertEqual(ingress["metadata"]["annotations"]["kubernetes.io/ingress.class"], "gce")
        self.assertEqual(ingress["metadata"]["annotations"]["kubernetes.io/ingress.global-static-ip-name"], "adam-public")
        self.assertEqual(service["spec"]["selector"], {"hamster.system/adam-edge-bootstrap": "closed"})
        self.assertEqual(service["spec"]["type"], "ClusterIP")
        self.assertEqual(service["spec"]["ports"], [{"name": "http", "port": 3000, "targetPort": "http", "protocol": "TCP"}])
        self.assertEqual(service["metadata"]["annotations"]["cloud.google.com/neg"], '{"ingress": true}')
        self.assertEqual(service["metadata"]["annotations"]["cloud.google.com/backend-config"], '{"default": "adam-health"}')
        self.assertEqual(backend["spec"], {"timeoutSec": 3600, "healthCheck": {"type": "HTTP", "requestPath": "/", "port": 3000}})

    def test_rejects_wrong_context_namespace_names_and_certificate_mode(self):
        for section, key, value in [("cluster", "kube_context", "default"), ("cluster", "namespace", "other"),
                ("cluster", "gcp_project", ""), ("public_adam", "host", "127.0.0.1"),
                ("public_adam", "host", "-bad.example"), ("public_adam", "managed_certificate_name", ""),
                ("public_adam", "static_ip_name", ""), ("public_adam", "tls_secret", "live-tls")]:
            with self.subTest(key=key):
                invalid = stack(); invalid[section][key] = value
                with self.assertRaises(edge.system.InvalidConfiguration): edge.render(invalid)

    def test_prepare_checks_address_before_resource_reads_then_creates_only_missing(self):
        events = []
        def command(args, **kwargs):
            events.append((args, kwargs))
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")
        with patch.object(edge.system, "check_public_address", side_effect=lambda _: events.append("address"), create=True), patch.object(edge.subprocess, "run", side_effect=command):
            self.assertEqual(edge.prepare(stack()), 4)
        self.assertEqual(events[0], "address")
        self.assertEqual(len(events), 6)
        for args, _ in events[1:]:
            self.assertEqual(args[:5], ["kubectl", "--context", stack()["cluster"]["kube_context"], "-n", "hamster-system"])
        args, kwargs = events[-1]
        self.assertEqual(args[5:], ["create", "-f", "-"])
        self.assertEqual(json.loads(kwargs["input"]), edge.render(stack()))

    def test_idempotent_owned_resources_allow_controller_defaults(self):
        resources = copy.deepcopy(edge.render(stack())["items"])
        resources[-1]["spec"].update(clusterIP="10.0.0.1", clusterIPs=["10.0.0.1"], ipFamilies=["IPv4"], ipFamilyPolicy="SingleStack", sessionAffinity="None", internalTrafficPolicy="Cluster")
        for resource in resources: resource["status"] = {"controller": "assigned"}
        responses = [subprocess.CompletedProcess([], 0, json.dumps(r), "") for r in resources]
        with patch.object(edge.system, "check_public_address", create=True), patch.object(edge.subprocess, "run", side_effect=responses) as run:
            self.assertEqual(edge.prepare(stack()), 0)
        self.assertEqual(run.call_count, 4)

    def test_preexisting_unowned_changed_and_live_service_are_never_written(self):
        for kind in ("unowned", "host", "live-service", "affinity"):
            resources = copy.deepcopy(edge.render(stack())["items"])
            if kind == "unowned": resources[0]["metadata"]["annotations"].pop("meta.helm.sh/release-name")
            elif kind == "host": resources[1]["spec"]["rules"][0]["host"] = "other.example.test"
            elif kind == "affinity": resources[-1]["spec"]["sessionAffinity"] = "ClientIP"
            else: resources[-1]["spec"]["selector"] = {"app.kubernetes.io/name": "adam"}
            responses = [subprocess.CompletedProcess([], 0, json.dumps(r), "") for r in resources]
            with self.subTest(kind=kind), patch.object(edge.system, "check_public_address", create=True), patch.object(edge.subprocess, "run", side_effect=responses) as run:
                with self.assertRaises(edge.system.InvalidConfiguration): edge.prepare(stack())
                self.assertTrue(all("create" not in c.args[0] for c in run.call_args_list))

    def test_failure_and_bad_json_do_not_write(self):
        for response in (subprocess.CompletedProcess([], 1, "", "sensitive-error"), subprocess.CompletedProcess([], 0, "not-json", "")):
            with patch.object(edge.system, "check_public_address", create=True), patch.object(edge.subprocess, "run", return_value=response) as run:
                with self.assertRaises(edge.system.InvalidConfiguration) as err: edge.prepare(stack())
                self.assertNotIn("sensitive-error", str(err.exception)); self.assertEqual(run.call_count, 1)

    def test_address_failure_prevents_all_kubernetes_actions(self):
        with patch.object(edge.system, "check_public_address", side_effect=edge.system.InvalidConfiguration("DNS mismatch")), patch.object(edge.subprocess, "run") as run:
            with self.assertRaises(edge.system.InvalidConfiguration): edge.prepare(stack())
            run.assert_not_called()

    def test_partial_prepare_creates_only_missing_and_race_cannot_update(self):
        resources = edge.render(stack())["items"]
        reads = [subprocess.CompletedProcess([], 0, json.dumps(resources[0]), ""),
                 subprocess.CompletedProcess([], 0, "", ""),
                 subprocess.CompletedProcess([], 0, json.dumps(resources[2]), ""),
                 subprocess.CompletedProcess([], 0, json.dumps(resources[3]), "")]
        with patch.object(edge.system, "check_public_address"), patch.object(edge.subprocess, "run", side_effect=[*reads, subprocess.CompletedProcess([], 0, "", "")]) as run:
            self.assertEqual(edge.prepare(stack()), 1)
        created = json.loads(run.call_args.kwargs["input"])
        self.assertEqual([r["kind"] for r in created["items"]], ["Ingress"])
        with patch.object(edge.system, "check_public_address"), patch.object(edge.subprocess, "run", side_effect=[*reads, subprocess.CompletedProcess([], 1, "", "AlreadyExists")]):
            with self.assertRaises(edge.system.InvalidConfiguration): edge.prepare(stack())

    def test_malformed_resource_and_configuration_shapes_fail_closed(self):
        for section in ("cluster", "public_adam"):
            invalid = stack(); invalid[section] = []
            with self.assertRaises(edge.system.InvalidConfiguration): edge.render(invalid)
        desired = edge.render(stack())["items"][-1]
        for key, value in (("metadata", None), ("spec", None), ("kind", "Secret")):
            existing = copy.deepcopy(desired); existing[key] = value
            self.assertFalse(edge.identical_bootstrap(existing, desired))
        for key, value in (("clusterIP", "bad"), ("clusterIPs", []), ("clusterIPs", 1)):
            existing = copy.deepcopy(desired); existing["spec"][key] = value
            self.assertFalse(edge.identical_bootstrap(existing, desired))

    def test_cli_defaults_to_local_render_and_prepare_is_explicit(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "stack.json"; path.write_text(json.dumps(stack()))
            output = io.StringIO()
            with patch.object(sys, "argv", ["adam_edge.py", "--stack", str(path)]), redirect_stdout(output), patch.object(edge.system, "check_public_address") as address, patch.object(edge.subprocess, "run") as run:
                self.assertEqual(edge.main(), 0)
            address.assert_not_called(); run.assert_not_called()
            self.assertEqual(json.loads(output.getvalue()), edge.render(stack()))
            with patch.object(sys, "argv", ["adam_edge.py", "prepare", "--stack", str(path)]), redirect_stdout(io.StringIO()), patch.object(edge, "prepare", return_value=0) as prepare:
                self.assertEqual(edge.main(), 0)
            prepare.assert_called_once_with(stack())
            path.write_text('{}')
            with patch.object(sys, "argv", ["adam_edge.py", "--stack", str(path)]), redirect_stderr(io.StringIO()):
                self.assertEqual(edge.main(), 1)


@unittest.skipUnless(shutil.which("helm"), "helm required")
class CertificateChartTests(unittest.TestCase):
    def render(self, public, fail=False):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "values.yaml"; path.write_text(yaml.safe_dump({"global": {"publicAdam": public}}))
            result = subprocess.run(["helm", "template", "hamster-system", str(ROOT / "charts/system"), "--namespace", "hamster-system", "-f", str(path)], capture_output=True, text=True)
            if fail: self.assertNotEqual(result.returncode, 0); return
            self.assertEqual(result.returncode, 0, result.stderr)
            return {d["kind"]: d for d in yaml.safe_load_all(result.stdout) if d}

    def test_managed_certificate_static_ip_and_gce_annotation(self):
        docs = self.render({"enabled": True, "host": "adam.example.test", "managedCertificateName": "adam-public", "staticIpName": "adam-public"})
        self.assertEqual(docs["ManagedCertificate"]["spec"], {"domains": ["adam.example.test"]})
        ingress = docs["Ingress"]
        self.assertNotIn("tls", ingress["spec"])
        self.assertEqual(ingress["metadata"]["annotations"]["kubernetes.io/ingress.class"], "gce")
        self.assertEqual(ingress["metadata"]["annotations"]["networking.gke.io/managed-certificates"], "adam-public")
        self.assertEqual(ingress["metadata"]["annotations"]["kubernetes.io/ingress.global-static-ip-name"], "adam-public")

    def test_public_backend_health_port_and_chat_timeout(self):
        result = subprocess.run(["helm", "template", "hamster-system", str(ROOT / "charts/system"),
            "--set", "global.publicAdam.enabled=true", "--set", "global.publicAdam.host=adam.example.test",
            "--set", "global.publicAdam.managedCertificateName=adam-public",
            "--set", "components.adam.port=3000", "--set", "components.adam.healthPath=/"],
            capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        backend = next(d for d in yaml.safe_load_all(result.stdout) if d and d["kind"] == "BackendConfig")
        self.assertEqual(backend["spec"], {"timeoutSec": 3600, "healthCheck": {"type": "HTTP", "requestPath": "/", "port": 3000}})

    def test_tls_secret_and_disabled_gate(self):
        docs = self.render({"enabled": True, "host": "adam.example.test", "tlsSecret": "adam-tls"})
        self.assertNotIn("ManagedCertificate", docs)
        self.assertEqual(docs["Ingress"]["spec"]["tls"][0]["secretName"], "adam-tls")
        self.assertNotIn("kubernetes.io/ingress.global-static-ip-name", docs["Ingress"]["metadata"]["annotations"])
        self.assertNotIn("Ingress", self.render({"enabled": False, "managedCertificateName": "adam-public"}))
        self.assertNotIn("ManagedCertificate", self.render({"enabled": False, "managedCertificateName": "adam-public"}))

    def test_certificate_modes_are_exclusive(self):
        for settings in ({}, {"tlsSecret": "adam-tls", "managedCertificateName": "adam-public"}):
            self.render({"enabled": True, "host": "adam.example.test", **settings}, fail=True)


if __name__ == "__main__": unittest.main()
