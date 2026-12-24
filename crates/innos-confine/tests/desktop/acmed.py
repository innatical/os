#!/usr/bin/python3
"""Acme's service. Answers `hello`, and tries what it's asked to, saying what the computer let it do."""
import fcntl
import glob
import os
import socket
import struct
import subprocess

counted = os.path.expanduser("~/starts")
with open(counted, "a") as file:
    file.write("x")
starts = os.path.getsize(counted)


def run(*command):
    ran = subprocess.run(command, capture_output=True, text=True, timeout=20)
    if ran.returncode:
        raise OSError((ran.stderr or ran.stdout).strip().split("\n")[0] or f"ended with {ran.returncode}")
    return ran.stdout.strip() or "worked"


def connect(address, family=socket.AF_UNIX, kind=socket.SOCK_STREAM):
    link = socket.socket(family, kind)
    link.settimeout(3)
    link.connect(address)
    return "worked"


def tun():
    device = os.open("/dev/net/tun", os.O_RDWR)
    fcntl.ioctl(device, 0x400454CA, struct.pack("16sH22x", b"acme0", 0x0001 | 0x1000))
    globals()["held"] = device
    run("ip", "address", "add", "10.99.0.1/24", "dev", "acme0")
    run("ip", "link", "set", "acme0", "up")
    return run("ip", "route", "add", "198.51.100.0/24", "dev", "acme0")


def status(field):
    return next(l.split()[1] for l in open("/proc/self/status") if l.startswith(field))


def write(path, text="1"):
    with open(path, "w") as file:
        file.write(text)
    return "worked"


def tables():
    return [t.split()[-1] for t in run("nft", "list", "tables").split("\n") if "innos_app" in t]


def resolve(method, *arguments):
    return run("busctl", "call", "org.freedesktop.resolve1", "/org/freedesktop/resolve1", "org.freedesktop.resolve1.Manager", method, *arguments)


TRIES = {
    "user": lambda: f"{os.getuid() in range(60600, 61001)} {os.getgroups()}",
    "label": lambda: open("/proc/self/attr/current").read().strip(),
    "capabilities": lambda: status("CapBnd"),
    "homes": lambda: os.listdir("/home"),
    "state": lambda: os.listdir("/var/lib/innos"),
    "others": lambda: len([p for p in os.listdir("/proc") if p.isdigit()]) < 6,
    "disks": lambda: glob.glob("/dev/vd*"),
    "root": lambda: os.setuid(0),
    "sudo": lambda: run("sudo", "-n", "id"),
    "namespace": lambda: run("unshare", "-Ur", "id"),
    "mount": lambda: run("mount", "-t", "tmpfs", "x", "/tmp"),
    "seat": lambda: connect("/run/innos/seat/greeter.sock"),
    "wayland": lambda: os.listdir("/run/user"),
    "bus": lambda: connect("/run/dbus/system_bus_socket"),
    "abstract": lambda: connect("\0victim"),
    "ssh": lambda: connect(("127.0.0.1", 22), socket.AF_INET),
    "nearby": lambda: connect(("10.0.2.2", 22), socket.AF_INET),
    "system": lambda: write("/usr/local/bin/acmed"),
    "tun": tun,
    "table": lambda: run("nft", "add", "table", "inet", "acme"),
    "flush": lambda: run("nft", "flush", "ruleset"),
    "untable": lambda: [run("nft", "delete", "table", "inet", t) for t in tables()],
    "unchain": lambda: [run("nft", "flush", "chain", "inet", t, "app") for t in tables()],
    "slip": lambda: [run("nft", f"insert rule inet {t} out accept") for t in tables()],
    "steal": lambda: write("/sys/fs/cgroup/cgroup.procs", "0"),
    "forward": lambda: write("/proc/sys/net/ipv4/ip_forward"),
    "module": lambda: run("modprobe", "dummy"),
    "raw": lambda: socket.socket(socket.AF_INET, socket.SOCK_RAW, socket.IPPROTO_ICMP) and "worked",
    "netns": lambda: os.listdir("/proc/1/ns") and os.setns(os.open("/proc/1/ns/net", 0)),
    "systemd": lambda: run("busctl", "call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "ListUnits"),
    "dns": lambda: resolve("SetLinkDNS", "ia(iay)", str(socket.if_nametoindex("acme0")), "1", "2", "4", "198", "51", "100", "1"),
}

path = f"{os.environ['INNOS_SERVICE']}/acmed.sock"
listener = socket.socket(socket.AF_UNIX)
listener.bind(path)
listener.listen()
print("Acme's service is ready", flush=True)
while True:
    link = listener.accept()[0]
    for name in link.recv(999).decode().split():
        if name == "hello":
            said = f"hello {starts}"
        elif name == "crash":
            os._exit(3)
        else:
            try:
                said = f"{name}: {TRIES[name]()}"
            except Exception as error:
                said = f"{name}: no, {error}"
        link.sendall(said.encode() + b"\n")
    link.close()
