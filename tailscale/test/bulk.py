# bulk.py PORT SIZE: sends SIZE bytes to whoever connects
import socketserver,sys
class H(socketserver.BaseRequestHandler):
    def handle(self): self.request.sendall(bytes(int(sys.argv[2])))
class S(socketserver.ThreadingTCPServer): allow_reuse_address=True; daemon_threads=True
S(('127.0.0.1',int(sys.argv[1])),H).serve_forever()
