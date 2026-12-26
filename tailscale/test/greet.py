# greet.py PORT: an SSH server, as far as its greeting
import asyncio,sys
async def h(r,w):
    w.write(b'SSH-2.0-OpenSSH_test\r\n'); await w.drain(); await r.read(1); w.close()
async def m():
    s=await asyncio.start_server(h,'127.0.0.1',int(sys.argv[1]))
    async with s: await s.serve_forever()
asyncio.run(m())
