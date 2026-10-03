import unittest
from check_modules import services, check_loopback


class SandboxesBoundary(unittest.TestCase):
    def test_execution_and_deployment_storage_are_separate(self):
        resources = services("sandboxes")
        execution = resources["sandbox-docker"]
        deployment = resources["deploy-docker"]
        self.assertEqual(execution["networks"], ["execution"])
        self.assertEqual(deployment["networks"], ["deployment"])
        self.assertTrue(execution["privileged"])
        self.assertTrue(deployment["privileged"])
        self.assertNotEqual(execution["volumes"][0]["source"], deployment["volumes"][0]["source"])
        self.assertNotIn("workspaces", [m["source"] for m in deployment["volumes"]])
        check_loopback(self, resources)
