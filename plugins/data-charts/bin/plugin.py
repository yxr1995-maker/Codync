#!/usr/bin/env python3
"""JSON-RPC 2.0 backend & SSOT manager for the data-charts L4 plugin."""
from __future__ import annotations

import base64
import binascii
import csv
import errno
import fcntl
import hashlib
import html
import io
import json
import math
import os
import re
import signal
import stat
import sys
import threading
import time
import uuid
from contextlib import contextmanager
from pathlib import Path
from typing import Any, NamedTuple

SCHEMA_VERSION = 1
CHART_TYPES = ("bar", "line", "area", "pie", "scatter", "kpi")
AGG_MODES = ("sum", "avg", "count", "min", "max")
SORT_MODES = ("none", "asc", "desc")

MAX_DATA_ROWS = 5000
MAX_COLUMNS = 64
MAX_SPEC_BYTES = 1_572_864  # 1.5 MiB
MAX_SOURCE_FILE_BYTES = 5 * 1024 * 1024  # 5 MiB
MAX_PNG_BYTES = 4 * 1024 * 1024  # 4 MiB
MAX_TOP_N = 200
PNG_MAGIC = b"\x89PNG\r\n\x1a\n"
SVG_XMLNS = "http://www.w3.org/2000/svg"

ID_RE = re.compile(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$")
KV_KEY_RE = re.compile(r"^[a-zA-Z0-9._-]{1,64}$")
SENSITIVE_EXTS = (".pem", ".key", ".p12", ".pfx")

FORBIDDEN_STRING_PATTERNS = (
    re.compile(r"<\s*/?\s*script\b", re.IGNORECASE),
    re.compile(r"javascript\s*:", re.IGNORECASE),
    re.compile(r"vbscript\s*:", re.IGNORECASE),
    re.compile(r"data\s*:\s*text/html", re.IGNORECASE),
    re.compile(r"\bnew\s+Function\b"),
    re.compile(r"\beval\s*\("),
    re.compile(r"\bfunction\s*\([^)]*\)\s*\{"),
    re.compile(r"=>\s*\{"),
)

ALLOWED_THEME_HINT_KEYS = frozenset({
    "palette",
    "showLabel",
    "smooth",
    "stack",
    "sort",
    "topN",
    "horizontal",
    "unit",
    "legendPosition",
    "darkMode",
})

_PROCESS_LOCK = threading.Lock()


class ValidationError(ValueError):
    """Raised when tool/RPC arguments violate schema or security constraints."""


class NotFoundError(LookupError):
    """Raised when a requested chart or file does not exist."""


class ShutdownRequested(Exception):
    """Raised on SIGTERM/SIGINT to break cleanly out of blocking stdin reads."""


def now_ms() -> int:
    return int(time.time() * 1000)


def get_data_dir() -> Path:
    raw = os.environ.get("CODYNC_PLUGIN_DATA_DIR")
    if raw and raw.strip():
        return Path(raw)
    return Path(__file__).resolve().parent.parent / "data"


def validate_identifier(raw: Any, field: str, max_len: int = 128) -> str:
    if not isinstance(raw, str):
        raise ValidationError(f"`{field}` must be a non-empty string")
    val = raw.strip()
    if not val or len(val) > max_len:
        raise ValidationError(f"`{field}` must be 1..{max_len} characters")
    if "\x00" in val or "/" in val or "\\" in val or ".." in val or val in (".", ".."):
        raise ValidationError(f"invalid `{field}`: {val!r}")
    if not ID_RE.match(val):
        raise ValidationError(f"invalid `{field}` format: {val!r}")
    return val


def slugify_chart_id(raw: Any) -> str:
    if isinstance(raw, str):
        cleaned = re.sub(r"[^a-zA-Z0-9._-]+", "-", raw.strip()).strip(".-_")
        if cleaned and ID_RE.match(cleaned[:64]):
            return cleaned[:64].lower()
    return f"chart-{uuid.uuid4().hex[:8]}"


def _is_sensitive_name(name: str) -> bool:
    lower = name.lower()
    if (
        lower == ".env"
        or lower.startswith(".env.")
        or lower in (".ssh", ".gnupg", ".aws")
        or lower.startswith("id_rsa")
        or lower.startswith("id_ed25519")
    ):
        return True
    return any(lower.endswith(ext) for ext in SENSITIVE_EXTS)


def validate_rel_path(raw: Any, field: str = "relative_path") -> tuple[str, tuple[str, ...], str]:
    if not isinstance(raw, str):
        raise ValidationError(f"`{field}` must be a string")
    path = raw.strip()
    if not path:
        raise ValidationError(f"`{field}` must not be empty")
    if "\x00" in path:
        raise ValidationError(f"`{field}` contains NUL byte")
    if "\\" in path:
        raise ValidationError(f"`{field}` must use '/' separators")
    if path.startswith("/"):
        raise ValidationError(f"`{field}` must be relative: {path!r}")
    if len(path) >= 2 and path[1] == ":" and path[0].isalpha():
        raise ValidationError(f"`{field}` must not use drive prefix: {path!r}")
    parts: list[str] = []
    for seg in path.split("/"):
        if not seg or seg == ".":
            continue
        if seg == "..":
            raise ValidationError(f"`{field}` escapes workspace root: {path!r}")
        if seg == ".git" or _is_sensitive_name(seg):
            raise ValidationError(f"`{field}` references forbidden sensitive entry {seg!r}")
        parts.append(seg)
    if not parts:
        raise ValidationError(f"`{field}` must point to a file: {path!r}")
    return "/".join(parts), tuple(parts[:-1]), parts[-1]


def kv_key_for_group(group_id: str) -> str:
    candidate = f"chart_{group_id}"
    if KV_KEY_RE.match(candidate) and ".." not in candidate:
        return candidate
    digest = hashlib.sha256(group_id.encode("utf-8")).hexdigest()[:24]
    return f"chart_{digest}"


def _strip_trailing_slashes(raw_path: str) -> str:
    no_trailing = raw_path.rstrip("/")
    return no_trailing if no_trailing else "/"


def validate_workspace_root(raw_ws: Any) -> Path | None:
    if raw_ws is None:
        return None
    if not isinstance(raw_ws, str):
        raise ValidationError("workspaceRoot must be a string")
    stripped = raw_ws.strip()
    if not stripped:
        return None
    if "\x00" in stripped:
        raise ValidationError("workspaceRoot contains NUL byte")
    no_trailing = _strip_trailing_slashes(stripped)
    raw_p = Path(no_trailing)
    if not raw_p.is_absolute():
        raise ValidationError("workspaceRoot must be an absolute path")
    if ".." in raw_p.parts:
        raise ValidationError("workspaceRoot must not contain '..'")
    norm_p = Path(os.path.normpath(no_trailing))
    if norm_p.is_symlink():
        raise ValidationError("workspaceRoot must not be a symlink")
    canon = Path(os.path.realpath(norm_p))
    if not canon.is_dir():
        raise ValidationError("workspaceRoot is not an existing directory")
    return canon


def _canonicalize_data_dir(data_dir: Path) -> Path:
    raw_str = str(data_dir).strip()
    if not raw_str:
        raise ValidationError("data_dir must not be empty")
    no_trailing = _strip_trailing_slashes(raw_str)
    raw_p = Path(no_trailing)
    if ".." in raw_p.parts:
        raise ValidationError("data_dir must not contain '..'")
    norm_p = Path(os.path.normpath(no_trailing))
    if norm_p.is_symlink():
        raise ValidationError("data_dir must not be a symlink")
    return Path(os.path.realpath(norm_p))


class TargetSpec(NamedTuple):
    root: Path
    rel_dirs: tuple[str, ...]
    filename: str
    ensure_root: bool = False


_ROOT_BASE_FLAGS = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_CLOEXEC", 0)
_DIR_FLAGS = _ROOT_BASE_FLAGS | getattr(os, "O_NOFOLLOW", 0)
_NOFOLLOW_FLAGS = getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0)


def _open_pinned_root_fd(canonical_root: Path, create_missing: bool = False) -> int:
    if not canonical_root.is_absolute():
        raise ValidationError(f"root path must be absolute: {canonical_root!r}")
    parts = canonical_root.parts
    if not parts or parts[0] != os.sep:
        raise ValidationError(f"unsupported root anchor: {canonical_root!r}")

    cur_fd: int | None = None
    try:
        try:
            cur_fd = os.open(parts[0], _ROOT_BASE_FLAGS)
        except OSError as exc:
            raise ValidationError(f"cannot safely open filesystem root: {exc}") from exc

        for seg in parts[1:]:
            if not seg or seg in (".", ".."):
                raise ValidationError(f"invalid path component in root: {seg!r}")
            try:
                next_fd = os.open(seg, _DIR_FLAGS, dir_fd=cur_fd)
            except FileNotFoundError:
                if not create_missing:
                    raise
                try:
                    os.mkdir(seg, 0o755, dir_fd=cur_fd)
                except FileExistsError:
                    pass
                except OSError as exc:
                    raise ValidationError(f"cannot create root directory component {seg!r}: {exc}") from exc
                try:
                    next_fd = os.open(seg, _DIR_FLAGS, dir_fd=cur_fd)
                except OSError as exc:
                    if exc.errno in (errno.ELOOP, errno.ENOTDIR):
                        raise ValidationError(f"symlink or non-directory is not allowed at {seg!r}") from exc
                    raise ValidationError(f"cannot safely open root component {seg!r}: {exc}") from exc
            except OSError as exc:
                if exc.errno in (errno.ELOOP, errno.ENOTDIR):
                    raise ValidationError(f"symlink or non-directory is not allowed at {seg!r}") from exc
                raise ValidationError(f"cannot safely open root component {seg!r}: {exc}") from exc

            old_fd = cur_fd
            cur_fd = next_fd
            os.close(old_fd)

        st = os.fstat(cur_fd)
        if not stat.S_ISDIR(st.st_mode):
            raise ValidationError(f"root path is not a directory: {canonical_root}")
        pinned_fd = cur_fd
        cur_fd = None
        return pinned_fd
    finally:
        if cur_fd is not None:
            try:
                os.close(cur_fd)
            except OSError:
                pass


def _open_pinned_parent_fd(spec: TargetSpec, create: bool) -> int | None:
    try:
        cur_fd = _open_pinned_root_fd(spec.root, create_missing=(spec.ensure_root and create))
    except FileNotFoundError as exc:
        if not create:
            return None
        raise ValidationError(f"root directory does not exist: {spec.root}") from exc

    try:
        for seg in spec.rel_dirs:
            if create:
                try:
                    os.mkdir(seg, 0o755, dir_fd=cur_fd)
                except FileExistsError:
                    pass
                except OSError as exc:
                    raise ValidationError(f"cannot create directory {seg!r}: {exc}") from exc
            try:
                next_fd = os.open(seg, _DIR_FLAGS, dir_fd=cur_fd)
            except FileNotFoundError as exc:
                if not create:
                    return None
                raise ValidationError(f"directory {seg!r} disappeared during open") from exc
            except OSError as exc:
                if exc.errno in (errno.ELOOP, errno.ENOTDIR):
                    raise ValidationError(f"symlink or non-directory is not allowed at {seg!r}") from exc
                raise ValidationError(f"cannot safely open directory {seg!r}: {exc}") from exc
            old_fd = cur_fd
            cur_fd = next_fd
            os.close(old_fd)
        pinned_fd = cur_fd
        cur_fd = None
        return pinned_fd
    finally:
        if cur_fd is not None:
            try:
                os.close(cur_fd)
            except OSError:
                pass


def _assert_safe_existing_entry(dir_fd: int, name: str) -> None:
    try:
        st = os.lstat(name, dir_fd=dir_fd)
    except FileNotFoundError:
        return
    if stat.S_ISLNK(st.st_mode):
        raise ValidationError(f"symlink is not allowed at {name!r}")
    if stat.S_ISDIR(st.st_mode):
        raise ValidationError(f"target path is a directory: {name!r}")
    if not stat.S_ISREG(st.st_mode):
        raise ValidationError(f"target path is not a regular file: {name!r}")


@contextmanager
def _locked_target(spec: TargetSpec, create: bool = True):
    with _PROCESS_LOCK:
        dir_fd = _open_pinned_parent_fd(spec, create=create)
        if dir_fd is None:
            yield None
            return
        lock_fd = None
        try:
            _assert_safe_existing_entry(dir_fd, spec.filename)
            lock_name = f"{spec.filename}.lock"
            _assert_safe_existing_entry(dir_fd, lock_name)
            try:
                lock_fd = os.open(
                    lock_name,
                    os.O_CREAT | os.O_EXCL | os.O_RDWR | getattr(os, "O_CLOEXEC", 0),
                    0o600,
                    dir_fd=dir_fd,
                )
            except FileExistsError:
                _assert_safe_existing_entry(dir_fd, lock_name)
                try:
                    lock_fd = os.open(
                        lock_name,
                        os.O_RDWR
                        | getattr(os, "O_NOFOLLOW", 0)
                        | getattr(os, "O_CLOEXEC", 0)
                        | getattr(os, "O_NONBLOCK", 0),
                        dir_fd=dir_fd,
                    )
                except OSError as exc:
                    if exc.errno == errno.ELOOP:
                        raise ValidationError(f"symlink is not allowed at {lock_name!r}") from exc
                    raise ValidationError(f"cannot open lock file {lock_name!r}: {exc}") from exc
            except OSError as exc:
                raise ValidationError(f"cannot create lock file {lock_name!r}: {exc}") from exc

            st = os.fstat(lock_fd)
            if not stat.S_ISREG(st.st_mode):
                os.close(lock_fd)
                lock_fd = None
                raise ValidationError(f"lock path is not a regular file: {lock_name!r}")

            fcntl.flock(lock_fd, fcntl.LOCK_EX)
            _assert_safe_existing_entry(dir_fd, spec.filename)
            yield dir_fd
        finally:
            if lock_fd is not None:
                try:
                    fcntl.flock(lock_fd, fcntl.LOCK_UN)
                finally:
                    os.close(lock_fd)
            os.close(dir_fd)


def _atomic_write_bytes(dir_fd: int, filename: str, data: bytes) -> None:
    _assert_safe_existing_entry(dir_fd, filename)
    tmp_name = f".tmp.{filename}.{os.getpid()}.{threading.get_ident()}.{uuid.uuid4().hex[:8]}"
    fd = os.open(tmp_name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | _NOFOLLOW_FLAGS, 0o600, dir_fd=dir_fd)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp_name, filename, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
        try:
            os.fsync(dir_fd)
        except OSError:
            pass
    except Exception:
        try:
            os.unlink(tmp_name, dir_fd=dir_fd)
        except OSError:
            pass
        raise


def _atomic_write_json(dir_fd: int, filename: str, payload: Any) -> None:
    raw = (json.dumps(payload, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    _atomic_write_bytes(dir_fd, filename, raw)


def _read_json_or_none(dir_fd: int | None, filename: str) -> Any:
    if dir_fd is None:
        return None
    _assert_safe_existing_entry(dir_fd, filename)
    try:
        fd = os.open(
            filename,
            os.O_RDONLY | _NOFOLLOW_FLAGS | getattr(os, "O_NONBLOCK", 0),
            dir_fd=dir_fd,
        )
    except FileNotFoundError:
        return None
    except OSError as exc:
        if exc.errno == errno.ELOOP:
            raise ValidationError(f"symlink is not allowed at {filename!r}") from exc
        raise
    with os.fdopen(fd, "r", encoding="utf-8") as fh:
        st = os.fstat(fh.fileno())
        if not stat.S_ISREG(st.st_mode):
            raise ValidationError(f"target path is not a regular file: {filename!r}")
        text = fh.read()
    if not text.strip():
        return None
    return json.loads(text)


def _read_workspace_text_file(workspace_root: Path, rel_path: str) -> tuple[str, str]:
    clean_rel, rel_dirs, filename = validate_rel_path(rel_path, "relative_path")
    spec = TargetSpec(root=workspace_root, rel_dirs=rel_dirs, filename=filename, ensure_root=False)
    dir_fd = _open_pinned_parent_fd(spec, create=False)
    if dir_fd is None:
        raise NotFoundError(f"dataset file not found: {clean_rel}")
    try:
        _assert_safe_existing_entry(dir_fd, filename)
        try:
            fd = os.open(
                filename,
                os.O_RDONLY | _NOFOLLOW_FLAGS | getattr(os, "O_NONBLOCK", 0),
                dir_fd=dir_fd,
            )
        except FileNotFoundError as exc:
            raise NotFoundError(f"dataset file not found: {clean_rel}") from exc
        except OSError as exc:
            if exc.errno == errno.ELOOP:
                raise ValidationError(f"symlink is not allowed at {clean_rel!r}") from exc
            raise ValidationError(f"cannot open dataset file {clean_rel!r}: {exc}") from exc
        with os.fdopen(fd, "rb") as fh:
            st = os.fstat(fh.fileno())
            if not stat.S_ISREG(st.st_mode):
                raise ValidationError(f"dataset path is not a regular file: {clean_rel!r}")
            if st.st_size > MAX_SOURCE_FILE_BYTES:
                raise ValidationError(f"dataset file exceeds {MAX_SOURCE_FILE_BYTES} bytes limit")
            raw = fh.read(MAX_SOURCE_FILE_BYTES + 1)
            if len(raw) > MAX_SOURCE_FILE_BYTES:
                raise ValidationError(f"dataset file exceeds {MAX_SOURCE_FILE_BYTES} bytes limit")
    finally:
        os.close(dir_fd)

    try:
        return clean_rel, raw.decode("utf-8-sig")
    except UnicodeDecodeError as exc:
        raise ValidationError(f"dataset file {clean_rel!r} is not valid UTF-8 text") from exc


def _check_safe_string(text: str, field: str) -> str:
    if "\x00" in text:
        raise ValidationError(f"{field} contains NUL byte")
    for pat in FORBIDDEN_STRING_PATTERNS:
        if pat.search(text):
            raise ValidationError(f"{field} contains forbidden script or function pattern")
    return text


def _assert_safe_value(val: Any, field: str, depth: int = 0) -> None:
    if depth > 12:
        raise ValidationError(f"{field} exceeds maximum nesting depth")
    if isinstance(val, str):
        _check_safe_string(val, field)
    elif isinstance(val, list):
        if len(val) > MAX_DATA_ROWS:
            raise ValidationError(f"{field} exceeds {MAX_DATA_ROWS} items")
        for idx, item in enumerate(val):
            _assert_safe_value(item, f"{field}[{idx}]", depth + 1)
    elif isinstance(val, dict):
        if len(val) > 128:
            raise ValidationError(f"{field} exceeds maximum object keys")
        for k, v in val.items():
            if not isinstance(k, str):
                raise ValidationError(f"{field} keys must be strings")
            _check_safe_string(k, f"{field}.<key>")
            if k.strip().lower() == "formatter":
                raise ValidationError("`formatter` keys are forbidden in chart specs")
            _assert_safe_value(v, f"{field}.{k}", depth + 1)
    elif isinstance(val, (int, float)) and not isinstance(val, bool):
        if not math.isfinite(val):
            raise ValidationError(f"{field} contains non-finite number")


def _sanitize_theme_hints(raw: Any) -> dict[str, Any]:
    if raw is None:
        return {}
    if not isinstance(raw, dict):
        raise ValidationError("`echarts_theme_hints` must be a JSON object")
    out: dict[str, Any] = {}
    for k, v in raw.items():
        if k not in ALLOWED_THEME_HINT_KEYS:
            raise ValidationError(f"unsupported `echarts_theme_hints` key: {k!r}")
        _assert_safe_value(v, f"echarts_theme_hints.{k}")
        out[k] = v
    return out


def _sanitize_kpi_cards(raw: Any) -> list[dict[str, Any]]:
    if raw is None:
        return []
    if not isinstance(raw, list):
        raise ValidationError("`kpi_cards` must be an array")
    if len(raw) > 16:
        raise ValidationError("`kpi_cards` must have at most 16 items")
    out: list[dict[str, Any]] = []
    for idx, item in enumerate(raw):
        if not isinstance(item, dict):
            raise ValidationError(f"kpi_cards[{idx}] must be an object")
        label = _check_safe_string(str(item.get("label") or "").strip(), f"kpi_cards[{idx}].label")
        if not label:
            raise ValidationError(f"kpi_cards[{idx}].label must not be empty")
        val = item.get("value")
        if isinstance(val, bool) or not isinstance(val, (int, float, str)):
            raise ValidationError(f"kpi_cards[{idx}].value must be number or string")
        if isinstance(val, float) and not math.isfinite(val):
            raise ValidationError(f"kpi_cards[{idx}].value must be finite")
        if isinstance(val, str):
            val = _check_safe_string(val.strip(), f"kpi_cards[{idx}].value")
        card: dict[str, Any] = {"label": label[:80], "value": val}
        if item.get("unit") is not None:
            unit = _check_safe_string(str(item.get("unit")).strip(), f"kpi_cards[{idx}].unit")
            if unit:
                card["unit"] = unit[:32]
        if item.get("delta") is not None:
            delta = _check_safe_string(str(item.get("delta")).strip(), f"kpi_cards[{idx}].delta")
            if delta:
                card["delta"] = delta[:48]
        out.append(card)
    return out


def _sanitize_data_rows(raw_rows: Any, raw_cols: Any) -> tuple[list[str], list[dict[str, Any]]]:
    if raw_rows is None:
        rows_in: list[Any] = []
    elif isinstance(raw_rows, list):
        rows_in = raw_rows
    else:
        raise ValidationError("`data_rows` must be an array of objects")

    if len(rows_in) > MAX_DATA_ROWS:
        raise ValidationError(f"`data_rows` exceeds limit of {MAX_DATA_ROWS} rows")

    col_order: list[str] = []
    seen_cols: set[str] = set()
    if raw_cols is not None:
        if not isinstance(raw_cols, list):
            raise ValidationError("`columns` must be an array of strings")
        for c in raw_cols:
            if not isinstance(c, str):
                raise ValidationError("each column name must be a string")
            name = _check_safe_string(c.strip(), "columns[]")
            if name and name not in seen_cols:
                seen_cols.add(name)
                col_order.append(name)

    cleaned_rows: list[dict[str, Any]] = []
    for r_idx, row in enumerate(rows_in):
        if not isinstance(row, dict):
            raise ValidationError(f"data_rows[{r_idx}] must be an object")
        _assert_safe_value(row, f"data_rows[{r_idx}]")
        clean_row: dict[str, Any] = {}
        for k, v in row.items():
            key = k.strip()
            if not key:
                continue
            if key not in seen_cols:
                seen_cols.add(key)
                col_order.append(key)
            if isinstance(v, (str, int, float, bool)) or v is None:
                clean_row[key] = v
            else:
                clean_row[key] = json.dumps(v, ensure_ascii=False)
        cleaned_rows.append(clean_row)

    if len(col_order) > MAX_COLUMNS:
        raise ValidationError(f"column count {len(col_order)} exceeds limit of {MAX_COLUMNS}")
    return col_order, cleaned_rows


def _normalize_chart_spec(raw: dict[str, Any], group_id: str, actor: str) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValidationError("chart spec must be a JSON object")

    raw_id = raw.get("id")
    chart_id = validate_identifier(raw_id, "id", max_len=64) if raw_id is not None and str(raw_id).strip() else slugify_chart_id(raw.get("title"))

    title_raw = raw.get("title")
    if not isinstance(title_raw, str) or not title_raw.strip():
        raise ValidationError("`title` must be a non-empty string")
    title = _check_safe_string(title_raw.strip(), "title")[:160]

    chart_type = raw.get("chart_type") or raw.get("chartType") or "bar"
    if chart_type not in CHART_TYPES:
        raise ValidationError(f"`chart_type` must be one of {list(CHART_TYPES)}")

    subtitle_raw = raw.get("subtitle")
    subtitle = _check_safe_string(str(subtitle_raw).strip(), "subtitle")[:240] if subtitle_raw is not None and str(subtitle_raw).strip() else None

    columns, data_rows = _sanitize_data_rows(
        raw.get("data_rows") if "data_rows" in raw else raw.get("dataRows"),
        raw.get("columns"),
    )

    x_raw = raw.get("x_field") if "x_field" in raw else raw.get("xField")
    x_field = _check_safe_string(str(x_raw).strip(), "x_field") if x_raw is not None and str(x_raw).strip() else (columns[0] if columns else None)

    y_raw = raw.get("y_fields") if "y_fields" in raw else raw.get("yFields")
    y_fields: list[str] = []
    if y_raw is not None:
        if not isinstance(y_raw, list):
            raise ValidationError("`y_fields` must be an array of strings")
        for item in y_raw:
            if not isinstance(item, str):
                raise ValidationError("each y_fields item must be a string")
            yf = _check_safe_string(item.strip(), "y_fields[]")
            if yf and yf not in y_fields:
                y_fields.append(yf)

    s_raw = raw.get("series_field") if "series_field" in raw else raw.get("seriesField")
    series_field = _check_safe_string(str(s_raw).strip(), "series_field") if s_raw is not None and str(s_raw).strip() else None

    agg = raw.get("agg") or "sum"
    if agg not in AGG_MODES:
        raise ValidationError(f"`agg` must be one of {list(AGG_MODES)}")

    kpi_cards = _sanitize_kpi_cards(raw.get("kpi_cards") if "kpi_cards" in raw else raw.get("kpiCards"))

    src_raw = raw.get("source_file") if "source_file" in raw else raw.get("sourceFile")
    source_file: str | None = None
    if src_raw is not None and str(src_raw).strip():
        source_file, _, _ = validate_rel_path(str(src_raw), "source_file")

    theme_hints = _sanitize_theme_hints(raw.get("echarts_theme_hints") if "echarts_theme_hints" in raw else raw.get("echartsThemeHints"))

    updated_by = str(raw.get("updated_by") or raw.get("updatedBy") or actor or "system").strip() or "system"
    _check_safe_string(updated_by, "updatedBy")

    spec: dict[str, Any] = {
        "schemaVersion": SCHEMA_VERSION,
        "id": chart_id,
        "groupId": group_id,
        "title": title,
        "subtitle": subtitle,
        "chartType": chart_type,
        "sourceFile": source_file,
        "columns": columns,
        "xField": x_field,
        "yFields": y_fields,
        "seriesField": series_field,
        "agg": agg,
        "dataRows": data_rows,
        "kpiCards": kpi_cards,
        "echartsThemeHints": theme_hints,
        "updatedAt": now_ms(),
        "updatedBy": updated_by[:80],
    }

    encoded = json.dumps(spec, ensure_ascii=False).encode("utf-8")
    if len(encoded) > MAX_SPEC_BYTES:
        raise ValidationError(f"chart spec exceeds {MAX_SPEC_BYTES} bytes limit")
    return spec


def _spec_summary(spec: dict[str, Any], relative_path: str) -> dict[str, Any]:
    return {
        "id": spec.get("id"),
        "title": spec.get("title"),
        "chartType": spec.get("chartType"),
        "sourceFile": spec.get("sourceFile"),
        "rowCount": len(spec.get("dataRows") or []),
        "updatedAt": spec.get("updatedAt"),
        "updatedBy": spec.get("updatedBy"),
        "relativePath": relative_path,
    }


def _workspace_index_spec(data_dir: Path) -> TargetSpec:
    return TargetSpec(root=_canonicalize_data_dir(data_dir), rel_dirs=(), filename="workspace_index.json", ensure_root=True)


def _record_workspace_binding(data_dir: Path, group_id: str, canon_ws: Path) -> None:
    spec = _workspace_index_spec(data_dir)
    with _locked_target(spec, create=True) as dir_fd:
        assert dir_fd is not None
        existing = _read_json_or_none(dir_fd, spec.filename)
        mapping = existing if isinstance(existing, dict) else {}
        ws_str = str(canon_ws)
        if mapping.get(group_id) == ws_str:
            return
        mapping[group_id] = ws_str
        _atomic_write_json(dir_fd, spec.filename, mapping)


def _lookup_workspace_binding(data_dir: Path, group_id: str) -> Path | None:
    spec = _workspace_index_spec(data_dir)
    try:
        with _locked_target(spec, create=False) as dir_fd:
            mapping = _read_json_or_none(dir_fd, spec.filename)
    except Exception:
        return None
    if not isinstance(mapping, dict):
        return None
    raw = mapping.get(group_id)
    if not isinstance(raw, str) or not raw.strip():
        return None
    try:
        return validate_workspace_root(raw)
    except ValidationError:
        return None


def _resolve_target_for_tool(
    arguments: dict[str, Any],
    context: dict[str, Any],
    data_dir: Path,
) -> tuple[str, Path | None, str]:
    raw_ctx_group = context.get("groupId")
    ctx_group = (
        validate_identifier(raw_ctx_group, "context.groupId")
        if raw_ctx_group is not None and str(raw_ctx_group).strip()
        else None
    )
    raw_ctx_bot = context.get("botId")
    ctx_bot = (
        validate_identifier(raw_ctx_bot, "context.botId")
        if raw_ctx_bot is not None and str(raw_ctx_bot).strip()
        else None
    )

    raw_gid_snake = arguments.get("group_id")
    raw_gid_camel = arguments.get("groupId")
    if raw_gid_snake is not None and raw_gid_camel is not None and raw_gid_snake != raw_gid_camel:
        raise ValidationError("conflicting `group_id` and `groupId` arguments")
    raw_requested = raw_gid_snake if raw_gid_snake is not None else raw_gid_camel

    requested_group: str | None = None
    if raw_requested is not None:
        requested_group = validate_identifier(raw_requested, "group_id")
        if ctx_group is not None:
            if requested_group != ctx_group:
                raise ValidationError("`group_id` must match the caller's group context")
        elif ctx_bot is not None:
            if requested_group != ctx_bot:
                raise ValidationError("`group_id` must match the caller bot in DM context")
        else:
            raise ValidationError("`group_id` cannot be specified without caller context")

    group_id = requested_group or ctx_group or ctx_bot or "default"

    raw_ws = context.get("workspaceRoot")
    if raw_ws is not None and str(raw_ws).strip():
        ws_root = validate_workspace_root(raw_ws)
        if ws_root is not None:
            _record_workspace_binding(data_dir, group_id, ws_root)
    else:
        ws_root = _lookup_workspace_binding(data_dir, group_id)

    actor = str(
        arguments.get("updated_by")
        or arguments.get("updatedBy")
        or ctx_bot
        or ctx_group
        or "bot"
    ).strip() or "bot"
    return group_id, ws_root, actor


def _resolve_target_for_ui(params: dict[str, Any], data_dir: Path) -> tuple[str, Path | None, str]:
    raw_group = params.get("groupId") or params.get("group_id") or params.get("botId") or "default"
    group_id = validate_identifier(raw_group, "groupId")
    ws_root = _lookup_workspace_binding(data_dir, group_id)
    actor = str(params.get("updatedBy") or params.get("updated_by") or "user").strip() or "user"
    return group_id, ws_root, actor


def _charts_dir_spec(workspace_root: Path) -> TargetSpec:
    return TargetSpec(root=workspace_root, rel_dirs=(".codync", "charts"), filename=".index", ensure_root=False)


def _chart_file_spec(workspace_root: Path, chart_id: str) -> TargetSpec:
    return TargetSpec(root=workspace_root, rel_dirs=(".codync", "charts"), filename=f"{chart_id}.chart.json", ensure_root=False)


def _kv_index_spec(data_dir: Path, group_id: str) -> TargetSpec:
    key = kv_key_for_group(group_id)
    return TargetSpec(root=_canonicalize_data_dir(data_dir), rel_dirs=("kv",), filename=f"{key}_index.json", ensure_root=True)


def _kv_chart_spec(data_dir: Path, group_id: str, chart_id: str) -> TargetSpec:
    key = kv_key_for_group(group_id)
    return TargetSpec(root=_canonicalize_data_dir(data_dir), rel_dirs=("kv",), filename=f"{key}_{chart_id}.json", ensure_root=True)


def _persist_chart_spec(
    spec_data: dict[str, Any],
    group_id: str,
    ws_root: Path | None,
    data_dir: Path,
) -> tuple[str, str]:
    chart_id = spec_data["id"]
    if ws_root is not None:
        target = _chart_file_spec(ws_root, chart_id)
        with _locked_target(target, create=True) as dir_fd:
            assert dir_fd is not None
            _atomic_write_json(dir_fd, target.filename, spec_data)
        return "workspace", f".codync/charts/{chart_id}.chart.json"

    kv_target = _kv_chart_spec(data_dir, group_id, chart_id)
    with _locked_target(kv_target, create=True) as dir_fd:
        assert dir_fd is not None
        _atomic_write_json(dir_fd, kv_target.filename, spec_data)

    idx_target = _kv_index_spec(data_dir, group_id)
    rel_key = f"kv:{kv_key_for_group(group_id)}:{chart_id}"
    with _locked_target(idx_target, create=True) as idx_fd:
        assert idx_fd is not None
        raw_idx = _read_json_or_none(idx_fd, idx_target.filename)
        idx_map = raw_idx if isinstance(raw_idx, dict) else {}
        idx_map[chart_id] = _spec_summary(spec_data, rel_key)
        _atomic_write_json(idx_fd, idx_target.filename, idx_map)
    return "kv", rel_key


def op_chart_list(group_id: str, ws_root: Path | None, data_dir: Path) -> dict[str, Any]:
    if ws_root is not None:
        dir_spec = _charts_dir_spec(ws_root)
        dir_fd = _open_pinned_parent_fd(dir_spec, create=False)
        if dir_fd is None:
            return {"ok": True, "storage": "workspace", "groupId": group_id, "charts": []}
        charts: list[dict[str, Any]] = []
        try:
            for name in sorted(os.listdir(dir_fd)):
                if not name.endswith(".chart.json") or name.startswith("."):
                    continue
                try:
                    raw = _read_json_or_none(dir_fd, name)
                except (ValidationError, json.JSONDecodeError, OSError):
                    continue
                if isinstance(raw, dict) and isinstance(raw.get("id"), str):
                    charts.append(_spec_summary(raw, f".codync/charts/{name}"))
        finally:
            os.close(dir_fd)
        charts.sort(key=lambda c: int(c.get("updatedAt") or 0), reverse=True)
        return {"ok": True, "storage": "workspace", "groupId": group_id, "charts": charts}

    idx_target = _kv_index_spec(data_dir, group_id)
    with _locked_target(idx_target, create=False) as idx_fd:
        raw_idx = _read_json_or_none(idx_fd, idx_target.filename)
    charts_kv = list(raw_idx.values()) if isinstance(raw_idx, dict) else []
    charts_kv.sort(key=lambda c: int(c.get("updatedAt") or 0), reverse=True)
    return {"ok": True, "storage": "kv", "groupId": group_id, "charts": charts_kv}


def op_chart_get(group_id: str, ws_root: Path | None, data_dir: Path, raw_id: Any) -> dict[str, Any]:
    chart_id = validate_identifier(raw_id, "id", max_len=64)
    if ws_root is not None:
        target = _chart_file_spec(ws_root, chart_id)
        with _locked_target(target, create=False) as dir_fd:
            data = _read_json_or_none(dir_fd, target.filename)
        if not isinstance(data, dict):
            raise NotFoundError(f"chart `{chart_id}` not found")
        return {
            "ok": True,
            "storage": "workspace",
            "relativePath": f".codync/charts/{chart_id}.chart.json",
            "chart": data,
        }

    kv_target = _kv_chart_spec(data_dir, group_id, chart_id)
    with _locked_target(kv_target, create=False) as dir_fd:
        data = _read_json_or_none(dir_fd, kv_target.filename)
    if not isinstance(data, dict):
        raise NotFoundError(f"chart `{chart_id}` not found")
    return {
        "ok": True,
        "storage": "kv",
        "relativePath": f"kv:{kv_key_for_group(group_id)}:{chart_id}",
        "chart": data,
    }


def op_chart_delete(group_id: str, ws_root: Path | None, data_dir: Path, raw_id: Any) -> dict[str, Any]:
    chart_id = validate_identifier(raw_id, "id", max_len=64)
    if ws_root is not None:
        target = _chart_file_spec(ws_root, chart_id)
        with _locked_target(target, create=False) as dir_fd:
            if dir_fd is None:
                raise NotFoundError(f"chart `{chart_id}` not found")
            _assert_safe_existing_entry(dir_fd, target.filename)
            try:
                os.unlink(target.filename, dir_fd=dir_fd)
            except FileNotFoundError as exc:
                raise NotFoundError(f"chart `{chart_id}` not found") from exc
        return {"ok": True, "storage": "workspace", "deletedId": chart_id}

    kv_target = _kv_chart_spec(data_dir, group_id, chart_id)
    with _locked_target(kv_target, create=False) as dir_fd:
        if dir_fd is None:
            raise NotFoundError(f"chart `{chart_id}` not found")
        _assert_safe_existing_entry(dir_fd, kv_target.filename)
        try:
            os.unlink(kv_target.filename, dir_fd=dir_fd)
        except FileNotFoundError as exc:
            raise NotFoundError(f"chart `{chart_id}` not found") from exc

    idx_target = _kv_index_spec(data_dir, group_id)
    with _locked_target(idx_target, create=False) as idx_fd:
        if idx_fd is not None:
            raw_idx = _read_json_or_none(idx_fd, idx_target.filename)
            if isinstance(raw_idx, dict) and chart_id in raw_idx:
                del raw_idx[chart_id]
                _atomic_write_json(idx_fd, idx_target.filename, raw_idx)
    return {"ok": True, "storage": "kv", "deletedId": chart_id}


def op_chart_save_spec(group_id: str, ws_root: Path | None, data_dir: Path, arguments: dict[str, Any], actor: str) -> dict[str, Any]:
    spec_data = _normalize_chart_spec(arguments, group_id, actor)
    storage_kind, rel_path = _persist_chart_spec(spec_data, group_id, ws_root, data_dir)
    return {
        "ok": True,
        "storage": storage_kind,
        "chartId": spec_data["id"],
        "relativePath": rel_path,
        "chart": spec_data,
        "kpiCards": spec_data["kpiCards"],
    }


def _to_number(raw: Any) -> float | None:
    if isinstance(raw, bool) or raw is None:
        return None
    if isinstance(raw, (int, float)):
        return float(raw) if math.isfinite(float(raw)) else None
    text = str(raw).strip()
    if not text:
        return None
    cleaned = text.replace(",", "").rstrip("%")
    try:
        val = float(cleaned)
        return val if math.isfinite(val) else None
    except ValueError:
        return None


def _parse_dataset(rel_path: str, content: str) -> tuple[list[str], list[dict[str, Any]]]:
    lower = rel_path.lower()
    if lower.endswith(".csv") or lower.endswith(".tsv"):
        delimiter = "\t" if lower.endswith(".tsv") else ","
        reader = csv.DictReader(io.StringIO(content), delimiter=delimiter)
        if not reader.fieldnames:
            raise ValidationError("CSV/TSV file has no header row")
        columns = [str(c).strip() for c in reader.fieldnames if c is not None and str(c).strip()]
        rows: list[dict[str, Any]] = []
        for idx, row in enumerate(reader):
            if idx >= MAX_DATA_ROWS:
                break
            cleaned: dict[str, Any] = {}
            for k, v in row.items():
                if k is None:
                    continue
                ks = str(k).strip()
                if not ks:
                    continue
                num = _to_number(v)
                cleaned[ks] = num if num is not None else (str(v).strip() if v is not None else "")
            rows.append(cleaned)
        return columns, rows

    if lower.endswith(".json"):
        parsed = json.loads(content)
        if isinstance(parsed, dict):
            if isinstance(parsed.get("rows"), list):
                parsed = parsed["rows"]
            elif isinstance(parsed.get("data"), list):
                parsed = parsed["data"]
            elif isinstance(parsed.get("dataRows"), list):
                parsed = parsed["dataRows"]
            else:
                raise ValidationError("JSON dataset must be an array of objects or contain `rows`/`data`")
        if not isinstance(parsed, list):
            raise ValidationError("JSON dataset must be an array of row objects")
        return _sanitize_data_rows(parsed[:MAX_DATA_ROWS], None)

    raise ValidationError("dataset extension must be .csv, .tsv, or .json")


def _aggregate_values(vals: list[float], agg: str, raw_count: int) -> float | int:
    if agg == "count":
        return raw_count
    if not vals:
        return 0
    if agg == "sum":
        return round(sum(vals), 4)
    if agg == "avg":
        return round(sum(vals) / len(vals), 4)
    if agg == "min":
        return round(min(vals), 4)
    if agg == "max":
        return round(max(vals), 4)
    return round(sum(vals), 4)


def op_chart_from_csv(
    group_id: str,
    ws_root: Path | None,
    data_dir: Path,
    arguments: dict[str, Any],
    actor: str,
) -> dict[str, Any]:
    if ws_root is None:
        raise ValidationError("chart_from_csv requires a bound workspaceRoot for this group/bot")

    rel_raw = arguments.get("relative_path")
    clean_rel, content = _read_workspace_text_file(ws_root, str(rel_raw or ""))
    columns, raw_rows = _parse_dataset(clean_rel, content)
    if not raw_rows:
        raise ValidationError(f"dataset {clean_rel!r} contains zero rows")

    x_field = _check_safe_string(str(arguments.get("x_field") or "").strip(), "x_field")
    if not x_field or x_field not in columns:
        raise ValidationError(f"`x_field` {x_field!r} not found in dataset columns: {columns}")

    y_raw = arguments.get("y_fields")
    y_fields: list[str] = []
    if isinstance(y_raw, list):
        for item in y_raw:
            if not isinstance(item, str):
                raise ValidationError("each y_fields entry must be a string")
            yf = _check_safe_string(item.strip(), "y_fields[]")
            if yf:
                if yf not in columns:
                    raise ValidationError(f"`y_fields` column {yf!r} not found in dataset columns: {columns}")
                if yf not in y_fields:
                    y_fields.append(yf)

    series_raw = arguments.get("series_field")
    series_field: str | None = None
    if series_raw is not None and str(series_raw).strip():
        series_field = _check_safe_string(str(series_raw).strip(), "series_field")
        if series_field not in columns:
            raise ValidationError(f"`series_field` {series_field!r} not found in dataset columns: {columns}")

    agg = arguments.get("agg") or ("sum" if y_fields else "count")
    if agg not in AGG_MODES:
        raise ValidationError(f"`agg` must be one of {list(AGG_MODES)}")
    if not y_fields and agg != "count":
        # Auto-pick first numeric column if available
        for c in columns:
            if c == x_field or c == series_field:
                continue
            if any(_to_number(r.get(c)) is not None for r in raw_rows[:20]):
                y_fields.append(c)
                break
        if not y_fields:
            agg = "count"

    chart_type = arguments.get("chart_type") or "bar"
    if chart_type not in CHART_TYPES:
        raise ValidationError(f"`chart_type` must be one of {list(CHART_TYPES)}")

    sort_mode = arguments.get("sort") or "desc"
    if sort_mode not in SORT_MODES:
        raise ValidationError(f"`sort` must be one of {list(SORT_MODES)}")

    top_n_raw = arguments.get("top_n")
    if top_n_raw is None:
        top_n = MAX_TOP_N
    elif isinstance(top_n_raw, int) and not isinstance(top_n_raw, bool) and 1 <= top_n_raw <= MAX_TOP_N:
        top_n = top_n_raw
    else:
        raise ValidationError(f"`top_n` must be an integer between 1 and {MAX_TOP_N}")

    metric_fields = y_fields if y_fields else ["count"]
    buckets: dict[tuple[str, str], list[dict[str, Any]]] = {}
    for row in raw_rows:
        x_val = str(row.get(x_field) if row.get(x_field) is not None else "(空)")
        s_val = str(row.get(series_field) if row.get(series_field) is not None else "(空)") if series_field else ""
        buckets.setdefault((x_val, s_val), []).append(row)

    aggregated_rows: list[dict[str, Any]] = []
    for (x_val, s_val), group_rows in buckets.items():
        entry: dict[str, Any] = {x_field: x_val}
        if series_field:
            entry[series_field] = s_val
        if not y_fields:
            entry["count"] = len(group_rows)
        else:
            for yf in y_fields:
                nums = [n for r in group_rows if (n := _to_number(r.get(yf))) is not None]
                entry[yf] = _aggregate_values(nums, agg, len(group_rows))
        aggregated_rows.append(entry)

    primary_metric = metric_fields[0]
    if sort_mode in ("asc", "desc"):
        aggregated_rows.sort(
            key=lambda r: float(r.get(primary_metric) or 0),
            reverse=(sort_mode == "desc"),
        )
    aggregated_rows = aggregated_rows[:top_n]

    primary_vals = [float(r.get(primary_metric) or 0) for r in aggregated_rows]
    total_primary = round(sum(primary_vals), 4) if primary_vals else 0
    avg_primary = round(total_primary / len(primary_vals), 4) if primary_vals else 0
    top_row = max(aggregated_rows, key=lambda r: float(r.get(primary_metric) or 0)) if aggregated_rows else None

    kpi_cards = [
        {"label": "原始记录数", "value": len(raw_rows), "unit": "行"},
        {"label": "聚合分组数", "value": len(aggregated_rows), "unit": "组"},
        {"label": f"{primary_metric} ({agg})", "value": total_primary},
        {"label": f"{primary_metric} 均值", "value": avg_primary},
    ]
    if top_row is not None:
        kpi_cards.append({
            "label": "Top 1 维度",
            "value": str(top_row.get(x_field, "")),
            "delta": str(top_row.get(primary_metric, "")),
        })

    base_stem = Path(clean_rel).stem
    title = str(arguments.get("title") or f"{base_stem}: {x_field} ({primary_metric})").strip()
    chart_id = arguments.get("id") or slugify_chart_id(f"{base_stem}-{x_field}-{primary_metric}")

    spec_columns = [x_field] + ([series_field] if series_field else []) + metric_fields
    spec_payload = {
        "id": chart_id,
        "title": title,
        "subtitle": f"来源: {clean_rel} · 聚合: {agg} · 共 {len(raw_rows)} 行",
        "chart_type": chart_type,
        "source_file": clean_rel,
        "columns": spec_columns,
        "x_field": x_field,
        "y_fields": metric_fields,
        "series_field": series_field,
        "agg": agg,
        "data_rows": aggregated_rows,
        "kpi_cards": kpi_cards,
        "echarts_theme_hints": {"sort": sort_mode, "topN": top_n},
        "updated_by": actor,
    }
    spec_data = _normalize_chart_spec(spec_payload, group_id, actor)
    storage_kind, rel_out = _persist_chart_spec(spec_data, group_id, ws_root, data_dir)
    return {
        "ok": True,
        "storage": storage_kind,
        "chartId": spec_data["id"],
        "relativePath": rel_out,
        "rowCount": len(aggregated_rows),
        "sourceRows": len(raw_rows),
        "kpiCards": spec_data["kpiCards"],
        "chart": spec_data,
    }


def _sanitize_svg_fragment(raw_svg: Any) -> str | None:
    if not isinstance(raw_svg, str):
        return None
    svg = raw_svg.strip()
    if not svg or len(svg) > MAX_SPEC_BYTES:
        return None
    if not svg.startswith("<svg") or not svg.endswith("</svg>"):
        return None
    lower = svg.lower()
    if "<script" in lower or "<foreignobject" in lower or "javascript:" in lower or "vbscript:" in lower:
        return None
    if re.search(r"\bon[a-z]+\s*=", lower):
        return None
    # Disallow any external http(s):// references inside SVG except standard SVG XMLNS
    for m in re.finditer(r"https?://[^\s\"'<>)]+", svg, re.IGNORECASE):
        if m.group(0) != SVG_XMLNS:
            return None
    return svg


def _render_fallback_svg(spec: dict[str, Any]) -> str:
    rows = spec.get("dataRows") or []
    x_field = spec.get("xField") or (spec.get("columns")[0] if spec.get("columns") else None)
    y_fields = spec.get("yFields") or []
    y_field = y_fields[0] if y_fields else None
    if not rows or not x_field or not y_field:
        return (
            f'<svg xmlns="{SVG_XMLNS}" viewBox="0 0 640 160" width="640" height="160">'
            '<rect width="640" height="160" rx="12" fill="#f8fafc" stroke="#e2e8f0"/>'
            '<text x="320" y="86" text-anchor="middle" font-size="14" fill="#475569">KPI / Summary Snapshot</text>'
            "</svg>"
        )
    sample = rows[:10]
    vals = [max(0.0, float(_to_number(r.get(y_field)) or 0.0)) for r in sample]
    max_val = max(vals) if vals and max(vals) > 0 else 1.0
    w, h = 680, 260
    pad_l, pad_b, pad_t = 48, 44, 24
    chart_h = h - pad_b - pad_t
    step = (w - pad_l - 24) / max(1, len(sample))
    bar_w = max(14.0, step * 0.62)
    bars: list[str] = [
        f'<svg xmlns="{SVG_XMLNS}" viewBox="0 0 {w} {h}" width="{w}" height="{h}">',
        f'<rect width="{w}" height="{h}" rx="12" fill="#f8fafc" stroke="#e2e8f0"/>',
    ]
    for idx, row in enumerate(sample):
        val = vals[idx]
        bh = (val / max_val) * chart_h
        x = pad_l + idx * step + (step - bar_w) / 2
        y = pad_t + chart_h - bh
        label = html.escape(str(row.get(x_field, ""))[:12], quote=True)
        bars.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{bar_w:.1f}" height="{bh:.1f}" rx="4" fill="#2563eb"/>')
        bars.append(
            f'<text x="{x + bar_w / 2:.1f}" y="{h - 18}" text-anchor="middle" font-size="11" fill="#334155">{label}</text>'
        )
    bars.append("</svg>")
    return "\n".join(bars)


def export_html_report(spec: dict[str, Any], raw_svg: Any = None, title_override: Any = None) -> str:
    title = html.escape(str(title_override or spec.get("title") or "Data Chart Report"), quote=True)
    subtitle = html.escape(str(spec.get("subtitle") or f"Group: {spec.get('groupId', 'default')}"), quote=True)
    ts = time.strftime("%Y-%m-%d %H:%M:%S UTC", time.gmtime(int(spec.get("updatedAt", now_ms())) / 1000))
    svg_block = _sanitize_svg_fragment(raw_svg) or _render_fallback_svg(spec)

    kpi_html_parts: list[str] = []
    for kpi in spec.get("kpiCards") or []:
        lbl = html.escape(str(kpi.get("label", "")), quote=True)
        val = html.escape(str(kpi.get("value", "")), quote=True)
        unit = html.escape(str(kpi.get("unit") or ""), quote=True)
        delta = html.escape(str(kpi.get("delta") or ""), quote=True)
        kpi_html_parts.append(
            f'<div class="kpi"><div class="kpi-label">{lbl}</div>'
            f'<div class="kpi-val">{val}{(" " + unit) if unit else ""}</div>'
            f'{f"<div class=kpi-delta>{delta}</div>" if delta else ""}</div>'
        )

    columns = spec.get("columns") or []
    rows = spec.get("dataRows") or []
    if not columns and rows and isinstance(rows[0], dict):
        columns = list(rows[0].keys())

    th_html = "".join(f"<th>{html.escape(str(c), quote=True)}</th>" for c in columns)
    tr_parts: list[str] = []
    for row in rows[:200]:
        tds = "".join(f"<td>{html.escape(str(row.get(c, '')), quote=True)}</td>" for c in columns)
        tr_parts.append(f"<tr>{tds}</tr>")

    return f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<style>
  body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; background: #f8fafc; color: #0f172a; margin: 0; padding: 24px; }}
  .wrap {{ max-width: 980px; margin: 0 auto; }}
  .card {{ background: #ffffff; border: 1px solid #e2e8f0; border-radius: 12px; padding: 20px; margin-bottom: 16px; }}
  h1 {{ margin: 0 0 6px; font-size: 20px; }}
  .meta {{ font-size: 13px; color: #64748b; }}
  .kpis {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 12px; margin-bottom: 16px; }}
  .kpi {{ background: #ffffff; border: 1px solid #e2e8f0; border-radius: 10px; padding: 12px 14px; }}
  .kpi-label {{ font-size: 12px; color: #64748b; }}
  .kpi-val {{ font-size: 18px; font-weight: 700; margin-top: 4px; }}
  .kpi-delta {{ font-size: 12px; color: #2563eb; margin-top: 2px; }}
  .svg-box {{ overflow-x: auto; text-align: center; }}
  .svg-box svg {{ max-width: 100%; height: auto; }}
  table {{ width: 100%; border-collapse: collapse; font-size: 13px; }}
  th, td {{ text-align: left; padding: 8px 10px; border-bottom: 1px solid #e2e8f0; }}
  th {{ background: #f1f5f9; font-weight: 600; }}
</style>
</head>
<body>
  <div class="wrap">
    <div class="card">
      <h1>{title}</h1>
      <div class="meta">{subtitle} · 生成于 {html.escape(ts, quote=True)}</div>
    </div>
    {f'<div class="kpis">{"".join(kpi_html_parts)}</div>' if kpi_html_parts else ''}
    <div class="card svg-box">{svg_block}</div>
    {f'<div class="card"><table><thead><tr>{th_html}</tr></thead><tbody>{"".join(tr_parts)}</tbody></table></div>' if columns else ''}
  </div>
</body>
</html>
"""


def op_save_png(group_id: str, data_dir: Path, params: dict[str, Any]) -> dict[str, Any]:
    ws_root = _lookup_workspace_binding(data_dir, group_id)
    if ws_root is None:
        return {"ok": False, "reason": "workspace_not_indexed_by_tool"}

    chart_id = validate_identifier(params.get("chartId") or params.get("id"), "chartId", max_len=64)
    data_url = params.get("dataUrl")
    if not isinstance(data_url, str) or not data_url.startswith("data:image/png;base64,"):
        raise ValidationError("`dataUrl` must be a PNG base64 data URL")

    b64_part = data_url[len("data:image/png;base64,"):].strip()
    if len(b64_part) > (MAX_PNG_BYTES * 4 // 3) + 16:
        raise ValidationError(f"PNG payload exceeds {MAX_PNG_BYTES} bytes limit")
    try:
        raw_bytes = base64.b64decode(b64_part, validate=True)
    except (binascii.Error, ValueError) as exc:
        raise ValidationError(f"invalid PNG base64 payload: {exc}") from exc

    if len(raw_bytes) > MAX_PNG_BYTES:
        raise ValidationError(f"PNG binary exceeds {MAX_PNG_BYTES} bytes limit")
    if not raw_bytes.startswith(PNG_MAGIC):
        raise ValidationError("decoded bytes do not match PNG magic header")

    target = TargetSpec(root=ws_root, rel_dirs=(".codync", "charts"), filename=f"{chart_id}.png", ensure_root=False)
    with _locked_target(target, create=True) as dir_fd:
        assert dir_fd is not None
        _atomic_write_bytes(dir_fd, target.filename, raw_bytes)
    return {
        "ok": True,
        "storage": "workspace",
        "relativePath": f".codync/charts/{chart_id}.png",
        "bytes": len(raw_bytes),
    }


CHART_CARD_RESOURCE_URI = "ui://data-charts/card.html"


def _format_tool_text_summary(tool_name: str, payload: dict[str, Any]) -> str:
    if tool_name == "chart_list":
        charts = payload.get("charts") or []
        storage = payload.get("storage") or "workspace"
        if not charts:
            return f"暂无已保存图表（存储: {storage}）。"
        names = ", ".join(
            f"{c.get('title') or c.get('id')} ({c.get('chartType') or 'bar'})"
            for c in charts[:5]
            if isinstance(c, dict)
        )
        extra = f" 等共 {len(charts)} 个图表" if len(charts) > 5 else f"（共 {len(charts)} 个图表）"
        return f"已读取图表列表（{storage}）：{names}{extra}。"

    chart = payload.get("chart") if isinstance(payload.get("chart"), dict) else {}
    title = chart.get("title") or payload.get("chartId") or "数据图表"
    chart_type = chart.get("chartType") or "bar"
    rel_path = payload.get("relativePath") or chart.get("relativePath") or ""
    kpis = payload.get("kpiCards") or chart.get("kpiCards") or []
    kpi_parts = []
    for k in kpis[:4]:
        if not isinstance(k, dict):
            continue
        unit = f" {k['unit']}" if k.get("unit") else ""
        kpi_parts.append(f"{k.get('label', '')}: {k.get('value', '')}{unit}")
    kpi_line = f" 关键指标: {' | '.join(kpi_parts)}。" if kpi_parts else ""
    if tool_name == "chart_from_csv":
        src_rows = payload.get("sourceRows")
        row_cnt = payload.get("rowCount")
        src_file = chart.get("sourceFile") or ""
        return (
            f"已生成图表「{title}」（{chart_type}，来源 {src_file}，原始 {src_rows} 行 → 聚合 {row_cnt} 组，"
            f"路径: {rel_path}）。{kpi_line}"
        ).strip()
    row_cnt = len(chart.get("dataRows") or [])
    return f"已保存图表「{title}」（{chart_type}，{row_cnt} 行，路径: {rel_path}）。{kpi_line}".strip()


def _attach_mcp_apps_envelope(tool_name: str, payload: dict[str, Any]) -> dict[str, Any]:
    summary = _format_tool_text_summary(tool_name, payload)
    structured = dict(payload)
    out = dict(payload)
    out["content"] = [{"type": "text", "text": summary}]
    out["structuredContent"] = structured
    out["_meta"] = {"ui": {"resourceUri": CHART_CARD_RESOURCE_URI}}
    return out


def handle_tool_invoke(params: dict[str, Any], data_dir: Path) -> dict[str, Any]:
    tool_name = params.get("name")
    arguments = params.get("arguments")
    if arguments is None:
        arguments = {}
    if not isinstance(arguments, dict):
        raise ValidationError("tool arguments must be a JSON object")
    context = params.get("context")
    if context is None:
        context = {}
    if not isinstance(context, dict):
        raise ValidationError("tool context must be a JSON object")

    group_id, ws_root, actor = _resolve_target_for_tool(arguments, context, data_dir)

    if tool_name == "chart_list":
        return _attach_mcp_apps_envelope("chart_list", op_chart_list(group_id, ws_root, data_dir))
    if tool_name == "chart_save_spec":
        return _attach_mcp_apps_envelope("chart_save_spec", op_chart_save_spec(group_id, ws_root, data_dir, arguments, actor))
    if tool_name == "chart_from_csv":
        return _attach_mcp_apps_envelope("chart_from_csv", op_chart_from_csv(group_id, ws_root, data_dir, arguments, actor))
    raise NotFoundError(f"unknown tool `{tool_name}`")


def handle_ui_call(params: dict[str, Any], data_dir: Path) -> dict[str, Any]:
    rpc_method = params.get("method")
    rpc_params = params.get("params")
    if rpc_params is None:
        rpc_params = {}
    if not isinstance(rpc_params, dict):
        raise ValidationError("ui/call params must be a JSON object")

    if rpc_method == "health.ping":
        return {"ok": True, "pluginId": "data-charts"}

    group_id, ws_root, actor = _resolve_target_for_ui(rpc_params, data_dir)

    if rpc_method == "chart.list":
        return op_chart_list(group_id, ws_root, data_dir)
    if rpc_method == "chart.get":
        return op_chart_get(group_id, ws_root, data_dir, rpc_params.get("id"))
    if rpc_method == "chart.saveSpec":
        return op_chart_save_spec(group_id, ws_root, data_dir, rpc_params, actor)
    if rpc_method == "chart.delete":
        return op_chart_delete(group_id, ws_root, data_dir, rpc_params.get("id"))
    if rpc_method == "chart.savePng":
        return op_save_png(group_id, data_dir, rpc_params)
    if rpc_method == "chart.exportHtml":
        raw_chart = rpc_params.get("chart")
        if isinstance(raw_chart, dict):
            spec = _normalize_chart_spec(raw_chart, group_id, actor)
        else:
            spec = op_chart_get(group_id, ws_root, data_dir, rpc_params.get("id"))["chart"]
        html_doc = export_html_report(spec, rpc_params.get("svg"), rpc_params.get("title"))
        return {
            "ok": True,
            "html": html_doc,
            "chartId": spec["id"],
            "title": spec["title"],
            "rowCount": len(spec.get("dataRows") or []),
            "kpiCards": spec.get("kpiCards") or [],
        }
    raise NotFoundError(f"unknown ui/call method `{rpc_method}`")


def reply(req_id: Any, result: Any = None, error: dict[str, Any] | None = None) -> None:
    if req_id is None:
        return
    msg: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id}
    if error is not None:
        msg["error"] = error
    else:
        msg["result"] = result
    sys.stdout.write(json.dumps(msg, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main() -> int:
    def handle_term(_signum, _frame):
        raise ShutdownRequested()

    signal.signal(signal.SIGTERM, handle_term)
    signal.signal(signal.SIGINT, handle_term)

    data_dir = get_data_dir()

    try:
        while True:
            raw = sys.stdin.readline()
            if not raw:
                break
            line = raw.strip()
            if not line:
                continue
            try:
                req = json.loads(line)
            except Exception as exc:
                reply(None, error={"code": -32700, "message": f"Parse error: {exc}"})
                continue

            if not isinstance(req, dict):
                reply(None, error={"code": -32600, "message": "Invalid Request"})
                continue

            req_id = req.get("id")
            method = req.get("method")
            params = req.get("params") or {}
            if not isinstance(params, dict):
                reply(req_id, error={"code": -32602, "message": "params must be an object"})
                continue

            try:
                if method == "initialize":
                    reply(req_id, {"ok": True, "pluginId": params.get("pluginId", "data-charts")})
                elif method == "ping":
                    reply(req_id, {"pong": True})
                elif method == "shutdown":
                    reply(req_id, {"ok": True})
                    break
                elif method == "tool/invoke":
                    reply(req_id, handle_tool_invoke(params, data_dir))
                elif method == "ui/call":
                    reply(req_id, handle_ui_call(params, data_dir))
                else:
                    reply(req_id, error={"code": -32601, "message": f"Method not found: {method}"})
            except ValidationError as exc:
                reply(req_id, error={"code": -32602, "message": str(exc)})
            except NotFoundError as exc:
                reply(req_id, error={"code": -32004, "message": str(exc)})
            except ShutdownRequested:
                break
            except Exception as exc:
                reply(req_id, error={"code": -32603, "message": f"Internal error: {exc}"})
    except ShutdownRequested:
        return 0
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
