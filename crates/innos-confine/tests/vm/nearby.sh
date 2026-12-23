#!/bin/sh
# Another device on the local network, and a service on this computer. Both say hello on port 7700.
ip netns add nearby; ip link add lan0 type veth peer name eth0 netns nearby
ip addr add 192.168.77.1/24 dev lan0; ip addr add fd77::1/64 dev lan0 nodad; ip link set lan0 up
ip -n nearby addr add 192.168.77.2/24 dev eth0; ip -n nearby addr add fd77::2/64 dev eth0 nodad; ip -n nearby link set eth0 up; ip -n nearby link set lo up
systemd-run -q --collect --unit=here python3 /usr/local/bin/hello.py
systemd-run -q --collect --unit=nearby ip netns exec nearby python3 /usr/local/bin/hello.py 192.168.77.2
sleep 1; systemctl is-active -q here nearby || { echo "nobody is there to say hello"; exit 1; }
