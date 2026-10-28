"""Loopback-only Anthropic transport inside OpenShell; never logs model bodies or credentials."""
import hmac
import http.server
import os
from pathlib import Path
import urllib.request
import urllib.error

TOKEN = Path('/sandbox/transport-token').read_text().strip()
assert len(TOKEN) >= 32
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass
    def do_POST(self):
        if self.path != '/v1/messages' or not hmac.compare_digest(self.headers.get('x-api-key', ''), TOKEN):
            self.send_error(403)
            return
        length = int(self.headers.get('content-length', '0'))
        if not 0 < length <= 8 * 1024 * 1024:
            self.send_error(413)
            return
        headers = {'Content-Type': 'application/json',
                   'x-api-key': os.environ['ANTHROPIC_API_KEY'],
                   'anthropic-version': self.headers.get('anthropic-version', '2023-06-01')}
        if self.headers.get('anthropic-beta'):
            headers['anthropic-beta'] = self.headers['anthropic-beta']
        request = urllib.request.Request('https://api.anthropic.com/v1/messages',
                                         data=self.rfile.read(length), headers=headers)
        try:
            response = urllib.request.urlopen(request, timeout=180)
        except urllib.error.HTTPError as error:
            response = error
        except Exception:
            self.send_error(502, 'Managed model transport unavailable')
            return
        with response:
            self.send_response(response.status)
            self.send_header('Content-Type', response.headers.get('content-type', 'application/json'))
            self.send_header('Connection', 'close')
            self.end_headers()
            self.close_connection = True
            while chunk := response.read1(8192):
                self.wfile.write(chunk)
                self.wfile.flush()
http.server.ThreadingHTTPServer(('127.0.0.1', 18792), Handler).serve_forever()
