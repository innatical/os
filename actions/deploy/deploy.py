import json
import os
import re
import subprocess
import sys
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request


def fail(message):
    print(f"::error::{message}")
    sys.exit(1)


def identity(audience):
    url = os.environ.get("ACTIONS_ID_TOKEN_REQUEST_URL")
    if not url:
        fail("Give the job `permissions: id-token: write` so it can deploy as this repository.")
    request = urllib.request.Request(
        f"{url}&audience={urllib.parse.quote(audience)}",
        headers={"Authorization": f"bearer {os.environ['ACTIONS_ID_TOKEN_REQUEST_TOKEN']}"},
    )
    with urllib.request.urlopen(request, timeout=30) as reply:
        return json.load(reply)["value"]


class Cluster:
    def __init__(self, server, token):
        self.api = server.rstrip("/") + "/api"
        self.token = token

    def call(self, method, path, body=None):
        request = urllib.request.Request(
            self.api + path,
            data=None if body is None else json.dumps(body).encode(),
            method=method,
            headers={"Authorization": f"Bearer {self.token}", "Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=120) as reply:
                return reply.status, json.load(reply)
        except urllib.error.HTTPError as error:
            text = error.read().decode(errors="replace")
            try:
                return error.code, json.loads(text)
            except ValueError:
                return error.code, {"error": text}
        except (urllib.error.URLError, TimeoutError) as error:
            fail(f"Couldn't reach {self.api}: {getattr(error, 'reason', error)}")


def merged(base, changes):
    out = dict(base)
    for key, change in changes.items():
        kept = out.get(key)
        out[key] = merged(kept, change) if isinstance(kept, dict) and isinstance(change, dict) else change
    return out


def entries(spec):
    for section in ("services", "jobs"):
        for entry in (spec.get(section) or {}).values():
            if isinstance(entry, dict):
                yield entry


def secrets(spec):
    names = set()
    for entry in entries(spec):
        for secret in entry.get("secrets") or []:
            names.add(secret["name"] if isinstance(secret, dict) else secret)
        registry, dns = entry.get("registry"), entry.get("dns")
        password = registry.get("password") if isinstance(registry, dict) else None
        key = dns.get("key") if isinstance(dns, dict) else dns
        for reference in (password, entry.get("tunnel"), key, entry.get("certificate")):
            if isinstance(reference, str) and (found := re.fullmatch(r"\$\{(\w+)\}", reference)):
                names.add(found.group(1))
    return sorted(names)


def pin(source, spec):
    images = {e["image"] for e in entries(spec) if isinstance(e.get("image"), str) and "@" not in e["image"]}
    for image in sorted(images):
        found = subprocess.run(
            ["docker", "buildx", "imagetools", "inspect", image, "--format", "{{json .Manifest}}"],
            capture_output=True,
            text=True,
        )
        if found.returncode != 0:
            fail(f"Couldn't look up {image}: {found.stderr.strip()}")
        digest = json.loads(found.stdout)["digest"]
        print(f"{image} is {digest}")
        pattern = re.compile(r"""(image\s*=\s*)(["'])""" + re.escape(image) + r"\2")
        source = pattern.sub(lambda m: f'{m.group(1)}"{image}@{digest}"', source)
    return source


def event():
    try:
        with open(os.environ["GITHUB_EVENT_PATH"]) as file:
            return json.load(file)
    except (KeyError, OSError, ValueError):
        return {}


def pull_request():
    """The number of the pull request this runs for, and whether it was just closed."""
    found = event()
    if "pull_request" not in found:
        return None, False
    return found.get("number"), found.get("action") == "closed"


def commit():
    """What this deploys: the pull request, or the commit the workflow runs for."""
    found = event()
    pull = found.get("pull_request")
    if pull:
        return {
            "id": pull["head"]["sha"],
            "message": f"{pull['title']} (#{pull['number']})",
            "author": pull["user"]["login"],
        }
    sha = os.environ.get("GITHUB_SHA")
    head = found.get("head_commit") or {}
    if head.get("id") == sha and head.get("message"):
        return {"id": sha, "message": head["message"], "author": (head.get("author") or {}).get("name") or ""}
    try:
        log = subprocess.run(
            ["git", "-c", "safe.directory=*", "log", "-1", "--format=%an%n%s", sha or "HEAD"],
            capture_output=True,
            text=True,
        )
    except OSError:
        return None
    if log.returncode != 0 or not sha:
        return None
    author, _, message = log.stdout.partition("\n")
    return {"id": sha, "message": message, "author": author}


def filled(value, number):
    if isinstance(value, str):
        return value.replace("{number}", str(number))
    if isinstance(value, list):
        return [filled(item, number) for item in value]
    if isinstance(value, dict):
        return {key: filled(item, number) for key, item in value.items()}
    return value


def address(reply):
    try:
        services = tomllib.loads(reply.get("file") or "").get("services") or {}
    except ValueError:
        return ""
    found = [domain for service in services.values() for domain in service.get("domains") or [] if "*" not in domain]
    return f"https://{min(found, key=len)}" if found else ""


def main():
    server = os.environ["INNOS_SERVER"]
    if not server:
        fail("Set server to the cluster's address.")
    if "://" not in server:
        server = "https://" + server
    project = os.environ["GITHUB_REPOSITORY"].split("/")[1].lower()
    path = os.environ["INNOS_FILE"]
    try:
        source = open(path).read()
    except OSError as error:
        fail(f"Couldn't read {path}: {error.strerror}")
    spec = tomllib.loads(source)
    environment = os.environ.get("INNOS_ENVIRONMENT")
    closed = False
    if environment:
        changes = (spec.get("environments") or {}).get(environment)
        if not isinstance(changes, dict):
            fail(f"There's no [environments.{environment}] in {path}.")
        if "each" in changes:
            number, closed = pull_request()
            if not number:
                fail(f"[environments.{environment}] is for pull requests, so run this on the pull_request event.")
            environment = f"{environment}-{number}"
            changes = filled({key: value for key, value in changes.items() if key != "each"}, number)
        spec = merged(spec, changes)
        project = f"{project}-{environment}"
    cluster = Cluster(server, identity(os.environ["INNOS_AUDIENCE"]))

    if closed:
        status, reply = cluster.call("DELETE", f"/dev/projects/{project}")
        if status == 200:
            print(f"Removed {project}")
        else:
            print(f"::warning::{project} is still there ({status}): {reply.get('detail') or reply.get('error')}. The cluster removes it after a few quiet days.")
        return

    for name in secrets(spec):
        value = os.environ.get(name)
        if not value:
            continue
        status, reply = cluster.call("PUT", f"/deploy/projects/{project}/secrets/{name}", {"value": value})
        if status != 200:
            fail(f"Setting {name} failed ({status}): {reply.get('detail') or reply.get('error', reply)}")
        print(f"Set {name}")

    if os.environ["INNOS_PIN"] == "true":
        source = pin(source, spec)

    body = {"source": source, "commit": commit()}
    if environment:
        body["environment"] = environment
    status, reply = cluster.call("PUT", f"/dev/projects/{project}", body)
    if status != 200:
        fail(f"The cluster refused the deploy ({status}): {reply.get('detail') or json.dumps(reply)}")
    release = (reply.get("release") or {}).get("id")
    print(f"Release {release}")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        output.write(f"release={release or ''}\nurl={address(reply)}\n")
    if os.environ["INNOS_WAIT"] != "true" or release is None:
        return

    deadline = time.monotonic() + int(os.environ["INNOS_TIMEOUT"]) * 60
    while time.monotonic() < deadline:
        status, reply = cluster.call("GET", f"/dev/projects/{project}")
        latest = reply.get("release") or {}
        if status == 200 and latest.get("id") == release:
            if latest.get("status") == "done":
                print("Deployed")
                return
            if latest.get("status") == "failed":
                fail(latest.get("error") or "The release failed.")
            if latest.get("status") == "replaced":
                print("A newer deploy replaced this one.")
                return
        time.sleep(5)
    fail(f"The release didn't finish in {os.environ['INNOS_TIMEOUT']} minutes.")


main()
