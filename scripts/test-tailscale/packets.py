# Prints each packet that arrives on the loopback interface: time, protocol, ports, length, start, addresses.
import os, socket, struct, time
s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(0x0800))
s.bind(("lo", 0))
parent = os.getppid()
s.settimeout(2)
while os.getppid() == parent:
    try: data, where = s.recvfrom(65535)
    except TimeoutError: continue
    if where[2] == socket.PACKET_OUTGOING: continue
    ip = data[14:]; head = (ip[0] & 15) * 4; rest = ip[head:]
    if ip[9] not in (6, 17): continue
    a, b = struct.unpack("!HH", rest[:4])
    body = rest[8:] if ip[9] == 17 else rest[(rest[12] >> 4) * 4:]
    flags = "" if ip[9] == 17 else "".join(n for i, n in enumerate("FSRPAU") if rest[13] >> i & 1)
    end = struct.unpack("!H", ip[2:4])[0] - (len(ip) - len(ip[head:])) - (len(rest) - len(body))
    print("%.3f" % time.time(), "udp" if ip[9] == 17 else "tcp", a, b, end, flags or body[:4].hex(),
          socket.inet_ntoa(ip[12:16]), socket.inet_ntoa(ip[16:20]), flush=True)
