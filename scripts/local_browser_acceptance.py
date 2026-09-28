#!/usr/bin/env python3
"""Exercise scoped local browser sessions without exporting their credentials."""
import argparse
import http.cookiejar
import json
from pathlib import Path
import sys
import urllib.error
import urllib.request

sys.path.insert(0, str(Path(__file__).parent))
import local_stack


def origin(scope):
    if scope not in local_stack.BROWSER_HOSTS:
        raise ValueError('browser acceptance requires Foundry or Local')
    return f'http://{local_stack.BROWSER_HOSTS[scope]}:{local_stack.SCOPES[scope]}'


def cookie_sent(jar, url):
    request = urllib.request.Request(url)
    jar.add_cookie_header(request)
    return bool(request.get_header('Cookie'))


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def request(opener, url, method='GET', payload=None, headers=None):
    encoded = None if payload is None else json.dumps(payload).encode()
    message = urllib.request.Request(url, data=encoded, method=method,
        headers={'Content-Type': 'application/json', **(headers or {})})
    try:
        with opener.open(message, timeout=15) as response:
            body = response.read(65537)
            if len(body) > 65536:
                raise ValueError('browser acceptance response exceeds limit')
            return response.status, json.loads(body) if body else {}
    except urllib.error.HTTPError as error:
        return error.code, {}


def probe(state, scope):
    credentials = json.loads((state / 'credentials.json').read_text())
    if credentials.get('scope') != scope:
        raise ValueError('browser acceptance state scope mismatch')
    jar = http.cookiejar.CookieJar()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),
        urllib.request.HTTPCookieProcessor(jar), NoRedirect)
    own = origin(scope)
    other = origin('local' if scope == 'foundry' else 'foundry')
    checks = {}
    code, _ = request(opener, own + '/auth/session')
    checks['anonymous_denied'] = code == 401
    code, session = request(opener, own + '/auth/login', 'POST',
        {'token': credentials['human']}, {'Origin': own})
    checks['login_succeeded'] = code == 200 and bool(session.get('csrf_token'))
    checks['host_only_cookie'] = bool(list(jar)) and all(
        not cookie.domain_specified and cookie.has_nonstandard_attr('HttpOnly')
        for cookie in jar)
    retained = urllib.request.Request(own + '/auth/session')
    jar.add_cookie_header(retained)
    revoked_cookie = retained.get_header('Cookie', '')
    code, identity = request(opener, own + '/auth/session')
    checks['session_succeeded'] = code == 200 and identity.get('subject') == scope + '-operator'
    checks['cookie_withheld_from_other_installation'] = not cookie_sent(jar, other + '/auth/session')
    checks['cookie_withheld_from_previews'] = all(not cookie_sent(jar,
        f'http://127.0.0.1:{port}/') for port in (17330, 17430, 17431, 17432))
    code, _ = request(opener, other + '/auth/session')
    checks['other_installation_denied'] = code == 401
    code, _ = request(opener, own + '/auth/logout', 'POST', headers={'Origin': own})
    checks['missing_csrf_denied'] = code in (401, 403)
    code, _ = request(opener, own + '/auth/logout', 'POST',
        headers={'Origin': other, 'X-Adam-CSRF': session.get('csrf_token', '')})
    checks['cross_origin_denied'] = code in (401, 403)
    code, _ = request(opener, own + '/auth/logout', 'POST',
        headers={'Origin': own, 'X-Adam-CSRF': session.get('csrf_token', '')})
    checks['logout_succeeded'] = code == 200
    code, _ = request(opener, own + '/auth/session', headers={'Cookie': revoked_cookie})
    checks['revoked_session_denied'] = bool(revoked_cookie) and code == 401
    result = {'schema_version': 1, 'scope': scope, 'origin': own,
        'checks': checks, 'verified': all(checks.values())}
    local_stack.write_private(state / 'browser-isolation-probe.json', result)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--state', type=Path, required=True)
    parser.add_argument('--scope', choices=('foundry', 'local'), required=True)
    args = parser.parse_args()
    result = probe(args.state.resolve(), args.scope)
    print(json.dumps(result, indent=2))
    return 0 if result['verified'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
