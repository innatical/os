"""Public domains: certificates from a test authority, routing and entry servers."""

import io
import json
import subprocess
import tarfile

from bed import PYTHON, check, docker, until
from suites._shared import suite, web

CURL = "curlimages/curl:8.16.0"
PEBBLE = "ghcr.io/letsencrypt/pebble:2.8.0"
DNS = "ghcr.io/letsencrypt/pebble-challtestsrv:2.8.0"
GRPC = "moul/grpcbin:latest"
GRPCURL = "fullstorydev/grpcurl:v1.9.3"
ECHO = """
import http.server, time
class Echo(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def do_GET(self):
        if self.headers.get("Upgrade"):
            self.send_response(101)
            self.send_header("Connection", "Upgrade")
            self.send_header("Upgrade", self.headers["Upgrade"])
            self.end_headers()
            self.wfile.write(b"echo " + self.rfile.readline())
            self.close_connection = True
            return
        if self.path == "/slow":
            time.sleep(6)
        body = str(self.headers).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
http.server.ThreadingHTTPServer(("", 8080), Echo).serve_forever()
"""
SOCKET = """
import socket, ssl, sys
context = ssl.create_default_context()
context.check_hostname, context.verify_mode = False, ssl.CERT_NONE
context.set_alpn_protocols(["http/1.1"])
with context.wrap_socket(socket.create_connection((sys.argv[1], 443), 10), server_hostname=sys.argv[2]) as s:
    s.sendall(f"GET / HTTP/1.1\\r\\nHost: {sys.argv[2]}\\r\\nConnection: Upgrade\\r\\nUpgrade: websocket\\r\\n\\r\\n".encode())
    got = b""
    while b"\\r\\n\\r\\n" not in got:
        got += s.recv(4096)
    s.sendall(b"hi\\n")
    while b"echo hi" not in got:
        more = s.recv(4096)
        if not more:
            break
        got += more
    print(got.decode())
"""
LAYOUTS = ["single", "pair", "three"]
scenarios, scenario = suite()


def bed(layout):
    return {"env": {"INNOS_ACME_DIRECTORY": "https://pebble:14000/dir", "SSL_CERT_FILE": "/etc/innos/test-ca.pem"},
            "files": {"etc/innos/test-ca.pem": authority()}}


def authority():
    docker("rm", "-f", "innos-e2e-ca", check=False)
    docker("create", "--name", "innos-e2e-ca", PEBBLE)
    packed = subprocess.run(["docker", "cp", "innos-e2e-ca:/test/certs/pebble.minica.pem", "-"], capture_output=True, check=True).stdout
    docker("rm", "-f", "innos-e2e-ca")
    with tarfile.open(fileobj=io.BytesIO(packed)) as tar:
        return tar.extractfile(tar.getmembers()[0]).read().decode()


def address(server):
    return docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", server.container).stdout.strip()


def curl(server, domain, path="/", scheme="https", *more):
    """What a visitor gets: the body, the status and where it's sent."""
    port = 443 if scheme == "https" else 80
    out = docker("run", "--rm", "--network", server.bed.network, CURL, "-sk", "--max-time", "5", "-w", "\n%{http_code} %{redirect_url}",
                 "--resolve", f"{domain}:{port}:{address(server)}", *more, f"{scheme}://{domain}{path}", check=False)
    return out.stdout + (out.stderr if more else "")


@scenario("a domain gets a certificate and reaches its service")
def certificate(b):
    entry = b.workers[0]
    config = {"pebble": {"listenAddress": "0.0.0.0:14000", "managementListenAddress": "0.0.0.0:15000", "certificate": "test/certs/localhost/cert.pem",
                         "privateKey": "test/certs/localhost/key.pem", "httpPort": 80, "tlsPort": 443, "ocspResponderURL": "", "externalAccountBindingRequired": False}}
    b.helper("dns", DNS, "-defaultIPv4", address(entry), "-defaultIPv6", "")
    start_pebble(b, config)
    b.main.api("PUT", f"/cluster/servers/{b.id(entry.name)}/entry", {"entry": True})
    b.deploy(web(extra='domains = ["shop.example.test"]') + web("api", text="api", extra='domains = ["api.example.test"]'))
    until("the site to answer over HTTPS", lambda: curl(entry, "shop.example.test").split() == ["hello", "200"], 180)
    until("the other site to answer", lambda: curl(entry, "api.example.test").split() == ["api", "200"], 120)
    shown = curl(entry, "shop.example.test", "/", "https", "-v")
    check("Pebble" in shown and "shop.example.test" in shown, f"the certificate is {shown[-800:]}")


def start_pebble(b, config):
    name = f"{b.name}-pebble"
    docker("create", "--name", name, "--network", b.network, "--network-alias", "pebble", "-e", "PEBBLE_VA_NOSLEEP=1",
           PEBBLE, "-config", "/e2e.json", "-dnsserver", "dns:8053")
    certs = subprocess.run(["docker", "cp", f"{name}:/test/certs", "-"], capture_output=True).stdout
    packed = io.BytesIO()
    with tarfile.open(fileobj=packed, mode="w") as tar:
        text = json.dumps(config).encode()
        entry = tarfile.TarInfo("e2e.json")
        entry.size = len(text)
        tar.addfile(entry, io.BytesIO(text))
    subprocess.run(["docker", "cp", "-", f"{name}:/"], input=packed.getvalue(), check=True)
    docker("start", name)
    b.helpers.append(name)


@scenario("plain HTTP is sent to HTTPS and unknown domains get nothing")
def redirects(b):
    entry = b.workers[0]
    out = curl(entry, "shop.example.test", "/a?b=c", scheme="http")
    check("https://shop.example.test/a?b=c" in out, f"plain HTTP answered {out}")
    out = curl(entry, "stranger.example.test")
    check("hello" not in out, f"an unknown domain answered {out}")


def echo():
    return f"""
[services.echo]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(ECHO)}]
port = 8080
init = true
domains = ["echo.example.test"]
"""


@scenario("visitors can use HTTP/2, HTTP/1.1 and WebSockets")
def protocols(b):
    entry = b.workers[0]
    b.deploy(web(extra='domains = ["shop.example.test"]') + echo())
    until("the echo to answer", lambda: "200" in curl(entry, "echo.example.test"), 180)
    for flag, version in [("--http2", "2"), ("--http1.1", "1.1")]:
        out = curl(entry, "echo.example.test", "/", "https", flag, "-w", "\nversion %{http_version}", "-H", "Cookie: a=1")
        check(f"version {version}" in out, f"{flag} answered {out}")
        check("Host: echo.example.test" in out and "a=1" in out, f"the service saw {out}")
    out = docker("run", "--rm", "--network", b.network, PYTHON, "python3", "-Iuc", SOCKET, address(entry), "echo.example.test", check=False)
    check("echo hi" in out.stdout, f"the WebSocket answered {out.stdout}{out.stderr}")


@scenario("a slow request doesn't hold up the others on its connection")
def together(b):
    entry = b.workers[0]
    urls = [f"https://echo.example.test/{path}" for path in ["slow", *(f"fast{n}" for n in range(20))]]
    outputs = [part for url in urls for part in ("-o", "/dev/null", url)]
    out = docker("run", "--rm", "--network", b.network, CURL, "-sk", "--http2", "--parallel", "--parallel-max", "30", "--max-time", "20",
                 "-w", "%{urlnum} %{http_code} %{num_connects} %{time_total}\n",
                 "--resolve", f"echo.example.test:443:{address(entry)}", *outputs, check=False).stdout
    rows = [line.split() for line in out.splitlines()]
    check(len(rows) == len(urls) and all(row[1] == "200" for row in rows), f"the requests answered {out}")
    check(sum(int(row[2]) for row in rows) <= 2, f"they didn't share a connection: {out}")
    slow = [float(row[3]) for row in rows if row[0] != "0"]
    check(max(slow) < 5, f"the fast ones waited for the slow one: {out}")


@scenario("visitors can use IPv6, and services see their address")
def newer_addresses(b):
    entry = b.workers[0]
    network = f"{b.name}-v6"
    docker("network", "create", "--ipv6", network)
    try:
        docker("network", "connect", network, entry.container)
        found = json.loads(docker("inspect", entry.container).stdout)[0]["NetworkSettings"]["Networks"][network]
        for name, target, inside in [("IPv6", f"[{found['GlobalIPv6Address']}]", ":"), ("IPv4", found["IPAddress"], ".")]:
            out = docker("run", "--rm", "--network", network, CURL, "-sk", "--max-time", "5",
                         "--resolve", f"echo.example.test:443:{target}", "https://echo.example.test/", check=False).stdout
            seen = [line.split(": ", 1)[1] for line in out.splitlines() if line.lower().startswith("x-forwarded-for: ")]
            check(len(seen) == 1 and inside in seen[0] and "ffff" not in seen[0], f"over {name}, the service saw {out}")
    finally:
        docker("network", "disconnect", "-f", network, entry.container, check=False)
        docker("network", "rm", network, check=False)


@scenario("a gRPC service answers with its trailers")
def grpc(b):
    entry = b.workers[0]
    b.deploy(web(extra='domains = ["shop.example.test"]') + f"""
[services.grpc]
image = "{GRPC}"
port = 9000
protocol = "h2c"
domains = ["grpc.example.test"]
""")

    def called():
        return docker("run", "--rm", "--network", b.network, GRPCURL, "-insecure", "-max-time", "5", "-authority", "grpc.example.test",
                      "-d", '{"greeting": "you"}', f"{address(entry)}:443", "hello.HelloService/SayHello", check=False).stdout
    until("the gRPC service to answer", lambda: "hello you" in called(), 180)


@scenario("the entry reaches copies on other servers", lambda layout: layout.workers > 1)
def elsewhere(b):
    entry, other = b.workers[0], b.workers[1]
    b.deploy(web(text="far", extra=f'domains = ["shop.example.test"]\non = "{other.hostname}"'))
    until("the far copy to answer", lambda: curl(entry, "shop.example.test").split() == ["far", "200"], 90)


@scenario("another entry server takes the same certificate", lambda layout: layout.workers > 1)
def second_entry(b):
    other = b.workers[1]
    b.main.api("PUT", f"/cluster/servers/{b.id(other.name)}/entry", {"entry": True})
    until("the second entry to answer", lambda: curl(other, "shop.example.test").split() == ["far", "200"], 120)


@scenario("removing a domain stops serving it")
def removed(b):
    b.deploy(web())
    until("the site to stop", lambda: "200" not in curl(b.workers[0], "shop.example.test"), 60)
