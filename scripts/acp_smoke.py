#!/usr/bin/env python3
"""Drives `acme acp` like an editor would. Needs Apple Intelligence.

Usage: scripts/acp_smoke.py path/to/acme [folder]
"""
import json
import subprocess
import sys
import tempfile

acme = sys.argv[1]
cwd = sys.argv[2] if len(sys.argv) > 2 else tempfile.mkdtemp(prefix="acme-acp-")
open(f"{cwd}/notes.txt", "w").write("The launch code is 4242.\n")

p = subprocess.Popen([acme, "acp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)


seen_usage = []


def send(msg):
    p.stdin.write(json.dumps(msg) + "\n")
    p.stdin.flush()


def until(pred):
    while True:
        line = p.stdout.readline()
        if not line:
            sys.exit("acme exited")
        msg = json.loads(line)
        if msg.get("method") == "session/request_permission":
            print("permission asked:", msg["params"]["toolCall"]["title"])
            send({"jsonrpc": "2.0", "id": msg["id"],
                  "result": {"outcome": {"outcome": "selected", "optionId": "allow-once"}}})
            continue
        if msg.get("method") == "session/update":
            u = msg["params"]["update"]
            kind = u["sessionUpdate"]
            if kind == "agent_message_chunk":
                print(u["content"]["text"], end="", flush=True)
            elif kind in ("tool_call", "tool_call_update"):
                print(f"\n[{kind} {u.get('title', '')} {u.get('status', '')}]")
            elif kind == "usage_update":
                q = u["_meta"]["acme"]
                print(f"\n[usage {u['used']}/{u['size']} model={q['model']} quota={q['quota']['status']}]")
                seen_usage.append(u)
            else:
                print(f"[{kind}]")
        if pred(msg):
            return msg


send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}})
r = until(lambda m: m.get("id") == 1)
assert r["result"]["protocolVersion"] == 1, r

send({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": cwd, "mcpServers": []}})
r = until(lambda m: m.get("id") == 2)
sid = r["result"]["sessionId"]
assert r["result"]["modes"]["currentModeId"] == "trusted", r
opts = {o["id"]: o for o in r["result"]["configOptions"]}
assert opts["model"]["currentValue"] == "on-device", opts
print("models:", [(o["value"], o["description"]) for o in opts["model"]["options"]])

send({"jsonrpc": "2.0", "id": 30, "method": "session/set_config_option",
      "params": {"sessionId": sid, "configId": "model", "value": "auto"}})
r = until(lambda m: m.get("id") == 30)
assert {o["id"]: o for o in r["result"]["configOptions"]}["model"]["currentValue"] == "auto", r

send({"jsonrpc": "2.0", "id": 3, "method": "session/set_mode", "params": {"sessionId": sid, "modeId": "ask"}})
until(lambda m: m.get("id") == 3)

send({"jsonrpc": "2.0", "id": 4, "method": "session/prompt", "params": {
    "sessionId": sid,
    "prompt": [{"type": "text", "text": "Use run_command to run `cat notes.txt`, then tell me the launch code."}]}})
r = until(lambda m: m.get("id") == 4)
print("\nstop reason:", r["result"]["stopReason"])
assert r["result"]["stopReason"] == "end_turn", r
assert seen_usage, "expected a usage_update"

send({"jsonrpc": "2.0", "id": 5, "method": "session/prompt", "params": {
    "sessionId": sid, "prompt": [{"type": "text", "text": "/persona planner"}]}})
r = until(lambda m: m.get("id") == 5)
print()
send({"jsonrpc": "2.0", "id": 6, "method": "session/close", "params": {"sessionId": sid}})
until(lambda m: m.get("id") == 6)
p.stdin.close()
p.wait(timeout=10)
print("ACP smoke test passed")
