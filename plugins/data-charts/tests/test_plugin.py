from __future__ import annotations

import base64
import hashlib
import importlib.util
import json
import os
import re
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

_SPEC = importlib.util.spec_from_file_location("data_charts_plugin", PLUGIN_PY)
assert _SPEC and _SPEC.loader
mod = importlib.util.module_from_spec(_SPEC)
sys.modules[_SPEC.name] = mod
_SPEC.loader.exec_module(mod)


SAMPLE_PNG_BYTES = (
    b"\x89PNG\r\n\x1a\n"
    b"\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15c4"
    b"\x00\x00\x00\nIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82"
)


class DataChartsTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.ws = self.root / "ws"
        self.ws.mkdir()
        self.data_dir = self.root / "data"
        self.data_dir.mkdir()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def invoke_tool(self, name: str, arguments: dict | None = None, context: dict | None = None) -> dict:
        ctx = context if context is not None else {
            "botId": "bot-analyst",
            "groupId": "grp-charts",
            "isGroup": True,
            "workspaceRoot": str(self.ws),
        }
        return mod.handle_tool_invoke(
            {"name": name, "arguments": arguments or {}, "context": ctx},
            self.data_dir,
        )

    def invoke_ui(self, method: str, params: dict | None = None) -> dict:
        return mod.handle_ui_call({"method": method, "params": params or {}}, self.data_dir)

    def test_manifest_contract_and_offline_vendor_bundle(self) -> None:
        manifest = json.loads((PLUGIN_DIR / "plugin.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["id"], "data-charts")
        self.assertEqual(manifest["apiVersion"], "codync/plugin/v2")
        for req_scope in ("chat:context:read", "chat:draft:write", "chat:attachments:read"):
            self.assertIn(req_scope, manifest["scopes"])
        self.assertNotIn("chat:send", manifest["scopes"])
        self.assertNotIn("bots:read", manifest["scopes"])
        self.assertEqual([t["name"] for t in manifest["tools"]], ["chart_list", "chart_save_spec", "chart_from_csv"])
        for tool in manifest["tools"]:
            self.assertEqual(tool["_meta"]["ui"]["resourceUri"], "ui://data-charts/card.html")

        slot_names = [s["slot"] for s in manifest["slots"]]
        self.assertEqual(slot_names, ["attachment-viewer", "message-card"])
        self.assertNotIn("chat-right-panel", slot_names)
        self.assertNotIn("main-nav", slot_names)
        self.assertEqual(manifest["ui"]["entry"], "viewer.html")
        self.assertEqual(manifest["ui"]["slots"], ["attachment-viewer", "message-card"])

        contributes = manifest["contributes"]
        editors = contributes["attachmentEditors"]
        self.assertEqual(len(editors), 1)
        self.assertEqual(editors[0]["extensions"], ["csv", "tsv", "xlsx", "xls"])
        self.assertEqual(editors[0]["priority"], 0)
        self.assertNotIn("commands", contributes)
        self.assertNotIn("settings", contributes)

        vendor_dir = PLUGIN_DIR / "ui" / "vendor"
        echarts_js = vendor_dir / "echarts.min.js"
        license_txt = vendor_dir / "LICENSE-echarts.txt"
        vendor_info = json.loads((vendor_dir / "VENDOR_INFO.json").read_text(encoding="utf-8"))
        self.assertTrue(echarts_js.is_file())
        self.assertTrue(license_txt.is_file())
        raw_js = echarts_js.read_bytes()
        self.assertLessEqual(len(raw_js), 1_572_864)
        self.assertEqual(hashlib.sha256(raw_js).hexdigest(), vendor_info["sha256"])
        self.assertEqual(len(raw_js), vendor_info["bytes"])
        self.assertEqual(vendor_info["license"], "Apache-2.0")

        # Vendor must not reference external CDNs
        js_text = raw_js.decode("utf-8")
        self.assertIsNone(re.search(r"https?://(cdn|unpkg|jsdelivr|cdnjs|esm\.sh|fonts\.|echarts\.apache\.org)", js_text))

        self.assertFalse((PLUGIN_DIR / "ui" / "panel.html").exists(), "panel.html should be removed with chat-right-panel")
        # Self-written UI files: zero external URLs, zero inline scripts, zero sendMessage, minimal preview + annotation only
        html_files = [
            PLUGIN_DIR / "ui" / "index.html",
            PLUGIN_DIR / "ui" / "viewer.html",
            PLUGIN_DIR / "ui" / "card.html",
        ]
        for p in html_files:
            txt = p.read_text(encoding="utf-8")
            self.assertIn('/_codync/base.css', txt, f"base.css missing in {p}")
            self.assertIsNone(re.search(r"<script(?![^>]*\bsrc=)", txt, re.IGNORECASE), f"inline script found in {p}")
            self.assertNotIn("btn-send-chat", txt, f"send button forbidden in v2 {p}")
            for bloated in ("paste-modal", "btn-load-sample", "recent-attachments-list", "data-files-list", "saved-charts-list", "cfg-agg"):
                self.assertNotIn(bloated, txt, f"bloated workbench control {bloated} must not exist in {p}")
            for required in ("cfg-type", "sheet-select", "chart-canvas", "annotation-popover", "annotation-input", "btn-annotation-draft"):
                self.assertIn(required, txt, f"required preview/annotation control {required} missing in {p}")

        for p in html_files + [
            PLUGIN_DIR / "ui" / "styles.css",
            PLUGIN_DIR / "ui" / "xlsx.js",
            PLUGIN_DIR / "ui" / "charts.js",
            PLUGIN_DIR / "ui" / "app.js",
        ]:
            txt = p.read_text(encoding="utf-8")
            self.assertNotIn("http://", txt, f"http:// found in {p}")
            self.assertNotIn("https://", txt, f"https:// found in {p}")
            self.assertNotIn("download=", txt.lower(), f"<a download> forbidden in {p}")
            self.assertNotIn("sendMessage", txt, f"ui.sendMessage forbidden in v2 {p}")

        py_txt = PLUGIN_PY.read_text(encoding="utf-8")
        found_urls = set(re.findall(r"https?://[^\s\"'<>)]+", py_txt))
        self.assertTrue(found_urls <= {mod.SVG_XMLNS}, f"unexpected URLs in plugin.py: {found_urls}")

    def test_v2_tool_results_include_mcp_apps_meta_and_text_summary(self) -> None:
        listed = self.invoke_tool("chart_list", {})
        self.assertEqual(listed["_meta"]["ui"]["resourceUri"], "ui://data-charts/card.html")
        self.assertTrue(listed["content"][0]["text"])
        self.assertEqual(listed["structuredContent"]["ok"], True)

        saved = self.invoke_tool(
            "chart_save_spec",
            {"id": "v2-card", "title": "v2 卡片", "chart_type": "bar", "data_rows": [{"k": "A", "v": 10}]},
        )
        self.assertEqual(saved["_meta"]["ui"]["resourceUri"], "ui://data-charts/card.html")
        self.assertIn("v2 卡片", saved["content"][0]["text"])
        self.assertEqual(saved["structuredContent"]["chartId"], "v2-card")

        (self.ws / "sales.csv").write_text("region,amount\nEast,42\n", encoding="utf-8")
        from_csv = self.invoke_tool(
            "chart_from_csv",
            {"relative_path": "sales.csv", "x_field": "region", "y_fields": ["amount"]},
        )
        self.assertEqual(from_csv["_meta"]["ui"]["resourceUri"], "ui://data-charts/card.html")
        self.assertIn("sales.csv", from_csv["content"][0]["text"])
        self.assertEqual(from_csv["structuredContent"]["rowCount"], 1)

    def test_workspace_root_symlink_and_toctou_nofollow_anchoring(self) -> None:
        outside_ws = self.root / "outside-ws"
        outside_ws.mkdir()

        sym_ws = self.root / "sym-ws"
        os.symlink(outside_ws, sym_ws)
        for bad_root in (str(sym_ws), str(sym_ws) + "/", str(sym_ws) + "/."):
            with self.assertRaises(mod.ValidationError):
                mod.validate_workspace_root(bad_root)
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool(
                    "chart_save_spec",
                    {"title": "Escape", "chart_type": "bar"},
                    {"botId": "b1", "groupId": "g-sym", "isGroup": True, "workspaceRoot": bad_root},
                )
        self.assertFalse((outside_ws / ".codync").exists())

        # macOS-like symlinked parent directory (/var -> /private/var) still works
        real_parent = self.root / "private_var"
        real_parent.mkdir()
        sys_parent_link = self.root / "var_alias"
        os.symlink(real_parent, sys_parent_link)
        nested_real = real_parent / "proj"
        nested_real.mkdir()
        via_alias = str(sys_parent_link / "proj") + "/"
        res = self.invoke_tool(
            "chart_save_spec",
            {"id": "c1", "title": "Alias Parent OK", "chart_type": "bar", "data_rows": [{"k": "A", "v": 10}]},
            {"botId": "b1", "groupId": "g-alias", "isGroup": True, "workspaceRoot": via_alias},
        )
        self.assertTrue(res["ok"])
        self.assertEqual(res["storage"], "workspace")

        with self.assertRaises(mod.ValidationError):
            mod._open_pinned_root_fd(sym_ws)
        with self.assertRaises(mod.ValidationError):
            mod._open_pinned_root_fd(sys_parent_link / "proj")

        # Simulated TOCTOU swap after validate_workspace_root
        toctou_outside = self.root / "toctou-outside"
        toctou_outside.mkdir()
        race_ws = self.root / "race-ws"
        race_ws.mkdir()
        orig_validate = mod.validate_workspace_root

        def validate_then_swap(raw_ws):
            resolved = orig_validate(raw_ws)
            if resolved == race_ws.resolve():
                race_ws.rmdir()
                os.symlink(toctou_outside, race_ws)
            return resolved

        mod.validate_workspace_root = validate_then_swap
        try:
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool(
                    "chart_save_spec",
                    {"id": "c-race", "title": "Race", "chart_type": "bar"},
                    {"botId": "b1", "groupId": "g-race", "isGroup": True, "workspaceRoot": str(race_ws)},
                )
        finally:
            mod.validate_workspace_root = orig_validate
        self.assertFalse((toctou_outside / ".codync").exists())

    def test_parent_dir_and_lock_and_source_symlinks_rejected(self) -> None:
        # Read-only chart_list must not create .codync
        listed = self.invoke_tool("chart_list", {})
        self.assertTrue(listed["ok"])
        self.assertEqual(listed["charts"], [])
        self.assertFalse((self.ws / ".codync").exists())

        # Symlinked source CSV must be rejected
        secret = self.root / "secret.csv"
        secret.write_text("a,b\nx,1\n", encoding="utf-8")
        os.symlink(secret, self.ws / "leak.csv")
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("chart_from_csv", {"relative_path": "leak.csv", "x_field": "a"})

        # Symlinked .codync directory rejected
        outside_dir = self.root / "outside-dir"
        outside_dir.mkdir()
        os.symlink(outside_dir, self.ws / ".codync")
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("chart_list", {})
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("chart_save_spec", {"id": "c1", "title": "Nope", "chart_type": "bar"})

        # Real .codync, symlinked charts dir rejected
        (self.ws / ".codync").unlink()
        (self.ws / ".codync").mkdir()
        os.symlink(outside_dir, self.ws / ".codync" / "charts")
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("chart_save_spec", {"id": "c1", "title": "Nope", "chart_type": "bar"})

    def test_csv_tsv_json_aggregation_and_chart_from_csv_lifecycle(self) -> None:
        (self.ws / "data").mkdir()
        (self.ws / "data" / "sales.csv").write_text(
            "区域,品类,销售额,订单数\n"
            "华东,SaaS,1000,10\n"
            "华东,API,500,5\n"
            "华南,SaaS,800,8\n"
            "华北,API,300,3\n",
            encoding="utf-8",
        )
        res = self.invoke_tool(
            "chart_from_csv",
            {
                "relative_path": "data/sales.csv",
                "id": "sales-by-region",
                "title": "各区域销售额",
                "chart_type": "bar",
                "x_field": "区域",
                "y_fields": ["销售额", "订单数"],
                "agg": "sum",
                "sort": "desc",
                "top_n": 10,
            },
        )
        self.assertTrue(res["ok"])
        self.assertEqual(res["storage"], "workspace")
        self.assertEqual(res["relativePath"], ".codync/charts/sales-by-region.chart.json")
        self.assertEqual(res["rowCount"], 3)
        self.assertEqual(res["chart"]["dataRows"][0]["区域"], "华东")
        self.assertEqual(res["chart"]["dataRows"][0]["销售额"], 1500.0)
        self.assertEqual(res["chart"]["dataRows"][0]["订单数"], 15.0)
        self.assertTrue((self.ws / ".codync" / "charts" / "sales-by-region.chart.json").is_file())

        # TSV with series_field & avg
        (self.ws / "data" / "metrics.tsv").write_text("day\tchannel\tlatency\nD1\tweb\t120\nD1\tweb\t140\nD1\tios\t90\n", encoding="utf-8")
        tsv_res = self.invoke_tool(
            "chart_from_csv",
            {
                "relative_path": "data/metrics.tsv",
                "id": "latency-tsv",
                "x_field": "day",
                "series_field": "channel",
                "y_fields": ["latency"],
                "agg": "avg",
            },
        )
        self.assertEqual(tsv_res["rowCount"], 2)

        # JSON dataset
        (self.ws / "data" / "kpi.json").write_text(
            json.dumps({"rows": [{"team": "Core", "score": 95}, {"team": "Core", "score": 85}, {"team": "UI", "score": 96}]}),
            encoding="utf-8",
        )
        json_res = self.invoke_tool(
            "chart_from_csv",
            {"relative_path": "data/kpi.json", "id": "team-score", "x_field": "team", "y_fields": ["score"], "agg": "avg"},
        )
        self.assertEqual(json_res["chart"]["dataRows"][0]["team"], "UI")
        self.assertEqual(json_res["chart"]["dataRows"][0]["score"], 96.0)

        listed = self.invoke_tool("chart_list", {})
        self.assertEqual(len(listed["charts"]), 3)

    def test_spec_security_blocks_xss_formatter_and_traversal(self) -> None:
        bad_payloads = [
            {"title": "<script>alert(1)</script>", "chart_type": "bar"},
            {"title": "OK", "chart_type": "bar", "data_rows": [{"x": "javascript:alert(1)", "y": 1}]},
            {"title": "OK", "chart_type": "bar", "echarts_theme_hints": {"formatter": "function(x){return x}"}},
            {"title": "OK", "chart_type": "bar", "data_rows": [{"x": "a", "fn": "() => { return 1; }"}]},
            {"title": "OK", "chart_type": "bar", "source_file": "../../etc/passwd"},
            {"title": "OK", "chart_type": "bar", "source_file": ".env"},
            {"title": "OK", "chart_type": "bar", "data_rows": [{"x": "a"} for _ in range(5001)]},
        ]
        for payload in bad_payloads:
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool("chart_save_spec", payload)

        with self.assertRaises(mod.ValidationError):
            self.invoke_tool("chart_from_csv", {"relative_path": ".git/config", "x_field": "a"})

    def test_ui_call_export_html_and_save_png_magic_validation(self) -> None:
        # Unindexed group -> savePng returns workspace_not_indexed_by_tool
        png_b64 = base64.b64encode(SAMPLE_PNG_BYTES).decode("ascii")
        unindexed = self.invoke_ui(
            "chart.savePng",
            {"groupId": "unindexed-grp", "chartId": "demo", "dataUrl": f"data:image/png;base64,{png_b64}"},
        )
        self.assertFalse(unindexed["ok"])
        self.assertEqual(unindexed["reason"], "workspace_not_indexed_by_tool")

        # Index group via MCP tool, then exportHtml and savePng
        self.invoke_tool(
            "chart_save_spec",
            {
                "id": "rev-chart",
                "title": "季度收入 <Q4>",
                "chart_type": "bar",
                "columns": ["季度", "收入"],
                "x_field": "季度",
                "y_fields": ["收入"],
                "data_rows": [{"季度": "Q3", "收入": 120}, {"季度": "Q4", "收入": 180}],
                "kpi_cards": [{"label": "Q4 收入", "value": 180, "unit": "万"}],
            },
        )
        # Malicious SVG must be sanitized away to fallback SVG
        html_res = self.invoke_ui(
            "chart.exportHtml",
            {
                "groupId": "grp-charts",
                "id": "rev-chart",
                "svg": '<svg onload="alert(1)"><script>bad()</script></svg>',
            },
        )
        self.assertTrue(html_res["ok"])
        self.assertIn("季度收入 &lt;Q4&gt;", html_res["html"])
        self.assertNotIn("<script", html_res["html"].lower())
        self.assertNotIn("onload=", html_res["html"].lower())
        self.assertIn(mod.SVG_XMLNS, html_res["html"])

        # Valid PNG save
        png_res = self.invoke_ui(
            "chart.savePng",
            {"groupId": "grp-charts", "chartId": "rev-chart", "dataUrl": f"data:image/png;base64,{png_b64}"},
        )
        self.assertTrue(png_res["ok"])
        self.assertEqual(png_res["relativePath"], ".codync/charts/rev-chart.png")
        self.assertEqual((self.ws / ".codync" / "charts" / "rev-chart.png").read_bytes(), SAMPLE_PNG_BYTES)

        # Invalid magic header rejected
        bad_b64 = base64.b64encode(b"NOTAPNGDATA").decode("ascii")
        with self.assertRaises(mod.ValidationError):
            self.invoke_ui(
                "chart.savePng",
                {"groupId": "grp-charts", "chartId": "rev-chart", "dataUrl": f"data:image/png;base64,{bad_b64}"},
            )

        # Delete via ui/call
        del_res = self.invoke_ui("chart.delete", {"groupId": "grp-charts", "id": "rev-chart"})
        self.assertTrue(del_res["ok"])
        self.assertEqual(self.invoke_ui("chart.list", {"groupId": "grp-charts"})["charts"], [])

    def test_unbound_kv_fallback_and_concurrent_writes(self) -> None:
        solo_ctx = {"botId": "solo-1", "groupId": None, "isGroup": False, "workspaceRoot": None}
        errors: list[Exception] = []

        def worker(i: int) -> None:
            try:
                self.invoke_tool(
                    "chart_save_spec",
                    {"id": f"c-{i}", "title": f"Chart {i}", "chart_type": "line", "data_rows": [{"x": "A", "y": i}]},
                    solo_ctx,
                )
            except Exception as exc:
                errors.append(exc)

        threads = [threading.Thread(target=worker, args=(i,)) for i in range(10)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])

        listed = self.invoke_tool("chart_list", {}, solo_ctx)
        self.assertEqual(listed["storage"], "kv")
        self.assertEqual(len(listed["charts"]), 10)

    def test_jsonrpc_subprocess_and_sigterm_clean_exit(self) -> None:
        env = dict(os.environ)
        env["CODYNC_PLUGIN_DATA_DIR"] = str(self.data_dir)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        proc = subprocess.Popen(
            [str(RUN_SH)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )
        assert proc.stdin and proc.stdout
        try:
            proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"pluginId": "data-charts"}}) + "\n")
            proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 2, "method": "ui/call", "params": {"method": "health.ping", "params": {}}}) + "\n")
            proc.stdin.flush()
            r1 = json.loads(proc.stdout.readline())
            r2 = json.loads(proc.stdout.readline())
            self.assertTrue(r1["result"]["ok"])
            self.assertTrue(r2["result"]["ok"])
            proc.send_signal(signal.SIGTERM)
            rc = proc.wait(timeout=5)
            self.assertEqual(rc, 0)
        finally:
            for stream in (proc.stdin, proc.stdout, proc.stderr):
                if stream is not None:
                    stream.close()
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)

    def test_cross_group_and_dm_group_id_hijack_rejected(self) -> None:
        ws_a = self.root / "wsA"
        ws_a.mkdir()
        (ws_a / "sales.csv").write_text("x,y\nA,10\n", encoding="utf-8")
        ctx_a = {"botId": "bot-A", "groupId": "group-A", "isGroup": True, "workspaceRoot": str(ws_a)}

        for bad_arg in (
            {"group_id": "group-B"},
            {"groupId": "group-B"},
            {"group_id": "bot-A"},
            {"group_id": ""},
        ):
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool(
                    "chart_save_spec",
                    {**bad_arg, "id": "hijack-spec", "title": "Hijack", "chart_type": "bar"},
                    ctx_a,
                )
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool(
                    "chart_from_csv",
                    {**bad_arg, "relative_path": "sales.csv", "id": "hijack-csv", "x_field": "x", "y_fields": ["y"]},
                    ctx_a,
                )
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool("chart_list", bad_arg, ctx_a)

        idx_path = self.data_dir / "workspace_index.json"
        self.assertFalse(idx_path.exists())
        self.assertFalse((ws_a / ".codync").exists())

        # DM bot must not forge another group_id or another bot's id
        ws_dm = self.root / "wsDM"
        ws_dm.mkdir()
        (ws_dm / "dm.csv").write_text("x,y\nB,20\n", encoding="utf-8")
        ctx_dm = {"botId": "dm-bot", "groupId": None, "isGroup": False, "workspaceRoot": str(ws_dm)}
        for bad_dm_arg in ({"group_id": "group-B"}, {"group_id": "other-bot"}):
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool(
                    "chart_save_spec",
                    {**bad_dm_arg, "id": "dm-hijack", "title": "DM Hijack", "chart_type": "bar"},
                    ctx_dm,
                )
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool(
                    "chart_from_csv",
                    {**bad_dm_arg, "relative_path": "dm.csv", "x_field": "x"},
                    ctx_dm,
                )
            with self.assertRaises(mod.ValidationError):
                self.invoke_tool("chart_list", bad_dm_arg, ctx_dm)

        # Empty context cannot claim an arbitrary group_id
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool(
                "chart_save_spec",
                {"group_id": "group-B", "id": "anon", "title": "Anon", "chart_type": "bar"},
                {"workspaceRoot": str(ws_a)},
            )
        self.assertFalse(idx_path.exists())

        # Matching explicit group_id succeeds for both Group and DM contexts
        ok_grp = self.invoke_tool(
            "chart_save_spec",
            {"group_id": "group-A", "id": "legit-a", "title": "Legit A", "chart_type": "bar", "data_rows": [{"x": "A", "y": 1}]},
            ctx_a,
        )
        self.assertTrue(ok_grp["ok"])
        ok_dm = self.invoke_tool(
            "chart_save_spec",
            {"group_id": "dm-bot", "id": "legit-dm", "title": "Legit DM", "chart_type": "bar", "data_rows": [{"x": "B", "y": 2}]},
            ctx_dm,
        )
        self.assertTrue(ok_dm["ok"])
        idx_map = json.loads(idx_path.read_text(encoding="utf-8"))
        self.assertEqual(set(idx_map.keys()), {"group-A", "dm-bot"})

    def test_workspace_fifo_and_non_regular_files_rejected_without_blocking(self) -> None:
        fifo_path = self.ws / "pipe.csv"
        os.mkfifo(fifo_path)

        t0 = time.monotonic()
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool(
                "chart_from_csv",
                {"relative_path": "pipe.csv", "x_field": "a"},
            )
        elapsed = time.monotonic() - t0
        self.assertLess(elapsed, 0.5, f"FIFO check took too long or blocked: {elapsed:.3f}s")

        # Direct _read_workspace_text_file post-open fstat check with bypassed _assert_safe_existing_entry
        orig_assert = mod._assert_safe_existing_entry
        mod._assert_safe_existing_entry = lambda _dir_fd, _name: None
        try:
            t1 = time.monotonic()
            with self.assertRaises(mod.ValidationError):
                mod._read_workspace_text_file(self.ws, "pipe.csv")
            self.assertLess(time.monotonic() - t1, 0.5)
        finally:
            mod._assert_safe_existing_entry = orig_assert

        # FIFO inside .codync/charts/*.chart.json must not block chart_list or chart.get
        charts_dir = self.ws / ".codync" / "charts"
        charts_dir.mkdir(parents=True, exist_ok=True)
        os.mkfifo(charts_dir / "hang.chart.json")
        t2 = time.monotonic()
        listed = self.invoke_tool("chart_list", {})
        self.assertTrue(listed["ok"])
        self.assertEqual(listed["charts"], [])
        self.assertLess(time.monotonic() - t2, 0.5)

        with self.assertRaises(mod.ValidationError):
            self.invoke_ui("chart.get", {"groupId": "grp-charts", "id": "hang"})

    def test_two_step_lock_creation_concurrent_and_safe(self) -> None:
        # Symlink or FIFO at lock path must be rejected without creating/blocking
        charts_dir = self.ws / ".codync" / "charts"
        charts_dir.mkdir(parents=True, exist_ok=True)
        os.mkfifo(charts_dir / "fifo-chart.chart.json.lock")
        t0 = time.monotonic()
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool(
                "chart_save_spec",
                {"id": "fifo-chart", "title": "FIFO Lock", "chart_type": "bar"},
            )
        self.assertLess(time.monotonic() - t0, 0.5)

        outside_lock = self.root / "outside.lock"
        outside_lock.write_text("", encoding="utf-8")
        os.symlink(outside_lock, charts_dir / "sym-chart.chart.json.lock")
        with self.assertRaises(mod.ValidationError):
            self.invoke_tool(
                "chart_save_spec",
                {"id": "sym-chart", "title": "Sym Lock", "chart_type": "bar"},
            )

        # Concurrent writes to workspace charts using two-step lock creation succeed cleanly
        errors: list[Exception] = []

        def ws_worker(i: int) -> None:
            try:
                self.invoke_tool(
                    "chart_save_spec",
                    {"id": f"ws-conc-{i}", "title": f"WS {i}", "chart_type": "bar", "data_rows": [{"x": "A", "y": i}]},
                )
            except Exception as exc:
                errors.append(exc)

        threads = [threading.Thread(target=ws_worker, args=(i,)) for i in range(12)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        listed = self.invoke_tool("chart_list", {})
        self.assertEqual(len(listed["charts"]), 12)


if __name__ == "__main__":
    unittest.main()
