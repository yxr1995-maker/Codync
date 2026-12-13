"""Deterministic ACP fixture for EX-15 (BotRequest waiting on derived add_task subtasks)."""

import json
import pathlib
import re
import subprocess
import sys
import threading

sys.stdin.reconfigure(encoding="utf-8")
sys.stdout.reconfigure(encoding="utf-8")

output_lock = threading.Lock()
cancel = threading.Event()
servers = []


def send(value):
    with output_lock:
        print(json.dumps({"jsonrpc": "2.0", **value}), flush=True)


def update(value):
    send({"method": "session/update", "params": {"sessionId": "session", "update": value}})


def mcp_call(server_name, tool, arguments):
    server = next(s for s in servers if s["name"] == server_name)
    with subprocess.Popen(
        [server["command"], *server["args"]],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        encoding="utf-8",
    ) as mcp:
        def rpc(identifier, method, params):
            mcp.stdin.write(json.dumps({"jsonrpc": "2.0", "id": identifier, "method": method, "params": params}) + "\n")
            mcp.stdin.flush()
            return json.loads(mcp.stdout.readline())

        rpc(1, "initialize", {"protocolVersion": "2025-06-18"})
        response = rpc(2, "tools/call", {"name": tool, "arguments": arguments})
        mcp.stdin.close()
        return response["result"]


REPLIES_END = "\n\n[Codync: these are bot replies"


def prompt(request):
    text = re.sub(r"\[Codync: message [^\]]*\]\n", "", request["params"]["prompt"][0]["text"])
    with open("prompts.jsonl", "a", encoding="utf-8") as log:
        log.write(json.dumps(text) + "\n")

    if REPLIES_END in text:
        parts = text.split(REPLIES_END, 1)[0].split("\n\n")
        relayed = [p.split(".]\n", 1)[1] if ".]\n" in p else p for p in parts]
        reply = "Relayed:\n" + "\n---\n".join(relayed)
        update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
        send({"id": request["id"], "result": {"stopReason": "end_turn"}})
        return

    if text.startswith("DELEGATE "):
        _, target, payload = text.split("\n", 1)[0].split(" ", 2)
        response = mcp_call("team", "message_bot", {"botId": target, "message": payload})
        assert not response.get("isError"), response
        result = json.loads(response["content"][0]["text"])
        assert result["status"] == "queued" and "reply" not in result
        update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Message queued"}})
        send({"id": request["id"], "result": {"stopReason": "end_turn"}})
        return

    if "Your final reply goes back to" in text:
        body = text.split("say so in your reply.\n\n", 1)[-1].split("\n\n")[0].strip()
        if body.startswith("EX15_SINGLE "):
            gate = body.split(" ", 1)[1].strip()
            res = mcp_call(
                "chat",
                "add_task",
                {
                    "title": "Inspect auth module",
                    "brief": f"WAIT_FILE:{gate} OUTCOME:SUBTASK_DONE_42",
                },
            )
            assert not res.get("isError"), res
            reply = "Delegated auth inspection to subtask."
        elif body.startswith("EX15_MULTI "):
            gate = body.split(" ", 1)[1].strip()
            r1 = mcp_call(
                "chat",
                "add_task",
                {
                    "title": "Part One Check",
                    "brief": f"WAIT_FILE:{gate} OUTCOME:PART_ONE_OK",
                },
            )
            assert not r1.get("isError"), r1
            r2 = mcp_call(
                "chat",
                "add_task",
                {
                    "title": "Part Two Check",
                    "brief": f"WAIT_FILE:{gate} FAIL_TASK:subtask_two_exploded",
                },
            )
            assert not r2.get("isError"), r2
            reply = "Dispatched two subtasks."
        elif body.startswith("EX15_CANCEL_WAIT "):
            gate = body.split(" ", 1)[1].strip()
            res = mcp_call(
                "chat",
                "add_task",
                {
                    "title": "Cancellable Child",
                    "brief": f"BLOCK_FILE:{gate}",
                },
            )
            assert not res.get("isError"), res
            reply = "Waiting on cancellable child."
        else:
            reply = f"Plain direct reply: {body}"

        update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
        send({"id": request["id"], "result": {"stopReason": "end_turn"}})
        return

    if "WAIT_FILE:" in text or "BLOCK_FILE:" in text:
        m = re.search(r"(?:WAIT_FILE|BLOCK_FILE):(\S+)", text)
        gate_path = pathlib.Path(m.group(1))
        while not gate_path.exists() and not cancel.wait(0.02):
            pass
        if cancel.is_set():
            send({"id": request["id"], "result": {"stopReason": "cancelled"}})
            return
        fail_m = re.search(r"FAIL_TASK:(\S+)", text)
        if fail_m:
            send({"id": request["id"], "error": {"code": -32000, "message": fail_m.group(1)}})
            return
        ok_m = re.search(r"OUTCOME:(\S+)", text)
        reply = ok_m.group(1) if ok_m else "SUBTASK_COMPLETE"
        update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
        send({"id": request["id"], "result": {"stopReason": "end_turn"}})
        return

    update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Unhandled"}})
    send({"id": request["id"], "result": {"stopReason": "end_turn"}})


for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "initialize":
        send({"id": request["id"], "result": {"agentCapabilities": {"loadSession": True, "_meta": {"claudeCode": {}}}}})
    elif method in ("session/new", "session/load"):
        servers = request["params"]["mcpServers"]
        send({"id": request["id"], "result": {"sessionId": "session"}})
    elif method == "session/prompt":
        cancel = threading.Event()
        threading.Thread(target=prompt, args=(request,), daemon=True).start()
    elif method == "session/cancel":
        cancel.set()
    elif "id" in request:
        send({"id": request["id"], "result": {}})
