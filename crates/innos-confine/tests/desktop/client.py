#!/usr/bin/python3
"""An app without a window that says hello to its service, which may only just be starting."""
import socket
import time

folder = "/run/innos/service"
for _ in range(20):
    try:
        link = socket.socket(socket.AF_UNIX)
        link.connect(f"{folder}/acmed.sock")
        link.sendall(b"hello")
        said = link.makefile().read().strip()
        break
    except OSError as error:
        said = f"no service, {error.strerror}"
        time.sleep(0.1)
try:
    open(f"{folder}/made-by-app", "w")
    said += ", and it can write there"
except OSError:
    pass
print(f"Acme says: {said}", flush=True)
time.sleep(4)
