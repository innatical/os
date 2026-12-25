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
        body = f"asked for {self.requestline.split()[1]}\\n{self.headers}".encode()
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
CLOUDFLARE = """
import http.server, json, urllib.parse, urllib.request
records = {"mine": {"id": "mine", "name": "taken.example.test", "type": "A", "content": "198.51.100.1", "comment": None}}

def tell_dns(what, record):
    if record["type"] == "TXT":
        body = json.dumps({"host": record["name"] + ".", "value": record["content"].strip('"')}).encode()
        urllib.request.urlopen(urllib.request.Request("http://dns:8055/" + what, body), timeout=5).read()

class Api(http.server.BaseHTTPRequestHandler):
    def answer(self, result, status=200):
        body = json.dumps({"success": status == 200, "result": result, "errors": []}).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def handle_any(self):
        url = urllib.parse.urlsplit(self.path)
        query = {key: values[0] for key, values in urllib.parse.parse_qs(url.query).items()}
        sent = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or "{}")
        if url.path == "/all":
            return self.answer(list(records.values()))
        if self.headers.get("Authorization") != "Bearer e2e-token":
            return self.answer(None, 403)
        if url.path == "/zones":
            return self.answer([{"id": "zone", "account": {"id": "account"}}] if query["name"] == "example.test" else [])
        at = url.path.removeprefix("/zones/zone/dns_records").strip("/")
        if self.command == "GET":
            return self.answer([r for r in records.values()
                                if query.get("name", r["name"]) == r["name"] and query.get("comment.exact", r["comment"]) == r["comment"]])
        if self.command == "POST":
            at = f"made{len(records)}-{sent['type']}-{id(sent)}"
            records[at] = {**sent, "id": at}
            tell_dns("set-txt", records[at])
        elif self.command == "PATCH":
            records[at].update(sent)
        elif self.command == "DELETE":
            tell_dns("clear-txt", records.pop(at))
        self.answer({"id": at})

    do_GET = do_POST = do_PATCH = do_DELETE = handle_any

http.server.HTTPServer(("", 8080), Api).serve_forever()
"""
LAYOUTS = ["single", "pair", "three"]
scenarios, scenario = suite()


def bed(layout):
    return {"env": {"INNOS_ACME_DIRECTORY": "https://pebble:14000/dir", "SSL_CERT_FILE": "/etc/innos/test-ca.pem",
                    "INNOS_CLOUDFLARE_API": "http://cloudflare:8080", "INNOS_PUBLIC_ADDRESS": "203.0.113.7,2001:db8::7"},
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


def echo(domain="echo.example.test"):
    return f"""
[services.echo]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(ECHO)}]
port = 8080
init = true
domains = ["{domain}"]
"""


@scenario("visitors can use HTTP/2, HTTP/1.1 and WebSockets")
def protocols(b):
    entry = b.workers[0]
    b.deploy(web(extra='domains = ["shop.example.test"]') + echo())
    until("the echo to answer", lambda: "200" in curl(entry, "echo.example.test"), 180)
    for flag, version in [("--http2", "2"), ("--http1.1", "1.1")]:
        out = curl(entry, "echo.example.test", "/", "https", flag, "-w", "\nversion %{http_version}", "-H", "Cookie: a=1")
        check(f"version {version}" in out, f"{flag} answered {out}")
        check("\nhost: echo.example.test" in out.lower() and "a=1" in out, f"the service saw {out}")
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


DATAGRAMS = '''
import socket, socketserver, threading
name = socket.gethostname().encode()
class Tcp(socketserver.BaseRequestHandler):
    def handle(self):
        while data := self.request.recv(65536):
            self.request.sendall(name + b" " + data)
socketserver.ThreadingTCPServer.allow_reuse_address = True
threading.Thread(target=socketserver.ThreadingTCPServer(("", 7000), Tcp).serve_forever, daemon=True).start()
udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp.bind(("", 7001))
while True:
    data, who = udp.recvfrom(65535)
    udp.sendto(name + b" " + data, who)
'''
VISIT = '''
import socket, sys
kind = socket.SOCK_DGRAM if sys.argv[1] == "udp" else socket.SOCK_STREAM
for visitor in range(6):
    s = socket.socket(socket.AF_INET, kind)
    s.settimeout(3)
    try:
        s.connect((sys.argv[2], int(sys.argv[3])))
        seen = set()
        for n in range(3):
            s.send(b"%d-%d" % (visitor, n))
            who, _, said = s.recv(65535).partition(b" ")
            assert said == b"%d-%d" % (visitor, n), said
            seen.add(who.decode())
        assert len(seen) == 1, seen
        print("got", seen.pop())
    except OSError as error:
        print("lost", error)
'''


@scenario("a service has TCP and UDP ports of its own, and every copy gets visitors")
def public_ports(b):
    entry = b.workers[0]
    copies = min(2, b.layout.workers)
    source = lambda ports: f"""
[services.game]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(DATAGRAMS)}]
background = true
init = true
copies = {copies}
public = {json.dumps(ports)}
"""
    def visit(kind, port):
        return docker("run", "--rm", "--network", b.network, PYTHON, "python3", "-Iuc", VISIT, kind, address(entry), str(port),
                      check=False).stdout.splitlines()
    fine = lambda seen: len(seen) == 6 and all(line.startswith("got") for line in seen) and len(set(seen)) == copies
    b.deploy(source(["2700:7000", "2701:7001/udp"]))
    for kind, port in (("tcp", 2700), ("udp", 2701)):
        until(f"every copy to answer over {kind}", lambda: fine(visit(kind, port)), 90)
    shown = [(p["port"], p["to"], p["udp"]) for p in b.view()["traffic"]["public"]]
    check(shown == [(2700, 7000, False), (2701, 7001, True)], f"it shows {shown}")
    b.deploy(source(["2701:7001/udp"]))
    until("the port to close", lambda: all(line.startswith("lost") for line in visit("tcp", 2700)), 60)
    check(fine(visit("udp", 2701)), "closing one port broke the other")


@scenario("a busy domain gets more copies")
def busy(b):
    entry = b.workers[0]
    source = web(copies="@", extra='domains = ["shop.example.test"]')
    b.deploy(source.replace("copies = @", "copies = { max = 3, requests = 2 }"))
    until("the site to answer", lambda: "hello" in curl(entry, "shop.example.test"), 180)
    visitors = f"{b.name}-visitors"
    docker("run", "-d", "--name", visitors, "--network", b.network, "--entrypoint", "sh", CURL, "-c",
           f"while true; do curl -sk -o /dev/null --resolve shop.example.test:443:{address(entry)} https://shop.example.test/; sleep 0.05; done")
    try:
        until("three copies", lambda: sum(len(s.containers("web")) for s in b.workers) == 3, 240)
        seen = b.view()["activity"]["scaled"]["web"]
        check(seen["to"] == 3 and seen["usage"]["requests"] > 2, f"it says {seen}")
    finally:
        docker("rm", "-f", visitors)


VERSION = """
import http.server, os
class Version(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(int(os.environ["CODE"]) if self.path != "/health" else 200)
        self.end_headers()
        self.wfile.write(os.environ["TEXT"].encode())
http.server.ThreadingHTTPServer(("", 8080), Version).serve_forever()
"""


@scenario("a new version is tried on some visitors, and taken back if it answers with errors")
def rollout(b):
    entry = b.workers[0]
    version = lambda text, code=200: f"""
[services.web]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(VERSION)}]
port = 8080
copies = 2
init = true
health = {{ http = "/health", interval = "2s", retries = 2 }}
domains = ["shop.example.test"]
env = {{ TEXT = "{text}", CODE = "{code}" }}
rollout = {{ steps = [30], wait = "30s" }}
"""
    ask = "for n in $(seq 1 80); do echo $n $(curl -s --max-time 5 -w ' %{http_code}' -H 'Host: shop.example.test' -H \"cf-connecting-ip: 198.51.100.$n\" http://127.0.0.1:7180/); done"
    def visitors():
        out = docker("run", "--rm", "--network", f"container:{entry.container}", "--entrypoint", "sh", CURL, "-c", ask, check=False).stdout
        return {line.split()[0]: tuple(line.split()[1:]) for line in out.splitlines()}
    def got(text, code="200"):
        return {who for who, answer in visitors().items() if answer == (text, code)}
    state = lambda: next((s["rollout"] for s in b.view()["items"] if s["name"] == "web"), None)
    b.main.api("PUT", "/deploy/tunnel", {"token": "e2e"})
    try:
        b.deploy(version("one"))
        until("the first version for everyone", lambda: len(got("one")) == 80, 120)
        b.deploy(version("two"), wait=False)
        first = until("some visitors to get the new version", lambda: got("two"), 120)
        check(8 <= len(first) <= 45, f"{len(first)} of 80 visitors got the new version")
        answers = visitors()
        check(all(answer[1:] == ("200",) for answer in answers.values()), f"some requests failed: {answers}")
        check({who for who, answer in answers.items() if answer[0] == "two"} == first, "visitors changed version")
        until("everyone to get it", lambda: len(got("two")) == 80, 180)
        until("the extra copies to go", lambda: not b.where("web-next") and not state(), 120)
        b.deploy(version("three", 500), wait=False)
        until("some visitors to get errors", lambda: got("three", "500"), 120)
        until("it to be taken back", lambda: visitors() and (state() or {}).get("phase") == "stopped", 120)
        until("everyone to be on the old version", lambda: len(got("two")) == 80, 60)
        check("errors" in state()["reason"], f"it says {state()}")
        until("an alert", lambda: any("taken back" in str(a) for a in b.alerts()), 30)
        b.deploy(version("four"), wait=False)
        until("the next version to be tried", lambda: got("four"), 120)
        b.main.api("POST", "/deploy/rollout", {"service": "web", "action": "finish"})
        until("everyone to get it at once", lambda: len(got("four")) == 80, 120)
    finally:
        b.main.api("DELETE", "/deploy/tunnel")


@scenario("two services share a domain by path, with a tunnel and without")
def paths(b):
    entry = b.workers[0]
    b.deploy(web(extra='domains = ["shop.example.test"]') + echo("shop.example.test/api"))
    until("the path to answer", lambda: "asked for /api " in curl(entry, "shop.example.test", "/api").replace("\n", " "), 180)
    through = {"an open port": lambda path: curl(entry, "shop.example.test", path, "https", "--path-as-is")}
    b.main.api("PUT", "/deploy/tunnel", {"token": "e2e"})
    try:
        def tunnel(path):
            return docker("run", "--rm", "--network", f"container:{entry.container}", CURL, "-s", "--max-time", "5", "--path-as-is",
                          "-w", "\n%{http_code}", "-H", "Host: shop.example.test", f"http://127.0.0.1:7180{path}", check=False).stdout
        until("the tunnel's side to answer", lambda: "200" in tunnel("/"), 60)
        through["a tunnel"] = tunnel
        for name, ask in through.items():
            for path in ("/api", "/api/users?id=1", "/api%2Fusers", "//api/users"):
                out = ask(path)
                check(f"asked for {path}\n" in out and "200" in out, f"through {name}, {path} answered {out}")
            check("hello" in ask("/"), f"through {name}, the rest of the domain answered {ask('/')}")
            check("asked for" not in ask("/apis"), f"through {name}, /apis answered {ask('/apis')}")
            for path in ("/api/../admin", "/api/%2e%2e/admin", "/x%2F..%2Fapi"):
                out = ask(path)
                check("400" in out and "asked for" not in out, f"through {name}, {path} answered {out}")
    finally:
        b.main.api("DELETE", "/deploy/tunnel")


def kept(b):
    out = docker("run", "--rm", "--network", b.network, CURL, "-s", "http://cloudflare:8080/all").stdout
    return {(r["name"], r["type"], r["content"]) for r in json.loads(out)["result"]}


@scenario("a domain that moves here gets its certificate soon after DNS changes")
def moving(b):
    entry, host = b.workers[0], "moving.example.test"
    def points_at(ip):
        code = "import sys, urllib.request; print(urllib.request.urlopen('http://dns:8055/add-a', sys.argv[1].encode(), timeout=5).status)"
        docker("run", "--rm", "--network", b.network, PYTHON, "python3", "-Iuc", code, json.dumps({"host": host + ".", "addresses": [ip]}))
        for server in b.servers.values():
            server.sh(f"grep -v {host} /etc/hosts > /tmp/hosts; echo '{ip} {host}' >> /tmp/hosts; cat /tmp/hosts > /etc/hosts")
    state = lambda: b.view(b.leader())["activity"]["issuing"].get(host, {}).get("state")
    points_at("127.0.0.2")
    b.deploy(web(extra=f'domains = ["{host}"]'))
    until("the first try to fail", lambda: state() == "failed", 180)
    points_at(address(entry))
    until("the site to answer over HTTPS", lambda: curl(entry, host).split() == ["hello", "200"], 120)


TAKEN = ("taken.example.test", "A", "198.51.100.1")


@scenario("a wildcard domain gets its DNS records and its certificate")
def wildcard(b):
    entry = b.workers[0]
    b.helper("cloudflare", PYTHON, "python3", "-Iuc", CLOUDFLARE)
    b.main.api("PUT", "/deploy/services/web/secrets/DNS_TOKEN", {"value": "e2e-token"}, b.token)
    b.deploy(web(text="tenant", extra='domains = ["*.example.test", "taken.example.test"]\ndns = "${DNS_TOKEN}"')
             + web("api", text="exact", extra='domains = ["exact.example.test"]'))
    ours = {("*.example.test", "A", "203.0.113.7"), ("*.example.test", "AAAA", "2001:db8::7")}
    until("the records", lambda: ours <= kept(b), 120)
    until("the wildcard to answer", lambda: curl(entry, "acme.example.test").split() == ["tenant", "200"], 240)
    until("the exact domain to answer", lambda: curl(entry, "exact.example.test").split() == ["exact", "200"], 120)
    check("tenant" not in curl(entry, "a.b.example.test"), "the wildcard answered for two levels")
    until("the certificate check to be cleaned up", lambda: kept(b) == ours | {TAKEN}, 60)
    shown = {d["domain"]: d for d in b.view()["traffic"]["domains"]}
    check(shown["*.example.test"]["certificate"], f"there's no wildcard certificate: {shown}")
    until("a certificate for the domain that isn't here yet", lambda: curl(entry, "taken.example.test").split() == ["tenant", "200"], 120)
    check("taken.example.test already has" in (shown["taken.example.test"]["problem"] or ""), f"it didn't say a record was taken: {shown}")


@scenario("removing dns takes away only the records innaticalOS made")
def records_removed(b):
    b.deploy(web(extra='domains = ["shop.example.test"]'))
    until("the records to go", lambda: kept(b) == {TAKEN}, 120)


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
