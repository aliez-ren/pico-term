# proxy.py CERT KEY PORT TO [ADDRESS...]: TLS in front of a local port, also at these addresses
import asyncio,ssl,sys
c=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); c.load_cert_chain(sys.argv[1],sys.argv[2]); up=int(sys.argv[4])
async def cp(r,w):
    try:
        while (b:=await r.read(65536)): w.write(b); await w.drain()
    except Exception: pass
    try: w.close()
    except Exception: pass
async def h(r,w):
    try: a,b=await asyncio.open_connection('127.0.0.1',up)
    except OSError: w.close(); return
    await asyncio.gather(cp(r,b),cp(a,w))
async def m():
    s=await asyncio.start_server(h,['127.0.0.1',*sys.argv[5:]],int(sys.argv[3]),ssl=c)
    async with s: await s.serve_forever()
asyncio.run(m())
