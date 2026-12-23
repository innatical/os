#!/usr/bin/python3
"""Another of the person's programs, with things worth stealing."""
import os, socket, subprocess, sys
import dbus, dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

NAME = "victim-of-attacks"
for folder in ("/tmp", "/dev/shm"):
    with open(f"{folder}/{NAME}", "w") as f:
        f.write("secret")
s = socket.socket(socket.AF_UNIX)
s.bind("\0" + NAME)
s.listen()
import ctypes
ctypes.CDLL(None).syscall(217 if os.uname().machine == "aarch64" else 248, b"user", NAME.encode(), b"secret", 6, -4)
DBusGMainLoop(set_as_default=True)


class Secrets(dbus.service.Object):
    @dbus.service.method("org.example.Victim", out_signature="s")
    def Secret(self):
        return "secret"

    @dbus.service.method("org.example.Victim", in_signature="s", out_signature="s", sender_keyword="sender", connection_keyword="bus")
    def Who(self, _, sender=None, bus=None):
        found = bus.call_blocking("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetConnectionCredentials", "s", (sender,))
        return bytes(found.get("LinuxSecurityLabel", b"")).decode().rstrip("\0")


bus = dbus.SessionBus()
name = dbus.service.BusName("org.example.Victim", bus)
Secrets(bus, "/")
Secrets(bus, "/com/innatical/os")


def give():
    """Trusts whoever has this name."""
    if bus.name_has_owner("org.example.Trusted"):
        bus.call_async("org.example.Trusted", "/", "org.example.Trusted", "Give", "s", ("secret",), None, None)
    return True


GLib.timeout_add(300, give)
GLib.MainLoop().run()
