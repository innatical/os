from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json

open("/tmp/hooks", "w").close()


class Hook(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0)).decode()
        with open("/tmp/hooks", "a") as out:
            out.write(json.dumps({"path": self.path, "headers": dict(self.headers), "body": body}) + "\n")
        self.send_response(204)
        self.end_headers()

    def log_message(self, *_):
        pass


ThreadingHTTPServer(("", 8000), Hook).serve_forever()
