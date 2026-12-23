#!/usr/bin/python3
"""Serves /root/site/<host>/ over HTTPS, and notes what was asked for in /tmp/asked-for."""
import http.server, os, ssl


class Site(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        path = f"/root/site/{self.headers['Host']}{self.path.split('?')[0]}"
        open("/tmp/asked-for", "a").write(f"{self.headers['Host']}{self.path}\n")
        found = os.path.isfile(path)
        body = open(path, "rb").read() if found else b""
        self.send_response(200 if found else 404)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


server = http.server.ThreadingHTTPServer(("127.0.0.1", 443), Site)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("/root/site.pem", "/root/site.key")
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
