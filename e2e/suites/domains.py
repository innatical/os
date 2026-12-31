"""Public domains: certificates from a test authority, routing and entry servers."""

import base64
import hashlib
import io
import json
import re
import subprocess
import tarfile
import tempfile
import time
from pathlib import Path
from shlex import quote

from bed import PASSWORD, PYTHON, check, docker, until
from suites._shared import ask, client, suite, web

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
    return {"extra": {"witness": {"entry_ports": True}},
            "env": {"INNOS_ACME_DIRECTORY": "https://pebble:14000/dir", "SSL_CERT_FILE": "/etc/innos/test-ca.pem",
                    "INNOS_CLOUDFLARE_API": "http://cloudflare:8080", "INNOS_PUBLIC_ADDRESS": "203.0.113.7,2001:db8::7"},
            "files": {"etc/innos/test-ca.pem": authority()}}


def authority():
    docker("rm", "-f", "innos-e2e-ca", check=False)
    made = docker("create", PEBBLE).stdout.strip()
    packed = subprocess.run(["docker", "cp", f"{made}:/test/certs/pebble.minica.pem", "-"], capture_output=True, check=True).stdout
    docker("rm", "-f", made)
    with tarfile.open(fileobj=io.BytesIO(packed)) as tar:
        return tar.extractfile(tar.getmembers()[0]).read().decode()


def address_of(container):
    return docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", container).stdout.strip()


def address(server):
    return address_of(server.container)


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


scenario.part("traffic")


@scenario("plain HTTP is sent to HTTPS and unknown domains get nothing")
def redirects(b):
    entry = b.workers[0]
    out = curl(entry, "shop.example.test", "/a?b=c", scheme="http")
    check("https://shop.example.test/a?b=c" in out, f"plain HTTP answered {out}")
    out = curl(entry, "stranger.example.test")
    check("hello" not in out, f"an unknown domain answered {out}")
    for scheme in ("http", "https"):
        for name in ("stranger.example.test", address(entry)):
            out = docker("run", "--rm", "--network", b.network, CURL, "-skv", "--max-time", "5", "--resolve", f"stranger.example.test:80:{address(entry)}",
                         "--resolve", f"stranger.example.test:443:{address(entry)}", f"{scheme}://{name}/", check=False)
            check("Connected to" in out.stderr or "Established connection to" in out.stderr,f"{scheme}://{name} wasn't reached: {out.stderr}")
            check("< HTTP" not in out.stderr and "alert" not in out.stderr, f"{scheme}://{name} got an answer: {out.stderr}")


@scenario("a service can be kept to visitors who come through Cloudflare")
def only_cloudflare(b):
    entry, host = b.workers[0], "shop.example.test"
    shop = web(extra=f'domains = ["{host}"]')
    b.deploy(shop + "[services.web.visitors]\ncloudflare = true\n")
    b.main.api("PUT", "/deploy/tunnel", {"token": "e2e"})
    try:
        until("everyone else to be cut off", lambda: curl(entry, host).split() == ["000"], 60)
        out = curl(entry, host, "/", "http", "-H", "CF-Connecting-IP: 172.68.1.1")
        check(out.split()[0] == "000", f"plain HTTP with Cloudflare's header answered {out}")
        until("the tunnel's side to answer", lambda: "hello" in docker(
            "run", "--rm", "--network", f"container:{entry.container}", CURL, "-s", "--max-time", "5", "-H", f"Host: {host}",
            "http://127.0.0.1:7180/", check=False).stdout, 60)
    finally:
        b.main.api("DELETE", "/deploy/tunnel")
    b.deploy(shop)
    until("everyone to get in again", lambda: curl(entry, host).split() == ["hello", "200"], 60)


@scenario("services can't reach the servers' own ports, only each other")
def server_ports(b):
    b.deploy(web(copies=len(b.workers)) + client(copies=len(b.workers)))
    ask(b, "client", "http://web.innos:8080/", want="hello")
    opens = lambda ip, port: f"nc -z -w 3 {ip} {port} && echo open || echo closed"
    for server in b.where("client"):
        gateway = server.inside("client", "ip route | awk '/default/ { print $3 }'").strip()
        for port in (8090, 8091):
            check("open" in server.sh(f"bash -c '</dev/tcp/{gateway}/{port}' && echo open", check=False), f"{port} isn't open on {server.name} to begin with")
            targets = {gateway, *(address(other) for other in b.workers)}
            for ip in targets:
                until(f"{ip}:{port} to be closed to services on {server.name}",
                      lambda: server.inside("client", opens(ip, port)).split() == ["closed"], 45)
        check("hello" in server.inside("client", "wget -qO- -T 5 http://web.innos:8080/"), f"services on {server.name} can't reach each other")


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
        entry.find_port()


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


@scenario("services send each other datagrams, unless reached_by keeps them out")
def inside_datagrams(b):
    near, far = b.workers[0], b.workers[-1]
    here = f'on = "{near.hostname}"'
    asks = client("friend", image=PYTHON, extra=here) + client("stranger", image=PYTHON, extra=here)
    meter = lambda extra="": f"""
[services.meter]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(DATAGRAMS)}]
port = 7000
ports = ["7001/udp"]
init = true
on = "{far.hostname}"
{extra}
"""
    def visit(service):
        return near.inside(service, f"python3 -Iuc {quote(VISIT)} udp meter.innos 7001", check=False).splitlines()
    fine = lambda seen: len(seen) == 6 and all(line.startswith("got") for line in seen)
    b.deploy(asks + meter())
    for service in ("friend", "stranger"):
        until(f"the {service}'s datagrams to be answered", lambda: fine(visit(service)), 90)
    b.deploy(asks + meter('reached_by = ["friend"]'))
    until("the stranger to be kept out", lambda: not any(line.startswith("got") for line in visit("stranger")), 60)
    until("the friend's datagrams to be answered", lambda: fine(visit("friend")), 60)


COPY = '''
import http.server, socket
class Say(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = f"copy={socket.gethostname()} cookies={self.headers.get('Cookie')}\\n".encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *more):
        pass
http.server.ThreadingHTTPServer(("", 8080), Say).serve_forever()
'''


@scenario("a visitor stays on one copy until it's gone")
def sticky(b):
    entry, host = b.workers[0], "sticky.example.test"
    kept = web(extra='domains = ["shop.example.test"]') + web("api", text="api", extra='domains = ["api.example.test"]')
    source = lambda extra: kept + f"""
[services.basket]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(COPY)}]
port = 8080
init = true
copies = 2
domains = ["{host}"]
{extra}
"""
    def visit(cookie=None):
        out = curl(entry, host, "/", "https", "-i", *(["-H", f"Cookie: a=1; {cookie}"] if cookie else []))
        copy, given = re.search(r"copy=(\S+) cookies=(.*)", out), re.search(r"set-cookie: (innos_copy_basket=[^;\s]+)", out, re.I)
        return (copy[1], copy[2].strip(), given and given[1]) if copy else None
    b.deploy(source("[services.basket.visitors]\nsticky = true"))
    until("both copies to answer", lambda: len({visit()[0] for _ in range(6)}) == 2, 180)
    copy, _, cookie = visit()
    check(cookie, "the visitor got no cookie")
    for _ in range(8):
        seen = visit(cookie)
        check(seen == (copy, "a=1", None), f"a visitor of {copy} got {seen}")
    where = next(s for s in b.workers if any(s.sh(f"docker inspect -f '{{{{.Config.Hostname}}}}' {c}") == copy for c in s.containers("basket")))
    where.sh(f"docker rm -f {copy}")
    other, _, fresh = until("the visitor to get another copy", lambda: (seen := visit(cookie)) and seen[0] != copy and seen, 60)
    check(fresh and fresh != cookie, f"the visitor kept the cookie of a copy that's gone: {fresh}")
    check(visit(fresh) == (other, "a=1", None), "the visitor didn't stay on the new copy")
    b.deploy(source(""))
    until("no more cookies", lambda: visit()[2] is None, 60)
    b.deploy(kept)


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
    b.main.api("PUT", f"/cluster/servers/{b.id(entry.name)}/entry", {"entry": True})
    b.main.api("PUT", "/deploy/tunnel", {"token": "e2e"})
    try:
        b.deploy(version("one"))
        until("the first version for everyone", lambda: len(got("one")) == 80, 120)
        b.deploy(version("two"), wait=False)
        until("some visitors to get the new version", lambda: got("two"), 120)
        first = got("two")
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


scenario.part("rules")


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
        code = "import sys, urllib.request; [urllib.request.urlopen('http://dns:8055/' + at, sys.argv[1].encode(), timeout=5) for at in ('clear-a', 'add-a')]"
        docker("run", "--rm", "--network", b.network, PYTHON, "python3", "-Iuc", code, json.dumps({"host": host + ".", "addresses": [ip]}))
        for server in b.servers.values():
            server.sh(f"grep -v {host} /etc/hosts > /tmp/hosts; echo '{ip} {host}' >> /tmp/hosts; cat /tmp/hosts > /etc/hosts")
    state = lambda: b.view(b.servers[b.leader()])["activity"]["issuing"].get(host, {}).get("state")
    points_at(address_of(f"{b.name}-dns"))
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


PROVIDER = """
import http.server, json, os, urllib.parse, urllib.request
records = {("taken.own.test", "A"): ["198.51.100.1"]}

def tell_dns(what, name, value):
    body = json.dumps({"host": name + ".", "value": value}).encode()
    urllib.request.urlopen(urllib.request.Request(f"http://{os.environ['DNS']}:8055/{what}", body), timeout=5).read()

class Provider(http.server.BaseHTTPRequestHandler):
    def answer(self, result, status=200):
        body = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def handle_any(self):
        url = urllib.parse.urlsplit(self.path)
        query = {key: values[0] for key, values in urllib.parse.parse_qs(url.query).items()}
        if url.path == "/all":
            return self.answer([[name, kind, values] for (name, kind), values in records.items()])
        if self.headers.get("Authorization") != "Bearer own-key":
            return self.answer({"error": "that key is wrong"}, 403)
        if self.command == "GET" and url.path == "/zones":
            return self.answer({"zones": ["own.test"]})
        if self.command == "GET" and url.path == "/records":
            return self.answer({"values": records.get((query["name"], query["type"]), [])})
        if self.command == "PUT" and url.path == "/records":
            sent = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            at = sent["name"], sent["type"]
            records.pop(at, None)
            if sent["values"]:
                records[at] = sent["values"]
            if sent["type"] == "TXT":
                tell_dns("clear-txt", sent["name"], "")
                for value in sent["values"]:
                    tell_dns("set-txt", sent["name"], value)
            return self.answer({})
        self.answer({"error": "there's no such request"}, 404)

    do_GET = do_PUT = do_POST = do_DELETE = handle_any

http.server.ThreadingHTTPServer(("", 8080), Provider).serve_forever()
"""


@scenario("someone's own DNS provider keeps the records and proves the domain")
def own_provider(b):
    entry = b.workers[0]
    provider = f"""
[services.acme-dns]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(PROVIDER)}]
port = 8080
background = true
init = true
reached_by = []
env = {{ DNS = "{address_of(f"{b.name}-dns")}" }}
"""
    dns = 'dns = { service = "acme-dns", key = "${OWN_DNS}" }'
    held = lambda: {(name, kind, *values) for name, kind, values in json.loads(b.where("acme-dns")[0].inside(
        "acme-dns", "python3 -Ic \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:8080/all').read().decode())\""))}
    shown = lambda: {d["domain"]: d for d in b.view()["traffic"]["domains"]}
    theirs = ("taken.own.test", "A", "198.51.100.1")

    b.main.api("PUT", "/deploy/services/web/secrets/OWN_DNS", {"value": "wrong"}, b.token)
    b.deploy(web(text="own", extra=f'domains = ["*.own.test", "taken.own.test"]\n{dns}') + provider)
    until("the provider's words to be shown", lambda: "that key is wrong" in (shown()["*.own.test"]["problem"] or ""), 120)
    b.main.api("PUT", "/deploy/services/web/secrets/OWN_DNS", {"value": "own-key"}, b.token)
    until("the records", lambda: {("*.own.test", "A", "203.0.113.7"), ("*.own.test", "AAAA", "2001:db8::7"), theirs} <= held(), 180)
    until("the wildcard to answer", lambda: curl(entry, "acme.own.test").split() == ["own", "200"], 300)
    until("the certificate check to be cleaned up", lambda: not any(row[0].startswith("_acme-challenge") for row in held()), 60)
    check("taken.own.test already has" in (shown()["taken.own.test"]["problem"] or ""), f"it didn't say a record was taken: {shown()}")
    b.deploy(web(text="own") + provider)
    until("only the records it made to go", lambda: held() == {theirs}, 120)


def codes(server, domain, times):
    """The statuses of several requests that one visitor makes in a row."""
    urls = [part for n in range(times) for part in ("-o", "/dev/null", f"https://{domain}/{n}")]
    return docker("run", "--rm", "--network", server.bed.network, CURL, "-sk", "--max-time", "5", "-w", "%{http_code}\n",
                  "--resolve", f"{domain}:443:{address(server)}", *urls, check=False).stdout.split()


@scenario("the entry turns visitors away, slows them down and redirects them")
def visitors(b):
    entry, host = b.workers[0], "echo.example.test"
    copies = lambda: [sorted(s.containers("echo")) for s in b.workers]
    b.deploy(echo())
    until("the echo to answer", lambda: "200" in curl(entry, host), 180)
    before = copies()

    b.deploy(echo() + """
[services.echo.visitors]
headers = { X-Frame-Options = "DENY", Server = "" }
redirects = { "/old" = "/new", "/docs/*" = "https://docs.example.test/*" }
""")
    seen = until("the headers", lambda: (out := curl(entry, host, "/", "https", "-i").lower()) and "x-frame-options: deny" in out and out, 60)
    check("\nserver:" not in seen, f"a header wasn't taken off: {seen}")
    for path, to in [("/old?a=1", f"https://{host}/new?a=1"), ("/docs/a/b?c=d", "https://docs.example.test/a/b?c=d")]:
        out = curl(entry, host, path)
        check(out.split()[-1] == to, f"{path} answered {out}")
    check("asked for /older" in curl(entry, host, "/older"), "a longer path was redirected too")

    b.deploy(echo() + '[services.echo.visitors]\nallow = ["203.0.113.0/24"]\n')
    until("everyone else to be turned away", lambda: "403" in curl(entry, host), 60)
    b.deploy(echo() + '[services.echo.visitors]\nallow = ["0.0.0.0/0", "::/0"]\n')
    until("everyone to get in", lambda: "200" in curl(entry, host), 60)
    b.deploy(echo() + '[services.echo.visitors]\nallow = ["0.0.0.0/0"]\nblock = ["0.0.0.0/0"]\n')
    until("a block to win", lambda: "403" in curl(entry, host), 60)

    b.deploy(echo() + '[services.echo.visitors]\nlimit = "5/m"\n')
    until("the limit", lambda: codes(entry, host, 9)[-4:] == ["429"] * 4, 60)
    out = curl(entry, host, "/", "https", "-i").lower()
    check("retry-after: " in out and "asked for" not in out, f"over the limit, it answered {out}")
    shown = next(d for d in b.view()["traffic"]["domains"] if d["domain"] == host)
    check(shown["rules"] == ["5 requests a minute for each visitor"], f"it shows {shown}")
    b.deploy(echo())
    until("the limit to go", lambda: codes(entry, host, 9) == ["200"] * 9, 60)
    check(copies() == before, "changing the rules restarted the service")


KIT = "a password for the test"


@scenario("people sign in at the entry, and only the right ones get through")
def signing_in(b):
    entry, host = b.workers[0], "echo.example.test"
    b.deploy(echo() + '[services.echo.visitors]\nsign_in = { roles = ["developer"] }\n')
    until("visitors to be asked", lambda: curl(entry, host).split()[-1] == "401", 180)
    page = curl(entry, host, "/a?b=c", "https", "-H", "Accept: text/html")
    check("name=password" in page and "asked for" not in page, f"a browser got {page}")
    for name in ("kit", "mel"):
        b.main.api("POST", "/people", {"username": name, "password": KIT, "role": "limited", "confirm": PASSWORD})
    ids = {p["name"]: p["id"] for p in b.main.api("GET", "/people")["people"]}
    b.main.api("PUT", f"/people/{ids['kit']}/roles", {"roles": [{"role": "developer"}]})

    def send(name, password, origin=f"https://{host}"):
        return curl(entry, host, "/_innos/sign-in", "https", "-i", "-H", f"Origin: {origin}", "--data-urlencode", f"username={name}",
                    "--data-urlencode", f"password={password}", "--data-urlencode", "to=/a?b=c")

    def cookie(out):
        found = [line.split(": ", 1)[1].split(";")[0] for line in out.splitlines() if line.lower().startswith("set-cookie: ")]
        return found[0] if found else None

    visit = lambda sent: curl(entry, host, "/a?b=c", "https", "-H", f"Cookie: {sent}; theirs=1", "-H", "X-Innos-User: ada")
    try:
        for who, out in {"a wrong password": send("kit", "wrong"), "someone without the role": send("mel", KIT),
                         "another site": send("kit", KIT, "https://evil.example.test")}.items():
            check(not cookie(out), f"{who} got in: {out}")
        out = until("someone with the role to get in", lambda: (out := send("kit", KIT)) and cookie(out) and out, 30)
        check(f"https://{host}/a?b=c" in out, f"signing in leads to {out}")
        kit = cookie(out)
        seen = visit(kit)
        check("asked for /a?b=c" in seen and "x-innos-user: kit" in seen.lower(), f"the service saw {seen}")
        check("innos_in" not in seen and "ada" not in seen and "theirs=1" in seen, f"the service saw too much: {seen}")
        check(visit(kit[:-2] + "xx").split()[-1] == "401", "a changed cookie got in")

        out = docker("run", "--rm", "--network", b.network, CURL, "-sk", "-o", "/dev/null", "-w", "%{redirect_url}", "-H",
                     f"Authorization: Bearer {b.main.admin()}", f"https://{address(b.main)}:8090/api/visit?to={host}/a").stdout
        check(out.startswith(f"https://{host}/_innos/enter?pass="), f"the control panel sends people to {out}")
        ada = cookie(curl(entry, host, out.removeprefix(f"https://{host}"), "https", "-i"))
        check(ada and "x-innos-user: ada" in visit(ada).lower(), "an administrator didn't get in through the control panel")
    finally:
        for name in ("kit", "mel"):
            b.main.api("DELETE", f"/people/{ids[name]}")
    until("a removed person to be signed out", lambda: visit(kit).split()[-1] == "401", 90)


CALLER = """
import socket, socketserver
class Caller(socketserver.BaseRequestHandler):
    def handle(self):
        got = b""
        while len(got) < 30:
            more = self.request.recv(100)
            if not more:
                return
            got += more
        self.request.sendall(f"{got[:12].hex()} {socket.inet_ntoa(got[16:20])} {got[28:].decode()}".encode())
socketserver.ThreadingTCPServer.allow_reuse_address = True
socketserver.ThreadingTCPServer(("", 7000), Caller).serve_forever()
"""
CALL = """
import socket, sys
s = socket.create_connection((sys.argv[1], 2710), 5)
s.sendall(b"hi")
print(s.getsockname()[0], s.recv(100).decode())
"""


@scenario("a public port says who's connecting, and keeps out blocked addresses")
def callers(b):
    entry = b.workers[0]
    source = lambda rules: f"""
[services.game]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(CALLER)}]
background = true
init = true
public = ["2710:7000"]
[services.game.visitors]
proxy = true
{rules}
"""
    call = lambda: docker("run", "--rm", "--network", b.network, PYTHON, "python3", "-Iuc", CALL, address(entry), check=False).stdout.split()
    b.deploy(source(""))
    me, start, seen, said = until("the port to answer", lambda: len(out := call()) == 4 and out, 90)
    check((start, said) == ("0d0a0d0a000d0a515549540a", "hi") and seen == me, f"the service was told {start} {seen} {said}, and it was {me}")
    b.deploy(source('block = ["0.0.0.0/0"]'))
    until("the port to turn it away", lambda: len(call()) < 4, 60)


def certificate_from(name, *domains):
    """A certificate and its key, from an authority nobody knows."""
    with tempfile.TemporaryDirectory() as at:
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "90", "-subj", f"/CN={name}",
                        "-addext", "subjectAltName=" + ",".join(f"DNS:{domain}" for domain in domains),
                        "-keyout", f"{at}/key", "-out", f"{at}/cert"], check=True, capture_output=True)
        return Path(at, "cert").read_text() + Path(at, "key").read_text()


@scenario("a service brings its own certificate, and a new one is used right away")
def own_certificate(b):
    entry, host = b.workers[0], "brought.example.test"
    put = lambda text: b.main.api("PUT", "/deploy/services/web/secrets/OWN_CERTIFICATE", {"value": text}, b.token)
    shown = lambda: next(d for d in b.view()["traffic"]["domains"] if d["domain"] == host)
    served = lambda: curl(entry, host, "/", "https", "-v")
    put(certificate_from("elsewhere", "other.example.test"))
    b.deploy(web(extra=f'domains = ["{host}"]\ncertificate = "${{OWN_CERTIFICATE}}"'))
    until("it to say the certificate is for something else", lambda: shown()["problem"], 90)
    put(certificate_from("first", host))
    until("the certificate", lambda: "issuer: CN=first" in served(), 90)
    until("it to be shown", lambda: not shown()["problem"] and shown()["certificate"]["own"], 60)
    put(certificate_from("second", host))
    until("the new certificate", lambda: "issuer: CN=second" in served(), 90)


VAULT = '''
import os, socket, socketserver, ssl, threading
def told(header):
    assert header[:12] == b"\\r\\n\\r\\n\\0\\r\\nQUIT\\n", header
    return socket.inet_ntoa(header[16:20])
class Vault(socketserver.BaseRequestHandler):
    def handle(self):
        who = told(self.request.recv(28, socket.MSG_WAITALL))
        with context.wrap_socket(self.request, server_side=True) as visitor:
            visitor.recv(65536)
            text = f"vault {who}".encode()
            visitor.sendall(b"HTTP/1.1 200 OK\\r\\nConnection: close\\r\\nContent-Length: %d\\r\\n\\r\\n%s" % (len(text), text))
open("/tmp/pem", "w").write(PEM)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("/tmp/pem")
socketserver.ThreadingTCPServer.allow_reuse_address = True
threading.Thread(target=socketserver.ThreadingTCPServer(("", 8443), Vault).serve_forever, daemon=True).start()
udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp.bind(("", 7001))
while True:
    data, who = udp.recvfrom(65535)
    udp.sendto(f"{told(data)} {data[28:].decode()}".encode(), who)
'''
KNOCK = '''
import socket, sys
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.settimeout(3)
s.connect((sys.argv[1], 2720))
for text in ("knock 0", "knock 1", "x" * 4000):
    s.send(text.encode())
    print(s.getsockname()[0], s.recv(65535).decode())
'''


@scenario("a service does its own encryption, and hears who's there through a witness")
def sealed(b):
    entry = b.witness if b.layout.witness else b.workers[0]
    certificate = certificate_from("vault", "vault.example.test")
    source = lambda rules="": web(extra='domains = ["shop.example.test"]') + web("api", text="api", extra='domains = ["api.example.test"]') + f"""
[services.vault]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(f"PEM = {certificate!r}" + VAULT)}]
port = 8443
background = true
init = true
protocol = "tls"
domains = ["*.vault.example.test"]
public = ["2720:7001/udp"]
reached_by = []
[services.vault.visitors]
proxy = true
{rules}
"""
    b.deploy(source())
    for host in ("a.vault.example.test", "a.b.vault.example.test"):
        shown = until(f"{host} to answer", lambda: "200" in (out := curl(entry, host, "/", "https", "-v")) and out, 90)
        check(re.search(r"^vault \d+\.\d+\.\d+\.\d+$", shown, re.M) and "issuer: CN=vault" in shown, f"{host} got {shown}")
        out = curl(entry, host, "/a?b=c", "http").split()
        check(out[-2:] == ["308", f"https://{host}/a?b=c"], f"plain HTTP got {out}")
    until("the other sites to answer on the same port", lambda: curl(entry, "shop.example.test").split() == ["hello", "200"], 120)
    view = next(d for d in b.view()["traffic"]["domains"] if d["service"] == "vault")
    check(view["sealed"] and not view["certificate"], f"it shows {view}")

    also = address(entry).rpartition(".")[0] + ".250"
    entry.sh(f"ip address add {also}/32 dev eth0")
    knock = lambda at: docker("run", "--rm", "--network", b.network, PYTHON, "python3", "-Iuc", KNOCK, at, check=False).stdout.splitlines()
    for at in (address(entry), also):
        said = until(f"datagrams to {at} to be answered", lambda: len(out := knock(at)) == 3 and out, 60)
        for sent, line in zip(("knock 0", "knock 1", "x" * 4000), said):
            me, told, text = line.split(" ", 2)
            check(me == told and text == sent, f"the service was told {line[:80]}")
    if b.layout.witness:
        check(not entry.containers("vault", all=True), "the witness runs the service")
    b.deploy(source('block = ["0.0.0.0/0"]'))
    until("visitors to be turned away", lambda: "200" not in curl(entry, "a.vault.example.test") and not knock(also), 60)


def unpacked(part):
    return base64.urlsafe_b64decode(part + "=" * (-len(part) % 4))


def verified(token, keys):
    """The token's claims, if one of the keys signed it (RSA with SHA-256)."""
    header, claims, signature = token.split(".")
    key = next(k for k in keys if k["kid"] == json.loads(unpacked(header))["kid"])
    n, e = (int.from_bytes(unpacked(key[part])) for part in ("n", "e"))
    size = (n.bit_length() + 7) // 8
    shown = pow(int.from_bytes(unpacked(signature)), e, n).to_bytes(size)
    digest = bytes.fromhex("3031300d060960864801650304020105000420") + hashlib.sha256(f"{header}.{claims}".encode()).digest()
    check(shown == b"\0\1" + b"\xff" * (size - len(digest) - 3) + b"\0" + digest, "the signature is wrong")
    return json.loads(unpacked(claims))


@scenario("a service gets a token that anyone can check at the identity domain")
def vouched(b):
    entry = b.workers[0]
    kept = web(extra='domains = ["shop.example.test"]') + web("api", text="api", extra='domains = ["api.example.test"]')
    b.deploy('[identity]\ndomain = "id.example.test"\n' + kept + client("app", extra='identity = { audience = "https://vault.example.test" }'))
    read = lambda path: json.loads(curl(entry, "id.example.test", path).rsplit("\n", 1)[0])
    said = until("the identity domain to answer", lambda: read("/.well-known/openid-configuration"), 180)
    check(said["issuer"] == "https://id.example.test" and said["jwks_uri"] == "https://id.example.test/.well-known/jwks.json", f"it says {said}")
    token = until("the token", lambda: b.where("app")[0].inside("app", 'cat "$INNOS_IDENTITY_TOKEN_FILE"'), 90)
    claims = verified(token, read("/.well-known/jwks.json")["keys"])
    check((claims["iss"], claims["sub"], claims["aud"]) == ("https://id.example.test", "cluster:app", "https://vault.example.test"), f"it claims {claims}")
    check(0 < claims["exp"] - time.time() <= 3600, f"it runs out at {claims['exp']}")
    b.deploy(kept)
    until("the identity domain to stop answering", lambda: "issuer" not in curl(entry, "id.example.test", "/.well-known/openid-configuration"), 60)


COLLECTOR = '''
import http.server
class Take(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        open("/tmp/got", "ab").write(self.path.encode() + b" " + self.rfile.read(int(self.headers["content-length"])) + b"\\n")
        self.send_response(200)
        self.send_header("content-length", "0")
        self.end_headers()
http.server.HTTPServer(("", 4318), Take).serve_forever()
'''


@scenario("a request can be followed from the entry to the service that answers it")
def traced(b):
    entry = b.workers[0]
    collector = b.helper("traces", PYTHON, "python", "-c", COLLECTOR)
    kept = web(extra='domains = ["shop.example.test"]') + web("api", text="api", extra='domains = ["api.example.test"]')
    b.deploy('[traces]\nurl = "http://traces:4318"\n' + kept + echo().rstrip() + "\ntraces = true\n")
    until("the echo to answer", lambda: "asked for" in curl(entry, "echo.example.test"), 180)
    ours, parent = "4bf92f3577b34da6a3ce929d0e0e4736", "00f067aa0ba902b7"
    body = curl(entry, "echo.example.test", "/private?secret=1", "https", "-H", f"traceparent: 00-{ours}-{parent}-01")
    found = re.search(r"traceparent: 00-(\w{32})-(\w{16})-01", body, re.I)
    check(found and found[1] == ours and found[2] != parent, f"the service was sent {body}")
    fresh = re.search(r"traceparent: 00-(\w{32})-", curl(entry, "echo.example.test"), re.I)
    check(fresh and fresh[1] != ours, "a request without a trace didn't start one")
    got = lambda: docker("exec", collector, "cat", "/tmp/got", check=False).stdout
    until("both requests to arrive", lambda: ours in got() and fresh[1] in got(), 60)
    check(found[2] in got() and parent in got() and "/v1/traces" in got(), "the entry's part isn't between the two")
    check("secret=1" not in got(), "it sent what comes after the ?")
    where = b.where("echo")[0]
    check(where.inside("echo", "printenv OTEL_EXPORTER_OTLP_ENDPOINT") == "http://traces:4318", "the service isn't told where to send its own")
    b.deploy(kept)


@scenario("a visitor wakes a service that's asleep")
def woken(b):
    entry = b.workers[0]
    kept = web(extra='domains = ["shop.example.test"]') + web("api", text="api", extra='domains = ["api.example.test"]')
    b.deploy(kept + web("quiet", text="awake", copies='{ min = 0, max = 2, idle = "1m" }', extra='background = true\ndomains = ["quiet.example.test"]'))
    until("it to answer", lambda: curl(entry, "quiet.example.test").split() == ["awake", "200"], 180)
    until("it to fall asleep", lambda: not b.where("quiet"), 240)
    said = curl(entry, "quiet.example.test", "/", "https", "--max-time", "90")
    check(said.split()[:2] == ["awake", "200"], f"the visitor got {said}")
    b.deploy(kept)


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
