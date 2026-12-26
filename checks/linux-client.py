"""Run against fresh administrator fixtures on an ephemeral Linux runner."""
import contextlib
import json
import os
import pathlib
import re
import subprocess
import sys
import time

root = pathlib.Path(sys.argv[1])
assert os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
assert os.environ.get("GITHUB_ACTIONS") == "true"
assert re.fullmatch(r"/var/lib/mcp-native\.[a-zA-Z0-9]{8}", str(root))
assert root.stat().st_uid == 0 and os.geteuid() != 0
server = "target/release/sustainer-mcp-server"
read = "common__filesystem__file__read"
screen = "common__desktop__screen__capture"
management = {"task_create", "task_finish", "task_status", "task_cancel"}
needle = "private-test-marker-8923"
os.environ.pop("DISPLAY", None)
os.environ.pop("WAYLAND_DISPLAY", None)


def admin(*args):
    return subprocess.check_output(["sudo", "-n", *args])


@contextlib.contextmanager
def session(config):
    with subprocess.Popen([server, root / config], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
        seq = 0

        def rpc(method, args):
            nonlocal seq
            seq += 1
            payload = {"jsonrpc": "2.0", "method": method, "params": args, "id": seq}
            print(json.dumps(payload), file=child.stdin, flush=True)
            reply = json.loads(child.stdout.readline())
            assert reply["jsonrpc"] == "2.0" and reply["id"] == seq
            return reply

        def call(name, **args):
            return rpc("tools/call", {"name": name, "arguments": args})

        try:
            assert "result" in rpc("initialize", {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "fixture", "version": "1"},
            })
            print('{"jsonrpc":"2.0","method":"notifications/initialized"}', file=child.stdin, flush=True)
            tools = [t["name"] for t in rpc("tools/list", {})["result"]["tools"]]
            assert tools == sorted(set(tools))
            yield set(tools), call
        finally:
            child.stdin.close()
            assert child.wait(timeout=10) == 0
            assert child.stdout.read() == ""
            err = child.stderr.read()
            assert all(value not in err for value in (needle, "R1,10k", "bom.txt", str(root)))


for level in ("error", "trace"):
    with session(level + ".toml") as (tools, call):
        assert tools == management | {read}
        assert call(screen)["error"]["code"] == -32601
        assert call("delete_logs", password=needle)["error"]["code"] == -32601
        assert call("task_create", password=needle)["error"]["code"] == -32602
        a = call("task_create")["result"]["structuredContent"]["task_id"]
        b = call("task_create")["result"]["structuredContent"]["task_id"]
        assert call("task_create")["result"]["structuredContent"]["code"] == "QUEUE_FULL"
        assert call("task_status", task_id=b)["result"]["structuredContent"]["state"] == "queued"
        assert call("task_cancel", task_id=b)["result"]["structuredContent"]["state"] == "cancelled"
        denied = call(read, task_id=a, path=str(root / "logs/audit.log"))["result"]
        assert denied["structuredContent"]["code"] == "PATH_DENIED"
        request = denied["structuredContent"]["request_id"]
        # An administrator temporarily changes protection on this disposable fixture.
        # The service must refuse all new operations until the setting is restored.
        admin("chmod", "0775", root / "logs")
        try:
            failed = call(read, task_id=a, path="bom.txt")["result"]
            assert failed["structuredContent"]["code"] == "AUDIT_UNAVAILABLE"
        finally:
            admin("chmod", "0755", root / "logs")
        assert call(read, task_id=a, path="bom.txt")["result"]["structuredContent"]["bytes"] == 6
        b = call("task_create")["result"]["structuredContent"]["task_id"]
        time.sleep(1.3)
        assert call("task_status", task_id=b)["result"]["structuredContent"]["state"] == "expired"
        assert call("task_finish", task_id=a)["result"]["structuredContent"]["state"] == "completed"
    for name in ("audit", "tool", "error", "system"):
        blob = admin("cat", root / "logs" / (name + ".log")).decode()
        assert all(v not in blob for v in [needle, "R1,10k", "bom.txt", str(root)])
        lines = [json.loads(line) for line in blob.splitlines()]
        assert any(e["event"] == "RECOVERY" for e in lines)
        if name == "system":
            assert any(e["error_code"] == "PLATFORM_UNSUPPORTED" for e in lines)
            assert any(e["status"] == "expired" for e in lines)
        else:
            assert any(e["request_id"] == request for e in lines)
        if name == "audit":
            assert any(e["request_id"] == request and e["event"] == "LOG_PATH_PROTECTED" for e in lines)

with session("disabled.toml") as (tools, call):
    assert tools == management
    assert call(read)["error"] == call("delete_logs")["error"]
print("Allowlist switching, redaction, expiry, cancellation and audit recovery passed.")
