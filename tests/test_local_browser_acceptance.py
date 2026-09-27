import http.cookiejar
import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location('local_browser_acceptance', Path(__file__).parents[1] / 'scripts/local_browser_acceptance.py')
browser = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(browser)


class BrowserIsolationTests(unittest.TestCase):
    def test_host_only_sessions_do_not_cross_installations_or_preview_hosts(self):
        jar = http.cookiejar.CookieJar()
        jar.set_cookie(http.cookiejar.Cookie(0, 'session', 'private', None, False,
            'foundry.localhost', False, False, '/', True, False, None, True,
            None, None, {'HttpOnly': None}, False))
        self.assertTrue(browser.cookie_sent(jar, 'http://foundry.localhost:17300/auth/session'))
        for url in ('http://local.localhost:17400/auth/session',
                    'http://127.0.0.1:17430/', 'http://127.0.0.1:17330/'):
            self.assertFalse(browser.cookie_sent(jar, url))

    def test_even_loopback_origins_must_match_the_scoped_hostname(self):
        self.assertEqual(browser.origin('foundry'), 'http://foundry.localhost:17300')
        self.assertEqual(browser.origin('local'), 'http://local.localhost:17400')
        with self.assertRaises(ValueError):
            browser.origin('cloud')


if __name__ == '__main__':
    unittest.main()
