import io
import json
import sys
import tempfile
import threading
import unittest
from contextlib import redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "gemini"))
import connector


class ConnectorTests(unittest.TestCase):
    def test_configuration_preserves_other_servers_and_revokes(self):
        secrets = {}
        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()), \
                patch.object(connector.vault, "read", lambda c, f: secrets.get((c, f))), \
                patch.object(connector.vault, "pair", lambda c, n: secrets.update({(c, "pair"): n})), \
                patch.object(connector.vault, "remove", lambda c, f: secrets.pop((c, f), None)):
            home = Path(tmp)
            for client, relative in connector.CLIENTS.items():
                path = home / ".gemini" / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                original = {"mcpServers": {"已有工具": {"command": "example"}}, "theme": "dark"}
                path.write_text(json.dumps(original), encoding="utf-8")
                connector.configure(client, "connect", home)
                connector.configure(client, "connect", home)
                self.assertNotIn(secrets[client, "pair"], path.read_text(encoding="utf-8"))
                connector.configure(client, "disconnect", home)
                self.assertEqual(json.loads(path.read_text(encoding="utf-8")), original)
                self.assertFalse(secrets)

    def test_session_and_authorization_pass_through(self):
        requests = []
        class Guard(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                requests.append((msg["method"], self.headers.get("Mcp-Session-Id"),
                                 self.headers.get("Authorization"), self.path))
                self.send_response(200)
                self.send_header("Mcp-Session-Id", "mock-session")
                self.end_headers()
                result = {"protocolVersion": "2025-11-25"} if msg["method"] == "initialize" else {"tools": []}
                self.wfile.write(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":result}).encode())

            def do_DELETE(self):
                requests.append(("DELETE", self.headers.get("Mcp-Session-Id")))
                self.send_response(204)
                self.end_headers()

        with HTTPServer(("127.0.0.1", 0), Guard) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                with patch.object(connector.vault, "read", return_value=f"{server.server_port} mock"):
                    conn = connector.Connection("antigravity")
                    conn.request({"jsonrpc":"2.0","id":1,"method":"initialize"})
                    conn.request({"jsonrpc":"2.0","id":2,"method":"tools/list"})
                    conn.close()
            finally:
                server.shutdown()
                thread.join()
        self.assertEqual(requests, [("initialize", None, "Bearer mock", "/mcp"),
                                    ("tools/list", "mock-session", "Bearer mock", "/mcp"),
                                    ("DELETE", "mock-session")])


if __name__ == "__main__":
    unittest.main()
