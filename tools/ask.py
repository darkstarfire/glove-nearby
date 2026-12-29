#!/usr/bin/env python3
"""ask.py [ADDRESS] [NAME] [SECONDS]: asks the network by mDNS and prints the answers (type, name,
data), with the standard library only: it judges the announcement of glove-nearby from outside."""
import socket, struct, sys, time


def name(b, i):
    out, end = [], None
    while b[i]:
        if b[i] & 0xC0 == 0xC0:
            end = end or i + 2
            i = struct.unpack(">H", b[i : i + 2])[0] & 0x3FFF
        else:
            out.append(b[i + 1 : i + 1 + b[i]].decode("utf-8", "replace"))
            i += 1 + b[i]
    return ".".join(out), end or i + 1


def ask(addr="0.0.0.0", q="_glove._udp.local", seconds=1.5):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind((addr, 0))  # any port: the answers come straight back (RFC 6762, 6.7)
    s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_TTL, 255)
    if addr != "0.0.0.0":
        s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(addr))
    s.sendto(struct.pack(">6H", 7, 0, 1, 0, 0, 0) + b"".join(bytes([len(p)]) + p.encode() for p in q.split(".")) + b"\0" + struct.pack(">HH", 12, 1), ("224.0.0.251", 5353))
    got, end = [], time.time() + seconds
    while (left := end - time.time()) > 0:
        s.settimeout(left)
        try:
            b, who = s.recvfrom(9000)
        except TimeoutError:
            break
        _, _, qd, *n = struct.unpack(">6H", b[:12])
        i = 12
        for _ in range(qd):
            i = name(b, i)[1] + 4
        for _ in range(sum(n)):
            nm, i = name(b, i)
            t, _, _, ln = struct.unpack(">HHIH", b[i : i + 10])
            i += 10
            d = b[i : i + ln]
            if t == 12: v = name(b, i)[0]
            elif t == 33: v = (struct.unpack(">H", d[4:6])[0], name(b, i + 6)[0])
            elif t == 1: v = socket.inet_ntoa(d)
            elif t == 16:
                v, j = [], 0
                while j < ln:
                    v.append(d[j + 1 : j + 1 + d[j]].decode()); j += 1 + d[j]
            else: v = d.hex()
            got.append((who[0], {12: "PTR", 33: "SRV", 1: "A", 16: "TXT", 28: "AAAA"}.get(t, t), nm, v))
            i += ln
    return got


if __name__ == "__main__":
    for r in ask(*sys.argv[1:3], *map(float, sys.argv[3:4])):
        print(*r)
