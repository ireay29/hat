"""Loopback-only MCP server for Hat's connection checks. Log method names only."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sys
import time

MODE, LOG = sys.argv[1:3]
SESSION = "private-test-session"
VERSION = "2025-06-18"
WIRE_SECRET = "private-test-error-detail"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def log_method(self, name):
        with Path(LOG).open("a") as log:
            print(name, file=log)

    def reply(self, status, body=b"", media="application/json", **headers):
        self.send_response(status)
        self.send_header("Content-Type", media)
        for key, value in headers.items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)

    def check_session(self):
        if MODE != "stateless":
            assert self.headers.get("MCP-Session-Id") == SESSION
        assert self.headers.get("MCP-Protocol-Version") == VERSION

    def do_POST(self):
        msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        method = msg.get("method", "reply")
        self.log_method(method)
        assert self.path == "/mcp"
        assert set(self.headers["Accept"].replace(" ", "").split(",")) == {"text/event-stream", "application/json"}
        assert self.headers["Content-Type"] == "application/json"
        if method == "initialize":
            assert not self.headers.get("MCP-Session-Id")
            if MODE == "unauthorized":
                return self.reply(401, WIRE_SECRET.encode(), **{"WWW-Authenticate": "Bearer"})
            if MODE == "redirect":
                return self.reply(307, Location="/elsewhere")
            self.server.starts += 1
            result = {"protocolVersion": VERSION, "capabilities": {"tools": {}},
                      "serverInfo": {"name": "fixture", "version": "1"}}
        else:
            self.check_session()
            if method == "reply":
                assert msg["id"] == "ping-1" and msg["result"] == {}
                return self.reply(202)
            if method == "notifications/initialized":
                return self.reply(202)
            assert method == "tools/list"
            if MODE == "expire" and self.server.starts == 1:
                return self.reply(404)
            if MODE == "slow-pages":
                time.sleep(6)
            if MODE == "stalled":
                time.sleep(30)
                return
            second = "cursor" in msg["params"]
            if second:
                assert msg["params"]["cursor"] == "next"
                if MODE == "forbidden":
                    return self.reply(403, WIRE_SECRET.encode())
            name = SESSION if second and MODE != "stateless" else "lookup"
            result = {"tools": [{"name": name, "inputSchema": {"type": "object"}}]}
            if not second:
                result["nextCursor"] = "next"
            if MODE == "oversized":
                return self.reply(200, b" " * (4 * 1024 * 1024 + 1), "text/event-stream")
            if MODE == "wrong-id":
                msg["id"] += 20
        headers = {"MCP-Session-Id": SESSION} if method == "initialize" and MODE != "stateless" else {}
        frame = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}).encode()
        if MODE == "resume" and method == "tools/list" and not second:
            self.server.frame = frame
            return self.reply(200, b"id: first\nretry: 5\ndata:\n\n", "text/event-stream")
        if MODE == "sse":
            # Split a JSON message over data lines and leave the stream open after the result.
            ping = b'event: message\r\ndata: {"jsonrpc":"2.0","id":"ping-1","method":"ping"}\r\n\r\n'
            prefix = ping if method == "tools/list" and not second else b""
            data = b"data: " + frame.replace(b', "id"', b',\r\ndata: "id"', 1) + b"\r\n\r\n"
            self.reply(200, b": heartbeat\r\n\r\n" + prefix + data, "text/event-stream; charset=utf-8", **headers)
            time.sleep(15)
            return
        self.reply(200, frame, "application/json; charset=utf-8", **headers)

    def do_GET(self):
        self.log_method("resume")
        self.check_session()
        assert self.path == "/mcp" and self.headers["Last-Event-ID"] == "first"
        self.reply(200, b"data: " + self.server.frame + b"\n\n", "text/event-stream")

    def do_DELETE(self):
        self.log_method("close")
        self.check_session()
        self.reply(204)


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.starts = 0
scheme = "http"
if MODE == "untrusted-tls":
    import ssl
    import subprocess

    folder = Path(LOG).parent
    cert, key = folder / "cert.pem", folder / "key.pem"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-subj", "/CN=localhost", "-keyout", key, "-out", cert],
                   check=True, timeout=5, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    scheme = "https"
print(f"{scheme}://127.0.0.1:{server.server_port}/mcp", flush=True)
server.serve_forever()
