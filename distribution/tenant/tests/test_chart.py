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
        'tenantId': 'tenant-a', 'publicOrigin': 'https://tenant-a.tryhamster.dev',
        'images': {key: f'registry.invalid/{key}@sha256:{digest}' for key in ('studio', 'agent', 'nginx')},
        'native': {'sandboxEndpoint': 'https://sandbox-access.internal.example.com',
                   'applicationRevision': f'source:{digest}', 'deploymentId': f'build:{"b" * 32}',
                   'workloadTemplateVersion': '1', 'guestImage': f'registry.invalid/guest@sha256:{digest}'}
    }


def render(config):
    with tempfile.TemporaryDirectory() as temporary:
        source = Path(temporary) / 'values.json'
        source.write_text(json.dumps(config))
        return subprocess.run(['helm', 'template', 'tenant', str(CHART), '--namespace', 'team-tenant-a', '-f', str(source)],
                              text=True, capture_output=True)


class TenantChart(unittest.TestCase):
    def test_profile_has_no_host_access_or_legacy_node_pool_assumption(self):
        result = render(values())
        self.assertEqual(result.returncode, 0, result.stderr)
        for forbidden in ('hostPath:', 'hostNetwork:', 'privileged: true', 'nodeSelector:', 'kind: Ingress'):
            self.assertNotIn(forbidden, result.stdout)
        self.assertEqual(result.stdout.count('automountServiceAccountToken: false'), 3)
        self.assertEqual(result.stdout.count('readOnlyRootFilesystem: true'), 7)
        self.assertIn('SYSTEM_AGENT_SANDBOX_BACKEND, value: openshell', result.stdout)
        self.assertIn('kind: StatefulSet', result.stdout)
        self.assertIn('mountPath: /data', result.stdout)
        self.assertIn('SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION', result.stdout)
        self.assertIn('location ^~ /internal', result.stdout)
        self.assertIn('ssl_protocols TLSv1.2 TLSv1.3', result.stdout)

    def test_sandbox_endpoint_is_required_and_reaches_every_client(self):
        config = values()
        del config['native']['sandboxEndpoint']
        result = render(config)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('native.sandboxEndpoint is required', result.stderr)
        result = render(values())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count('https://sandbox-access.internal.example.com'), 3)

    def test_runtime_identity_is_private_and_cannot_read_studio_credentials(self):
        result = render(values())
        self.assertEqual(result.returncode, 0, result.stderr)
        native = result.stdout.split('kind: StatefulSet', 2)[1]
        for required in ('name: "native-env"', 'key: runtime.json', 'key: runtime.secret',
                         'key: api.secret', 'chmod 600 /target/*', 'medium: Memory',
                         'value: /run/system-identity/runtime.json'):
            self.assertIn(required, native)
        for forbidden in ('studio-env', 'studio.json', 'studio.secret', 'exchange.secret',
                          'service-key.json', 'SYSTEM_AGENT_OPENSHELL_TOKEN'):
            self.assertNotIn(forbidden, native)

    def test_owner_places_through_sandbox_access_with_its_own_principal(self):
        result = render(values())
        self.assertEqual(result.returncode, 0, result.stderr)
        owner = result.stdout.split('kind: StatefulSet\nmetadata:\n  name: minion-owner', 1)[1]
        for required in ('key: sandbox-owner.json', 'value: /run/system-identity/sandbox-owner.json',
                         '- --sandbox-access', '/etc/owner-policies/thread-minion.yaml', 'medium: Memory',
                         'minion-owner.team-tenant-a.svc.cluster.local:8082/',
                         # Longer than the 45 seconds the owner waits for hosted model calls on a stop.
                         'terminationGracePeriodSeconds: 60'):
            self.assertIn(required, owner)
        for forbidden in ('studio.json', 'runtime.json', 'service-key.json', 'tls.key', 'STUDIO_CODING'):
            self.assertNotIn(forbidden, owner)
        self.assertIn('STUDIO_SANDBOX_ACCESS_URL', result.stdout)
        self.assertNotIn('STUDIO_CODING', result.stdout)

    def test_mutable_images_and_missing_template_revision_are_rejected(self):
        config = values()
        config['images']['agent'] = 'registry.invalid/agent:latest'
        self.assertNotEqual(render(config).returncode, 0)
        config = values()
        config['native']['workloadTemplateVersion'] = ''
        self.assertNotEqual(render(config).returncode, 0)

    def test_dual_runtime_wires_operator_pins_and_owner_policies(self):
        config = values()
        config['native'].update(dockerGuestImage='registry.invalid/docker@sha256:' + 'c' * 64,
                                dockerWorkloadTemplate='system-agent', dockerWorkloadTemplateVersion='2')
        result = render(config)
        self.assertEqual(result.returncode, 0, result.stderr)
        for field in ('SYSTEM_AGENT_OPENSHELL_DOCKER_IMAGE', 'SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE',
                      'SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE_VERSION', 'SYSTEM_SANDBOX_RUNTIME_MODE, value: dual',
                      '--standard-policy', '--standard-workspace-policy'):
            self.assertIn(field, result.stdout)
        legacy = render(values()).stdout
        self.assertNotIn('SYSTEM_AGENT_OPENSHELL_DOCKER_', legacy)
        self.assertNotIn('--standard-policy', legacy)

    def test_docker_pins_are_all_or_nothing_and_immutable(self):
        for fields in ({'dockerGuestImage': 'registry.invalid/docker@sha256:' + 'c' * 64},
                       {'dockerWorkloadTemplate': 'system-agent', 'dockerWorkloadTemplateVersion': '2'},
                       {'dockerGuestImage': 'registry.invalid/docker:latest', 'dockerWorkloadTemplate': 'system-agent', 'dockerWorkloadTemplateVersion': '2'}):
            config = values()
            config['native'].update(fields)
            self.assertNotEqual(render(config).returncode, 0)

    def test_optional_issuer_ca_preserves_required_identity_subsets(self):
        result = render(values())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count('items: [{key: issuer-ca.pem, path: issuer-ca.pem}]'), 3)
        self.assertEqual(result.stdout.count('optional: true'), 3)
        self.assertEqual(result.stdout.count('cp -L /issuer-ca-source/issuer-ca.pem /target/issuer-ca.pem'), 3)

    def test_profile_cannot_enable_public_http(self):
        config = values()
        config['publicOrigin'] = 'http://tenant-a.tryhamster.dev'
        self.assertNotEqual(render(config).returncode, 0)


if __name__ == '__main__':
    unittest.main()
