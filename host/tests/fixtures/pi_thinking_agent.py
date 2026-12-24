"""ACP agent mimicking pi-acp 0.0.36's mode surface for tests: thinking levels (low/medium/high) in the legacy
`modes` field, a `thought_level` config option for reasoning, and `session/set_mode` refused as an unknown mode.
Logs every request to requests.jsonl in its folder and answers "<thought> thinking"."""

import json
import sys

thought = "medium"


def send(value):
    print(json.dumps({"jsonrpc": "2.0", **value}), flush=True)


def log(value):
    with open("requests.jsonl", "a", encoding="utf-8") as f:
        f.write(json.dumps(value) + "\n")


def thinking_options():
    return [
        {
            "id": "thought_level",
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": thought,
            "options": [{"value": v, "name": v} for v in ("low", "medium", "high")],
        }
    ]


def session_result():
    return {
        "sessionId": "s1",
        "modes": {
            "currentModeId": thought,
            "availableModes": [{"id": v, "name": f"Thinking: {v}"} for v in ("low", "medium", "high")],
        },
        "configOptions": thinking_options(),
    }


for line in sys.stdin:
    message = json.loads(line)
    method, rid = message.get("method"), message.get("id")
    if method is None or rid is None:
        continue
    params = message.get("params", {})
    log({"method": method, "params": params})
    if method == "initialize":
        send({"id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method in ("session/new", "session/load"):
        send({"id": rid, "result": session_result()})
    elif method == "session/set_mode":
        send({"id": rid, "error": {"code": -32603, "message": "Unknown mode: " + str(params.get("modeId"))}})
    elif method == "session/set_config_option":
        if params.get("configId") == "thought_level":
            thought = params["value"]
        send({"id": rid, "result": {"configOptions": thinking_options()}})
    elif method == "session/prompt":
        update = {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": f"{thought} thinking"},
        }
        send({"method": "session/update", "params": {"sessionId": "s1", "update": update}})
        send({"id": rid, "result": {"stopReason": "end_turn"}})
    else:
        send({"id": rid, "result": {}})
