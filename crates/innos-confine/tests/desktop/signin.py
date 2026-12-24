"""Signs sam in the way the sign-in screen does, over its private socket. `ask` asks innos for more afterwards."""
import array, http.client, json, os, socket

seat = socket.socket(socket.AF_UNIX)
seat.connect("/run/innos/seat/greeter.sock")


def ask(path, body=None, token=None, method="POST"):
    seat.sendall(b"h")
    _, control, *_ = seat.recvmsg(1, socket.CMSG_LEN(4))
    link = http.client.HTTPConnection("desktop")
    link.sock = socket.socket(fileno=array.array("i", control[0][2])[0])
    headers = {"Content-Type": "application/json"} | ({"Authorization": f"Bearer {token}"} if token else {})
    link.request(method, path, None if method == "GET" else json.dumps(body or {}), headers)
    reply = link.getresponse()
    said = reply.read()
    if reply.status >= 300:
        raise SystemExit(f"{path}: {reply.status} {said.decode()}")
    return json.loads(said or b"null")


if __name__ == "__main__":
    token = ask("/api/setup", {"username": "sam", "password": "correct horse battery"})["token"]
    with open(os.open("/root/token", os.O_WRONLY | os.O_CREAT, 0o600), "w") as file:
        file.write(token)
    ask("/api/desktop/session", token=token)
