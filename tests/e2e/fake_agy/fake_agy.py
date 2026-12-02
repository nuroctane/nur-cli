"""A scripted stand-in for Google's `agy acp` server (ACP JSON-RPC over stdio).

It answers like agy 1.5: `initialize`, `session/new` with `model` and
`thought_level` options, `session/set_config_option`, and `session/prompt`,
during which it announces an edit, asks permission for it, writes the file
only when allowed, and replies. The written file records what nur set, so a
scenario can assert the model, the effort, the approval, and that no Gemini
key reached the agent.
"""

import json
import os
import sys
from pathlib import Path

if len(sys.argv) < 2 or sys.argv[1] != "acp":
    print("fake agy: only `agy acp` is scripted", file=sys.stderr)
    sys.exit(2)

state = {"model": "gemini-4-hydrogen", "thought_level": "high", "mode": "default"}
pending = {}
next_id = [1000]


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def options():
    return [
        {"id": "model", "type": "select", "category": "model", "currentValue": state["model"],
         "options": [{"value": "gemini-4-hydrogen", "name": "Gemini 4 Hydrogen"}]},
        {"id": "thought_level", "type": "select", "category": "thought_level",
         "currentValue": state["thought_level"],
         "options": [{"value": v, "name": v} for v in ("low", "medium", "high", "xhigh")]},
        {"id": "mode", "type": "select", "category": "mode", "currentValue": state["mode"],
         "options": [{"value": v, "name": v} for v in ("default", "accept-edits", "plan")]},
    ]


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": session, "update": body}})


def read_message():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def ask_permission(session, call):
    next_id[0] += 1
    rid = next_id[0]
    send({"jsonrpc": "2.0", "id": rid, "method": "session/request_permission", "params": {
        "sessionId": session, "toolCall": call,
        "options": [
            {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
            {"optionId": "always", "name": "Always", "kind": "allow_always"},
            {"optionId": "deny", "name": "Deny", "kind": "reject_once"},
        ]}})
    while True:
        message = read_message()
        if message.get("id") == rid and "method" not in message:
            outcome = message.get("result", {}).get("outcome", {})
            return outcome.get("outcome") == "selected" and outcome.get("optionId") in ("allow", "always")
        pending.setdefault("early", []).append(message)


def prompt(session, params):
    text = "".join(b.get("text", "") for b in params.get("prompt", []) if b.get("type") == "text")
    if os.environ.get("NUR_E2E_AGY_LOG"):
        with open(os.environ["NUR_E2E_AGY_LOG"], "a", encoding="utf-8") as log:
            log.write(text + "\n=====\n")
    target = Path.cwd() / "agy-wrote.txt"
    call = {"toolCallId": "call_1", "kind": "edit", "title": "File agy-wrote.txt",
            "status": "pending", "rawInput": {"Path": str(target)}}
    update(session, {"sessionUpdate": "tool_call", **call, "status": "in_progress"})
    allowed = ask_permission(session, call)
    if allowed:
        key = "present" if os.environ.get("GEMINI_API_KEY") else "absent"
        with target.open("w", encoding="utf-8", newline="") as out:
            out.write(f"model={state['model']} effort={state['thought_level']} mode={state['mode']} key={key}\n")
        update(session, {"sessionUpdate": "tool_call_update", **call, "status": "completed"})
    update(session, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking"}})
    reply = f"AGY_OK allowed={str(allowed).lower()} saw={text.strip()[:40]}"
    update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
    return {"stopReason": "end_turn",
            "usage": {"inputTokens": 120, "outputTokens": 8, "thoughtTokens": 3, "totalTokens": 131}}


while True:
    message = read_message()
    method = message.get("method")
    mid = message.get("id")
    params = message.get("params", {})
    if mid is None:
        continue  # notifications (session/cancel)
    if method == "initialize":
        result = {"protocolVersion": 1, "agentInfo": {"name": "Antigravity ACP Server", "version": "fake"},
                  "authMethods": [{"id": "oauth-personal", "name": "Log in with Google"}],
                  "agentCapabilities": {"loadSession": True}}
    elif method == "session/new":
        result = {"sessionId": "fake-session", "configOptions": options()}
    elif method == "session/set_config_option":
        state[params["configId"]] = params["value"]
        result = {"configOptions": options()}
    elif method == "session/prompt":
        result = prompt(params["sessionId"], params)
    else:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": f"no {method}"}})
        continue
    send({"jsonrpc": "2.0", "id": mid, "result": result})
