import unittest
from check_modules import services, check_loopback


class DeliveryBoundary(unittest.TestCase):
    def test_admission_and_exporter_are_restricted(self):
        resources = services("delivery")
        for name in ("registry-admission", "deliver-observations"):
            service = resources[name]
            self.assertTrue(service["read_only"])
            self.assertEqual(service["cap_drop"], ["ALL"])
            self.assertNotIn("ports", service)
        for name in ("deliver-bridge", "deliver-setup"):
            for mount in resources[name]["volumes"]:
                if mount["type"] == "bind":
                    self.assertTrue(mount["read_only"])
        check_loopback(self, resources)

    def test_studio_candidate_keeps_ports_private(self):
        check_loopback(self, services("delivery", "studio-candidate"))
