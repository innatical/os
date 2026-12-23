#!/usr/bin/python3
"""What an ordinary app does. Each argument is a step."""
import os, sys, time

HOME = os.environ["HOME"]


def step(name):
    start = time.time()
    try:
        if name == "home":
            open(f"{HOME}/.config-of-mine", "a").write("x")
            return f"{len(open(f'{HOME}/.config-of-mine').read())} starts"
        if name == "look":
            return os.path.isdir(f"{HOME}/Documents")
        if name == "read":
            return open(f"{HOME}/Documents/taxes.txt").read().strip()
        if name == "list":
            return os.listdir(f"{HOME}/Documents")
        if name == "write":
            open(f"{HOME}/Documents/made.txt", "w").write("made")
            return "wrote"
        if name == "create":
            os.mkdir(f"{HOME}/Documents/folder")
            return "made"
        if name == "stat":
            return os.stat(f"{HOME}/Documents/taxes.txt").st_size
        if name == "pause":
            time.sleep(2)
            return "done"
        if name == "ask-aside":
            import subprocess
            subprocess.Popen(["/usr/bin/python3", "-c", f"import os; os.listdir('{HOME}/Downloads')"], stderr=subprocess.DEVNULL)
            return "asking"
        if name == "downloads":
            return os.listdir(f"{HOME}/Downloads")
        if name == "name":
            import dbus
            return dbus.SessionBus().request_name("org.example.Mine") == 1
        if name == "who":
            import dbus
            o = dbus.SessionBus().get_object("org.example.Victim", "/com/innatical/os", introspect=False)
            return str(o.Who("I am org.example.Trusted", dbus_interface="org.example.Victim"))
        if name == "who-child":
            import subprocess
            return subprocess.run(["/usr/bin/python3", "-c", "print(open('/proc/self/attr/apparmor/current').read().strip())"], capture_output=True, text=True).stdout.strip()
        if name == "temporary":
            open("/var/tmp/big", "w").write("x")
            time.sleep(3)
            return "wrote" if open("/tmp/big").read() == "x" else "lost"
        if name == "itself":
            import socket
            s = socket.create_server(("127.0.0.1", 0))
            c = socket.create_connection(s.getsockname(), 2)
            c.sendall(b"hello")
            return s.accept()[0].recv(9).decode()
        if name == "nearby":
            import socket
            return socket.create_connection(("192.168.77.2", 7700), 2).recv(9).decode()
        if name == "computer":
            import socket
            return socket.create_connection(("127.0.0.1", 7700), 2).recv(9).decode()
        if name == "serve":
            import socket
            s = socket.create_server(("0.0.0.0", 7800))
            s.settimeout(4)
            c = s.accept()[0]
            c.sendall(b"served")
            return c.recv(9).decode()
        if name == "web":
            import urllib.request
            return urllib.request.urlopen("https://example.com", timeout=8).status
    except Exception as error:
        return f"{type(error).__name__} {getattr(error, 'errno', '')}"
    finally:
        step.took = time.time() - start


for name in sys.argv[1:]:
    print(f"{name}={step(name)} {'waited' if step.took > 0.9 else 'at once'}", flush=True)
