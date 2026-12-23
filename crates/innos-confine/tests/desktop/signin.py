"""Signs sam in the way the sign-in screen does, over its private socket."""
import array, http.client, json, socket

seat = socket.socket(socket.AF_UNIX)
seat.connect("/run/innos/seat/greeter.sock")


def ask(path, body=None, token=None):
    seat.sendall(b"h")
    _, control, *_ = seat.recvmsg(1, socket.CMSG_LEN(4))
    link = http.client.HTTPConnection("desktop")
    link.sock = socket.socket(fileno=array.array("i", control[0][2])[0])
    headers = {"Content-Type": "application/json"} | ({"Authorization": f"Bearer {token}"} if token else {})
    link.request("POST", path, json.dumps(body or {}), headers)
    reply = link.getresponse()
    said = reply.read()
    if reply.status >= 300:
        raise SystemExit(f"{path}: {reply.status} {said.decode()}")
    return json.loads(said or b"null")


token = ask("/api/setup", {"username": "sam", "password": "correct horse battery"})["token"]
ask("/api/desktop/session", token=token)
