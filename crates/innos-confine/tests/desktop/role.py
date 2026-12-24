"""Has alex, another administrator, change what sam is. usage: role.py <admin or standard>"""
import sys
from signin import ask

token = ask("/api/login", {"username": "alex", "password": "battery staple horse"})["token"]
sam = next(p for p in ask("/api/people", token=token, method="GET")["people"] if p["name"] == "sam")
ask(f"/api/people/{sam['id']}", {"role": sys.argv[1], "confirm": "battery staple horse"}, token, "PUT")
