"""Loop-isolated IPv4 binding responder for OpenUU's RFC 5389 probes."""

import selectors
import socket
import struct

sel = selectors.DefaultSelector()
for port in (3478, 80, 18000, 10000):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind(("0.0.0.0", port))
    sel.register(s, selectors.EVENT_READ)
while True:
    for k, _ in sel.select():
        sock = k.fileobj
        data, (ip, port) = sock.recvfrom(1024)
        if (
            len(data) < 20
            or data[:2] != b"\x00\x01"
            or data[4:8] != bytes.fromhex("2112a442")
        ):
            continue
        addr = int.from_bytes(socket.inet_aton(ip), "big") ^ 0x2112A442
        response = (
            bytes.fromhex("0101000c")
            + data[4:20]
            + struct.pack("!HHHHI", 32, 8, 1, port ^ 0x2112, addr)
        )
        sock.sendto(response, (ip, port))
