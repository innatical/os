"""A store with one app, Acme Notes, which it lists the way innatical's does. usage: catalog.py <folder with <version>.AppImage and version>. A <version>.deb is listed instead if there is one. <version>.service describes its service, if it has one. The file is sent on from another address, and takes 8 seconds if there's a file called slow."""
import hashlib, json, re, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(sys.argv[1])
SITE = "http://localhost:3900"


def file_of(version):
    package = HERE / f"{version}.deb"
    return package if package.exists() else HERE / f"{version}.AppImage"


def listing():
    version = (HERE / "version").read_text().strip()
    data = file_of(version).read_bytes()
    file = {"url": f"{SITE}/latest/{version}", "sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}
    if (HERE / "wrong").exists():
        file["sha256"] = "0" * 64
    download = {"version": version, "publisher": "acme.com", "window": "org.example.Acme", "mime": ["x-scheme-handler/acme", "x-scheme-handler/https"], "files": {"aarch64": file}}
    if file_of(version).suffix == ".deb":
        download["program"] = "/usr/lib/acme/wrong" if (HERE / "misnamed").exists() else "/usr/lib/acme/acme"
    if (service := HERE / f"{version}.service").exists():
        download["service"] = json.loads(service.read_text())
    return {"id": "com.acme.notes", "name": "Acme Notes", "tagline": "Notes that stay put", "description": "Notes.", "category": "Work", "developer": "Acme",
            "website": "https://acme.com", "icon": None, "verified": True, "arches": ["aarch64"], "download_size": len(data), "download": download}


class Store(BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.partition("?")[0]
        if path in ("/store/desktop", "/store/linux/downloads", "/store/linux/app/com.acme.notes"):
            app = listing()
            found = {"linux": [app], "apps": [app], "linux_discover": {}} if "/app/" not in path else app | {"screenshots": []}
            body = json.dumps(found).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif path.startswith("/latest/"):
            self.send_response(302)
            self.send_header("Location", f"/files/{path.split('/')[-1]}")
            self.send_header("Content-Length", "0")
            self.end_headers()
        elif path.startswith("/files/"):
            data = file_of(path.split("/")[-1]).read_bytes()
            start = int(re.match(r"bytes=(\d+)-", self.headers.get("Range", "bytes=0-"))[1])
            print("sent from", start, flush=True)
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {start}-{len(data) - 1}/{len(data)}")
            self.send_header("Content-Length", str(len(data) - start))
            self.end_headers()
            piece = len(data) // 40 + 1
            for at in range(start, len(data), piece):
                self.wfile.write(data[at:at + piece])
                time.sleep(0.2 if (HERE / "slow").exists() else 0)
        else:
            self.send_error(404)

    def log_message(self, *_):
        pass


ThreadingHTTPServer(("127.0.0.1", 3900), Store).serve_forever()
