# regions.py yaml CONTROL RELAY: as many regions of relays as Tailscale has, for Headscale. The one that is
#   near is the server at RELAY, all others are the one at CONTROL.
# regions.py serve: their STUN servers, which are as far away as Tailscale's are from Tokyo, and a time server.
import asyncio, socket, struct, sys, time

FIRST = 19968
NEAR = 7
# Region and round trip in ms.
REGIONS = {1: 162, 2: 108, 3: 71, 4: 243, 5: 104, 6: 137, 7: 1, 8: 235, 9: 136, 10: 138, 11: 300, 12: 155, 13: 138,
           14: 238, 15: 370, 16: 164, 17: 107, 18: 239, 19: 248, 20: 58, 21: 163, 22: 261, 23: 342, 25: 372,
           26: 267, 27: 173, 28: 276}

class Stun(asyncio.DatagramProtocol):
    def __init__(self, delay): self.delay = delay
    def connection_made(self, transport): self.transport = transport
    def datagram_received(self, data, address):
        if len(data) < 20 or data[:2] != b"\0\1": return
        ip = struct.unpack("!I", socket.inet_aton(address[0]))[0] ^ 0x2112A442
        answer = b"\1\1" + struct.pack("!H", 12) + data[4:20]
        answer += struct.pack("!HHBBHI", 0x20, 8, 0, 1, address[1] ^ 0x2112, ip)
        asyncio.get_running_loop().call_later(self.delay / 1000, self.transport.sendto, answer, address)

class Time(asyncio.DatagramProtocol):
    def connection_made(self, transport): self.transport = transport
    def datagram_received(self, data, address):
        if len(data) < 48: return
        now = struct.pack("!Q", int((time.time() + 2208988800) * 2**32))
        self.transport.sendto(bytes([0x24, 1, 0, 0xEC]) + bytes(8) + b"TEST" + now + data[40:48] + now + now, address)

async def serve():
    loop = asyncio.get_running_loop()
    await loop.create_datagram_endpoint(Time, ("0.0.0.0", 123))
    for id, delay in REGIONS.items():
        await loop.create_datagram_endpoint(lambda: Stun(delay), ("0.0.0.0", FIRST + id))
    await asyncio.Event().wait()

if sys.argv[1] == "serve":
    asyncio.run(serve())
print("regions:")
for id in REGIONS:
    port = sys.argv[3 if id == NEAR else 2]
    nodes = ", ".join(
        f"{{name: {id}{n}, regionid: {id}, hostname: derp{id}{n}.relay.test, certname: localhost, ipv4: 10.0.2.2, ipv6: none, "
        f"stunport: {FIRST + id}, stunonly: false, derpport: {port}, insecurefortests: true}}" for n in "abc")
    print(f"  {id}: {{regionid: {id}, regioncode: r{id}, regionname: r{id}, nodes: [{nodes}]}}")
