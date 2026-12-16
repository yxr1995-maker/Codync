#!/usr/bin/env python3
"""Zero-dependency JSON-RPC 2.0 plugin fixture for Phase 1 integration tests."""
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path


DATA_DIR = Path(os.environ.get("CODYNC_PLUGIN_DATA_DIR", "./data"))
EVENTS_LOG = DATA_DIR / "events.jsonl"
MODE_FILE = DATA_DIR / "mode.json"


def append_event(entry: dict) -> None:
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    with EVENTS_LOG.open("a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")


def load_mode() -> dict:
    if MODE_FILE.exists():
        try:
            return json.loads(MODE_FILE.read_text(encoding="utf-8"))
        except Exception:
            return {}
    return {}


def reply(req_id, result=None, error=None) -> None:
    msg = {"jsonrpc": "2.0", "id": req_id}
    if error is not None:
        msg["error"] = {"code": -32000, "message": error}
    else:
        msg["result"] = result
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


def main() -> None:
    mode = load_mode()
    if mode.get("mode") == "crash_on_init":
        sys.stderr.write("crashing on init as configured\n")
        sys.stderr.flush()
        sys.exit(1)

    child_proc = None
    if mode.get("mode") == "stubborn_with_child":
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        DATA_DIR.mkdir(parents=True, exist_ok=True)
        (DATA_DIR / "pid").write_text(str(os.getpid()), encoding="utf-8")
        child_proc = subprocess.Popen(
            [sys.executable, "-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        (DATA_DIR / "child.pid").write_text(str(child_proc.pid), encoding="utf-8")
        sys.stderr.write(f"stubborn plugin started pid={os.getpid()} child={child_proc.pid}\n")
        sys.stderr.flush()

    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        req = json.loads(raw)
        req_id = req.get("id")
        method = req.get("method")
        params = req.get("params") or {}
        mode = load_mode()

        if method == "initialize":
            stripped = all(
                k not in os.environ
                for k in (
                    "CODYNC_HOME",
                    "CODYNC_TOKEN",
                    "CODYNC_MCP_TOKEN",
                    "ANTHROPIC_API_KEY",
                    "OPENAI_API_KEY",
                    "AWS_SECRET_ACCESS_KEY",
                )
            )
            append_event(
                {
                    "event": "initialize",
                    "pluginId": params.get("pluginId"),
                    "dataDir": params.get("dataDir"),
                    "envDataDir": os.environ.get("CODYNC_PLUGIN_DATA_DIR"),
                    "home": os.environ.get("HOME"),
                    "strippedEnv": stripped,
                    "pid": os.getpid(),
                }
            )
            reply(req_id, {"ok": True, "pluginId": params.get("pluginId")})

        elif method == "hook/invoke":
            hook_event = params.get("event")
            context = params.get("context")
            append_event({"event": hook_event, "context": context})

            delay_ms = float(mode.get("delayMs", 0))
            if delay_ms > 0:
                time.sleep(delay_ms / 1000.0)

            hook_mode = mode.get("hookMode", "allow")
            if hook_mode == "sleep":
                time.sleep(float(mode.get("sleepSecs", 2.0)))
                reply(req_id, {"verdict": "allow"})
            elif hook_mode == "crash":
                sys.stderr.write("crashing during hook/invoke as configured\n")
                sys.stderr.flush()
                sys.exit(2)
            elif hook_mode == "invalid_json":
                sys.stdout.write("not-json-frame\n")
                sys.stdout.flush()
                reply(req_id, {"verdict": "bogus"})
            elif hook_mode == "fuse":
                reply(req_id, {"verdict": "fuse", "reason": "blocked-by-fixture"})
            elif hook_mode == "skip":
                reply(req_id, {"verdict": "skip", "reason": "skipped-by-fixture"})
            elif hook_mode == "modify":
                reply(req_id, {"verdict": "modify", "reason": "modified-by-fixture", "payload": {"patch": True}})
            elif hook_mode == "defer":
                reply(req_id, {"verdict": "defer", "reason": "deferred-by-fixture"})
            else:
                reply(req_id, {"verdict": "allow"})

        elif method == "tool/invoke":
            tool_name = params.get("name")
            arguments = params.get("arguments") or {}
            context = params.get("context") or {}
            append_event({"event": "tool/invoke", "name": tool_name, "arguments": arguments, "context": context})
            tool_mode = mode.get("toolMode", "echo")
            if tool_mode == "sleep":
                time.sleep(float(mode.get("sleepSecs", 11.5)))
                reply(req_id, {"content": [{"type": "text", "text": "late"}], "isError": False})
            elif tool_mode == "crash":
                sys.stderr.write("crashing during tool/invoke as configured\n")
                sys.stderr.flush()
                sys.exit(2)
            elif tool_mode == "error":
                reply(req_id, error="tool-error-from-fixture")
            else:
                reply(req_id, {"tool": tool_name, "arguments": arguments, "context": context})

        elif method == "ui/call":
            rpc_method = params.get("method")
            rpc_params = params.get("params") or {}
            append_event({"event": "ui/call", "method": rpc_method, "params": rpc_params})
            ui_mode = mode.get("uiMode", "echo")
            if ui_mode == "sleep":
                time.sleep(float(mode.get("sleepSecs", 11.5)))
                reply(req_id, {"ok": True})
            elif ui_mode == "error":
                reply(req_id, error="ui-call-error-from-fixture")
            else:
                reply(req_id, {"echoMethod": rpc_method, "echoParams": rpc_params})

        elif method == "shutdown":
            if mode.get("mode") == "stubborn_with_child":
                append_event({"event": "shutdown_ignored", "pid": os.getpid()})
                # Deliberately do not reply or exit so Draining times out and escalates to killpg.
                continue
            append_event({"event": "shutdown", "pid": os.getpid()})
            reply(req_id, {"ok": True})
            sys.exit(0)
        else:
            reply(req_id, error=f"unknown method: {method}")


if __name__ == "__main__":
    main()
