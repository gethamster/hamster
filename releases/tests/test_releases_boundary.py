import unittest
from check_modules import services, check_loopback


class ReleasesBoundary(unittest.TestCase):
    def test_promotion_uses_deployment_network_and_private_config(self):
        resources = services("releases")
        release = resources["release"]
        self.assertIn("deployment", release["networks"])
        self.assertNotIn("execution", release["networks"])
        self.assertEqual(release["depends_on"]["deploy-docker"]["condition"], "service_healthy")
        self.assertTrue(next(m for m in release["volumes"] if m["target"] == "/config/release.json")["read_only"])
        check_loopback(self, resources)

    def test_studio_candidate_keeps_ports_private(self):
        check_loopback(self, services("releases", "studio-candidate"))
