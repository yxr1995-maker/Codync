#!/usr/bin/env python3
"""JSON-RPC 2.0 backend & lossless sidecar manager for the pdf-annotator L4 plugin."""
from __future__ import annotations

import errno
import fcntl
import hashlib
import html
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
KINDS = ("highlight", "note", "area")
COLORS = ("amber", "rose", "sky", "emerald")
STATUSES = ("open", "resolved")
MAX_QUOTE_LEN = 2000
MAX_COMMENT_LEN = 4000
MAX_REPLY_LEN = 2000
MAX_ANNOTATIONS = 1000
MAX_REPLIES = 200
MAX_RECTS_PER_ANN = 128
MAX_PDF_HASH_BYTES = 32 * 1024 * 1024

ID_RE = re.compile(r"^[a-zA-Z0-9._-]{1,128}$")
KV_KEY_RE = re.compile(r"^[a-zA-Z0-9._-]{1,64}$")
SENSITIVE_EXTS = (".pem", ".key", ".p12", ".pfx")

_PROCESS_LOCK = threading.Lock()
_NOFOLLOW_FLAGS = os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
_DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | _NOFOLLOW_FLAGS


class ValidationError(ValueError):
    """Raised when tool/RPC arguments violate schema or security constraints."""


class NotFoundError(LookupError):
    """Raised when a requested annotation or resource does not exist."""


class ShutdownRequested(Exception):
    """Raised on SIGTERM/SIGINT to break cleanly out of blocking stdin reads."""


class TargetSpec(NamedTuple):
    root: Path
    rel_dirs: tuple[str, ...]
    filename: str
    ensure_root: bool


def now_ms() -> int:
    return int(time.time() * 1000)


def get_data_dir() -> Path:
    raw = os.environ.get("CODYNC_PLUGIN_DATA_DIR")
    if raw and raw.strip():
        return Path(raw)
    return Path(__file__).resolve().parent.parent / "data"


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


def validate_pdf_rel_path(raw: Any) -> str:
    if not isinstance(raw, str):
        raise ValidationError("`relative_path` must be a non-empty string")
    path = raw.strip()
    if not path:
        raise ValidationError("`relative_path` must not be empty")
    if "\x00" in path:
        raise ValidationError("`relative_path` contains NUL byte")
    if "\\" in path:
        raise ValidationError("`relative_path` must use '/' separators")
    if path.startswith("/"):
        raise ValidationError(f"`relative_path` must be relative: {path!r}")
    if len(path) >= 2 and path[1] == ":" and path[0].isalpha():
        raise ValidationError(f"`relative_path` must not use drive prefix: {path!r}")

    parts: list[str] = []
    for seg in path.split("/"):
        if not seg or seg == ".":
            continue
        if seg == "..":
            raise ValidationError(f"`relative_path` escapes workspace root: {path!r}")
        if seg == ".git" or _is_sensitive_name(seg):
            raise ValidationError(f"`relative_path` references forbidden entry {seg!r}")
        parts.append(seg)
    if not parts:
        raise ValidationError(f"`relative_path` must point to a .pdf file: {path!r}")
    normalized = "/".join(parts)
    if not normalized.lower().endswith(".pdf"):
        raise ValidationError(f"`relative_path` must end with .pdf: {normalized!r}")
    return normalized


def safe_pdf_stem(rel_pdf_path: str) -> str:
    basename = rel_pdf_path.rsplit("/", 1)[-1]
    raw_stem = basename[:-4] if basename.lower().endswith(".pdf") else basename
    cleaned = re.sub(r"[^a-zA-Z0-9._-]+", "-", raw_stem).strip("._-")
    return (cleaned or "doc")[:48]


def sidecar_rel_path(rel_pdf_path: str) -> str:
    norm = validate_pdf_rel_path(rel_pdf_path)
    stem = safe_pdf_stem(norm)
    digest12 = hashlib.sha256(norm.encode("utf-8")).hexdigest()[:12]
    return f".codync/pdf-annotations/{stem}-{digest12}.annotations.json"


def review_report_rel_paths(rel_pdf_path: str) -> dict[str, str]:
    norm = validate_pdf_rel_path(rel_pdf_path)
    stem = safe_pdf_stem(norm)
    return {
        "markdown": f".codync/pdf-annotations/{stem}-review.md",
        "html": f".codync/pdf-annotations/{stem}-review.html",
    }


def kv_key_for_pdf(group_id: str, rel_pdf_path: str) -> str:
    material = f"{group_id}\0{rel_pdf_path}"
    digest24 = hashlib.sha256(material.encode("utf-8")).hexdigest()[:24]
    key = f"pdfann.{digest24}"
    if not KV_KEY_RE.match(key):
        raise ValidationError("failed to derive valid KV key")
    return key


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
    abs_p = Path(os.path.abspath(no_trailing))
    if abs_p.is_symlink():
        raise ValidationError("data_dir must not be a symlink")
    probe = abs_p
    suffix_parts: list[str] = []
    while not probe.exists():
        if probe.is_symlink():
            raise ValidationError(f"data_dir component must not be a symlink: {probe}")
        parent = probe.parent
        if parent == probe:
            break
        suffix_parts.append(probe.name)
        probe = parent
    if probe.is_symlink():
        raise ValidationError(f"data_dir component must not be a symlink: {probe}")
    canon_existing = Path(os.path.realpath(probe))
    for name in reversed(suffix_parts):
        canon_existing = canon_existing / name
    return canon_existing


def _open_pinned_root_fd(canonical_root: Path, create_missing: bool) -> int:
    if not canonical_root.is_absolute():
        raise ValidationError(f"root path must be absolute: {canonical_root}")
    parts = [seg for seg in canonical_root.parts if seg not in ("", "/")]
    cur_fd: int | None = os.open("/", _DIR_FLAGS)
    try:
        for seg in parts:
            if seg in (".", ".."):
                raise ValidationError(f"invalid root path component: {seg!r}")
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


def _atomic_write_text(dir_fd: int, filename: str, raw: str) -> None:
    _assert_safe_existing_entry(dir_fd, filename)
    tmp_name = f".tmp.{filename}.{os.getpid()}.{threading.get_ident()}.{uuid.uuid4().hex[:8]}"
    fd = os.open(tmp_name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | _NOFOLLOW_FLAGS, 0o600, dir_fd=dir_fd)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(raw)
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
    raw = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
    _atomic_write_text(dir_fd, filename, raw)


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


def _workspace_index_spec(data_dir: Path) -> TargetSpec:
    return TargetSpec(
        root=_canonicalize_data_dir(data_dir),
        rel_dirs=(),
        filename="workspace_index.json",
        ensure_root=True,
    )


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


def _compute_pdf_sha256_readonly(workspace_root: Path | None, rel_pdf_path: str) -> str | None:
    if workspace_root is None:
        return None
    parts = rel_pdf_path.split("/")
    spec = TargetSpec(
        root=workspace_root,
        rel_dirs=tuple(parts[:-1]),
        filename=parts[-1],
        ensure_root=False,
    )
    dir_fd = _open_pinned_parent_fd(spec, create=False)
    if dir_fd is None:
        return None
    try:
        _assert_safe_existing_entry(dir_fd, spec.filename)
        try:
            fd = os.open(
                spec.filename,
                os.O_RDONLY | _NOFOLLOW_FLAGS | getattr(os, "O_NONBLOCK", 0),
                dir_fd=dir_fd,
            )
        except FileNotFoundError:
            return None
        except OSError as exc:
            if exc.errno == errno.ELOOP:
                raise ValidationError(f"symlink PDF is not allowed: {rel_pdf_path!r}") from exc
            raise
        with os.fdopen(fd, "rb") as fh:
            st = os.fstat(fh.fileno())
            if not stat.S_ISREG(st.st_mode):
                raise ValidationError(f"target PDF is not a regular file: {rel_pdf_path!r}")
            if st.st_size > MAX_PDF_HASH_BYTES:
                return None
            hasher = hashlib.sha256()
            while True:
                chunk = fh.read(65536)
                if not chunk:
                    break
                hasher.update(chunk)
            return hasher.hexdigest()
    finally:
        os.close(dir_fd)


def _validate_rects(raw: Any) -> list[list[float]]:
    if raw is None:
        return [[0.08, 0.08, 0.02, 0.02]]
    if not isinstance(raw, list) or len(raw) == 0:
        raise ValidationError("`rects` must be a non-empty array of [x, y, w, h]")
    if len(raw) > MAX_RECTS_PER_ANN:
        raise ValidationError(f"`rects` must contain at most {MAX_RECTS_PER_ANN} rectangles")
    cleaned: list[list[float]] = []
    for item in raw:
        if not isinstance(item, (list, tuple)) or len(item) != 4:
            raise ValidationError("each rect in `rects` must be [x, y, w, h]")
        nums: list[float] = []
        for idx, val in enumerate(item):
            if isinstance(val, bool) or not isinstance(val, (int, float)):
                raise ValidationError("rect coordinates must be finite numbers")
            f = float(val)
            if not math.isfinite(f):
                raise ValidationError("rect coordinates must be finite numbers")
            if f < 0.0 or f > 1.0:
                raise ValidationError(f"rect coordinate[{idx}]={f} out of [0.0, 1.0]")
            nums.append(f)
        x, y, w, h = nums
        if w <= 0.0 or h <= 0.0:
            raise ValidationError("rect width and height must be > 0")
        if x + w > 1.0001 or y + h > 1.0001:
            raise ValidationError("rect exceeds normalized page bounds [0.0, 1.0]")
        w = min(w, max(0.0001, 1.0 - x)) if x < 1.0 else w
        h = min(h, max(0.0001, 1.0 - y)) if y < 1.0 else h
        cleaned.append([round(x, 6), round(y, 6), round(w, 6), round(h, 6)])
    return cleaned


def _validate_page(raw: Any) -> int:
    if isinstance(raw, bool) or not isinstance(raw, int) or raw < 1 or raw > 100_000:
        raise ValidationError("`page` must be an integer >= 1")
    return raw


def _validate_kind(raw: Any, default: str = "note") -> str:
    if raw is None:
        return default
    if not isinstance(raw, str) or raw not in KINDS:
        raise ValidationError(f"`kind` must be one of {list(KINDS)}")
    return raw


def _validate_color(raw: Any, default: str = "amber") -> str:
    if raw is None:
        return default
    if not isinstance(raw, str) or raw not in COLORS:
        raise ValidationError(f"`color` must be one of {list(COLORS)}")
    return raw


def _validate_status(raw: Any, default: str = "open") -> str:
    if raw is None:
        return default
    if not isinstance(raw, str) or raw not in STATUSES:
        raise ValidationError(f"`status` must be one of {list(STATUSES)}")
    return raw


def _validate_text_field(raw: Any, field: str, max_len: int, required: bool = False) -> str:
    if raw is None:
        if required:
            raise ValidationError(f"`{field}` is required")
        return ""
    if not isinstance(raw, str):
        raise ValidationError(f"`{field}` must be a string")
    text = raw.strip()
    if required and not text:
        raise ValidationError(f"`{field}` must not be empty")
    if len(text) > max_len:
        raise ValidationError(f"`{field}` exceeds max length of {max_len} characters")
    return text


def _normalize_reply(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValidationError("reply entry must be an object")
    rep_id = validate_identifier(raw.get("id") or f"rep-{uuid.uuid4().hex[:8]}", "reply.id", max_len=64)
    author = str(raw.get("author") or "bot").strip()[:128] or "bot"
    text = _validate_text_field(raw.get("text"), "reply.text", MAX_REPLY_LEN, required=True)
    created_at = raw.get("createdAt")
    if isinstance(created_at, bool) or not isinstance(created_at, int) or created_at < 0:
        created_at = now_ms()
    return {
        "id": rep_id,
        "author": author,
        "text": text,
        "createdAt": created_at,
    }


def _normalize_annotation(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValidationError("annotation entry must be an object")
    ann_id = validate_identifier(raw.get("id") or f"ann-{uuid.uuid4().hex[:8]}", "annotation.id", max_len=64)
    page = _validate_page(raw.get("page"))
    kind = _validate_kind(raw.get("kind"), default="note")
    rects = _validate_rects(raw.get("rects"))
    quote = _validate_text_field(raw.get("quote"), "quote", MAX_QUOTE_LEN, required=False)
    comment = _validate_text_field(raw.get("comment"), "comment", MAX_COMMENT_LEN, required=False)
    color = _validate_color(raw.get("color"), default="amber")
    author = str(raw.get("author") or "user").strip()[:128] or "user"
    status = _validate_status(raw.get("status"), default="open")
    created_at = raw.get("createdAt")
    if isinstance(created_at, bool) or not isinstance(created_at, int) or created_at < 0:
        created_at = now_ms()
    updated_at = raw.get("updatedAt")
    if isinstance(updated_at, bool) or not isinstance(updated_at, int) or updated_at < 0:
        updated_at = created_at
    replies: list[dict[str, Any]] = []
    if isinstance(raw.get("replies"), list):
        for r in raw["replies"][:MAX_REPLIES]:
            try:
                replies.append(_normalize_reply(r))
            except ValidationError:
                continue
    return {
        "id": ann_id,
        "page": page,
        "kind": kind,
        "rects": rects,
        "quote": quote,
        "comment": comment,
        "color": color,
        "author": author,
        "status": status,
        "createdAt": created_at,
        "updatedAt": updated_at,
        "replies": replies,
    }


def _default_sidecar(
    group_id: str,
    rel_pdf_path: str,
    pdf_sha256: str | None = None,
    page_count: int | None = None,
) -> dict[str, Any]:
    return {
        "schemaVersion": SCHEMA_VERSION,
        "groupId": group_id,
        "relativePath": rel_pdf_path,
        "sidecarPath": sidecar_rel_path(rel_pdf_path),
        "pdfSha256": pdf_sha256,
        "pageCount": page_count,
        "updatedAt": now_ms(),
        "updatedBy": "system",
        "annotations": [],
    }


def _normalize_sidecar(raw: Any, group_id: str, rel_pdf_path: str) -> dict[str, Any]:
    if not isinstance(raw, dict):
        return _default_sidecar(group_id, rel_pdf_path)
    annotations: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    for item in (raw.get("annotations") or [])[:MAX_ANNOTATIONS]:
        try:
            ann = _normalize_annotation(item)
        except ValidationError:
            continue
        if ann["id"] in seen_ids:
            continue
        seen_ids.add(ann["id"])
        annotations.append(ann)

    pdf_sha = raw.get("pdfSha256")
    if not isinstance(pdf_sha, str) or not re.fullmatch(r"[0-9a-f]{64}", pdf_sha):
        pdf_sha = None
    page_count = raw.get("pageCount")
    if isinstance(page_count, bool) or not isinstance(page_count, int) or page_count < 1:
        page_count = None
    updated_at = raw.get("updatedAt")
    if isinstance(updated_at, bool) or not isinstance(updated_at, int) or updated_at < 0:
        updated_at = now_ms()
    updated_by = str(raw.get("updatedBy") or "system").strip()[:128] or "system"
    return {
        "schemaVersion": SCHEMA_VERSION,
        "groupId": str(raw.get("groupId") or group_id),
        "relativePath": rel_pdf_path,
        "sidecarPath": sidecar_rel_path(rel_pdf_path),
        "pdfSha256": pdf_sha,
        "pageCount": page_count,
        "updatedAt": updated_at,
        "updatedBy": updated_by,
        "annotations": annotations,
    }


def _counts_for_sidecar(sidecar: dict[str, Any]) -> dict[str, int]:
    anns = sidecar.get("annotations") or []
    open_count = sum(1 for a in anns if a.get("status") == "open")
    resolved_count = sum(1 for a in anns if a.get("status") == "resolved")
    return {
        "total": len(anns),
        "openCount": open_count,
        "resolvedCount": resolved_count,
    }


def _resolve_target_spec(
    group_id: str,
    rel_pdf_path: str,
    workspace_root: Path | None,
    data_dir: Path | None = None,
) -> tuple[str, TargetSpec]:
    if workspace_root is not None:
        sc_rel = sidecar_rel_path(rel_pdf_path)
        parts = sc_rel.split("/")
        return (
            "workspace",
            TargetSpec(
                root=workspace_root,
                rel_dirs=tuple(parts[:-1]),
                filename=parts[-1],
                ensure_root=False,
            ),
        )
    canon_data = _canonicalize_data_dir(data_dir or get_data_dir())
    key = kv_key_for_pdf(group_id, rel_pdf_path)
    return (
        "kv",
        TargetSpec(
            root=canon_data,
            rel_dirs=("kv",),
            filename=f"{key}.json",
            ensure_root=True,
        ),
    )


def _resolve_context_for_tool(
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
        arguments.get("author")
        or arguments.get("updated_by")
        or arguments.get("updatedBy")
        or ctx_bot
        or ctx_group
        or "bot"
    ).strip()[:128] or "bot"
    return group_id, ws_root, actor


def _resolve_context_for_ui(params: dict[str, Any], data_dir: Path) -> tuple[str, Path | None, str]:
    raw_group = params.get("groupId") or params.get("group_id") or params.get("botId") or "default"
    group_id = validate_identifier(raw_group, "groupId")
    ws_root = _lookup_workspace_binding(data_dir, group_id)
    actor = str(params.get("author") or params.get("updatedBy") or "user").strip()[:128] or "user"
    return group_id, ws_root, actor


def _filter_annotations(
    annotations: list[dict[str, Any]],
    status: str | None = None,
    page: int | None = None,
) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    for ann in annotations:
        if status and status != "all" and ann.get("status") != status:
            continue
        if page is not None and ann.get("page") != page:
            continue
        out.append(ann)
    out.sort(key=lambda a: (a.get("page", 1), a.get("createdAt", 0), a.get("id", "")))
    return out


def _summarize_sidecar(sidecar: dict[str, Any], storage: str) -> dict[str, Any]:
    counts = _counts_for_sidecar(sidecar)
    return {
        "relativePath": sidecar["relativePath"],
        "sidecarPath": sidecar["sidecarPath"],
        "storage": storage,
        "pageCount": sidecar.get("pageCount"),
        "pdfSha256": sidecar.get("pdfSha256"),
        "updatedAt": sidecar.get("updatedAt"),
        "updatedBy": sidecar.get("updatedBy"),
        **counts,
    }


def _list_all_sidecars(
    group_id: str,
    workspace_root: Path | None,
    data_dir: Path | None = None,
) -> tuple[str, list[dict[str, Any]]]:
    summaries: list[dict[str, Any]] = []
    if workspace_root is not None:
        spec = TargetSpec(
            root=workspace_root,
            rel_dirs=(".codync", "pdf-annotations"),
            filename="__dir__",
            ensure_root=False,
        )
        dir_fd = _open_pinned_parent_fd(spec, create=False)
        if dir_fd is None:
            return ("workspace", [])
        try:
            for name in sorted(os.listdir(dir_fd)):
                if not name.endswith(".annotations.json") or name.startswith("."):
                    continue
                try:
                    raw = _read_json_or_none(dir_fd, name)
                except (ValidationError, json.JSONDecodeError):
                    continue
                if not isinstance(raw, dict) or not isinstance(raw.get("relativePath"), str):
                    continue
                try:
                    rel_pdf = validate_pdf_rel_path(raw["relativePath"])
                except ValidationError:
                    continue
                sc = _normalize_sidecar(raw, group_id, rel_pdf)
                summaries.append(_summarize_sidecar(sc, "workspace"))
        finally:
            os.close(dir_fd)
        summaries.sort(key=lambda s: (-(s.get("updatedAt") or 0), s["relativePath"]))
        return ("workspace", summaries)

    canon_data = _canonicalize_data_dir(data_dir or get_data_dir())
    spec = TargetSpec(root=canon_data, rel_dirs=("kv",), filename="__dir__", ensure_root=False)
    dir_fd = _open_pinned_parent_fd(spec, create=False)
    if dir_fd is None:
        return ("kv", [])
    try:
        for name in sorted(os.listdir(dir_fd)):
            if not name.startswith("pdfann.") or not name.endswith(".json"):
                continue
            try:
                raw = _read_json_or_none(dir_fd, name)
            except (ValidationError, json.JSONDecodeError):
                continue
            if not isinstance(raw, dict) or raw.get("groupId") != group_id:
                continue
            if not isinstance(raw.get("relativePath"), str):
                continue
            try:
                rel_pdf = validate_pdf_rel_path(raw["relativePath"])
            except ValidationError:
                continue
            sc = _normalize_sidecar(raw, group_id, rel_pdf)
            summaries.append(_summarize_sidecar(sc, "kv"))
    finally:
        os.close(dir_fd)
    summaries.sort(key=lambda s: (-(s.get("updatedAt") or 0), s["relativePath"]))
    return ("kv", summaries)


def op_list_annotations(
    group_id: str,
    workspace_root: Path | None,
    params: dict[str, Any],
    data_dir: Path | None = None,
) -> dict[str, Any]:
    raw_rel = params.get("relative_path") if "relative_path" in params else params.get("relativePath")
    if raw_rel is None or (isinstance(raw_rel, str) and not raw_rel.strip()):
        storage, documents = _list_all_sidecars(group_id, workspace_root, data_dir=data_dir)
        return {
            "ok": True,
            "groupId": group_id,
            "storage": storage,
            "documents": documents,
        }

    rel_pdf = validate_pdf_rel_path(raw_rel)
    raw_status = params.get("status")
    status_filter: str | None = None
    if raw_status is not None:
        if raw_status not in ("all", "open", "resolved"):
            raise ValidationError("`status` must be one of ['all', 'open', 'resolved']")
        status_filter = raw_status

    raw_page = params.get("page")
    page_filter: int | None = None
    if raw_page is not None:
        page_filter = _validate_page(raw_page)

    storage, spec = _resolve_target_spec(group_id, rel_pdf, workspace_root, data_dir=data_dir)
    with _locked_target(spec, create=False) as dir_fd:
        raw_sc = _read_json_or_none(dir_fd, spec.filename)
    sidecar = _normalize_sidecar(raw_sc, group_id, rel_pdf)
    filtered = _filter_annotations(sidecar["annotations"], status=status_filter, page=page_filter)
    counts = _counts_for_sidecar(sidecar)
    return {
        "ok": True,
        "groupId": group_id,
        "storage": storage,
        "sidecar": sidecar,
        "annotations": filtered,
        **counts,
    }


def op_add_annotation(
    group_id: str,
    workspace_root: Path | None,
    params: dict[str, Any],
    actor: str,
    data_dir: Path | None = None,
) -> dict[str, Any]:
    raw_rel = params.get("relative_path") if "relative_path" in params else params.get("relativePath")
    rel_pdf = validate_pdf_rel_path(raw_rel)
    page = _validate_page(params.get("page"))
    kind = _validate_kind(params.get("kind"), default="note")
    rects = _validate_rects(params.get("rects"))
    quote = _validate_text_field(params.get("quote"), "quote", MAX_QUOTE_LEN, required=False)
    comment = _validate_text_field(params.get("comment"), "comment", MAX_COMMENT_LEN, required=True)
    color = _validate_color(params.get("color"), default="amber")

    raw_page_count = params.get("page_count") if "page_count" in params else params.get("pageCount")
    page_count: int | None = None
    if raw_page_count is not None:
        page_count = _validate_page(raw_page_count)

    pdf_sha256 = _compute_pdf_sha256_readonly(workspace_root, rel_pdf)
    storage, spec = _resolve_target_spec(group_id, rel_pdf, workspace_root, data_dir=data_dir)
    ts = now_ms()
    new_ann = {
        "id": f"ann-{uuid.uuid4().hex[:8]}",
        "page": page,
        "kind": kind,
        "rects": rects,
        "quote": quote,
        "comment": comment,
        "color": color,
        "author": actor,
        "status": "open",
        "createdAt": ts,
        "updatedAt": ts,
        "replies": [],
    }

    with _locked_target(spec, create=True) as dir_fd:
        assert dir_fd is not None
        raw_sc = _read_json_or_none(dir_fd, spec.filename)
        sidecar = _normalize_sidecar(raw_sc, group_id, rel_pdf)
        if len(sidecar["annotations"]) >= MAX_ANNOTATIONS:
            raise ValidationError(f"annotation limit reached ({MAX_ANNOTATIONS} per document)")
        if pdf_sha256 is not None:
            sidecar["pdfSha256"] = pdf_sha256
        if page_count is not None:
            sidecar["pageCount"] = page_count
        sidecar["annotations"].append(new_ann)
        sidecar["updatedAt"] = ts
        sidecar["updatedBy"] = actor
        _atomic_write_json(dir_fd, spec.filename, sidecar)

    counts = _counts_for_sidecar(sidecar)
    return {
        "ok": True,
        "groupId": group_id,
        "storage": storage,
        "sidecarPath": sidecar["sidecarPath"],
        "annotation": new_ann,
        "sidecar": sidecar,
        **counts,
    }


def op_resolve_annotation(
    group_id: str,
    workspace_root: Path | None,
    params: dict[str, Any],
    actor: str,
    data_dir: Path | None = None,
) -> dict[str, Any]:
    raw_rel = params.get("relative_path") if "relative_path" in params else params.get("relativePath")
    rel_pdf = validate_pdf_rel_path(raw_rel)
    ann_id = validate_identifier(params.get("id"), "id", max_len=64)
    target_status = _validate_status(params.get("status"), default="resolved")
    reply_text = _validate_text_field(params.get("reply"), "reply", MAX_REPLY_LEN, required=False)

    storage, spec = _resolve_target_spec(group_id, rel_pdf, workspace_root, data_dir=data_dir)
    ts = now_ms()
    updated_ann: dict[str, Any] | None = None
    with _locked_target(spec, create=False) as dir_fd:
        raw_sc = _read_json_or_none(dir_fd, spec.filename)
        if raw_sc is None:
            raise NotFoundError(f"sidecar not found for {rel_pdf!r}")
        sidecar = _normalize_sidecar(raw_sc, group_id, rel_pdf)
        for ann in sidecar["annotations"]:
            if ann["id"] == ann_id:
                ann["status"] = target_status
                ann["updatedAt"] = ts
                if reply_text:
                    if len(ann["replies"]) >= MAX_REPLIES:
                        raise ValidationError(f"reply limit reached ({MAX_REPLIES} per annotation)")
                    ann["replies"].append(
                        {
                            "id": f"rep-{uuid.uuid4().hex[:8]}",
                            "author": actor,
                            "text": reply_text,
                            "createdAt": ts,
                        }
                    )
                updated_ann = ann
                break
        if updated_ann is None:
            raise NotFoundError(f"annotation not found: {ann_id!r}")
        sidecar["updatedAt"] = ts
        sidecar["updatedBy"] = actor
        assert dir_fd is not None
        _atomic_write_json(dir_fd, spec.filename, sidecar)

    counts = _counts_for_sidecar(sidecar)
    return {
        "ok": True,
        "groupId": group_id,
        "storage": storage,
        "sidecarPath": sidecar["sidecarPath"],
        "annotation": updated_ann,
        "sidecar": sidecar,
        **counts,
    }


def op_delete_annotation(
    group_id: str,
    workspace_root: Path | None,
    params: dict[str, Any],
    actor: str,
    data_dir: Path | None = None,
) -> dict[str, Any]:
    raw_rel = params.get("relative_path") if "relative_path" in params else params.get("relativePath")
    rel_pdf = validate_pdf_rel_path(raw_rel)
    ann_id = validate_identifier(params.get("id"), "id", max_len=64)

    storage, spec = _resolve_target_spec(group_id, rel_pdf, workspace_root, data_dir=data_dir)
    ts = now_ms()
    with _locked_target(spec, create=False) as dir_fd:
        raw_sc = _read_json_or_none(dir_fd, spec.filename)
        if raw_sc is None:
            raise NotFoundError(f"sidecar not found for {rel_pdf!r}")
        sidecar = _normalize_sidecar(raw_sc, group_id, rel_pdf)
        before = len(sidecar["annotations"])
        sidecar["annotations"] = [a for a in sidecar["annotations"] if a["id"] != ann_id]
        if len(sidecar["annotations"]) == before:
            raise NotFoundError(f"annotation not found: {ann_id!r}")
        sidecar["updatedAt"] = ts
        sidecar["updatedBy"] = actor
        assert dir_fd is not None
        _atomic_write_json(dir_fd, spec.filename, sidecar)

    counts = _counts_for_sidecar(sidecar)
    return {
        "ok": True,
        "groupId": group_id,
        "storage": storage,
        "deletedId": ann_id,
        "sidecar": sidecar,
        **counts,
    }


def render_markdown_report(sidecar: dict[str, Any]) -> str:
    counts = _counts_for_sidecar(sidecar)
    lines = [
        f"# PDF 批注审阅报告 — {sidecar['relativePath']}",
        "",
        f"- **群组/Bot**: `{sidecar['groupId']}`",
        f"- **Sidecar**: `{sidecar['sidecarPath']}`",
        f"- **总批注数**: {counts['total']}（未解决: {counts['openCount']} / 已解决: {counts['resolvedCount']}）",
    ]
    if sidecar.get("pageCount"):
        lines.append(f"- **总页数**: {sidecar['pageCount']}")
    if sidecar.get("pdfSha256"):
        lines.append(f"- **原 PDF SHA-256**: `{sidecar['pdfSha256']}`")
    lines.append("")

    sorted_anns = _filter_annotations(sidecar.get("annotations") or [])
    if not sorted_anns:
        lines.append("_暂无批注记录。_")
        lines.append("")
        return "\n".join(lines)

    for ann in sorted_anns:
        badge = "🟢 已解决" if ann["status"] == "resolved" else "🟡 未解决"
        lines.append(f"## 第 {ann['page']} 页 · `{ann['id']}` · {badge} ({ann['kind']})")
        lines.append("")
        lines.append(f"- **作者**: `{ann['author']}` · **颜色**: `{ann['color']}`")
        if ann.get("quote"):
            quote_clean = ann["quote"].replace("\n", " ")
            lines.append("")
            lines.append(f"> {quote_clean}")
        if ann.get("comment"):
            lines.append("")
            lines.append(ann["comment"])
        if ann.get("replies"):
            lines.append("")
            lines.append("**回复线程：**")
            for rep in ann["replies"]:
                lines.append(f"- `{rep['author']}`: {rep['text']}")
        lines.append("")
    return "\n".join(lines)


def render_html_report(sidecar: dict[str, Any]) -> str:
    counts = _counts_for_sidecar(sidecar)
    rel_esc = html.escape(sidecar["relativePath"])
    group_esc = html.escape(sidecar["groupId"])
    sidecar_esc = html.escape(sidecar["sidecarPath"])
    sha_esc = html.escape(sidecar.get("pdfSha256") or "未计算")

    cards_html: list[str] = []
    for ann in _filter_annotations(sidecar.get("annotations") or []):
        status_cls = "resolved" if ann["status"] == "resolved" else "open"
        status_label = "已解决" if ann["status"] == "resolved" else "未解决"
        quote_block = (
            f'<blockquote>{html.escape(ann["quote"])}</blockquote>'
            if ann.get("quote")
            else ""
        )
        replies_block = ""
        if ann.get("replies"):
            rep_items = "".join(
                f'<li><span class="rep-author">{html.escape(r["author"])}</span>: {html.escape(r["text"])}</li>'
                for r in ann["replies"]
            )
            replies_block = f'<ul class="replies">{rep_items}</ul>'
        cards_html.append(
            f'<article class="card status-{status_cls}" data-color="{html.escape(ann["color"])}">'
            f'<header class="card-head">'
            f'<span class="page-pill">第 {int(ann["page"])} 页</span>'
            f'<span class="kind-pill">{html.escape(ann["kind"])}</span>'
            f'<span class="status-pill {status_cls}">{status_label}</span>'
            f'<code class="ann-id">{html.escape(ann["id"])}</code>'
            f'<span class="author">作者: {html.escape(ann["author"])}</span>'
            f"</header>"
            f"{quote_block}"
            f'<p class="comment">{html.escape(ann.get("comment") or "")}</p>'
            f"{replies_block}"
            f"</article>"
        )

    body_content = "\n".join(cards_html) if cards_html else '<p class="empty">暂无批注记录。</p>'
    return f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>PDF 批注审阅报告 — {rel_esc}</title>
  <style>
    :root {{ color-scheme: light dark; --bg:#f8fafc; --fg:#0f172a; --card:#ffffff; --border:#e2e8f0; --muted:#475569; --open:#b45309; --open-bg:#fef3c7; --res:#047857; --res-bg:#d1fae5; }}
    @media (prefers-color-scheme: dark) {{
      :root {{ --bg:#0b1120; --fg:#e2e8f0; --card:#111827; --border:#1f2937; --muted:#94a3b8; --open:#fbbf24; --open-bg:#451a03; --res:#34d399; --res-bg:#064e3b; }}
    }}
    * {{ box-sizing: border-box; }}
    body {{ margin:0; padding:24px; font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif; background:var(--bg); color:var(--fg); line-height:1.55; }}
    .wrap {{ max-width:920px; margin:0 auto; }}
    .summary {{ background:var(--card); border:1px solid var(--border); border-radius:12px; padding:18px 20px; margin-bottom:20px; }}
    .summary h1 {{ margin:0 0 10px; font-size:20px; word-break:break-all; }}
    .meta {{ display:flex; flex-wrap:wrap; gap:12px; font-size:13px; color:var(--muted); }}
    .card {{ background:var(--card); border:1px solid var(--border); border-radius:10px; padding:14px 16px; margin-bottom:12px; }}
    .card-head {{ display:flex; flex-wrap:wrap; align-items:center; gap:8px; margin-bottom:10px; font-size:12px; }}
    .page-pill {{ background:#e0f2fe; color:#0369a1; padding:2px 8px; border-radius:999px; font-weight:600; }}
    .kind-pill {{ background:var(--border); padding:2px 8px; border-radius:999px; }}
    .status-pill.open {{ background:var(--open-bg); color:var(--open); padding:2px 8px; border-radius:999px; font-weight:600; }}
    .status-pill.resolved {{ background:var(--res-bg); color:var(--res); padding:2px 8px; border-radius:999px; font-weight:600; }}
    .ann-id {{ font-size:12px; color:var(--muted); }}
    .author {{ margin-left:auto; color:var(--muted); }}
    blockquote {{ margin:0 0 10px; padding:8px 12px; border-left:3px solid #f59e0b; background:rgba(245,158,11,0.08); border-radius:4px; white-space:pre-wrap; }}
    .comment {{ margin:0; white-space:pre-wrap; }}
    .replies {{ margin:10px 0 0; padding-left:18px; color:var(--muted); font-size:13px; }}
    .rep-author {{ font-weight:600; color:var(--fg); }}
    .empty {{ text-align:center; color:var(--muted); padding:32px; }}
  </style>
</head>
<body>
  <div class="wrap">
    <section class="summary">
      <h1>PDF 批注审阅报告 — {rel_esc}</h1>
      <div class="meta">
        <span>群组/Bot: <code>{group_esc}</code></span>
        <span>总批注: <strong>{counts['total']}</strong></span>
        <span>未解决: <strong>{counts['openCount']}</strong></span>
        <span>已解决: <strong>{counts['resolvedCount']}</strong></span>
        <span>Sidecar: <code>{sidecar_esc}</code></span>
        <span>PDF SHA-256: <code>{sha_esc}</code></span>
      </div>
    </section>
    {body_content}
  </div>
</body>
</html>
"""


def op_export_report(
    params: dict[str, Any],
    fmt: str,
    data_dir: Path,
) -> dict[str, Any]:
    raw_sidecar = params.get("sidecar")
    workspace_root: Path | None = None
    if isinstance(raw_sidecar, dict):
        rel_pdf = validate_pdf_rel_path(raw_sidecar.get("relativePath") or params.get("relativePath") or params.get("relative_path"))
        group_id = validate_identifier(raw_sidecar.get("groupId") or params.get("groupId") or params.get("group_id") or "default", "groupId")
        sidecar = _normalize_sidecar(raw_sidecar, group_id, rel_pdf)
    else:
        group_id, workspace_root, _ = _resolve_context_for_ui(params, data_dir)
        sidecar = op_list_annotations(group_id, workspace_root, params, data_dir=data_dir)["sidecar"]

    report_paths = review_report_rel_paths(sidecar["relativePath"])
    content = render_html_report(sidecar) if fmt == "html" else render_markdown_report(sidecar)
    rel_out = report_paths["html"] if fmt == "html" else report_paths["markdown"]
    out: dict[str, Any] = {
        "ok": True,
        "format": fmt,
        "relativePath": rel_out,
        "content": content,
        "written": False,
    }
    if workspace_root is not None and params.get("write_to_workspace", params.get("writeToWorkspace")):
        parts = rel_out.split("/")
        spec = TargetSpec(root=workspace_root, rel_dirs=tuple(parts[:-1]), filename=parts[-1], ensure_root=False)
        with _locked_target(spec, create=True) as dir_fd:
            assert dir_fd is not None
            _atomic_write_text(dir_fd, spec.filename, content)
        out["written"] = True
    return out


def handle_tool_invoke(params: dict[str, Any], data_dir: Path) -> dict[str, Any]:
    name = params.get("name")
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

    group_id, ws_root, actor = _resolve_context_for_tool(arguments, context, data_dir)
    if name == "pdf_list_annotations":
        return op_list_annotations(group_id, ws_root, arguments, data_dir=data_dir)
    if name == "pdf_add_annotation":
        return op_add_annotation(group_id, ws_root, arguments, actor, data_dir=data_dir)
    if name == "pdf_resolve_annotation":
        return op_resolve_annotation(group_id, ws_root, arguments, actor, data_dir=data_dir)
    raise NotFoundError(f"unknown tool `{name}`")


def handle_ui_call(params: dict[str, Any], data_dir: Path) -> dict[str, Any]:
    rpc_method = params.get("method")
    rpc_params = params.get("params") or {}
    if not isinstance(rpc_params, dict):
        raise ValidationError("ui/call params must be a JSON object")

    if rpc_method == "health.ping":
        return {"ok": True, "pluginId": "pdf-annotator"}
    if rpc_method == "pdf.exportMarkdown":
        return op_export_report(rpc_params, fmt="markdown", data_dir=data_dir)
    if rpc_method == "pdf.exportHtml":
        return op_export_report(rpc_params, fmt="html", data_dir=data_dir)

    group_id, ws_root, actor = _resolve_context_for_ui(rpc_params, data_dir)
    if rpc_method == "pdf.listSidecars":
        return op_list_annotations(group_id, ws_root, rpc_params, data_dir=data_dir)
    if rpc_method == "pdf.getSidecar":
        if not (rpc_params.get("relative_path") or rpc_params.get("relativePath")):
            raise ValidationError("`relativePath` is required")
        return op_list_annotations(group_id, ws_root, rpc_params, data_dir=data_dir)
    if rpc_method == "pdf.addAnnotation":
        return op_add_annotation(group_id, ws_root, rpc_params, actor, data_dir=data_dir)
    if rpc_method == "pdf.resolveAnnotation":
        return op_resolve_annotation(group_id, ws_root, rpc_params, actor, data_dir=data_dir)
    if rpc_method == "pdf.deleteAnnotation":
        return op_delete_annotation(group_id, ws_root, rpc_params, actor, data_dir=data_dir)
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
    def handle_term(_signum: int, _frame: Any) -> None:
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
                    reply(req_id, {"ok": True, "pluginId": params.get("pluginId", "pdf-annotator")})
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
            except Exception as exc:
                reply(req_id, error={"code": -32000, "message": str(exc)})
    except ShutdownRequested:
        return 0
    return 0


if __name__ == "__main__":
    sys.exit(main())
