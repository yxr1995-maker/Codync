#!/usr/bin/env python3
"""Unit & security tests for plugins/pdf-annotator/bin/plugin.py."""
from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

PLUGIN_ROOT = Path(__file__).resolve().parent.parent
PLUGIN_PY = PLUGIN_ROOT / "bin" / "plugin.py"

spec = importlib.util.spec_from_file_location("pdf_annotator_plugin", PLUGIN_PY)
assert spec and spec.loader
mod = importlib.util.module_from_spec(spec)
sys.modules["pdf_annotator_plugin"] = mod
spec.loader.exec_module(mod)


class PdfAnnotatorTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="pdfann-test-")
        self.root = Path(self.tmp.name)
        self.ws = self.root / "ws"
        self.ws.mkdir()
        self.data_dir = self.root / "data"
        self.data_dir.mkdir()

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _ctx(self, bot_id: str = "grp-alpha", ws: Path | None = None) -> dict:
        return {
            "botId": bot_id,
            "groupId": bot_id,
            "isGroup": True,
            "workspaceRoot": str(ws) if ws is not None else None,
        }

    def test_path_validation_and_sidecar_isolation(self) -> None:
        for bad in [
            "",
            "../evil.pdf",
            "docs/../../evil.pdf",
            "/abs/spec.pdf",
            "C:\\docs\\spec.pdf",
            "docs\\spec.pdf",
            ".git/config.pdf",
            ".env.pdf",
            "keys/server.pem",
            "docs/readme.txt",
            "docs/spec.pdf\x00.txt",
        ]:
            with self.assertRaises(mod.ValidationError, msg=f"expected reject for {bad!r}"):
                mod.validate_pdf_rel_path(bad)

        p1 = mod.sidecar_rel_path("v1/spec.pdf")
        p2 = mod.sidecar_rel_path("v2/spec.pdf")
        self.assertNotEqual(p1, p2)
        self.assertTrue(p1.startswith(".codync/pdf-annotations/spec-"))
        self.assertTrue(p1.endswith(".annotations.json"))

    def test_lossless_pdf_add_resolve_delete_and_readonly_list(self) -> None:
        docs = self.ws / "docs"
        docs.mkdir()
        pdf_file = docs / "spec.pdf"
        raw_pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n"
        pdf_file.write_bytes(raw_pdf)
        orig_sha = hashlib.sha256(raw_pdf).hexdigest()
        orig_stat = pdf_file.stat()

        ctx = self._ctx("grp-1", self.ws)
        # Read-only list before any annotation must not create .codync/
        empty_list = mod.handle_tool_invoke(
            {"name": "pdf_list_annotations", "arguments": {}, "context": ctx},
            self.data_dir,
        )
        self.assertEqual(empty_list["documents"], [])
        self.assertFalse((self.ws / ".codync").exists())

        added = mod.handle_tool_invoke(
            {
                "name": "pdf_add_annotation",
                "arguments": {
                    "relative_path": "docs/spec.pdf",
                    "page": 2,
                    "kind": "highlight",
                    "rects": [[0.1, 0.2, 0.4, 0.05]],
                    "quote": "并发上限默认 50",
                    "comment": "确认超限时是否 clamp",
                    "color": "amber",
                },
                "context": ctx,
            },
            self.data_dir,
        )
        self.assertEqual(added["storage"], "workspace")
        self.assertEqual(added["openCount"], 1)
        self.assertEqual(added["sidecar"]["pdfSha256"], orig_sha)
        ann_id = added["annotation"]["id"]

        resolved = mod.handle_tool_invoke(
            {
                "name": "pdf_resolve_annotation",
                "arguments": {
                    "relative_path": "docs/spec.pdf",
                    "id": ann_id,
                    "status": "resolved",
                    "reply": "已在网关层统一 clamp 并记录告警日志",
                    "author": "eng-bot",
                },
                "context": ctx,
            },
            self.data_dir,
        )
        self.assertEqual(resolved["resolvedCount"], 1)
        self.assertEqual(resolved["openCount"], 0)
        self.assertEqual(len(resolved["annotation"]["replies"]), 1)

        # Export Markdown and offline HTML reports
        md_res = mod.handle_ui_call(
            {"method": "pdf.exportMarkdown", "params": {"groupId": "grp-1", "relativePath": "docs/spec.pdf"}},
            self.data_dir,
        )
        self.assertIn("确认超限时是否 clamp", md_res["content"])
        html_res = mod.handle_ui_call(
            {"method": "pdf.exportHtml", "params": {"groupId": "grp-1", "relativePath": "docs/spec.pdf"}},
            self.data_dir,
        )
        self.assertNotIn("http://", html_res["content"])
        self.assertNotIn("https://", html_res["content"])

        # Original PDF must remain byte-for-byte identical
        self.assertEqual(pdf_file.read_bytes(), raw_pdf)
        self.assertEqual(pdf_file.stat().st_mtime_ns, orig_stat.st_mtime_ns)

    def test_symlink_rejections_and_large_pdf_hash_skip(self) -> None:
        outside = self.root / "outside"
        outside.mkdir()
        ws_link = self.root / "ws-link"
        os.symlink(outside, ws_link)
        with self.assertRaises(mod.ValidationError):
            mod.validate_workspace_root(str(ws_link))

        # Symlink PDF inside workspace must be rejected
        docs = self.ws / "docs"
        docs.mkdir()
        secret_pdf = outside / "secret.pdf"
        secret_pdf.write_bytes(b"%PDF-1.4\n")
        os.symlink(secret_pdf, docs / "leak.pdf")
        with self.assertRaises(mod.ValidationError):
            mod.handle_tool_invoke(
                {
                    "name": "pdf_add_annotation",
                    "arguments": {"relative_path": "docs/leak.pdf", "page": 1, "comment": "bad"},
                    "context": self._ctx("grp-sym", self.ws),
                },
                self.data_dir,
            )

        # Symlink .codync directory must be rejected
        os.symlink(outside, self.ws / ".codync")
        with self.assertRaises(mod.ValidationError):
            mod.handle_tool_invoke(
                {
                    "name": "pdf_add_annotation",
                    "arguments": {"relative_path": "docs/normal.pdf", "page": 1, "comment": "bad"},
                    "context": self._ctx("grp-sym2", self.ws),
                },
                self.data_dir,
            )

        # Large sparse PDF (>32 MiB) skips full-file hash without blocking annotation
        ws2 = self.root / "ws2"
        (ws2 / "docs").mkdir(parents=True)
        big_pdf = ws2 / "docs" / "big.pdf"
        with open(big_pdf, "wb") as fh:
            fh.truncate(33 * 1024 * 1024)
        res = mod.handle_tool_invoke(
            {
                "name": "pdf_add_annotation",
                "arguments": {"relative_path": "docs/big.pdf", "page": 1, "comment": "大文件仍可批注"},
                "context": self._ctx("grp-big", ws2),
            },
            self.data_dir,
        )
        self.assertIsNone(res["sidecar"]["pdfSha256"])
        self.assertEqual(res["total"], 1)

    def test_rect_validation_and_html_xss_escaping(self) -> None:
        ctx = self._ctx("grp-xss", self.ws)
        for bad_rects in [
            [],
            [[0.1, 0.1, 0.0, 0.2]],
            [[-0.1, 0.1, 0.2, 0.2]],
            [[0.8, 0.1, 0.5, 0.2]],
            [[0.1, 0.1, float("nan"), 0.2]],
        ]:
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_add_annotation",
                        "arguments": {
                            "relative_path": "docs/a.pdf",
                            "page": 1,
                            "rects": bad_rects,
                            "comment": "test",
                        },
                        "context": ctx,
                    },
                    self.data_dir,
                )

        mod.handle_tool_invoke(
            {
                "name": "pdf_add_annotation",
                "arguments": {
                    "relative_path": "docs/a.pdf",
                    "page": 1,
                    "quote": "<script>alert(1)</script>",
                    "comment": "<img src=x onerror=alert(2)>",
                },
                "context": ctx,
            },
            self.data_dir,
        )
        html_doc = mod.handle_ui_call(
            {"method": "pdf.exportHtml", "params": {"groupId": "grp-xss", "relativePath": "docs/a.pdf"}},
            self.data_dir,
        )["content"]
        self.assertNotIn("<script>", html_doc)
        self.assertNotIn("<img ", html_doc)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", html_doc)

    def test_concurrent_annotations_preserve_all_entries(self) -> None:
        ctx = self._ctx("grp-conc", self.ws)
        errors: list[Exception] = []

        def worker(idx: int) -> None:
            try:
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_add_annotation",
                        "arguments": {
                            "relative_path": "docs/conc.pdf",
                            "page": 1,
                            "comment": f"item-{idx}",
                        },
                        "context": ctx,
                    },
                    self.data_dir,
                )
            except Exception as exc:
                errors.append(exc)

        threads = [threading.Thread(target=worker, args=(i,)) for i in range(12)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()

        self.assertEqual(errors, [])
        listed = mod.handle_tool_invoke(
            {
                "name": "pdf_list_annotations",
                "arguments": {"relative_path": "docs/conc.pdf"},
                "context": ctx,
            },
            self.data_dir,
        )
        self.assertEqual(listed["total"], 12)

    def test_kv_fallback_and_stdio_jsonrpc_lifecycle(self) -> None:
        env = dict(os.environ)
        env["CODYNC_PLUGIN_DATA_DIR"] = str(self.data_dir)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        reqs = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"pluginId": "pdf-annotator"}},
            {"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}},
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tool/invoke",
                "params": {
                    "name": "pdf_add_annotation",
                    "arguments": {"relative_path": "manual/guide.pdf", "page": 3, "comment": "KV 模式批注"},
                    "context": {"botId": "solo-kv", "groupId": "solo-kv", "isGroup": False, "workspaceRoot": None},
                },
            },
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "ui/call",
                "params": {
                    "method": "pdf.listSidecars",
                    "params": {"groupId": "solo-kv"},
                },
            },
            {"jsonrpc": "2.0", "id": 5, "method": "shutdown", "params": {}},
        ]
        stdin_payload = "\n".join(json.dumps(r) for r in reqs) + "\n"
        proc = subprocess.run(
            ["python3", "-X", "utf8", "-u", str(PLUGIN_PY)],
            input=stdin_payload,
            text=True,
            capture_output=True,
            env=env,
            timeout=10,
            check=True,
        )
        lines = [json.loads(line) for line in proc.stdout.strip().splitlines() if line.strip()]
        self.assertEqual(len(lines), 5)
        self.assertEqual(lines[2]["result"]["storage"], "kv")
        self.assertEqual(lines[3]["result"]["documents"][0]["relativePath"], "manual/guide.pdf")
        self.assertTrue(lines[4]["result"]["ok"])

    def test_cross_group_and_dm_group_id_hijack_rejected(self) -> None:
        ws_a = self.root / "wsA"
        ws_b = self.root / "wsB"
        ws_a.mkdir()
        ws_b.mkdir()
        (ws_a / "a.pdf").write_bytes(b"%PDF-1.4\n%group-a\n%%EOF\n")
        (ws_b / "secret.pdf").write_bytes(b"%PDF-1.4\n%group-b\n%%EOF\n")

        ctx_a = {"botId": "bot-A", "groupId": "group-A", "isGroup": True, "workspaceRoot": str(ws_a)}
        ctx_b = {"botId": "bot-B", "groupId": "group-B", "isGroup": True, "workspaceRoot": str(ws_b)}

        b_add = mod.handle_tool_invoke(
            {
                "name": "pdf_add_annotation",
                "arguments": {"relative_path": "secret.pdf", "page": 1, "comment": "SECRET-B-NOTE"},
                "context": ctx_b,
            },
            self.data_dir,
        )
        b_ann_id = b_add["annotation"]["id"]
        b_sidecar_path = ws_b / b_add["sidecarPath"]
        b_before = b_sidecar_path.read_text(encoding="utf-8")

        for bad_arg in (
            {"group_id": "group-B"},
            {"groupId": "group-B"},
            {"group_id": "bot-A"},
            {"group_id": ""},
        ):
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_list_annotations",
                        "arguments": {**bad_arg, "relative_path": "secret.pdf"},
                        "context": ctx_a,
                    },
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_list_annotations",
                        "arguments": {**bad_arg},
                        "context": ctx_a,
                    },
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_add_annotation",
                        "arguments": {**bad_arg, "relative_path": "secret.pdf", "page": 1, "comment": "INJECTED-BY-A"},
                        "context": ctx_a,
                    },
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_resolve_annotation",
                        "arguments": {**bad_arg, "relative_path": "secret.pdf", "id": b_ann_id, "status": "resolved"},
                        "context": ctx_a,
                    },
                    self.data_dir,
                )

        # Group B sidecar and workspace_index.json remain completely intact
        self.assertEqual(b_sidecar_path.read_text(encoding="utf-8"), b_before)
        idx_map = json.loads((self.data_dir / "workspace_index.json").read_text(encoding="utf-8"))
        self.assertEqual(idx_map, {"group-B": str(ws_b.resolve())})
        self.assertFalse((ws_a / ".codync").exists())

        # DM bot cannot target group-B or another bot's id
        ws_dm = self.root / "wsDM"
        ws_dm.mkdir()
        (ws_dm / "dm.pdf").write_bytes(b"%PDF-1.4\n%dm\n%%EOF\n")
        ctx_dm = {"botId": "dm-bot", "groupId": None, "isGroup": False, "workspaceRoot": str(ws_dm)}
        for bad_dm_arg in ({"group_id": "group-B"}, {"group_id": "other-bot"}):
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_list_annotations",
                        "arguments": {**bad_dm_arg, "relative_path": "secret.pdf"},
                        "context": ctx_dm,
                    },
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_add_annotation",
                        "arguments": {**bad_dm_arg, "relative_path": "secret.pdf", "page": 1, "comment": "DM-INJECT"},
                        "context": ctx_dm,
                    },
                    self.data_dir,
                )
            with self.assertRaises(mod.ValidationError):
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_resolve_annotation",
                        "arguments": {**bad_dm_arg, "relative_path": "secret.pdf", "id": b_ann_id, "status": "resolved"},
                        "context": ctx_dm,
                    },
                    self.data_dir,
                )

        # Empty context cannot specify group_id
        with self.assertRaises(mod.ValidationError):
            mod.handle_tool_invoke(
                {
                    "name": "pdf_list_annotations",
                    "arguments": {"group_id": "group-B"},
                    "context": {"workspaceRoot": str(ws_a)},
                },
                self.data_dir,
            )
        self.assertEqual(b_sidecar_path.read_text(encoding="utf-8"), b_before)

        # Matching explicit group_id succeeds for both Group and DM contexts
        ok_a = mod.handle_tool_invoke(
            {
                "name": "pdf_add_annotation",
                "arguments": {"group_id": "group-A", "relative_path": "a.pdf", "page": 1, "comment": "Legit A"},
                "context": ctx_a,
            },
            self.data_dir,
        )
        self.assertTrue(ok_a["ok"])
        ok_dm = mod.handle_tool_invoke(
            {
                "name": "pdf_add_annotation",
                "arguments": {"group_id": "dm-bot", "relative_path": "dm.pdf", "page": 1, "comment": "Legit DM"},
                "context": ctx_dm,
            },
            self.data_dir,
        )
        self.assertTrue(ok_dm["ok"])

    def test_fifo_and_non_regular_files_rejected_without_blocking(self) -> None:
        # 1. FIFO at source PDF path
        fifo_pdf = self.ws / "pipe.pdf"
        os.mkfifo(fifo_pdf)
        t0 = time.monotonic()
        with self.assertRaises(mod.ValidationError):
            mod.handle_tool_invoke(
                {
                    "name": "pdf_add_annotation",
                    "arguments": {"relative_path": "pipe.pdf", "page": 1, "comment": "fifo"},
                    "context": {"botId": "b1", "groupId": "g-fifo", "isGroup": True, "workspaceRoot": str(self.ws)},
                },
                self.data_dir,
            )
        self.assertLess(time.monotonic() - t0, 0.5)

        # Bypass _assert_safe_existing_entry to verify O_NONBLOCK + post-open fstat S_ISREG
        orig_assert = mod._assert_safe_existing_entry
        mod._assert_safe_existing_entry = lambda _dir_fd, _name: None
        try:
            t1 = time.monotonic()
            with self.assertRaises(mod.ValidationError):
                mod._compute_pdf_sha256_readonly(self.ws, "pipe.pdf")
            self.assertLess(time.monotonic() - t1, 0.5)
        finally:
            mod._assert_safe_existing_entry = orig_assert

        # 2. FIFO at sidecar path must not block list or get
        ann_dir = self.ws / ".codync" / "pdf-annotations"
        ann_dir.mkdir(parents=True, exist_ok=True)
        fifo_sidecar = ann_dir / "pipe-000000000000.annotations.json"
        os.mkfifo(fifo_sidecar)
        t2 = time.monotonic()
        listed = mod.handle_tool_invoke(
            {
                "name": "pdf_list_annotations",
                "arguments": {},
                "context": {"botId": "b1", "groupId": "g-fifo", "isGroup": True, "workspaceRoot": str(self.ws)},
            },
            self.data_dir,
        )
        self.assertTrue(listed["ok"])
        self.assertEqual(listed["documents"], [])
        self.assertLess(time.monotonic() - t2, 0.5)

    def test_two_step_lock_creation_concurrent_and_safe(self) -> None:
        (self.ws / "locktest.pdf").write_bytes(b"%PDF-1.4\n%lock\n%%EOF\n")
        sc_rel = mod.sidecar_rel_path("locktest.pdf")
        sc_path = self.ws / sc_rel
        sc_path.parent.mkdir(parents=True, exist_ok=True)

        # FIFO at lock path must be rejected without blocking
        os.mkfifo(sc_path.with_name(sc_path.name + ".lock"))
        t0 = time.monotonic()
        with self.assertRaises(mod.ValidationError):
            mod.handle_tool_invoke(
                {
                    "name": "pdf_add_annotation",
                    "arguments": {"relative_path": "locktest.pdf", "page": 1, "comment": "fifo-lock"},
                    "context": {"botId": "b1", "groupId": "g-lock", "isGroup": True, "workspaceRoot": str(self.ws)},
                },
                self.data_dir,
            )
        self.assertLess(time.monotonic() - t0, 0.5)
        sc_path.with_name(sc_path.name + ".lock").unlink()

        # Symlink at lock path must be rejected
        outside_lock = self.root / "outside.lock"
        outside_lock.write_text("", encoding="utf-8")
        os.symlink(outside_lock, sc_path.with_name(sc_path.name + ".lock"))
        with self.assertRaises(mod.ValidationError):
            mod.handle_tool_invoke(
                {
                    "name": "pdf_add_annotation",
                    "arguments": {"relative_path": "locktest.pdf", "page": 1, "comment": "sym-lock"},
                    "context": {"botId": "b1", "groupId": "g-lock", "isGroup": True, "workspaceRoot": str(self.ws)},
                },
                self.data_dir,
            )
        sc_path.with_name(sc_path.name + ".lock").unlink()

        # Concurrent two-step lock writes preserve all annotations
        errors: list[Exception] = []

        def worker(i: int) -> None:
            try:
                mod.handle_tool_invoke(
                    {
                        "name": "pdf_add_annotation",
                        "arguments": {"relative_path": "locktest.pdf", "page": 1, "comment": f"conc-{i}"},
                        "context": {"botId": f"b-{i}", "groupId": "g-lock", "isGroup": True, "workspaceRoot": str(self.ws)},
                    },
                    self.data_dir,
                )
            except Exception as exc:
                errors.append(exc)

        threads = [threading.Thread(target=worker, args=(i,)) for i in range(10)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        listed = mod.handle_tool_invoke(
            {
                "name": "pdf_list_annotations",
                "arguments": {"relative_path": "locktest.pdf"},
                "context": {"botId": "b-0", "groupId": "g-lock", "isGroup": True, "workspaceRoot": str(self.ws)},
            },
            self.data_dir,
        )
        self.assertEqual(listed["total"], 10)

    def test_ui_call_ignores_arbitrary_workspace_root(self) -> None:
        arbitrary_ws = self.root / "arbitrary-target"
        arbitrary_ws.mkdir()
        (arbitrary_ws / "victim.pdf").write_bytes(b"%PDF-1.4\n%victim\n%%EOF\n")

        # ui/call with arbitrary workspaceRoot must not write into arbitrary_ws (falls back to KV because unbound)
        add_res = mod.handle_ui_call(
            {
                "method": "pdf.addAnnotation",
                "params": {
                    "groupId": "unbound-ui-group",
                    "workspaceRoot": str(arbitrary_ws),
                    "relativePath": "victim.pdf",
                    "page": 1,
                    "comment": "should-not-hit-arbitrary-ws",
                },
            },
            self.data_dir,
        )
        self.assertEqual(add_res["storage"], "kv")
        self.assertFalse((arbitrary_ws / ".codync").exists())

        exp_res = mod.handle_ui_call(
            {
                "method": "pdf.exportMarkdown",
                "params": {
                    "groupId": "unbound-ui-group",
                    "workspaceRoot": str(arbitrary_ws),
                    "relativePath": "victim.pdf",
                    "writeToWorkspace": True,
                },
            },
            self.data_dir,
        )
        self.assertFalse(exp_res["written"])
        self.assertFalse((arbitrary_ws / ".codync").exists())


if __name__ == "__main__":
    unittest.main()
