import unittest
from check_modules import services, check_loopback


class FoundationsBoundary(unittest.TestCase):
    def test_initialization_has_no_network_and_registry_is_scoped(self):
        resources = services("foundations")
        self.assertEqual(resources["init-data"]["network_mode"], "none")
        self.assertEqual(resources["registry"]["networks"], ["execution", "deployment"])
        self.assertNotIn("ports", resources["rustfs"])
        self.assertTrue(next(m for m in resources["walgit"]["volumes"] if m["target"] == "/config/walgit.toml")["read_only"])
        check_loopback(self, resources)

    def test_studio_candidate_keeps_ports_private(self):
        check_loopback(self, services("foundations", "studio-candidate"))
