#!/usr/bin/env python3
"""Local-only TLS ingress from thread sandboxes to System's scoped callback path.

Only binding-authenticated tool callbacks pass. System still verifies each
binding's derived key and live authority; this process holds no credentials.
The private key stays on the host; workloads trust only the public test CA.
"""
import argparse
import http.client
import http.server
import re
import ssl

CALLBACK = re.compile(r'^/internal/agent/conversations/[0-9a-f-]{36}/operations$')
# Team workspace Chief sessions admit their native external roots (ADR 0006);
# System accepts only that workspace binding's derived key, scoped to its project.
ADMISSION = re.compile(r'^/internal/agent/external-native/(admit|owner|lifecycle)$')
FORWARDED = ('X-Adam-Tool-Assertion', 'X-System-Minion-Binding', 'Content-Type')
LIMIT = 2 * 1024 * 1024


class Handler(http.server.BaseHTTPRequestHandler):
    upstream_port = 0

    def log_message(self, *args):
        pass  # No assertions, bodies or transcripts in access logs.

    def do_POST(self):
        admission = bool(ADMISSION.match(self.path))
        if ((not CALLBACK.match(self.path) and not admission) or self.headers.get('Origin')
                or (self.headers.get('Authorization') and not admission) or self.headers.get('Cookie')
                or len(self.headers.get_all('X-System-Minion-Binding') or []) != 1):
            self.send_error(403)
            return
        try:
            size = int(self.headers.get('Content-Length', '-1'))
        except ValueError:
            size = -1
        if size < 0 or size > LIMIT:
            self.send_error(413)
            return
        headers = {name: self.headers[name] for name in FORWARDED if name in self.headers}
        if admission and 'Authorization' in self.headers:
            headers['Authorization'] = self.headers['Authorization']
        connection = http.client.HTTPConnection('127.0.0.1', self.upstream_port, timeout=80)
        try:
            connection.request('POST', self.path, self.rfile.read(size), headers)
            reply = connection.getresponse()
            body = reply.read(LIMIT + 1)
            if len(body) > LIMIT:
                self.send_error(502)
                return
            self.send_response(reply.status)
            self.send_header('Content-Type', reply.getheader('Content-Type', 'application/json'))
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        except (OSError, http.client.HTTPException):
            self.send_error(502)
        finally:
            connection.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--certificate', required=True)
    parser.add_argument('--key', required=True)
    parser.add_argument('--port', type=int, default=18793)
    parser.add_argument('--system-port', type=int, required=True)
    args = parser.parse_args()
    Handler.upstream_port = args.system_port
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(args.certificate, args.key)
    server = http.server.ThreadingHTTPServer(('127.0.0.1', args.port), Handler)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    server.serve_forever()


if __name__ == '__main__':
    main()
