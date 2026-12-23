#!/usr/bin/python3
"""Writes who made it into an AppImage's update information. usage: claim.py <AppImage> <text>"""
import struct, sys

with open(sys.argv[1], "r+b") as file:
    head = file.read(64)
    table, (count, names) = struct.unpack_from("<Q", head, 40)[0], struct.unpack_from("<HH", head, 60)

    def section(n):
        file.seek(table + n * 64)
        return struct.unpack("<IIQQQQIIQQ", file.read(64))

    start = section(names)[4]
    for n in range(count):
        found = section(n)
        file.seek(start + found[0])
        if file.read(10) == b".upd_info\0":
            file.seek(found[4])
            file.write(sys.argv[2].encode().ljust(found[5], b"\0"))
            break
    else:
        raise SystemExit("it has no room for update information")
