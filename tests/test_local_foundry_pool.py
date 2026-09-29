"""Legacy entry points delegate setup without inspecting component state."""
import sys
from pathlib import Path
import unittest
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).parents[1] / 'scripts'))
import local_foundry_pool as pool

class DelegateTests(unittest.TestCase):
    def test_native_api_setup(self):
        with patch.object(pool.local_stack, 'native_setup', return_value={'ok': True}) as setup:
            self.assertEqual(pool.activate(Path('/private/state')), {'ok': True})
            setup.assert_called_once_with('foundry', Path('/private/state'), 'account-pool')
