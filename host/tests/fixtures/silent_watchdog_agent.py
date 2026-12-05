"""Scripted ACP agent for the silent-progress watchdog tests.

`python3 silent_watchdog_agent.py <mode> [seconds]` runs one scenario per prompt:
partial text then silence, an active tool that finishes or stays stuck, a card
the user answers, or a thread turn the agent starts by itself. The `own-turn`
mode waits for `release-own-turn` before starting that turn, after the initial
user prompt has ended.
The `usage-heartbeat` mode keeps sending usage updates; `background-heartbeat`
then sends only background-task reports after its first reply chunk.
"""

import json
import pathlib
import sys
import threading
import time

NAME = sys.argv[1]
SECONDS = float(sys.argv[2]) if len(sys.argv) > 2 else 3
pending = {}
sid = "s1"


def send(value):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **value}) + "\n")
    sys.stdout.flush()


def log(file, value):
    with open(file, "a", encoding="utf-8") as output:
        output.write(json.dumps(value) + "\n")


def reply(rid, text="Done"):
    update(
        {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text},
        }
    )
    send({"id": rid, "result": {"stopReason": "end_turn"}})


def update(value):
    send({"method": "session/update", "params": {"sessionId": sid, "update": value}})


def text_chunk(text):
    update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})


def tool_call(tool_id, status):
    update(
        {
            "sessionUpdate": "tool_call",
            "toolCallId": tool_id,
            "title": "Work",
            "kind": "execute",
            "status": status,
        }
    )


def tool_call_update(tool_id, status):
    update({"sessionUpdate": "tool_call_update", "toolCallId": tool_id, "status": status})


def usage_update(used):
    update({"sessionUpdate": "usage_update", "used": used, "size": 128000})


def background_started(task_id, name):
    update(
        {
            "sessionUpdate": "async_task_spawned",
            "asyncTaskId": task_id,
            "name": name,
            "taskType": "shell",
        }
    )


def background_ended(task_id):
    update({"sessionUpdate": "async_task_state_update", "asyncTaskId": task_id, "state": "completed"})


def background_progress(task_id):
    # Some adapters send progress without a description; those reports parse as Other.
    update({"sessionUpdate": "async_task_progress", "asyncTaskId": task_id})


def card(pid, options):
    event = threading.Event()
    pending[pid] = event
    message_id = 100 + pid
    send(
        {
            "id": message_id,
            "method": "session/request_permission",
            "params": {
                "sessionId": sid,
                "toolCall": {
                    "toolCallId": "t1",
                    "title": "Approve",
                    "kind": "execute",
                    "rawInput": {"command": "echo ok"},
                },
                "options": options,
            },
        }
    )
    event.wait()
    return event.answer


def self_turn(rid, joined):
    report = {
        "sessionUpdate": "async_task_spawned",
        "asyncTaskId": "turn-1",
        "name": "Agent is working",
        "taskType": "turn",
    }
    with open("agent_turn_events.jsonl", "a", encoding="utf-8") as stream:
        stream.write(json.dumps({"session": sid, **report}) + "\n")
    update(report)
    text_chunk("Partial own turn")
    # In Own mode the prompt already ended; in Joined mode it stays open.
    log("turn_mode.jsonl", {"session": sid, "mode": "Joined" if joined else "Own"})
    time.sleep(60)


def turn(rid):
    if NAME in ("own-turn", "joined-turn"):
        if NAME == "joined-turn":
            self_turn(rid, True)
        else:
            background_started("work-1", "Background work")
            reply(rid, "Prompt done")
            while not pathlib.Path("release-own-turn").exists():
                time.sleep(0.05)
            background_ended("work-1")
            self_turn(rid, False)
    elif NAME == "silent":
        text_chunk("Part way")
        time.sleep(60)
        reply(rid)
    elif NAME == "usage-heartbeat":
        text_chunk("Part way")
        for used in range(7611, 7611 + int(SECONDS)):
            time.sleep(1)
            usage_update(used)
        reply(rid)
    elif NAME == "background-heartbeat":
        text_chunk("Part way")
        background_started("t1", "Background work")
        for _ in range(int(SECONDS) + 1):
            time.sleep(1)
            background_progress("t1")
        reply(rid, "Done")
    elif NAME == "tool":
        tool_call("t1", "in_progress")
        time.sleep(SECONDS)
        tool_call_update("t1", "completed")
        reply(rid)
    elif NAME == "tool-stuck":
        tool_call("t1", "in_progress")
        time.sleep(60)
        reply(rid)
    elif NAME == "permission":
        text_chunk("Need approval")
        pid = 101
        answer = card(pid, [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}])
        if answer.get("outcome", {}).get("outcome") == "cancelled":
            send({"id": rid, "result": {"stopReason": "cancelled"}})
            return
        reply(rid, "Approved")
    elif NAME == "decision":
        time.sleep(60)
        reply(rid, "Chosen")
    else:
        reply(rid, NAME)


for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    if "method" not in message:
        event = pending.pop(message["id"] - 100, None)
        if event:
            event.answer = message.get("result", {})
            event.set()
        continue
    if method == "initialize":
        asked = message.get("params", {}).get("clientCapabilities", {}).get("_meta", {}).get("jetbrains", {}).get("air", {})
        log("initialize.jsonl", {"asyncTasks": "asyncTasks" in asked.get("capabilities", [])})
        result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": False}}
        if NAME in ("own-turn", "joined-turn"):
            result["_meta"] = {"jetbrains": {"air": {"version": 1, "capabilities": ["asyncTasks"]}}}
        send({"id": message["id"], "result": result})
    elif method == "session/new":
        send({"id": message["id"], "result": {"sessionId": sid, "mcpServers": message["params"].get("mcpServers", [])}})
    elif method == "session/prompt":
        log("prompts.jsonl", {"session": sid, "id": message["id"], "text": message["params"]["prompt"][0]["text"]})
        threading.Thread(target=turn, args=(message["id"],), daemon=True).start()
    elif method == "session/cancel":
        for event in pending.values():
            event.answer = {"outcome": {"outcome": "cancelled"}}
            event.set()
