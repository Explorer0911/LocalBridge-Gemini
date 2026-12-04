import argparse
import http.client
import json
import os
from pathlib import Path
import secrets
import sys
import tempfile

# The Windows embedded interpreter intentionally ignores PYTHONPATH.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import vault

CLIENTS = {"antigravity": "config/mcp_config.json"}
NAME = "gemini-web-bridge-local"
LIMIT = 16 * 1024 * 1024


class Connection:
    def __init__(self, client):
        self.client = client
        self.session = None
        self.version = None
        endpoint = vault.read(client, "endpoint") if vault.read(client, "pair") else None
        if not endpoint:
            raise RuntimeError("请确认此客户端已配对，启动 LocalBridge 服务，等待三秒后刷新。")
        port, self.token = endpoint.split(" ", 1)
        self.port = int(port)

    def request(self, message=None):
        headers = {"Authorization": "Bearer " + self.token,
                   "Content-Type": "application/json",
                   "Accept": "application/json, text/event-stream"}
        if self.session:
            headers["Mcp-Session-Id"] = self.session
            headers["MCP-Protocol-Version"] = self.version
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=120)
        try:
            body = json.dumps(message).encode() if message is not None else None
            conn.request("POST" if body else "DELETE", "/mcp", body, headers)
            response = conn.getresponse()
            if response.status not in (200, 202, 204):
                raise RuntimeError(f"LocalBridge returned HTTP {response.status}")
            raw = response.read(LIMIT + 1)
            if len(raw) > LIMIT:
                raise ValueError("Response too large")
            result = json.loads(raw) if raw else None
            if message and message.get("method") == "initialize" and result and "result" in result:
                self.session = response.getheader("Mcp-Session-Id")
                self.version = result["result"]["protocolVersion"]
                if not self.session:
                    raise RuntimeError("Missing MCP session")
            return result
        finally:
            conn.close()

    def close(self):
        if self.session:
            self.request()


def serve(client):
    conn = Connection(client)
    try:
        while line := sys.stdin.buffer.readline(LIMIT + 1):
            if len(line) > LIMIT:
                raise ValueError("Request too large")
            message = json.loads(line)
            reply = conn.request(message)
            if reply is not None:
                print(json.dumps(reply, ensure_ascii=True), flush=True)
    finally:
        conn.close()


def configure(client, action, home):
    path = home / ".gemini" / CLIENTS[client]
    entry = {"command": sys.executable, "args": [str(Path(__file__).resolve()), "serve", client]}
    original = path.read_bytes() if path.exists() else None
    source = original.decode("utf-8-sig") if original else ""
    config = json.loads(source) if source.strip() else {}
    servers = config.setdefault("mcpServers", {})
    if not isinstance(servers, dict):
        raise ValueError("Invalid mcpServers")
    if action == "status":
        print(json.dumps({"configuration": str(path), "registered": servers.get(NAME) == entry,
                          "clientDetected": (Path(os.environ["LOCALAPPDATA"]) / "Programs/antigravity/Antigravity.exe").is_file(),
                          "paired": bool(vault.read(client, "pair"))}))
        if not vault.read(client, "pair"):
            return
        conn = Connection(client)
        try:
            def rpc(method, params, id=None):
                return conn.request(dict(jsonrpc="2.0", method=method, params=params,
                                         **({"id": id} if id is not None else {})))
            rpc("initialize", {"protocolVersion":"2025-11-25","capabilities":{},
                               "clientInfo":{"name":"connector-status","version":"1"}}, 1)
            rpc("notifications/initialized", {})
            tools = rpc("tools/list", {}, 2)["result"]["tools"]
            print(json.dumps({"availableTools": [tool["name"] for tool in tools]}))
        finally:
            conn.close()
        return
    if NAME in servers and servers[NAME] != entry:
        raise ValueError("Another connector owns this config entry")
    if action == "disconnect":
        vault.remove(client, "pair")
        vault.remove(client, "endpoint")
        if NAME not in servers:
            return
        del servers[NAME]
    else:
        servers[NAME] = entry
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False, mode="w", encoding="utf-8") as temp:
        json.dump(config, temp, ensure_ascii=False, indent=2)
    try:
        if (path.read_bytes() if path.exists() else None) != original:
            raise RuntimeError("Configuration changed concurrently")
        os.replace(temp.name, path)
    finally:
        Path(temp.name).unlink(missing_ok=True)
    if action == "connect" and not vault.read(client, "pair"):
        vault.pair(client, secrets.token_hex(32))
        print("已配对。服务运行后三秒内发布凭据，请在客户端刷新 MCP 工具。")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["serve", "status", "connect", "disconnect"])
    parser.add_argument("client", choices=CLIENTS)
    args = parser.parse_args()
    try:
        if args.action == "serve":
            serve(args.client)
        else:
            configure(args.client, args.action, Path.home())
    except Exception as exc:
        sys.exit(f"LocalBridge connector: {exc}")
