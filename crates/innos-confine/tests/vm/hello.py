#!/usr/bin/python3
"""Says hello to anyone who asks, over TCP and UDP. With an address, also to its multicast group."""
import socket, sys, threading

tcp = socket.create_server(("::", 7700), family=socket.AF_INET6, dualstack_ipv6=True)
udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp.bind(("", 7700))
if sys.argv[1:]:
    udp.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, socket.inet_aton("239.7.7.7") + socket.inet_aton(sys.argv[1]))


def answer():
    while True:
        _, who = udp.recvfrom(99)
        udp.sendto(b"hello", who)


threading.Thread(target=answer, daemon=True).start()
while True:
    c, _ = tcp.accept()
    c.sendall(b"hello")
