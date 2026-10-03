import unittest
from check_modules import services, check_loopback


class SignalsBoundary(unittest.TestCase):
    def test_dedicated_telemetry_dependencies_remain_private(self):
        resources = services("signals")
        self.assertEqual(resources["signals"]["depends_on"]["clickhouse"]["condition"], "service_healthy")
        self.assertEqual(resources["clickstack"]["environment"]["MONGO_URI"], "mongodb://mongo:27017/hyperdx")
        self.assertNotIn("ports", resources["mongo"])
        self.assertEqual(resources["mongo"]["volumes"][0]["source"], "mongo-data")
        check_loopback(self, resources)

    def test_studio_candidate_keeps_ports_private(self):
        check_loopback(self, services("signals", "studio-candidate"))
