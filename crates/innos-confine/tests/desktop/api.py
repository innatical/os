"""Asks innos something as sam. usage: api.py <method> <path> [body], or api.py settle to wait for app changes and print where they ended"""
import json, sys, time
from signin import ask

token = open("/root/token").read()
if sys.argv[1] != "settle":
    print(json.dumps(ask(sys.argv[2], json.loads(sys.argv[3]) if sys.argv[3:] else {}, token, sys.argv[1])))
    raise SystemExit
for _ in range(120):
    status = ask("/api/linux", token=token, method="GET")
    if all(b["error"] or b["paused"] for b in status["busy"]):
        break
    time.sleep(0.25)
print(*(f"{a['name']} {a['version']}" for a in status["installed"]), *(b["error"] or "paused" for b in status["busy"]))
