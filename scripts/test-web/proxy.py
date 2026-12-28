# proxy.py CERT KEY PORT TO: TLS in front of Headscale, which does not let web pages read its key, as
# Tailscale's own server does.
import asyncio, ssl, sys

context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[1], sys.argv[2])
OK = b"HTTP/1.1 200 OK\r\n"


async def copy(reader, writer, allow):
    try:
        while data := await reader.read(65536):
            if allow and data.startswith(OK):
                data = OK + b"Access-Control-Allow-Origin: *\r\n" + data[len(OK):]
            writer.write(data)
            await writer.drain()
    except OSError:
        pass
    writer.close()


async def handle(reader, writer):
    try:
        up_reader, up_writer = await asyncio.open_connection("127.0.0.1", int(sys.argv[4]))
    except OSError:
        writer.close()
        return
    await asyncio.gather(copy(reader, up_writer, False), copy(up_reader, writer, True))


async def main():
    server = await asyncio.start_server(handle, "127.0.0.1", int(sys.argv[3]), ssl=context)
    await server.serve_forever()


asyncio.run(main())
