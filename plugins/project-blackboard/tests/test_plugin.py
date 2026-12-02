#!/usr/bin/env python3
"""Unit, concurrency, security, and signal-lifecycle tests for project-blackboard."""
from __future__ import annotations

import importlib.util
import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

PLUGIN_DIR = Path(__file__).resolve().parent.parent
PLUGIN_PY = PLUGIN_DIR / "bin" / "plugin.py"
RUN_SH = PLUGIN_DIR / "bin" / "run.sh"

spec = importlib.util.spec_from_file_location("project_blackboard_plugin", PLUGIN_PY)
assert spec is not None and spec.loader is not None
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)


class ProjectBlackboardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.data_dir = self.root / "plugin-data"
        self.ws = self.root / "group-workspace"
        self.ws.mkdir(parents=True, exist_ok=True)
        self.data_dir.mkdir(parents=True, exist_ok=True)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def invoke_tool(self, name: str, arguments: dict, context: dict | None = None) -> dict:
        ctx = context if context is not None else {
            "botId": "bot-eng",
            "groupId": "grp-alpha",
            "isGroup": True,
            "workspaceRoot": str(self.ws),
        }
        return mod.handle_tool_invoke(
            {"name": name, "arguments": arguments, "context": ctx},
            self.data_dir,
        )

    def test_four_mcp_tools_workspace_ssot_lifecycle(self) -> None:
        empty = self.invoke_tool("board_get", {})
        self.assertTrue(empty["ok"])
        self.assertEqual(empty["storage"], "workspace")
        self.assertEqual(empty["board"]["groupId"], "grp-alpha")
        self.assertEqual(empty["board"]["cards"], [])

        goal_res = self.invoke_tool("board_set_goal", {"goal": "交付 L4 项目黑板 MVP"})
        self.assertEqual(goal_res["board"]["goal"], "交付 L4 项目黑板 MVP")
        self.assertEqual(goal_res["board"]["updatedBy"], "bot-eng")

        ssot_path = self.ws / ".codync" / "blackboard.json"
        self.assertTrue(ssot_path.is_file())

        # Create card idempotently with stable id
        c1 = self.invoke_tool(
            "board_upsert_card",
            {
                "id": "card-01",
                "title": "实现四列看板",
                "column": "in_progress",
                "owner_bot_id": "bot-eng",
                "owner_name": "工程执行官",
                "summary": "正在编写 plugin.py 与 UI",
                "artifacts": ["docs/spec.md", "src/main.rs"],
            },
        )
        self.assertTrue(c1["created"])
        self.assertEqual(c1["card"]["column"], "in_progress")
        self.assertEqual(c1["card"]["artifacts"], ["docs/spec.md", "src/main.rs"])

        # Idempotent update preserves column & updates summary
        c1_upd = self.invoke_tool(
            "board_upsert_card",
            {
                "id": "card-01",
                "title": "实现四列看板 v2",
                "summary": "已完成主体逻辑",
            },
        )
        self.assertFalse(c1_upd["created"])
        self.assertEqual(len(c1_upd["board"]["cards"]), 1)
        self.assertEqual(c1_upd["card"]["column"], "in_progress")
        self.assertEqual(c1_upd["card"]["title"], "实现四列看板 v2")

        # Move to blocked_waiting_user with blocker
        blocked = self.invoke_tool(
            "board_move_card",
            {
                "id": "card-01",
                "column": "blocked_waiting_user",
                "blocker": "请确认是否开启自动轮询？",
            },
        )
        self.assertEqual(blocked["card"]["column"], "blocked_waiting_user")
        self.assertEqual(blocked["card"]["blocker"], "请确认是否开启自动轮询？")

        # Move forward to done -> clears blocker automatically
        done = self.invoke_tool(
            "board_move_card",
            {
                "id": "card-01",
                "column": "done",
                "summary": "已交付并通过全量测试",
            },
        )
        self.assertEqual(done["card"]["column"], "done")
        self.assertIsNone(done["card"]["blocker"])

        # Verify persisted schema
        persisted = json.loads(ssot_path.read_text(encoding="utf-8"))
        self.assertEqual(persisted["schemaVersion"], 1)
        self.assertEqual(persisted["goal"], "交付 L4 项目黑板 MVP")
        self.assertEqual(len(persisted["cards"]), 1)
        self.assertEqual(persisted["cards"][0]["column"], "done")

    def test_unbound_workspace_fallback_to_kv_dir(self) -> None:
        ctx = {"botId": "solo-bot", "groupId": None, "isGroup": False, "workspaceRoot": None}
        res = self.invoke_tool("board_set_goal", {"goal": "无工作区本地黑板"}, context=ctx)
        self.assertEqual(res["storage"], "kv")
        self.assertEqual(res["path"], "board.solo-bot")
        kv_file = self.data_dir / "kv" / "board.solo-bot.json"
        self.assertTrue(kv_file.is_file())
        data = json.loads(kv_file.read_text(encoding="utf-8"))
        self.assertEqual(data["goal"], "无工作区本地黑板")

    def test_schema_and_security_validation_blocks_traversal_and_secrets(self) -> None:
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_upsert_card", {"title": "Bad col", "column": "invalid_col"})

        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_upsert_card", {"title": "   "})

        with self.assertRaises(mod.NotFoundError):
            self.invoke_tool("board_move_card", {"id": "missing-card", "column": "done"})

        for bad_group in ["../escape", "a/b", "a\\b", "bad\x00id", ".."]:
            with self.assertRaises(mod.ValidationError, msg=bad_group):
                self.invoke_tool("board_get", {"group_id": bad_group})

        for bad_art in [
            "../secret.txt",
            "/etc/passwd",
            "docs\\evil.txt",
            "C:secret.txt",
            ".git/config",
            ".env",
            ".env.local",
            ".ssh/id_rsa",
            "certs/server.pem",
            "bad\x00path.md",
        ]:
            with self.assertRaises(mod.ValidationError, msg=bad_art):
                self.invoke_tool("board_upsert_card", {"title": "Bad art", "artifacts": [bad_art]})

        # Symlink inside workspace must be rejected
        escape_target = self.root / "outside.json"
        escape_target.write_text("{}", encoding="utf-8")
        codync_dir = self.ws / ".codync"
        codync_dir.mkdir(exist_ok=True)
        os.symlink(escape_target, codync_dir / "blackboard.json")
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_get", {})

    def test_parent_dir_and_lock_symlink_rejected_and_readonly_get_does_not_create_dir(self) -> None:
        # Read-only board_get on fresh workspace does not prematurely create .codync
        res = self.invoke_tool("board_get", {})
        self.assertTrue(res["ok"])
        self.assertFalse((self.ws / ".codync").exists())

        # Symlinked .codync parent directory is rejected via O_DIRECTORY | O_NOFOLLOW
        outside_dir = self.root / "outside-dir"
        outside_dir.mkdir()
        os.symlink(outside_dir, self.ws / ".codync")
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_get", {})
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_set_goal", {"goal": "must not escape"})

        # Replace with real directory, but plant symlinked lock file
        (self.ws / ".codync").unlink()
        (self.ws / ".codync").mkdir()
        outside_lock = self.root / "outside.lock"
        outside_lock.write_text("", encoding="utf-8")
        os.symlink(outside_lock, self.ws / ".codync" / "blackboard.json.lock")
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_set_goal", {"goal": "lock symlink blocked"})

    def test_workspace_root_symlink_and_toctou_nofollow_anchoring(self) -> None:
        outside_ws = self.root / "outside-ws"
        outside_ws.mkdir()

        # 1. Direct symlink passed as workspaceRoot (with or without trailing slash) must be rejected
        sym_ws = self.root / "sym-ws"
        os.symlink(outside_ws, sym_ws)
        for bad_root in (str(sym_ws), str(sym_ws) + "/", str(sym_ws) + "/."):
            with self.assertRaises(mod.ValidationError):
                mod.validate_workspace_root(bad_root)
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "board_set_goal",
                        "arguments": {"goal": "must not escape via root symlink"},
                        "context": {"botId": "b1", "groupId": "g-sym", "isGroup": True, "workspaceRoot": bad_root},
                    },
                    self.data_dir,
                )
        self.assertFalse((outside_ws / ".codync").exists())

        # 2. Real workspace inside a symlinked system-style parent (like macOS /tmp -> /private/tmp) must work
        real_parent = self.root / "private_var"
        real_parent.mkdir()
        sys_parent_link = self.root / "var_alias"
        os.symlink(real_parent, sys_parent_link)
        nested_real_ws = real_parent / "user-ws"
        nested_real_ws.mkdir()
        via_parent_alias = str(sys_parent_link / "user-ws") + "/"
        canon_ws = mod.validate_workspace_root(via_parent_alias)
        self.assertEqual(canon_ws, nested_real_ws.resolve())
        res = mod.handle_tool_invoke(
            {
                "name": "board_set_goal",
                "arguments": {"goal": "alias parent works"},
                "context": {"botId": "b1", "groupId": "g-parent", "isGroup": True, "workspaceRoot": via_parent_alias},
            },
            self.data_dir,
        )
        self.assertTrue(res["ok"])
        self.assertEqual(res["board"]["goal"], "alias parent works")

        # 3. Direct _open_pinned_root_fd rejects both final-component and intermediate symlinks (O_NOFOLLOW)
        with self.assertRaises(mod.ValidationError):
            mod._open_pinned_root_fd(sym_ws)
        with self.assertRaises(mod.ValidationError):
            mod._open_pinned_root_fd(sys_parent_link / "user-ws")

        # 4. Simulated TOCTOU: validate_workspace_root returns a path that turns into a symlink before open
        toctou_outside = self.root / "toctou-outside"
        toctou_outside.mkdir()
        race_ws = self.root / "race-ws"
        race_ws.mkdir()
        orig_validate = mod.validate_workspace_root

        def validate_then_swap(raw_ws: object):
            resolved = orig_validate(raw_ws)
            if resolved == race_ws.resolve():
                race_ws.rmdir()
                os.symlink(toctou_outside, race_ws)
            return resolved

        mod.validate_workspace_root = validate_then_swap
        try:
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "board_set_goal",
                        "arguments": {"goal": "toctou blocked"},
                        "context": {"botId": "b1", "groupId": "g-race", "isGroup": True, "workspaceRoot": str(race_ws)},
                    },
                    self.data_dir,
                )
        finally:
            mod.validate_workspace_root = orig_validate
        self.assertFalse((toctou_outside / ".codync").exists())

    def test_concurrent_atomic_writes_never_drop_cards(self) -> None:
        errors: list[Exception] = []
        total = 24

        def worker(idx: int) -> None:
            try:
                self.invoke_tool(
                    "board_upsert_card",
                    {
                        "id": f"c-{idx:02d}",
                        "title": f"Concurrent card {idx}",
                        "column": "todo",
                    },
                )
            except Exception as exc:  # pragma: no cover
                errors.append(exc)

        threads = [threading.Thread(target=worker, args=(i,)) for i in range(total)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()

        self.assertEqual(errors, [])
        board = self.invoke_tool("board_get", {})["board"]
        ids = {c["id"] for c in board["cards"]}
        self.assertEqual(len(ids), total)

    def test_ui_call_consistency_and_offline_html_summary_export(self) -> None:
        self.invoke_tool("board_set_goal", {"goal": "联调目标 <script>alert(1)</script>"})
        self.invoke_tool(
            "board_upsert_card",
            {
                "id": "card-xss",
                "title": "标题 & <b>加粗</b>",
                "column": "blocked_waiting_user",
                "blocker": "需要拍板",
                "artifacts": ["docs/summary.md"],
            },
        )

        # ui/call reads the same workspace board recorded by tool/invoke
        ui_board = mod.handle_ui_call({"method": "board.get", "params": {"groupId": "grp-alpha"}}, self.data_dir)
        self.assertEqual(ui_board["storage"], "workspace")
        self.assertEqual(len(ui_board["board"]["cards"]), 1)

        exported = mod.handle_ui_call({"method": "board.exportHtml", "params": {"groupId": "grp-alpha"}}, self.data_dir)
        self.assertTrue(exported["ok"])
        html_doc = exported["html"]
        self.assertIn("<!DOCTYPE html>", html_doc)
        self.assertNotIn("<script>alert(1)</script>", html_doc)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", html_doc)
        self.assertNotIn("http://", html_doc)
        self.assertNotIn("https://", html_doc)

        # ui/call moveCard & deleteCard update the workspace SSOT
        moved = mod.handle_ui_call(
            {"method": "board.moveCard", "params": {"groupId": "grp-alpha", "id": "card-xss", "column": "in_progress"}},
            self.data_dir,
        )
        self.assertEqual(moved["card"]["column"], "in_progress")
        deleted = mod.handle_ui_call(
            {"method": "board.deleteCard", "params": {"groupId": "grp-alpha", "id": "card-xss"}},
            self.data_dir,
        )
        self.assertEqual(deleted["deletedId"], "card-xss")
        self.assertEqual(len(deleted["board"]["cards"]), 0)

    def test_jsonrpc_subprocess_and_sigterm_clean_exit(self) -> None:
        env = {"PATH": os.environ.get("PATH", ""), "CODYNC_PLUGIN_DATA_DIR": str(self.data_dir)}
        proc = subprocess.Popen(
            [str(RUN_SH)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )
        assert proc.stdin is not None and proc.stdout is not None
        try:
            proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"pluginId": "project-blackboard"}}) + "\n")
            proc.stdin.flush()
            init_resp = json.loads(proc.stdout.readline())
            self.assertTrue(init_resp["result"]["ok"])

            proc.stdin.write(json.dumps({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tool/invoke",
                "params": {
                    "name": "board_set_goal",
                    "arguments": {"goal": "RPC Subprocess Goal"},
                    "context": {"botId": "b1", "groupId": "g1", "isGroup": True, "workspaceRoot": str(self.ws)},
                },
            }) + "\n")
            proc.stdin.flush()
            tool_resp = json.loads(proc.stdout.readline())
            self.assertEqual(tool_resp["result"]["board"]["goal"], "RPC Subprocess Goal")

            # Send SIGTERM while stdin is still open and verify clean zero exit
            proc.send_signal(signal.SIGTERM)
            rc = proc.wait(timeout=3.0)
            self.assertEqual(rc, 0)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=2.0)
            if proc.stdin:
                proc.stdin.close()
            if proc.stdout:
                proc.stdout.close()
            if proc.stderr:
                proc.stderr.close()

    def test_cross_group_and_dm_group_id_hijack_rejected(self) -> None:
        ws_a = self.root / "wsA"
        ws_b = self.root / "wsB"
        ws_a.mkdir()
        ws_b.mkdir()
        ctx_a = {"botId": "bot-A", "groupId": "group-A", "isGroup": True, "workspaceRoot": str(ws_a)}
        ctx_b = {"botId": "bot-B", "groupId": "group-B", "isGroup": True, "workspaceRoot": str(ws_b)}

        mod.handle_tool_invoke(
            {
                "name": "board_set_goal",
                "arguments": {"goal": "SECRET-B-GOAL"},
                "context": ctx_b,
            },
            self.data_dir,
        )
        mod.handle_tool_invoke(
            {
                "name": "board_upsert_card",
                "arguments": {"id": "card-b1", "title": "Secret B Card", "column": "todo"},
                "context": ctx_b,
            },
            self.data_dir,
        )
        b_board_path = ws_b / ".codync" / "blackboard.json"
        b_before = b_board_path.read_text(encoding="utf-8")

        for bad_arg in (
            {"group_id": "group-B"},
            {"groupId": "group-B"},
            {"group_id": "bot-A"},
            {"group_id": ""},
        ):
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {"name": "board_get", "arguments": {**bad_arg}, "context": ctx_a},
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {"name": "board_set_goal", "arguments": {**bad_arg, "goal": "PWNED"}, "context": ctx_a},
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "board_upsert_card",
                        "arguments": {**bad_arg, "id": "evil", "title": "Evil", "column": "todo"},
                        "context": ctx_a,
                    },
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "board_move_card",
                        "arguments": {**bad_arg, "id": "card-b1", "column": "done"},
                        "context": ctx_a,
                    },
                    self.data_dir,
                )

        # Group B board and workspace_index remain completely untouched
        self.assertEqual(b_board_path.read_text(encoding="utf-8"), b_before)
        idx_map = json.loads((self.data_dir / "workspace_index.json").read_text(encoding="utf-8"))
        self.assertEqual(idx_map, {"group-B": str(ws_b.resolve())})
        self.assertFalse((ws_a / ".codync").exists())

        # DM bot cannot read/write group-B or another bot's board
        ws_dm = self.root / "wsDM"
        ws_dm.mkdir()
        ctx_dm = {"botId": "dm-bot", "groupId": None, "isGroup": False, "workspaceRoot": str(ws_dm)}
        for bad_dm_arg in ({"group_id": "group-B"}, {"group_id": "other-bot"}):
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {"name": "board_get", "arguments": {**bad_dm_arg}, "context": ctx_dm},
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {"name": "board_set_goal", "arguments": {**bad_dm_arg, "goal": "DM-PWN"}, "context": ctx_dm},
                    self.data_dir,
                )

        # Empty context cannot specify group_id
        with self.assertRaises(mod.ValidationError):
            mod.handle_tool_invoke(
                {"name": "board_get", "arguments": {"group_id": "group-B"}, "context": {"workspaceRoot": str(ws_a)}},
                self.data_dir,
            )
        self.assertEqual(b_board_path.read_text(encoding="utf-8"), b_before)

        # Matching explicit group_id succeeds for both Group and DM
        ok_a = mod.handle_tool_invoke(
            {"name": "board_set_goal", "arguments": {"group_id": "group-A", "goal": "Legit A"}, "context": ctx_a},
            self.data_dir,
        )
        self.assertEqual(ok_a["board"]["goal"], "Legit A")
        ok_dm = mod.handle_tool_invoke(
            {"name": "board_set_goal", "arguments": {"group_id": "dm-bot", "goal": "Legit DM"}, "context": ctx_dm},
            self.data_dir,
        )
        self.assertEqual(ok_dm["board"]["goal"], "Legit DM")

    def test_fifo_board_and_lock_rejected_without_blocking(self) -> None:
        codync_dir = self.ws / ".codync"
        codync_dir.mkdir(parents=True, exist_ok=True)

        # 1. FIFO at blackboard.json must fail in milliseconds without blocking
        board_fifo = codync_dir / "blackboard.json"
        os.mkfifo(board_fifo)
        t0 = time.monotonic()
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_get", {})
        self.assertLess(time.monotonic() - t0, 0.5)

        # Bypass _assert_safe_existing_entry to verify O_NONBLOCK + post-open fstat S_ISREG in _read_json_or_none
        orig_assert = mod._assert_safe_existing_entry
        mod._assert_safe_existing_entry = lambda _dir_fd, _name: None
        try:
            dir_fd = os.open(codync_dir, os.O_RDONLY | os.O_DIRECTORY)
            try:
                t1 = time.monotonic()
                with self.assertRaises(mod.ValidationError):
                    mod._read_json_or_none(dir_fd, "blackboard.json")
                self.assertLess(time.monotonic() - t1, 0.5)
            finally:
                os.close(dir_fd)
        finally:
            mod._assert_safe_existing_entry = orig_assert
        board_fifo.unlink()

        # 2. FIFO or symlink at blackboard.json.lock must fail in milliseconds without blocking
        lock_fifo = codync_dir / "blackboard.json.lock"
        os.mkfifo(lock_fifo)
        t2 = time.monotonic()
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_set_goal", {"goal": "blocked"})
        self.assertLess(time.monotonic() - t2, 0.5)
        lock_fifo.unlink()

        outside_lock = self.root / "outside.lock"
        outside_lock.write_text("", encoding="utf-8")
        os.symlink(outside_lock, lock_fifo)
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("board_set_goal", {"goal": "sym-blocked"})

    def test_ui_call_ignores_arbitrary_workspace_root(self) -> None:
        arbitrary_ws = self.root / "arbitrary-bb"
        arbitrary_ws.mkdir()
        res = mod.handle_ui_call(
            {
                "method": "board.setGoal",
                "params": {
                    "groupId": "unbound-bb-ui",
                    "workspaceRoot": str(arbitrary_ws),
                    "goal": "should-not-hit-arbitrary-ws",
                },
            },
            self.data_dir,
        )
        self.assertEqual(res["storage"], "kv")
        self.assertFalse((arbitrary_ws / ".codync").exists())


if __name__ == "__main__":
    unittest.main()


class OfflineAndManifestTests(unittest.TestCase):
    def test_manifest_contract_and_zero_external_urls(self) -> None:
        manifest = json.loads((PLUGIN_DIR / "plugin.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["id"], "project-blackboard")
        self.assertEqual(manifest["apiVersion"], "codync/plugin/v1")
        self.assertEqual(manifest["entry"], "bin/run.sh")

        tool_names = [t["name"] for t in manifest["tools"]]
        self.assertEqual(
            tool_names,
            ["board_get", "board_set_goal", "board_upsert_card", "board_move_card"],
        )

        scopes = set(manifest["scopes"])
        for required in (
            "bots:read",
            "workspace:read",
            "workspace:write",
            "plugin:rpc",
            "chat:send",
            "plugin:storage:read",
            "plugin:storage:write",
        ):
            self.assertIn(required, scopes)

        slot_names = [s.get("slot") for s in manifest.get("slots", [])]
        self.assertIn("main-nav", slot_names)

        for folder in (PLUGIN_DIR / "ui", PLUGIN_DIR / "bin"):
            for path in folder.rglob("*"):
                if not path.is_file() or path.suffix in (".pyc",):
                    continue
                content = path.read_text(encoding="utf-8")
                self.assertNotIn("http://", content, f"external http:// found in {path}")
                self.assertNotIn("https://", content, f"external https:// found in {path}")

    def test_multiprocess_flock_preserves_all_cards(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ws = root / "ws"
            data_dir = root / "data"
            ws.mkdir()
            data_dir.mkdir()

            worker_code = """
import json, os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import plugin
ws = sys.argv[2]
data_dir = Path(sys.argv[3])
wid = sys.argv[4]
for j in range(6):
    plugin.handle_tool_invoke({
        "name": "board_upsert_card",
        "arguments": {"id": f"p{wid}-{j}", "title": f"Proc {wid} Card {j}", "column": "todo"},
        "context": {"botId": f"b-{wid}", "groupId": "grp-mp", "isGroup": True, "workspaceRoot": ws},
    }, data_dir)
"""
            procs = []
            for p_idx in range(4):
                procs.append(
                    subprocess.Popen(
                        [sys.executable, "-c", worker_code, str(PLUGIN_DIR / "bin"), str(ws), str(data_dir), str(p_idx)],
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                    )
                )
            for proc in procs:
                out, err = proc.communicate(timeout=10)
                self.assertEqual(proc.returncode, 0, msg=f"stderr={err} stdout={out}")

            board = json.loads((ws / ".codync" / "blackboard.json").read_text(encoding="utf-8"))
            self.assertEqual(len(board["cards"]), 24)
