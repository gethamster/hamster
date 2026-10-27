#!/usr/bin/env python3
"""Local-only TLS ingress for the System MCP qualification fixture.

The private key stays on the host. The workload trusts only the public test CA.
The fixed upstream is loopback; this is not a general forward proxy.
"""
import argparse
import http.client
import http.server
import ssl


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # No credentials, request bodies, or transcripts in access logs.

    def do_POST(self):
        if self.path != '/eve/v1/mcp' or self.headers.get('Origin'):
            self.send_error(403)
            return
        try:
            size = int(self.headers.get('Content-Length', '-1'))
        except ValueError:
            size = -1
        if size < 0 or size > 2 * 1024 * 1024:
            self.send_error(413)
            return
        headers = {name: self.headers[name] for name in (
            'Authorization', 'Content-Type', 'Accept', 'Mcp-Protocol-Version',
            'Mcp-Method', 'Mcp-Name') if name in self.headers}
        connection = http.client.HTTPConnection('127.0.0.1', 18781, timeout=50)
        try:
            connection.request('POST', self.path, self.rfile.read(size), headers)
            reply = connection.getresponse()
            body = reply.read(4 * 1024 * 1024 + 1)
            if len(body) > 4 * 1024 * 1024:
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
    args = parser.parse_args()
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(args.certificate, args.key)
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 18784), Handler)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    server.serve_forever()


if __name__ == '__main__':
    main()
