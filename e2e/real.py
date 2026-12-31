"""Runs suites on real servers at DigitalOcean: python3 e2e/run.py --on=digitalocean loss:pair power:three

It costs money. Everything it makes is named after the run and deleted at the end, whatever happens, and it stops by itself
when its time is up. If this computer dies in the middle, delete what's left with: python3 e2e/real.py clean <run>

DIGITALOCEAN_TOKEN  a token that may read and change droplets, volumes, SSH keys, VPCs, firewalls and tags
INNOS_REAL_RUN      what to call the run (default: a random name, which it prints first)
INNOS_REAL_MINUTES  how long it may take, not counting deleting everything (default 105)
"""

import atexit
import io
import json
import os
import random
import re
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import bed as beds
from bed import LOGS, Failed, Stopped, check, quote, run, say, until

API = os.environ.get("DIGITALOCEAN_API", "https://api.digitalocean.com/v2")
PREFIX = "innos-e2e-"
REGION = "sfo3"
SYSTEM = "debian-13-x64"
MADE = r"innos-[0-9a-f]{10}"
SIZES = {"server": "s-2vcpu-4gb", "witness": "s-1vcpu-1gb", "helpers": "s-1vcpu-2gb"}
HELPERS = ("cache", "s3", "hooks")
MIRROR = json.dumps({"registry-mirrors": ["http://cache:5000"]})
HERE = Path(__file__).parent.parent


class OutOfTime(BaseException):
    pass


def every(work, items):
    with ThreadPoolExecutor(max_workers=8) as pool:
        return list(pool.map(work, items))


def api(method, path, body=None, tries=6):
    for left in reversed(range(tries)):
        ask = urllib.request.Request(API + path, method=method, data=None if body is None else json.dumps(body).encode(), headers={
            "authorization": f"Bearer {os.environ['DIGITALOCEAN_TOKEN']}", "content-type": "application/json", "user-agent": "innos-e2e"})
        try:
            with urllib.request.urlopen(ask, timeout=60) as reply:
                return json.loads(reply.read() or b"{}")
        except urllib.error.HTTPError as error:
            text = error.read().decode(errors="replace")[:500]
            if error.code == 404 and method == "DELETE":
                return {}
            again = error.code == 429 or (error.code >= 500 and method != "POST")
            if not (again and left):
                raise Failed(f"DigitalOcean answered {method} {path} with {error.code}: {text}") from None
        except OSError as error:
            if method == "POST" or not left:
                raise Failed(f"DigitalOcean didn't answer {method} {path}: {error}") from None
        time.sleep(5)


def named(run_name):
    check(re.fullmatch(r"[a-z0-9][a-z0-9-]{3,40}", run_name), f"{run_name!r} can't name a run")
    return PREFIX + run_name


def mark_disks(name, droplets):
    """innos names its disks itself, so the ones on a run's droplets get its tag. They're found by it once they're detached."""
    droplets = {d["id"] for d in droplets}
    for disk in api("GET", "/volumes?per_page=200")["volumes"]:
        if name not in disk["tags"] and disk["droplet_ids"] and droplets.issuperset(disk["droplet_ids"]):
            api("POST", f"/tags/{name}/resources", {"resources": [{"resource_id": disk["id"], "resource_type": "volume"}]})


def clean(name):
    """Deletes what a run made and nothing else: droplets need both its tag and a name from it or from innos, and disks its tag."""
    check(name.startswith(PREFIX) and len(name) > len(PREFIX) + 3, f"{name!r} isn't the name of a run")
    named_here = lambda d: d["name"].startswith(name + "-") or re.fullmatch(MADE, d["name"])
    mine = lambda: [d for d in api("GET", f"/droplets?tag_name={name}&per_page=200")["droplets"] if name in d["tags"] and named_here(d)]
    droplets = mine()
    if droplets:
        mark_disks(name, droplets)
    for droplet in droplets:
        api("DELETE", f"/droplets/{droplet['id']}")
    until("the servers to be deleted", lambda: not mine(), 300, every=5)
    for droplet in droplets:
        if re.fullmatch(MADE, droplet["name"]):
            api("DELETE", f"/tags/{droplet['name']}")
    for disk in api("GET", "/volumes?per_page=200")["volumes"]:
        if name in disk["tags"]:
            gone = lambda: api("DELETE", f"/volumes/{disk['id']}", tries=1) is not None
            until("DigitalOcean to delete the disk", gone, 300, every=10)
    for kind, path in (("firewalls", "/firewalls"), ("ssh_keys", "/account/keys"), ("vpcs", "/vpcs")):
        for found in api("GET", f"{path}?per_page=200")[kind]:
            if found["name"] == name:
                gone = lambda: api("DELETE", f"{path}/{found['id']}", tries=1) is not None
                until(f"DigitalOcean to delete the {kind[:-1]}", gone, 300, every=10)
    api("DELETE", f"/tags/{name}")
    say(f"deleted everything {name} made")


class Machine:
    def __init__(self, cloud, droplet, kind):
        self.cloud = cloud
        self.kind = kind
        self.id = droplet["id"]
        self.price = droplet["size"]["price_hourly"]
        self.used = False
        self.on = True
        address = lambda which: next(n["ip_address"] for n in droplet["networks"]["v4"] if n["type"] == which)
        self.public, self.private = address("public"), address("private")

    def ssh(self, *options):
        folder = self.cloud.folder
        return ["ssh", "-i", f"{folder}/key", "-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes", "-o", "LogLevel=ERROR",
                "-o", "StrictHostKeyChecking=accept-new", "-o", f"UserKnownHostsFile={folder}/hosts", "-o", "ConnectTimeout=8",
                "-o", "ServerAliveInterval=4", "-o", "ServerAliveCountMax=3", *options, f"root@{self.public}"]

    def command(self, script, stdin=False):
        shared = ["-o", "ControlMaster=auto", "-o", f"ControlPath={self.cloud.folder}/{self.id}", "-o", "ControlPersist=60"]
        return [*self.ssh(*shared, *([] if stdin else ["-n"])), f"sh -c {quote(script)}"]

    def sh(self, script, check=True, timeout=300):
        return run(*self.command(script), check=check, timeout=timeout).stdout.strip()

    def hang_up(self):
        run(*self.ssh("-o", f"ControlPath={self.cloud.folder}/{self.id}", "-O", "exit"), check=False, timeout=20)

    def put(self, packed):
        done = subprocess.run(self.command("tar -xz --no-same-owner -C /", stdin=True), input=packed, capture_output=True, timeout=300)
        check(done.returncode == 0, f"copying files to {self.public}: {done.stderr.decode()[-500:]}")

    def act(self, what, seconds=180):
        action = api("POST", f"/droplets/{self.id}/actions", {"type": what})["action"]["id"]

        def finished():
            status = api("GET", f"/actions/{action}")["action"]["status"]
            if status == "errored":
                raise Stopped(f"DigitalOcean couldn't {what} {self.public}")
            return status == "completed"
        until(f"DigitalOcean to {what} {self.public}", finished, seconds, every=2)

    def shut_down(self):
        self.act("shutdown")
        self.went_off()

    def cut_power(self):
        """DigitalOcean's power_off lets the server shut down cleanly first, so the server's kernel cuts the power itself."""
        self.sh("(sleep 0.2; echo o > /proc/sysrq-trigger) > /dev/null 2>&1 &")
        self.went_off()

    def went_off(self):
        until(f"{self.public} to be off", lambda: api("GET", f"/droplets/{self.id}")["droplet"]["status"] == "off", 90)
        self.on = False
        self.hang_up()

    def power_on(self):
        self.act("power_on")
        self.on = True
        self.answers()

    def answers(self, seconds=240):
        until(f"{self.public} to answer over ssh", lambda: self.sh("echo up", timeout=20) == "up", seconds)

    def wipe(self):
        """Leaves nothing of the last cluster, so the server can stand in for a new one."""
        if not self.on:
            self.power_on()
        boot = self.sh("cat /proc/sys/kernel/random/boot_id")
        self.sh("""
systemctl disable --now innos docker docker.socket containerd >/dev/null 2>&1
awk -F: '$3 >= 1000 && $3 < 60000 {print $1}' /etc/passwd | xargs -rn1 userdel -rf 2>/dev/null
umount -q $(awk '$2 ~ "^/var/lib/(docker|containerd)/" {print $2}' /proc/mounts) 2>/dev/null
rm -rf /var/lib/innos* /var/lib/docker /var/lib/containerd /etc/innos /etc/docker /usr/local/bin/innos /usr/local/bin/inn \
    /usr/local/share/innos /etc/systemd/system/innos.service* /etc/systemd/system/docker.service.d/innos.conf
sync; systemctl reboot""", check=False, timeout=180)
        self.hang_up()
        until(f"{self.public} to restart", lambda: self.sh("cat /proc/sys/kernel/random/boot_id", timeout=20) not in ("", boot), 240)
        check(self.sh("ls -d /var/lib/innos 2>/dev/null", check=False) == "", f"{self.public} still has data from the last cluster")
        self.used = False


class Cloud:
    """The droplets of this run. Suites after each other use the same ones, wiped in between."""

    def __init__(self):
        self.name = named(os.environ.get("INNOS_REAL_RUN") or secrets.token_hex(4))
        self.folder = Path(tempfile.mkdtemp(prefix="innos-real-", dir="/tmp"))
        self.machines = []
        self.free = []
        self.count = 0
        self.began = time.monotonic()
        self.builds = {}
        self.helpers = None
        self.opened = False

    def open(self):
        self.opened = True
        say(f"making servers at DigitalOcean as {self.name}")
        api("POST", "/tags", {"name": self.name})
        run("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", self.name, "-f", str(self.folder / "key"))
        self.key = api("POST", "/account/keys", {"name": self.name, "public_key": (self.folder / "key.pub").read_text().strip()})["ssh_key"]["id"]
        for left in reversed(range(8)):
            self.range = f"10.{random.randint(50, 99)}.0.0/20"
            try:
                self.vpc = api("POST", "/vpcs", {"name": self.name, "region": REGION, "ip_range": self.range})["vpc"]["id"]
                break
            except Failed:
                if not left:
                    raise
        anywhere = {"addresses": ["0.0.0.0/0", "::/0"]}
        inside = {"addresses": [self.range]}
        api("POST", "/firewalls", {
            "name": self.name, "tags": [self.name],
            "inbound_rules": [{"protocol": "tcp", "ports": "22", "sources": anywhere}, {"protocol": "icmp", "sources": inside},
                              *({"protocol": p, "ports": "all", "sources": inside} for p in ("tcp", "udp"))],
            "outbound_rules": [{"protocol": "icmp", "destinations": anywhere},
                               *({"protocol": p, "ports": "all", "destinations": anywhere} for p in ("tcp", "udp"))],
        })
        self.helpers = self.take(["helpers"])[0]
        self.helpers.sh("export DEBIAN_FRONTEND=noninteractive; apt-get update -q && apt-get install -yq docker.io", timeout=600)

    def make(self, kinds):
        if not kinds:
            return []

        def one(kind):
            self.count += 1
            return api("POST", "/droplets", {
                "name": f"{self.name}-{self.count}", "region": REGION, "size": SIZES[kind], "image": SYSTEM,
                "ssh_keys": [self.key], "vpc_uuid": self.vpc, "tags": [self.name], "monitoring": False})["droplet"]["id"]

        return self.started([(kind, one(kind)) for kind in kinds])

    def started(self, droplets):
        def ready(made):
            kind, id = made
            get = lambda: api("GET", f"/droplets/{id}")["droplet"]
            droplet = until("a server to start", lambda: (d := get())["status"] == "active" and len(d["networks"]["v4"]) > 1 and d, 300, every=5)
            machine = Machine(self, droplet, kind)
            machine.answers()
            # Otherwise it writes /etc/hosts again on every start.
            machine.sh("cloud-init status --wait >/dev/null; touch /etc/cloud/cloud-init.disabled; echo 'DPkg::Lock::Timeout \"300\";' > /etc/apt/apt.conf.d/99wait", timeout=400)
            return machine
        made = every(ready, droplets)
        self.machines += made
        say(f"        {len(self.machines)} servers, about ${sum(m.price for m in self.machines):.2f} an hour together")
        return made

    def made_by_innos(self):
        found = api("GET", f"/droplets?tag_name={self.name}&per_page=200")["droplets"]
        return {d["name"]: d["id"] for d in found if re.fullmatch(MADE, d["name"])}

    def take(self, kinds):
        kept, missing = [], []
        for kind in kinds:
            found = next((m for m in self.free if m.kind == kind), None)
            if found:
                self.free.remove(found)
                kept.append(found)
            else:
                missing.append(kind)
        every(Machine.wipe, [m for m in kept if m.used])
        kept += self.make(missing)
        taken = [kept.pop(next(i for i, m in enumerate(kept) if m.kind == kind)) for kind in kinds]
        for machine in taken:
            machine.used = True
        return taken

    def give_back(self, machine):
        """It's lost to its cluster from here on, like a server that's gone for good."""
        if machine.on:
            machine.cut_power()
        self.free.append(machine)

    def build(self, image):
        """install.sh with the programs from a server image, packed for copying."""
        if image not in self.builds:
            folder = Path(tempfile.mkdtemp(dir=self.folder))
            box = run("docker", "create", image).stdout.strip()
            for name in ("innos", "inn"):
                run("docker", "cp", f"{box}:/usr/local/bin/{name}", str(folder / name))
            run("docker", "rm", box)
            packed = io.BytesIO()
            with tarfile.open(fileobj=packed, mode="w:gz", compresslevel=1) as tar:
                for file, place in ((folder / "innos", "innos"), (folder / "inn", "inn"), (HERE / "install.sh", "install.sh"),
                                    (HERE / "packaging/innos.service", "packaging/innos.service")):
                    tar.add(file, f"opt/innos-e2e/{place}")
            self.builds[image] = packed.getvalue()
        return self.builds[image]

    def close(self):
        signal.alarm(0)
        for wanted in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            signal.signal(wanted, signal.SIG_IGN)
        hours = (time.monotonic() - self.began) / 3600
        if not self.opened:
            shutil.rmtree(self.folder, ignore_errors=True)
            return
        try:
            clean(self.name)
        except BaseException:
            say(f"COULDN'T DELETE EVERYTHING. Run: python3 e2e/real.py clean {self.name.removeprefix(PREFIX)}")
            raise
        finally:
            shutil.rmtree(self.folder, ignore_errors=True)
        say(f"{len(self.machines)} servers for {hours * 60:.0f} minutes, at most ${sum(m.price for m in self.machines) * hours:.2f} before taxes and rounding")


cloud = None


class Server(beds.Server):
    def __init__(self, bed, name, machine):
        super().__init__(bed, name)
        self.machine = machine
        self.tunnel = None

    def command(self, script, stdin=False):
        return self.machine.command(script, stdin)

    def find_port(self):
        self.hang_up()
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            self.port = free.getsockname()[1]
        self.tunnel = subprocess.Popen(
            self.machine.ssh("-N", "-o", "ExitOnForwardFailure=yes", "-L", f"127.0.0.1:{self.port}:127.0.0.1:8090"),
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(100):
            with socket.socket() as port:
                if port.connect_ex(("127.0.0.1", self.port)) == 0 or self.tunnel.poll() is not None:
                    return
            time.sleep(0.1)

    def hang_up(self):
        if self.tunnel:
            self.tunnel.kill()
            self.tunnel.wait()
            self.tunnel = None

    def request(self, *args, **options):
        if self.machine.on and (not self.tunnel or self.tunnel.poll() is not None):
            self.find_port()
        return super().request(*args, **options)

    def put(self, files):
        packed = io.BytesIO()
        with tarfile.open(fileobj=packed, mode="w:gz") as tar:
            for name, text in files.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(text.encode())
                entry.mode = 0o755 if "/bin/" in name else 0o600
                tar.addfile(entry, io.BytesIO(text.encode()))
        self.machine.put(packed.getvalue())

    def wait(self, seconds=90):
        def answers():
            if not self.machine.on:
                raise Stopped(f"{self.name} is off")
            return self.up()
        until(f"{self.name} to answer", answers, seconds)

    def stop(self, kill=False):
        self.hang_up()
        if kill:
            self.machine.cut_power()
        else:
            self.machine.shut_down()

    def start(self, wait=True):
        self.machine.power_on()
        self.find_port()
        if wait:
            self.wait()

    def cut_power(self):
        self.stop(kill=True)

    def cut(self):
        """Only the cluster's own network goes, so the test can still reach the server."""
        self.sh(f"for chain in INPUT FORWARD; do iptables -I $chain -s {cloud.range} -j DROP; done; "
                f"for chain in OUTPUT FORWARD; do iptables -I $chain -d {cloud.range} -j DROP; done")

    def join(self):
        self.sh(f"for chain in INPUT FORWARD; do iptables -D $chain -s {cloud.range} -j DROP; done; "
                f"for chain in OUTPUT FORWARD; do iptables -D $chain -d {cloud.range} -j DROP; done", check=False)

    def install(self, image):
        self.machine.put(cloud.build(image))
        self.sh("cd /opt/innos-e2e && sh install.sh ./innos > /var/log/innos-install.log 2>&1 || { tail -n 20 /var/log/innos-install.log >&2; exit 1; }", timeout=900)

    def update(self, image=beds.IMAGE):
        before = self.pid()
        self.install(image)
        until(f"innos to restart on {self.name}", lambda: self.pid() not in ("", before), 60)
        self.wait()
        same = self.sh("cmp /proc/$(cat /var/lib/innos/innos.pid)/exe /opt/innos-e2e/innos && echo same", check=False)
        check(same == "same", f"{self.name} still runs the older version")


class Bed(beds.Bed):
    def __init__(self, name, *args, **options):
        check(not options.get("env") and not options.get("files"), "this suite changes the test image, so it can't run on real servers")
        if not cloud.helpers:
            try:
                cloud.open()
            except Exception as error:
                sys.exit(f"making the first server: {error}")
        try:
            super().__init__(name, *args, **options)
        except Exception:
            self.close()
            raise
        finally:
            # Everything is deleted at once at the end, so nothing has to be put away first.
            atexit.unregister(self.close)

    def helper(self, name, *args):
        container = f"{self.name}-{name}"
        beds.docker("rm", "-fv", container, check=False)
        beds.docker("run", "-d", "--name", container, "--network", "host", *args)
        self.helpers.append(container)
        return container

    def address(self, helper):
        return cloud.helpers.private

    def add(self, name, config=None):
        self.add_all([name], {name: config})
        return self.servers[name]

    def add_all(self, names, configs=None):
        machines = cloud.take(["witness" if name == "witness" else "server" for name in names])
        for name, machine in zip(names, machines):
            self.servers[name] = Server(self, name, machine)
        new = [self.servers[name] for name in names]

        def prepare(server):
            server.sh(f"hostnamectl set-hostname {server.hostname}")
            config = (configs or {}).get(server.name)
            server.put({
                "etc/innos/config.json": json.dumps(self.config(server.name) if config is None else config),
                "etc/docker/daemon.json": MIRROR,
            })
            server.install(self.image)
            server.find_port()
        cloud.build(self.image)
        self.introduce()
        every(prepare, new)

    def introduce(self):
        known = [f"{cloud.helpers.private} {' '.join(HELPERS)}", *(f"{s.machine.private} {s.hostname}" for s in self.servers.values())]
        lines = "\n".join(["127.0.0.1 localhost", "::1 localhost", *known]) + "\n"
        every(lambda server: server.sh(f"printf %s {quote(lines)} > /etc/hosts"), [s for s in self.servers.values() if s.machine.on])

    def adopt(self, hostname, droplet):
        """A server that innos made. Its first start did everything but install innos, since these versions aren't public."""
        name = hostname.removeprefix("innos-")
        [machine] = cloud.started([("server", droplet)])
        server = self.servers[name] = Server(self, name, machine)
        check(server.sh("hostname") == hostname, f"{hostname} calls itself {server.sh('hostname')}")
        check(server.sh("stat -c %a /var/lib/innos/join", check=False) == "600", f"{hostname} has no join token")
        self.introduce()
        server.put({"etc/docker/daemon.json": MIRROR})
        server.install(self.image)
        server.find_port()
        return server

    def forget(self, server):
        """innos deleted it itself."""
        self.servers.pop(server.name).hang_up()
        server.machine.on = False

    def destroy(self, name):
        server = self.servers.pop(name)
        server.hang_up()
        cloud.give_back(server.machine)

    def collect(self, tag=""):
        LOGS.mkdir(parents=True, exist_ok=True)
        for name, server in self.servers.items():
            if not server.machine.on:
                continue
            for what, script in (("", "journalctl -b -u innos -u docker --no-pager -n 4000"),
                                 ("-containers", "docker ps -a; for c in $(docker ps -aq); do echo; docker inspect -f '== {{.Name}} {{.State.Status}}' $c; "
                                                 "docker logs --tail 60 $c 2>&1; done; cat /var/log/innos-install.log")):
                try:
                    text = server.sh(script, check=False)
                except subprocess.TimeoutExpired as error:
                    text = str(error)
                (LOGS / f"{self.name}-{tag}-{name}{what}.log").write_text(text)
        try:
            (LOGS / f"{self.name}-{tag}-deploy.json").write_text(json.dumps(self.view(), indent=1))
        except Exception as error:
            (LOGS / f"{self.name}-{tag}-deploy.json").write_text(str(error))
        if self.next:
            self.next.collect(tag)

    def mend(self):
        for helper in self.helpers:
            beds.docker("start", helper, check=False)
        for server in self.servers.values():
            if server.machine.on:
                server.join()
            else:
                server.start()

    def clear(self):
        super().clear()
        for name in list(self.servers):
            self.destroy(name)

    def close(self):
        if self.next:
            self.next.close()
        if cloud.helpers:
            self.clear()


def use():
    global cloud
    if not os.environ.get("DIGITALOCEAN_TOKEN"):
        sys.exit("set DIGITALOCEAN_TOKEN. This makes real servers, which cost money until they're deleted at the end")
    cloud = Cloud()

    def finish():
        cloud.helpers = None
        cloud.close()
    atexit.register(finish)

    def stop(number, _):
        raise OutOfTime("the time is up" if number == signal.SIGALRM else "it was stopped")
    for wanted in (signal.SIGALRM, signal.SIGTERM, signal.SIGHUP):
        signal.signal(wanted, stop)
    signal.alarm(int(float(os.environ.get("INNOS_REAL_MINUTES", "105")) * 60))
    beds.Bed = Bed
    beds.docker_command = lambda *args: cloud.helpers.command("docker " + " ".join(map(quote, args)), stdin="-i" in args)


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] != "clean":
        sys.exit(__doc__)
    clean(named(sys.argv[2].removeprefix(PREFIX)))
