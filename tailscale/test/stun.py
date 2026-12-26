# stun.py PORT DELAY_MS: a slow STUN server, so that a client prefers another region
import asyncio,socket,struct,sys
class S(asyncio.DatagramProtocol):
    def connection_made(self,t): self.t=t
    def datagram_received(self,d,a):
        if len(d)<20 or d[:2]!=b'\0\1': return
        ip=struct.unpack('!I',socket.inet_aton(a[0]))[0]^0x2112A442
        r=b'\1\1'+struct.pack('!H',12)+d[4:20]+struct.pack('!HHBBHI',0x20,8,0,1,a[1]^0x2112,ip)
        asyncio.get_running_loop().call_later(int(sys.argv[2])/1000,self.t.sendto,r,a)
async def m():
    await asyncio.get_running_loop().create_datagram_endpoint(S,('127.0.0.1',int(sys.argv[1])))
    await asyncio.Event().wait()
asyncio.run(m())
