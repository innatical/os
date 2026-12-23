#!/usr/bin/env python3
"""Looks at and uses the VM's screen. usage: screen.py <QMP socket> <step>..., a step being shot=file.png, click=x,y, double=x,y, move=x,y, scroll=notches (down, or up if negative), type=text, key=name or wait=seconds"""
import json, socket, sys, time

SIZE = 1280, 800
qmp = socket.socket(socket.AF_UNIX)
qmp.connect(sys.argv[1])
lines = qmp.makefile()
lines.readline()


def ask(command, **arguments):
    qmp.sendall(json.dumps({"execute": command, "arguments": arguments}).encode() + b"\n")
    while True:
        said = json.loads(lines.readline())
        if "error" in said:
            raise SystemExit(said["error"]["desc"])
        if "return" in said:
            return said["return"]


def send(*events):
    ask("input-send-event", events=list(events))


def move(at):
    x, y = (float(n) for n in at.split(","))
    send(*({"type": "abs", "data": {"axis": a, "value": int(v * 32767 / s)}} for a, v, s in (("x", x, SIZE[0]), ("y", y, SIZE[1]))))
    time.sleep(0.05)


def press(button="left"):
    for down in (True, False):
        send({"type": "btn", "data": {"button": button, "down": down}})
        time.sleep(0.05)


KEYS = {" ": "spc", "-": "minus", ".": "dot", "/": "slash"}
ask("qmp_capabilities")
for step in sys.argv[2:]:
    name, _, value = step.partition("=")
    if name == "shot":
        ask("screendump", filename=value, format="png")
    elif name in ("click", "double"):
        move(value)
        press()
        if name == "double":
            press()
    elif name == "move":
        move(value)
    elif name == "scroll":
        for _ in range(abs(int(value))):
            press("wheel-down" if int(value) > 0 else "wheel-up")
    elif name == "key":
        ask("send-key", keys=[{"type": "qcode", "data": k} for k in value.split("+")])
    elif name == "type":
        for c in value:
            ask("send-key", keys=[{"type": "qcode", "data": KEYS.get(c, c)}])
            time.sleep(0.06)
    elif name == "wait":
        time.sleep(float(value))
