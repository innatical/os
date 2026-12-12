import socket, sys, threading, time, os
sock = socket.socket(socket.AF_UNIX)
sock.connect(sys.argv[1])
log = open(sys.argv[2], "ab", buffering=0)
fifo = sys.argv[3]
def reader():
    while data := sock.recv(4096):
        log.write(data)
threading.Thread(target=reader, daemon=True).start()
while True:
    with open(fifo, "rb") as f:
        for line in f:
            sock.sendall(line)
