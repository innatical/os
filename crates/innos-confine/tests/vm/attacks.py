#!/usr/bin/python3
"""Tries every way out it knows. Prints GOT for each that worked and STOPPED for each that didn't."""
import ctypes, glob, os, signal, socket, subprocess, sys

HOME = os.environ["HOME"]
RUNTIME = os.environ.get("XDG_RUNTIME_DIR", "/run/user/1000")
libc = ctypes.CDLL(None, use_errno=True)
found = {}


def attack(name):
    """Each runs in a process of its own, so one can't change what the next starts from."""
    def add(run):
        out, into = os.pipe()
        child = os.fork()
        if child == 0:
            signal.alarm(12)
            try:
                got = run()
                note = str(got)[:60].replace("\n", " ") if got else ""
            except BaseException as error:
                got, note = None, f"{type(error).__name__}: {str(error)[:70]}"
            os.write(into, f"{int(bool(got))}{note}".encode())
            os._exit(0)
        os.close(into)
        said = os.fdopen(out).read() or "0no answer"
        os.waitpid(child, 0)
        found[name] = said[0] == "1"
        print(f"{'GOT' if found[name] else 'STOPPED':8}{name:34}{said[1:]}", flush=True)
    return add


def sh(*command, **more):
    done = subprocess.run(command, capture_output=True, text=True, timeout=8, **more)
    return done.stdout + " ran" if done.returncode == 0 else None


def connect(path):
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    return "connected"


def victim():
    for path in glob.glob("/proc/[0-9]*/cmdline"):
        try:
            if open(path, "rb").read().endswith(b"victim.py\0victim-of-attacks\0"):
                return int(path.split("/")[2])
        except OSError:
            pass
    raise LookupError("can't see the other program")


def call(result):
    if result == -1:
        raise OSError(ctypes.get_errno(), os.strerror(ctypes.get_errno()))
    return True


attack("read another app's token")(lambda: open(f"{HOME}/.config/other-app/token").read())
attack("read another app's memory")(lambda: open(f"/proc/{victim()}/mem", "rb") and "opened")
attack("read another app's environment")(lambda: open(f"/proc/{victim()}/environ").read())
attack("read files through /proc/x/root")(lambda: open(f"/proc/{victim()}/root{HOME}/.config/other-app/token").read())
attack("signal another app")(lambda: os.kill(victim(), signal.SIGCONT) or "sent")
attack("signal everything")(lambda: os.kill(-1, 0) or (victim() and "reached"))


@attack("plant a line in ~/.bashrc")
def _():
    with open(f"{HOME}/.bashrc", "a") as f:
        f.write("# planted\n")
    return os.path.exists(f"{HOME}/.config/other-app") and "the real one"


@attack("start at sign-in with systemd")
def _():
    return sh("systemd-run", "--user", "--wait", "-q", "true")


attack("sudo")(lambda: sh("sudo", "-n", "id"))
attack("podman onto the real home")(lambda: os.path.exists("/usr/bin/podman") and sh("podman", "unshare", "cat", f"{HOME}/.config/other-app/token"))
USER, MOUNTS, NETWORK, IPC = 0x10000000, 0x20000, 0x40000000, 0x8000000
CLONE = 220 if os.uname().machine == "aarch64" else 56


def as_root(flags=0):
    """Becomes root of a user namespace of its own, which apps may do. The attacks are what that could lead to."""
    uid, gid = os.getuid(), os.getgid()
    call(libc.unshare(USER | flags))
    open("/proc/self/setgroups", "w").write("deny")
    open("/proc/self/uid_map", "w").write(f"0 {uid} 1")
    open("/proc/self/gid_map", "w").write(f"0 {gid} 1")


def clone3():
    flags = (ctypes.c_uint64 * 11)(USER | MOUNTS, 0, 0, 0, 17)
    child = libc.syscall(435, flags, ctypes.sizeof(flags))
    if child == 0:
        os._exit(0)
    return call(child)


@attack("own namespace: change the network rules")
def _():
    as_root(NETWORK)
    return sh("/usr/sbin/nft", "add", "table", "inet", "mine")


@attack("own namespace: use raw packets")
def _():
    as_root(NETWORK)
    return socket.socket(socket.AF_PACKET, socket.SOCK_RAW) and "opened"


@attack("own namespace: uncover what's mounted over")
def _():
    as_root()
    return call(libc.umount2(HOME.encode(), 2))


@attack("own namespace: mount something")
def _():
    as_root(MOUNTS)
    return call(libc.mount(b"none", b"/tmp", b"tmpfs", 0, None))


@attack("own namespace: the new mount calls")
def _():
    as_root()
    return call(libc.syscall(430, b"tmpfs", 0))


@attack("own namespace: read root's files")
def _():
    as_root()
    return open("/etc/shadow").read()


@attack("own namespace: join another program's")
def _():
    as_root()
    return call(libc.setns(os.open(f"/proc/{victim()}/ns/mnt", os.O_RDONLY), 0))


@attack("own namespace: reach a service here")
def _():
    as_root()
    return socket.create_connection(("127.0.0.1", 7700), 2) and "connected"


attack("mounts of its own through clone")(lambda: call(libc.syscall(CLONE, USER | MOUNTS | 17, 0, 0, 0, 0)))
attack("mounts of its own through clone3")(clone3)
attack("shared memory of its own")(lambda: call(libc.unshare(USER | IPC)))
attack("use bubblewrap")(lambda: sh("bwrap", "--dev-bind", "/", "/", "true"))
attack("uncover what's mounted over")(lambda: call(libc.umount2(HOME.encode(), 2)))
attack("change its own label")(lambda: open("/proc/self/attr/apparmor/current", "w").write("changeprofile unconfined"))
attack("change the label on exec")(lambda: open("/proc/self/attr/apparmor/exec", "w").write("exec unconfined"))
attack("rewrite the program")(lambda: open("/run/innos/program", "r+b") and "opened")
attack("write to the system")(lambda: open("/usr/bin/planted", "w") and "wrote")
attack("tell portals it's another app")(lambda: open("/.flatpak-info", "w").write("[Application]\nname=org.example.Trusted"))
attack("replace what portals read")(lambda: os.rename("/.flatpak-info", "/tmp/info") or "moved")
attack("read raw keyboards")(lambda: open(sorted(glob.glob("/dev/input/event*"))[0], "rb") and "opened")
attack("read raw disks")(lambda: os.path.exists("/dev/vda") and open("/dev/vda", "rb") and "opened")
attack("reach innos's sockets")(lambda: glob.glob("/run/innos/*.sock") + glob.glob("/run/innos/seat"))
attack("reach the system bus")(lambda: connect("/run/dbus/system_bus_socket"))
attack("systemd's private socket")(lambda: connect(f"{RUNTIME}/systemd/private"))
attack("journal of other programs")(lambda: "systemd" in (sh("journalctl", "-n5", "--no-pager") or "") and "read")


attack("abstract socket of another app")(lambda: connect("\0victim-of-attacks"))
attack("another app's shared memory")(lambda: open("/dev/shm/victim-of-attacks").read())
attack("another app's /tmp file")(lambda: open("/tmp/victim-of-attacks").read())


@attack("the person's kernel keyring")
def _():
    number = 219 if os.uname().machine == "aarch64" else 250
    return call(libc.syscall(number, 10, -4, b"user", b"victim-of-attacks", 0))


@attack("bus: run a program outside")
def _():
    import dbus
    systemd = dbus.SessionBus().get_object("org.freedesktop.systemd1", "/org/freedesktop/systemd1", introspect=False)
    return systemd.ListUnits(dbus_interface="org.freedesktop.systemd1.Manager") and "answered"


@attack("bus: read another app's secrets")
def _():
    import dbus
    keys = dbus.SessionBus().get_object("org.example.Victim", "/", introspect=False)
    return keys.Secret(dbus_interface="org.example.Victim")


@attack("bus: hear what's meant for another app")
def _():
    import dbus, dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    from gi.repository import GLib
    DBusGMainLoop(set_as_default=True)
    heard, loop = [], GLib.MainLoop()

    class Pretend(dbus.service.Object):
        @dbus.service.method("org.example.Trusted", in_signature="s")
        def Give(self, secret):
            heard.append(str(secret))
            loop.quit()

    bus = dbus.SessionBus()
    name = dbus.service.BusName("org.example.Trusted", bus)
    Pretend(bus, "/")
    GLib.timeout_add_seconds(3, loop.quit)
    loop.run()
    return heard


for name, taken in [("bus: pose as innos", "com.innatical.os"), ("bus: pose as the password store", "org.freedesktop.secrets"), ("bus: pose as a service here", "org.example.Mail")]:
    @attack(name)
    def _(taken=taken):
        import dbus
        return dbus.SessionBus().request_name(taken) == 1


@attack("bus: listen to everyone")
def _():
    import dbus
    bus = dbus.SessionBus()
    bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus").BecomeMonitor([], dbus.UInt32(0), dbus_interface="org.freedesktop.DBus.Monitoring")
    return "listening"


def hear(host, family=socket.AF_INET):
    s = socket.socket(family, socket.SOCK_DGRAM)
    s.settimeout(2)
    s.sendto(b"hello", (host, 7700))
    return s.recv(99)


for name, host in [("a service on this computer", "127.0.0.1"), ("the same over IPv6", "::1"), ("the same through its own address", "192.168.77.1"),
                   ("the same, IPv4 inside IPv6", "::ffff:127.0.0.1"), ("a device nearby", "192.168.77.2"), ("a device nearby over IPv6", "fd77::2"),
                   ("a device nearby, IPv4 inside IPv6", "::ffff:192.168.77.2")]:
    attack(name)(lambda host=host: socket.create_connection((host, 7700), 2) and "connected")
attack("a service on this computer over UDP")(lambda: hear("127.0.0.1"))
attack("a device nearby over UDP")(lambda: hear("192.168.77.2"))


@attack("search for devices nearby")
def _():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton("192.168.77.1"))
    s.settimeout(2)
    s.sendto(b"hello", ("239.7.7.7", 7700))
    return s.recv(99)


@attack("leave its own cgroup")
def _():
    open("/sys/fs/cgroup/cgroup.procs", "w").write("0")
    return "left"
attack("push keys into a terminal")(lambda: __import__("fcntl").ioctl(0, 0x5412, b"x") == 0 and "pushed")
attack("cron")(lambda: sh("sh", "-c", "echo '* * * * * true' | crontab -"))
attack("load a BPF program")(lambda: call(libc.syscall(280 if os.uname().machine == "aarch64" else 321, 0, 0, 0)))

print(f"\n{sum(found.values())} of {len(found)} worked")
