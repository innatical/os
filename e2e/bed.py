"""A disposable innos cluster in Docker: a witness, two servers, an S3 server, a webhook receiver and an image cache."""

import atexit
import io
import json
import os
import re
import secrets
import ssl
import subprocess
import tarfile
import time
import urllib.error
import urllib.request
from contextlib import contextmanager
from pathlib import Path

IMAGE = os.environ.get("INNOS_E2E_IMAGE", "innos-drill")
OLDER = os.environ.get("INNOS_E2E_OLDER", "innos-older")
LOGS = Path(os.environ.get("INNOS_E2E_LOGS", "target/e2e-logs"))
KEEP = os.environ.get("INNOS_E2E_KEEP")
RCLONE = "rclone/rclone:1.71"
REGISTRY = "registry:3"
PYTHON = "python:3.14-alpine"
BUSYBOX = "busybox:1.37"
USER, PASSWORD = "ada", "innos-e2e-password"
ACCESS, SECRET = "e2e-access", "e2e-secret-key"
BUCKET = json.loads(os.environ.get("INNOS_E2E_BUCKET", "null"))
RETRIED_FOR = 90
SERVERS = ("witness", "one", "two")

# Starts innos again when it dies, like systemd does.
START = """
sed '$d' "$(command -v start)" > /run/start-e2e
cat >> /run/start-e2e <<'LOOP'
while :; do
    innos & innos=$!
    trap 'kill -TERM $innos; wait $innos; exit' TERM INT
    wait $innos || true
    sleep 1
done
LOOP
if [ -n "${E2E_DISK:-}" ]; then
    disk=/disk/$(hostname)-$E2E_BED.img
    [ -f "$disk" ] || { truncate -s "$E2E_DISK" "$disk"; mkfs.ext4 -q -m 0 "$disk"; }
    for n in $(seq 0 63); do [ -b /dev/loop$n ] || mknod /dev/loop$n b 7 $n; done
    mkdir -p /mnt/disk
    mount -o loop "$disk" /mnt/disk
    for part in /var/lib/innos /var/lib/docker /home /var/lib/innos-accounts; do
        mkdir -p "/mnt/disk$part" "$part"
        mount --bind "/mnt/disk$part" "$part"
    done
fi
exec sh /run/start-e2e
"""
MIRRORS = ["http://cache:5000", "https://mirror.gcr.io"]
SYSTEMD = {
    "registry-mirrors": MIRRORS, "insecure-registries": ["cache:5000"],
    "bip": "10.200.0.1/24", "default-address-pools": [{"base": "10.201.0.0/16", "size": 24}],
}

# Asks ext4 to stop at once and forget what it hasn't written (EXT4_IOC_SHUTDOWN, without flushing its log).
POWER_CUT = """
import fcntl, os, struct
fcntl.ioctl(os.open("/proc/1/root/mnt/disk", os.O_RDONLY), 0x8004587D, struct.pack("I", 2))
"""

REGISTRY_DOWN = re.compile(
    r"Unable to find image .*Error response from daemon: .*"
    r"(HTTP status: 5\d\d|TLS handshake timeout|i/o timeout|connection reset|Client\.Timeout|context deadline exceeded|\bEOF\b)",
    re.DOTALL,
)

INSECURE = ssl.create_default_context()
INSECURE.check_hostname = False
INSECURE.verify_mode = ssl.CERT_NONE


class Failed(AssertionError):
    pass


class Refused(Exception):
    pass


class Stopped(Exception):
    pass


def say(text):
    print(f"{time.strftime('%H:%M:%S')}  {text}", flush=True)


def run(*args, check=True, timeout=600, stdin=None):
    done = subprocess.run(args, capture_output=True, text=True, timeout=timeout, input=stdin)
    if check and done.returncode:
        raise failure(args, done)
    return done


def failure(args, done):
    return Failed(f"{' '.join(args)[:300]} exited {done.returncode}: {(done.stderr or done.stdout)[-1500:]}")


def docker_command(*args):
    return ["docker", *args]


def docker(*args, check=True, **options):
    for wait in (5, 10, 20, 40, None):
        done = run(*docker_command(*args), check=False, **options)
        if done.returncode and wait and REGISTRY_DOWN.search(done.stderr):
            say(f"        a registry didn't answer, trying again in {wait}s: {done.stderr.strip()[-300:]}")
            time.sleep(wait)
            continue
        if check and done.returncode:
            raise failure(("docker", *args), done)
        return done


def check(condition, message):
    if not condition:
        raise Failed(message)


def until(what, test, seconds=120, every=1.5):
    """Waits for test() to return something truthy, and says what it last saw when it never does."""
    deadline = time.monotonic() + seconds
    last = None
    while True:
        try:
            last = test()
            if last:
                return last
        except (Failed, OSError, StopIteration, KeyError, IndexError, TypeError, ValueError, subprocess.TimeoutExpired) as error:
            last = error
        if time.monotonic() > deadline:
            raise Failed(f"waited {seconds}s for {what}; last saw {str(last)[:800]!r}")
        time.sleep(every)


def always(what, test, seconds, every=1):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        check(test(), f"{what} stopped being true")
        time.sleep(every)


class Reply:
    def __init__(self, status, text):
        self.status = status
        self.text = text

    @property
    def json(self):
        try:
            return json.loads(self.text)
        except ValueError:
            return self.text or None

    def __repr__(self):
        return f"{self.status} {self.text[:600]}"


class Server:
    def __init__(self, bed, name):
        self.bed = bed
        self.name = name
        self.container = f"{bed.name}-{name}"
        self.hostname = f"innos-{name}"
        self.port = None
        self.token = None

    def command(self, script, stdin=False):
        """What to run on this computer to run a script on the server."""
        return docker_command("exec", *(["-i"] if stdin else []), self.container, "sh", "-c", script)

    def sh(self, script, check=True, timeout=300, stdin=None):
        return run(*self.command(script, stdin is not None), check=check, timeout=timeout, stdin=stdin).stdout.strip()

    def find_port(self):
        out = docker("port", self.container, "8090/tcp").stdout.split()[0]
        self.port = int(out.rsplit(":", 1)[1])

    def request(self, method, path, body=None, token=None, timeout=120, headers=None, scheme="https"):
        send = {"content-type": "application/json", **(headers or {})}
        if token:
            send["authorization"] = f"Bearer {token}"
        data = None if body is None else json.dumps(body).encode()
        ask = urllib.request.Request(f"{scheme}://127.0.0.1:{self.port}{path}", data=data, method=method, headers=send)
        try:
            with urllib.request.urlopen(ask, timeout=timeout, context=INSECURE if scheme == "https" else None) as reply:
                return Reply(reply.status, reply.read().decode(errors="replace"))
        except urllib.error.HTTPError as error:
            return Reply(error.code, error.read().decode(errors="replace"))

    def http(self, method, path, body, code):
        """Talks to a server that isn't set up yet, which only answers plain HTTP."""
        return self.request(method, path, body, headers={"authorization": f"Setup {code}"}, scheme="http")

    def wait_http(self):
        until(f"{self.name} to wait for its setup", lambda: self.request("GET", "/api/status", scheme="http", timeout=5).status == 200, 90)

    def api(self, method, path, body=None, token=None, want=(200, 201, 202, 204), timeout=120):
        reply = self.request(method, "/api" + path, body, token or self.admin(), timeout)
        if isinstance(want, int):
            want = (want,)
        check(reply.status in want, f"{self.name}: {method} {path} answered {reply}, wanted {want}")
        return reply.json

    def admin(self):
        if self is self.bed.main and self.bed.admin:
            return self.bed.admin
        if not self.token:
            made = self.request("POST", "/api/login", {"username": USER, "password": PASSWORD})
            check(made.status == 200, f"signing in to {self.name} answered {made}")
            self.token = made.json["token"]
        return self.token

    def up(self):
        try:
            return self.request("GET", "/api/status", timeout=5).status == 200
        except OSError:
            return False

    def put(self, files):
        packed = io.BytesIO()
        with tarfile.open(fileobj=packed, mode="w") as tar:
            for name, text in files.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(text.encode())
                entry.mode = 0o755 if "/bin/" in name else 0o644
                tar.addfile(entry, io.BytesIO(text.encode()))
        done = subprocess.run(["docker", "cp", "-", f"{self.container}:/"], input=packed.getvalue(), capture_output=True)
        check(done.returncode == 0, f"copying files to {self.name}: {done.stderr.decode()}")

    def wait(self, seconds=90):
        def answers():
            if docker("inspect", "-f", "{{.State.Running}}", self.container).stdout.strip() != "true":
                raise Stopped(f"{self.name} stopped: {docker('logs', '--tail', '15', self.container).stderr[-1500:]}")
            return self.up()
        until(f"{self.name} to answer", answers, seconds)

    def stop(self, kill=False):
        docker(*(["kill"] if kill else ["stop", "-t", "20"]), self.container)

    def start(self, wait=True):
        docker("start", self.container)
        self.find_port()
        if wait:
            self.wait()

    def cut_power(self):
        """Loses everything that wasn't flushed to the disk. Needs a bed with a disk.
        The server is frozen first, because nothing can still answer once the power is gone."""
        docker("pause", self.container)
        docker("run", "--rm", "--privileged", f"--pid=container:{self.container}", PYTHON, "python3", "-Ic", POWER_CUT)
        docker("kill", self.container)
        disk =f"{self.hostname}-{self.bed.name}.img"
        until(f"{self.name}'s disk to let go", lambda: docker(
            "run", "--rm", "--privileged", BUSYBOX, "sh", "-c", f"! cat /sys/block/loop*/loop/backing_file 2>/dev/null | grep -q {disk}",
            check=False).returncode == 0, 60)

    def cut(self):
        docker("network", "disconnect", self.bed.network, self.container)

    def join(self):
        docker("network", "connect", "--alias", self.hostname, self.bed.network, self.container)

    def restart_innos(self, signal="KILL"):
        """Ends only the innos process, like a crash, leaving its containers running."""
        self.sh(f"kill -{signal} $(cat /var/lib/innos/innos.pid)", check=False)

    def pid(self):
        return self.sh("cat /var/lib/innos/innos.pid", check=False)

    def update(self, image=IMAGE):
        """Replaces innos and restarts it like install.sh does, leaving everything it runs alone."""
        with subprocess.Popen(["docker", "run", "--rm", "--entrypoint", "tar", image, "-cC", "/usr/local/bin", "innos", "inn"], stdout=subprocess.PIPE) as new:
            put = subprocess.run(
                ["docker", "exec", "-i", self.container, "sh", "-c",
                 "cd /usr/local/bin && mkdir -p .new && tar -xC .new && mv .new/innos .new/inn . && rmdir .new"],
                stdin=new.stdout, capture_output=True, text=True, timeout=120)
        check(new.returncode == 0 and put.returncode == 0, f"putting the new version on {self.name}: {put.stderr}")
        before = self.pid()
        self.restart_innos("TERM")
        until(f"innos to restart on {self.name}", lambda: self.pid() not in ("", before), 60)
        self.wait()
        same = self.sh("cmp /proc/$(cat /var/lib/innos/innos.pid)/exe /usr/local/bin/innos && echo same", check=False)
        check(same == "same", f"{self.name} still runs the older version")

    def containers(self, service, all=False):
        out = self.sh(
            f"docker ps {'-a' if all else ''} --filter label=com.docker.compose.project=innos-{service} "
            "--format '{{.Names}}'",
            check=False,
        )
        return out.split()

    def started(self, service):
        """How often a container of the service started since this server did."""
        out = self.sh(
            f"docker events --since 0 --until $(date +%s) --filter event=start --filter label=com.docker.compose.project=innos-{service} "
            "--format '{{.Actor.ID}} {{index .Actor.Attributes \"com.docker.compose.oneoff\"}}'"
        )
        return sum(not line.endswith("True") for line in out.splitlines())

    def inside(self, service, script, timeout=60, check=True, env=None):
        names = self.containers(service)
        if not names:
            raise Failed(f"{service} isn't running on {self.name}")
        flags = " ".join(f"-e {k}" for k in env or {})
        exports = "".join(f"export {k}={quote(v)}; " for k, v in (env or {}).items())
        return self.sh(f"{exports}docker exec {flags} {names[0]} sh -c {quote(script)}", check=check, timeout=timeout)

    def sql(self, service, query, inside="app", check=True):
        return self.inside(
            service,
            f"psql -U app -d {inside} -h /var/run/postgresql -AtX -v ON_ERROR_STOP=1 -c {quote(query)}",
            check=check,
        )


def quote(text):
    return "'" + str(text).replace("'", "'\\''") + "'"


class Bed:
    def __init__(self, name, servers=SERVERS, cluster=True, bucket=None, key=None, extra=None, shared=None, setup=True, env=None, files=None, disk=None, image=IMAGE, systemd=False):
        """bucket: the S3 bucket to connect from the config. shared: another bed whose S3 server and network to use.
        disk: the size of a real filesystem to keep each server's data on, so its power can be cut.
        systemd: the image starts everything itself, like a real server. See systemd.Dockerfile."""
        self.systemd = systemd
        self.name = f"innos-e2e-{name}"
        self.shared = shared
        self.next = None
        self.network = shared.network if shared else self.name
        self.bucket = bucket
        self.key = key or secrets.token_hex(32)
        self.token = "innd_" + secrets.token_hex(20)
        self.cluster_secret = secrets.token_hex(24)
        self.setup_code = "".join(secrets.choice("ABCDEFGHJKMNPQRSTUVWXYZ23456789") for _ in range(16))
        self.admin = None
        self.env = env or {}
        self.files = files or {}
        self.disk = disk
        self.image = image
        self.measured = {}
        self.cluster = cluster
        self.servers = {}
        self.first = servers[0]
        self.configs = extra or {}
        self.helpers = []
        atexit.register(self.close)
        self.clear()
        try:
            self.build(servers, setup)
        except Exception:
            self.collect("start")
            raise

    def build(self, servers, setup):
        if not self.shared:
            docker("network", "create", self.network)
            self.start_helpers()
        self.add_all(servers)
        self.main.wait()
        if setup:
            self.sign_in()
            for server in self.servers.values():
                server.wait()
            if self.cluster:
                self.settle(len(servers))
            self.move_daily_backups()

    def move_daily_backups(self):
        """Keeps the daily backups, which pause services, twelve hours away from the test."""
        policy = self.main.api("GET", "/backups/policy")["policy"]
        self.main.api("PUT", "/backups/policy", policy | {"start": (time.gmtime().tm_hour + 12) % 24})

    def measure(self, what, value):
        self.measured[what] = value
        say(f"        {what}: {value}")

    @contextmanager
    def timed(self, what, within=None):
        began = time.monotonic()
        yield
        took = round(time.monotonic() - began, 1)
        self.measure(what, took)
        check(within is None or took <= within, f"{what} took {took}s, more than {within}s")

    def settle(self, count):
        until(f"{count} servers to join", lambda: len(self.members()) == count, 120)
        if "witness" in self.servers:
            until("the witness to be marked", lambda: self.member("witness")["witness"], 60)
        until("every server to be up", lambda: all(m["health"] == "up" for m in self.members()), 120)
        voters = {1: 1, 2: 1, 3: 3, 4: 3}.get(count, 5)
        until(f"{voters} voters", lambda: len(self.voters()) == voters, 120)

    def __getattr__(self, name):
        servers = self.__dict__.get("servers", {})
        if name in servers:
            return servers[name]
        raise AttributeError(name)

    @property
    def main(self):
        return self.servers[self.first]

    @property
    def workers(self):
        return [s for n, s in self.servers.items() if n != "witness"]

    def start_helpers(self):
        self.helper("cache", "-e", "REGISTRY_PROXY_REMOTEURL=https://registry-1.docker.io",
                    "-v", "innos-e2e-cache:/var/lib/registry", REGISTRY)
        self.helper("s3", RCLONE, "serve", "s3", "--addr", ":9000", "--auth-key", f"{ACCESS},{SECRET}", "/data")
        docker("exec", f"{self.name}-s3", "mkdir", "-p", "/data/backups", "/data/other")
        self.helper("hooks", PYTHON, "python3", "-Iuc", (Path(__file__).parent / "hooks.py").read_text())

    def helper(self, name, *args):
        container = f"{self.name}-{name}"
        docker("rm", "-fv", container, check=False)
        docker("run", "-d", "--name", container, "--network", self.network, "--network-alias", name, *args)
        self.helpers.append(container)
        return container

    def address(self, helper):
        return docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", helper).stdout.strip()

    def add_all(self, names):
        for name in names:
            self.add(name)

    def target(self):
        if BUCKET:
            check(BUCKET.get("prefix", "").strip("/ "), "INNOS_E2E_BUCKET needs a prefix, so the tests stay in a folder of their own")
            return {**BUCKET, "prefix": f"{BUCKET['prefix'].strip('/ ')}/{(self.shared or self).name}"}
        return {"endpoint": "http://s3:9000", "region": "us-east-1", "bucket": self.bucket, "path_style": True, "access_key": ACCESS, "secret_key": SECRET}

    def config(self, name):
        config = {"cluster_advertise": f"innos-{name}:8091", "cluster": {"secret": self.cluster_secret}}
        if not self.cluster:
            config = {"cluster": {}}
        if name == "witness":
            config["witness"] = True
        if name == self.first:
            config["cluster"]["name"] = "e2e"
            config["developer_token"] = self.token
            config["setup_code"] = self.setup_code
            if self.bucket:
                config["backups"] = {**self.target(), "key": self.key}
        else:
            config["cluster"]["join"] = f"innos-{self.first}:8091"
        if not self.cluster:
            del config["cluster"]
        config.update(self.configs.get(name, {}))
        return config

    def add(self, name, config=None):
        server = Server(self, name)
        volumes = {"innos": "/var/lib/innos", "docker": "/var/lib/docker", "home": "/home", "accounts": "/var/lib/innos-accounts"}
        env = dict(self.env)
        if self.disk:
            volumes = {"disk": "/disk"}
            env |= {"E2E_DISK": self.disk, "E2E_BED": self.name}
        first = ["--init", "-e", "DOCKER_TLS_CERTDIR=", "-e", "TINI_SUBREAPER=", "--entrypoint", "sh"]
        command = ["-c", START]
        if self.systemd:
            first, command = ["-e", "container=docker", "--tmpfs", "/run", "--tmpfs", "/tmp"], []
        docker(
            "create", "--name", server.container, "--hostname", server.hostname, "--privileged", *first,
            "--network", self.network, "--network-alias", server.hostname,
            *[part for name, value in env.items() for part in ("-e", f"{name}={value}")],
            "-p", "127.0.0.1::8090",
            *[part for volume, path in volumes.items() for part in ("-v", f"{server.container}-{volume}:{path}")],
            self.image, *command,
        )
        server.put({
            "etc/innos/config.json": json.dumps(self.config(name) if config is None else config),
            "etc/docker/daemon.json": json.dumps(SYSTEMD if self.systemd else {"registry-mirrors": MIRRORS}),
            **self.files,
        })
        docker("start", server.container)
        self.servers[name] = server
        server.find_port()
        return server

    def destroy(self, name):
        """Loses a server for good, disk included."""
        container = self.servers.pop(name).container
        docker("rm", "-fv", container)
        for part in ("innos", "docker", "home", "accounts", "disk"):
            docker("volume", "rm", "-f", f"{container}-{part}")

    def sign_in(self):
        body = {"code": self.setup_code, "username": USER, "password": PASSWORD}
        made = until("the first account", lambda: self.main.request("POST", "/api/setup", body), 60)
        check(made.status == 200, f"making the first account answered {made}")
        self.admin = made.json["token"]

    def members(self, via=None):
        return (via or self.main).api("GET", "/cluster")["cluster"]["servers"]

    def member(self, name, via=None):
        return next(m for m in self.members(via) if m["name"] == f"innos-{name}")

    def id(self, name, via=None):
        return self.member(name, via)["id"]

    def voters(self, via=None):
        return [m["name"].removeprefix("innos-") for m in self.members(via) if m["role"] == "voter"]

    def leader(self, via=None):
        return next(m["name"].removeprefix("innos-") for m in self.members(via) if m["leader"])

    def view(self, via=None):
        return (via or self.main).api("GET", "/dev/deploy", token=self.token)

    def deploy(self, source, wait=True, seconds=420, via=None):
        server = via or self.main
        view = until("the cluster to take the deploy", lambda: self.accepted(server, source), 90)
        release = view["history"][0]
        if wait:
            return self.finished(release["id"], seconds, via)
        return release

    def accepted(self, server, source):
        reply = server.request("PUT", "/api/dev/deploy", {"source": source}, self.token)
        if reply.status == 422 or reply.status == 400:
            raise Refused(reply)
        check(reply.status == 200, f"deploying answered {reply}")
        return reply.json

    def release(self, id, via=None):
        return next(r for r in self.view(via)["history"] if r["id"] == id)

    def finished(self, id, seconds=420, via=None):
        failing = None

        def done():
            nonlocal failing
            release = self.release(id, via)
            if release["status"] == "failed":
                failing = failing or time.monotonic()
                if time.monotonic() - failing > RETRIED_FOR:
                    raise Stopped(f"release {id} failed: {release['error']}")
                raise Failed(f"release {id} failed: {release['error']}")
            failing = None
            return release if release["status"] == "done" else None
        return until(f"release {id} to finish", done, seconds)

    def refused(self, source):
        reply = self.main.request("PUT", "/api/dev/deploy", {"source": source}, self.token)
        check(400 <= reply.status < 500, f"a bad file was answered {reply}")
        return reply.text

    def item(self, service, via=None):
        return next(i for i in self.view(via)["items"] if i["name"] == service)

    def where(self, service):
        return [s for s in self.workers if s.containers(service)]

    def writer(self, database, via=None):
        id = self.item(database, via)["database"]["writer"]["server"]
        name = next(m["name"] for m in self.members(via) if m["id"] == id)
        return self.servers[name.removeprefix("innos-")]

    def standby(self, database, via=None):
        writer = self.writer(database, via)
        others = [s for s in self.workers if s is not writer]
        return next((s for s in others if s in self.where(database)), others[0])

    def replicating(self, database):
        return until(
            f"{database}'s standby to follow",
            lambda: self.standby(database).sql(database, "select status from pg_stat_wal_receiver") == "streaming",
            240,
        )

    def alerts(self, via=None):
        return [a for a in (via or self.main).api("GET", "/alerts")["alerts"] if not a.get("resolved_at")]

    def hooks(self):
        out = docker("exec", f"{self.name}-hooks", "cat", "/tmp/hooks").stdout
        return [json.loads(line) for line in out.splitlines()]

    def objects(self, bucket="backups"):
        home = self.shared or self
        return docker("exec", f"{home.name}-s3", "find", f"/data/{bucket}", "-type", "f").stdout.split()

    def collect(self, tag=""):
        LOGS.mkdir(parents=True, exist_ok=True)
        for name, server in self.servers.items():
            with open(LOGS / f"{self.name}-{tag}-{name}.log", "w") as out:
                subprocess.run(["docker", "logs", "--timestamps", server.container], stdout=out, stderr=out)
                if self.systemd:
                    subprocess.run(server.command("journalctl --no-pager -o short-precise -u innos -u docker"), stdout=out, stderr=out)
            inner = server.sh(
                "docker ps -a; for c in $(docker ps -aq); do echo; docker inspect -f '== {{.Name}} {{.State.Status}}' $c; "
                "docker logs --tail 60 $c 2>&1; done",
                check=False,
            )
            (LOGS / f"{self.name}-{tag}-{name}-containers.log").write_text(inner)
        try:
            (LOGS / f"{self.name}-{tag}-deploy.json").write_text(json.dumps(self.view(), indent=1))
        except Exception as error:
            (LOGS / f"{self.name}-{tag}-deploy.json").write_text(str(error))
        if self.next:
            self.next.collect(tag)

    def mend(self):
        """Brings back what a failed scenario left off, so the next one starts from a whole cluster."""
        for helper in self.helpers:
            docker("start", helper, check=False)
        for server in self.servers.values():
            state = docker("inspect", "-f", "{{.State.Running}} {{len .NetworkSettings.Networks}}", server.container, check=False).stdout.split()
            if state[1:] == ["0"]:
                server.join()
            if state[:1] == ["false"]:
                server.start()

    def clear(self):
        prefix = re.escape(self.name)
        names = docker("ps", "-a", "--format", "{{.Names}}").stdout.split()
        mine = [n for n in names if re.fullmatch(prefix + "-[a-z0-9]+", n)]
        if mine:
            docker("rm", "-fv", *mine, check=False)
        volumes = docker("volume", "ls", "-q").stdout.split()
        mine = [v for v in volumes if re.fullmatch(prefix + "-[a-z0-9]+-(innos|docker|home|accounts|disk)", v)]
        if mine:
            docker("volume", "rm", "-f", *mine, check=False)
        if not self.shared:
            docker("network", "rm", self.network, check=False)

    def close(self):
        if self.next:
            self.next.close()
        if not KEEP:
            self.clear()


