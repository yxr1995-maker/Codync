#!/usr/bin/env python3
"""Minimal JSON-RPC 2.0 runtime for the org-chart UI-centric L4 plugin."""
import json
import signal
import sys


def reply(req_id, result=None, error=None):
    if req_id is None:
        return
    msg = {"jsonrpc": "2.0", "id": req_id}
    if error is not None:
        msg["error"] = error
    else:
        msg["result"] = result
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


def main():
    running = True

    def handle_term(_signum, _frame):
        nonlocal running
        running = False

    signal.signal(signal.SIGTERM, handle_term)
    signal.signal(signal.SIGINT, handle_term)

    for raw in sys.stdin:
        if not running:
            break
        line = raw.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except Exception as exc:
            reply(None, error={"code": -32700, "message": f"Parse error: {exc}"})
            continue

        req_id = req.get("id")
        method = req.get("method")
        params = req.get("params") or {}

        if method == "initialize":
            reply(req_id, {"ok": True, "pluginId": params.get("pluginId", "org-chart")})
        elif method == "ping":
            reply(req_id, {"pong": True})
        elif method == "shutdown":
            reply(req_id, {"ok": True})
            break
        else:
            reply(
                req_id,
                error={"code": -32601, "message": f"Method not found: {method}"},
            )


if __name__ == "__main__":
    main()
