import unittest
from check_modules import services, check_loopback


class DiscoveryBoundary(unittest.TestCase):
    def test_runs_share_private_runtime_network(self):
        resources = services("discovery")
        self.assertEqual(resources["discover-runs"]["network_mode"], "service:discover")
        self.assertNotIn("ports", resources["discover-runs"])
        check_loopback(self, resources)

    def test_studio_candidate_keeps_ports_private(self):
        check_loopback(self, services("discovery", "studio-candidate"))
