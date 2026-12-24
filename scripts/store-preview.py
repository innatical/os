import base64
import json
import os
import subprocess
import sys
import tempfile
import threading
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ui, mode = sys.argv[1], sys.argv[2]
api = os.environ.get("INNOS_STORE_API", "https://api.innatical.com")
request = urllib.request.Request(f"{api}/store/desktop", headers={"user-agent": "innos"})
with urllib.request.urlopen(request, timeout=20) as response:
    catalog = response.read()

icons = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../apps/icons")


def art(app, name):
    with open(os.path.join(icons, app, f"{name}.svg"), "rb") as file:
        return f"data:image/svg+xml;base64,{base64.b64encode(file.read()).decode()}"


local = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../apps/desktop.json")
if os.path.exists(local):
    with open(local) as file:
        listed = json.load(file)
    store = json.loads(catalog)
    store["linux_discover"]["categories"] = listed["linux_discover"].get("categories", {})
    drawn = {app["flatpak"] for app in listed["linux"] if app.get("art")}
    for app in store["linux"]:
        if app["id"] in drawn:
            app["art"] = {name: art(app["id"], name) for name in ("tile", "glyph")}
    catalog = json.dumps(store).encode()

status = {
    "available": True,
    "arch": "x86_64",
    "installed": [{"id": "org.videolan.VLC", "name": "VLC"}, {"id": "md.obsidian.Obsidian", "name": "Obsidian"}],
    "busy": [],
    "updates": [],
    "checking": False,
}
routes = {"/api/linux": json.dumps(status).encode(), "/api/store/desktop": catalog}


def detail(path):
    if not path.startswith("/api/linux/app/"):
        return None
    try:
        request = urllib.request.Request(f"{api}/store{path.removeprefix('/api')}", headers={"user-agent": "innos"})
        with urllib.request.urlopen(request, timeout=20) as response:
            return response.read()
    except OSError:
        return None


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        path = self.path.split("?")[0]
        found = routes.get(path) or detail(path)
        body = found or b'{"error":"not_found"}'
        self.send_response(200 if found else 404)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


class Server(ThreadingHTTPServer):
    request_queue_size = 128
    daemon_threads = True


server = Server(("127.0.0.1", 0), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()

with tempfile.TemporaryDirectory() as home:
    os.makedirs(f"{home}/.config/innos")
    with open(f"{home}/.config/innos/preview.json", "w") as prefs:
        json.dump({"inn-ui-theme": mode}, prefs)
    url = f"http://127.0.0.1:{server.server_port}"
    try:
        sys.exit(subprocess.run([ui, "app", "store", url], env={**os.environ, "HOME": home}).returncode)
    except KeyboardInterrupt:
        pass
