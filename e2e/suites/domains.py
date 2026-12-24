"""Public domains: certificates from a test authority, routing and entry servers."""

import io
import json
import subprocess
import tarfile

from bed import check, docker, until
from suites._shared import suite, web

CURL = "curlimages/curl:8.16.0"
PEBBLE = "ghcr.io/letsencrypt/pebble:2.8.0"
DNS = "ghcr.io/letsencrypt/pebble-challtestsrv:2.8.0"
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
