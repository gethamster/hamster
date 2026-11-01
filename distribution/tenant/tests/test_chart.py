"""Render the tenant profile and check its deployment security contract."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

CHART = Path(__file__).resolve().parents[1]


def values():
    digest = 'a' * 64
    return {
        'tenantId': '1h31c', 'publicOrigin': 'https://1h31c.tryhamster.dev',
        'images': {key: f'registry.invalid/{key}@sha256:{digest}' for key in ('studio', 'agent', 'nginx')},
        'native': {'applicationRevision': f'source:{digest}', 'deploymentId': f'build:{"b" * 32}',
                   'workloadTemplateVersion': '1', 'guestImage': f'registry.invalid/guest@sha256:{digest}'}
    }


def render(config):
    with tempfile.TemporaryDirectory() as temporary:
        source = Path(temporary) / 'values.json'
        source.write_text(json.dumps(config))
        return subprocess.run(['helm', 'template', 'tenant', str(CHART), '--namespace', 'team-1h31c', '-f', str(source)],
                              text=True, capture_output=True)


class TenantChart(unittest.TestCase):
    def test_profile_has_no_host_access_or_legacy_node_pool_assumption(self):
        result = render(values())
        self.assertEqual(result.returncode, 0, result.stderr)
        for forbidden in ('hostPath:', 'hostNetwork:', 'privileged: true', 'nodeSelector:', 'kind: Ingress'):
            self.assertNotIn(forbidden, result.stdout)
        self.assertEqual(result.stdout.count('automountServiceAccountToken: false'), 2)
        self.assertEqual(result.stdout.count('readOnlyRootFilesystem: true'), 5)
        self.assertIn('SYSTEM_AGENT_SANDBOX_BACKEND, value: openshell', result.stdout)
        self.assertIn('kind: StatefulSet', result.stdout)
        self.assertIn('mountPath: /data', result.stdout)
        self.assertIn('SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION', result.stdout)
        self.assertIn('location ^~ /internal', result.stdout)
        self.assertIn('ssl_protocols TLSv1.2 TLSv1.3', result.stdout)
        # Studio serves System MCP at the public origin and forwards it to the System agent.
        self.assertIn('STUDIO_SYSTEM_AGENT_URL, value: "http://native-agent.team-1h31c.svc.cluster.local:8080/"', result.stdout)

    def test_runtime_identity_is_private_and_cannot_read_studio_credentials(self):
        result = render(values())
        self.assertEqual(result.returncode, 0, result.stderr)
        native = result.stdout.split('kind: StatefulSet', 1)[1]
        for required in ('name: "native-env"', 'key: runtime.json', 'key: runtime.secret',
                         'key: api.secret', 'chmod 600 /target/*', 'medium: Memory',
                         'value: /run/system-identity/runtime.json'):
            self.assertIn(required, native)
        for forbidden in ('studio-env', 'studio.json', 'studio.secret', 'exchange.secret',
                          'service-key.json', 'SYSTEM_AGENT_OPENSHELL_TOKEN'):
            self.assertNotIn(forbidden, native)

    def test_mutable_images_and_missing_template_revision_are_rejected(self):
        config = values()
        config['images']['agent'] = 'registry.invalid/agent:latest'
        self.assertNotEqual(render(config).returncode, 0)
        config = values()
        config['native']['workloadTemplateVersion'] = ''
        self.assertNotEqual(render(config).returncode, 0)

    def test_profile_cannot_enable_public_http(self):
        config = values()
        config['publicOrigin'] = 'http://1h31c.tryhamster.dev'
        self.assertNotEqual(render(config).returncode, 0)


if __name__ == '__main__':
    unittest.main()
