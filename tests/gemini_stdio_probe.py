"""Exercise the shipping stdio loop with an isolated Credential Manager namespace."""
import io
import hashlib
import json
from pathlib import Path
import sys
from contextlib import redirect_stdout

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "gemini"))
import connector

prefix = f"GeminiWebBridge/RuntimeApiKey/test-{int(sys.argv[1])}-gemini-"
connector.vault.target = lambda c, f: prefix + c + "-" + f
requests = [
    ("initialize", {"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"probe","version":"1"}}),
    ("notifications/initialized", {}),
    ("tools/list", {}),
    ("tools/call", {"name":"filesystem","arguments":{"action":"read","path":"probe.txt"}}),
    ("tools/call", {"name":"filesystem","arguments":{"action":"read","path":"../outside.txt"}}),
    ("tools/call", {"name":"document_workflow","arguments":{"action":"create","path":"gemini-test.txt","content":"before"}}),
    ("tools/call", {"name":"document_workflow","arguments":{"action":"rebuild","path":"gemini-test.txt","content":"修改成功","expected_sha256":hashlib.sha256(b"before").hexdigest()}}),
    ("tools/call", {"name":"document_workflow","arguments":{"action":"inspect","path":"gemini-test.txt"}}),
]
messages = []
for i, (method, params) in enumerate(requests):
    msg = dict(jsonrpc="2.0", method=method, params=params)
    if i != 1:
        msg["id"] = i
    messages.append(json.dumps(msg))
sys.stdin = io.TextIOWrapper(io.BytesIO(("\n".join(messages) + "\n").encode()))
with redirect_stdout(io.StringIO()) as stdout:
    connector.serve("antigravity")
results = {m["id"]: m["result"] for m in map(json.loads, stdout.getvalue().splitlines())}
assert "filesystem" in {t["name"] for t in results[2]["tools"]}
assert not results[3].get("isError") and "LB009 PEP" in json.dumps(results[3]), results[3]
assert results[4].get("isError") is True, results[4]
for i in (5, 6, 7):
    assert results[i]["structuredContent"]["ok"], results[i]
assert results[7]["structuredContent"]["data"]["text"] == "修改成功"
