#!/usr/bin/python3
"""A window with a button for each folder. Reading one waits for permission. Adds a line to a file it's opened with. Passes a link on to the copy that's running, if there is one."""
import os
import socket
import sys
import threading
import gi
gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk

held = None
link = sys.argv[1] if sys.argv[1:] and not sys.argv[1].startswith("/") else None
running = socket.socket(socket.AF_UNIX)
try:
    running.connect("/tmp/acme.sock")
    running.sendall((link or "nothing").encode())
    raise SystemExit
except OSError:
    running = socket.socket(socket.AF_UNIX)
    running.bind("/tmp/acme.sock")
    running.listen()


def follow():
    while True:
        print(f"Another copy: {running.accept()[0].recv(999).decode()}", flush=True)


threading.Thread(target=follow, daemon=True).start()


def read(button, folder):
    try:
        found = ", ".join(sorted(os.listdir(os.path.expanduser(f"~/{folder}")))) or "nothing"
        said.set_text(f"{folder}: {found}")
    except OSError as error:
        said.set_text(f"{folder}: {error.strerror}")
    print(said.get_text(), flush=True)


def edit(path):
    with open(path, "a+") as file:
        file.write("seen by Acme\n")
        file.seek(0)
        return f"Opened {path.split('/')[-1]}: {file.readline().strip()}"


def hold(button):
    global held
    held = held or os.open(os.path.expanduser("~/Pictures"), os.O_RDONLY)
    said.set_text(f"Held: {', '.join(os.listdir(held))}")
    print(said.get_text(), flush=True)


def start(app):
    global said
    window = Gtk.ApplicationWindow(application=app, title="Acme", default_width=420, default_height=260)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12, margin_top=24, margin_start=24, margin_end=24)
    for folder in ["Documents", "Downloads"]:
        button = Gtk.Button(label=f"Read {folder}")
        button.connect("clicked", read, folder)
        box.append(button)
    button = Gtk.Button(label="Keep Pictures open")
    button.connect("clicked", hold)
    box.append(button)
    said = Gtk.Label(label=f"Link: {link}" if link else edit(sys.argv[1]) if sys.argv[1:] else "Nothing read yet")
    print(said.get_text(), flush=True)
    box.append(said)
    window.set_child(box)
    window.present()


app = Gtk.Application(application_id="org.example.Acme")
app.connect("activate", start)
raise SystemExit(app.run([]))
