#!/usr/bin/env python3
"""JSON-RPC 2.0 backend & SSOT manager for the project-blackboard L4 plugin."""
from __future__ import annotations

import errno
import fcntl
import hashlib
import html
import json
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
COLUMNS = ("todo", "in_progress", "blocked_waiting_user", "done")
COLUMN_LABELS = {
    "todo": "待办 To Do",
    "in_progress": "进行中 In Progress",
    "blocked_waiting_user": "等你拍板 Blocked",
    "done": "已交付 Done",
}

ID_RE = re.compile(r"^[a-zA-Z0-9._-]{1,128}$")
KV_KEY_RE = re.compile(r"^[a-zA-Z0-9._-]{1,64}$")
SENSITIVE_EXTS = (".pem", ".key", ".p12", ".pfx")

_PROCESS_LOCK = threading.Lock()


class ValidationError(ValueError):
    """Raised when tool/RPC arguments violate schema or security constraints."""


class NotFoundError(LookupError):
    """Raised when a requested card or resource does not exist."""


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


def validate_column(raw: Any) -> str:
    if not isinstance(raw, str) or raw not in COLUMNS:
        raise ValidationError(f"`column` must be one of {list(COLUMNS)}")
    return raw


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


def validate_rel_artifact_path(raw: Any) -> str:
    if not isinstance(raw, str):
        raise ValidationError("each artifact path must be a string")
    path = raw.strip()
    if not path:
        raise ValidationError("artifact path must not be empty")
    if "\x00" in path:
        raise ValidationError("artifact path contains NUL byte")
    if "\\" in path:
        raise ValidationError("artifact path must use '/' separators")
    if path.startswith("/"):
        raise ValidationError(f"artifact path must be relative: {path!r}")
    if len(path) >= 2 and path[1] == ":" and path[0].isalpha():
        raise ValidationError(f"artifact path must not use drive prefix: {path!r}")
    parts: list[str] = []
    for seg in path.split("/"):
        if not seg or seg == ".":
            continue
        if seg == "..":
            raise ValidationError(f"artifact path escapes workspace root: {path!r}")
        if seg == ".git" or _is_sensitive_name(seg):
            raise ValidationError(f"artifact path references forbidden sensitive entry {seg!r}")
        parts.append(seg)
    if not parts:
        raise ValidationError(f"artifact path must point to a file: {path!r}")
    return "/".join(parts)


def validate_artifacts(raw: Any) -> list[str]:
    if raw is None:
        return []
    if not isinstance(raw, list):
        raise ValidationError("`artifacts` must be an array of relative file paths")
    seen: set[str] = set()
    cleaned: list[str] = []
    for item in raw:
        rel = validate_rel_artifact_path(item)
        if rel not in seen:
            seen.add(rel)
            cleaned.append(rel)
    return cleaned


def kv_key_for_group(group_id: str) -> str:
    candidate = f"board.{group_id}"
    if KV_KEY_RE.match(candidate) and ".." not in candidate:
        return candidate
    digest = hashlib.sha256(group_id.encode("utf-8")).hexdigest()[:24]
    return f"board.{digest}"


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
                # Create new lock entries without O_NOFOLLOW: an O_CREAT
                # openat(O_NOFOLLOW) racing with concurrent directory-entry
                # churn can spuriously fail with ENOENT on macOS/APFS. The
                # existing entry is checked above, and re-checked below
                # before falling back to opening it with O_NOFOLLOW|O_NONBLOCK.
                try:
                    lock_fd = os.open(
                        lock_name,
                        os.O_CREAT | os.O_EXCL | os.O_RDWR | getattr(os, "O_CLOEXEC", 0),
                        0o600,
                        dir_fd=dir_fd,
                    )
                except FileExistsError:
                    _assert_safe_existing_entry(dir_fd, lock_name)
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


def _atomic_write_json(dir_fd: int, filename: str, payload: Any) -> None:
    _assert_safe_existing_entry(dir_fd, filename)
    tmp_name = f".tmp.{filename}.{os.getpid()}.{threading.get_ident()}.{uuid.uuid4().hex[:8]}"
    raw = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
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


def _default_board(group_id: str) -> dict[str, Any]:
    return {
        "schemaVersion": SCHEMA_VERSION,
        "groupId": group_id,
        "goal": "",
        "updatedAt": now_ms(),
        "updatedBy": "system",
        "cards": [],
    }


def _normalize_card(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValidationError("card entry must be a JSON object")
    card_id = validate_identifier(raw.get("id"), "card.id", max_len=64)
    title = str(raw.get("title") or "").strip() or card_id
    col = raw.get("column")
    column = col if col in COLUMNS else "todo"
    owner_bot_id = raw.get("ownerBotId")
    if owner_bot_id is not None:
        owner_bot_id = str(owner_bot_id).strip() or None
    owner_name = raw.get("ownerName")
    if owner_name is not None:
        owner_name = str(owner_name).strip() or None
    summary = str(raw.get("summary") or "")
    blocker = raw.get("blocker")
    if blocker is not None:
        blocker = str(blocker).strip() or None
    artifacts_raw = raw.get("artifacts")
    artifacts: list[str] = []
    if isinstance(artifacts_raw, list):
        for item in artifacts_raw:
            try:
                artifacts.append(validate_rel_artifact_path(item))
            except ValidationError:
                continue
    updated_at = raw.get("updatedAt")
    if not isinstance(updated_at, int) or updated_at < 0:
        updated_at = now_ms()
    return {
        "id": card_id,
        "title": title,
        "column": column,
        "ownerBotId": owner_bot_id,
        "ownerName": owner_name,
        "summary": summary,
        "blocker": blocker,
        "artifacts": artifacts,
        "updatedAt": updated_at,
    }


def _normalize_board(raw: Any, group_id: str) -> dict[str, Any]:
    if not isinstance(raw, dict):
        return _default_board(group_id)
    cards_out: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    for item in raw.get("cards") or []:
        try:
            card = _normalize_card(item)
        except ValidationError:
            continue
        if card["id"] in seen_ids:
            continue
        seen_ids.add(card["id"])
        cards_out.append(card)
    updated_at = raw.get("updatedAt")
    if not isinstance(updated_at, int) or updated_at < 0:
        updated_at = now_ms()
    return {
        "schemaVersion": SCHEMA_VERSION,
        "groupId": str(raw.get("groupId") or group_id),
        "goal": str(raw.get("goal") or ""),
        "updatedAt": updated_at,
        "updatedBy": str(raw.get("updatedBy") or "system"),
        "cards": cards_out,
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


def _resolve_board_location(
    group_id: str,
    workspace_root: Path | None,
    data_dir: Path,
) -> tuple[TargetSpec, str, str]:
    """Returns `(target_spec, storage_kind, display_path)`."""
    if workspace_root is not None:
        spec = TargetSpec(root=workspace_root, rel_dirs=(".codync",), filename="blackboard.json", ensure_root=False)
        return spec, "workspace", ".codync/blackboard.json"
    key = kv_key_for_group(group_id)
    spec = TargetSpec(root=_canonicalize_data_dir(data_dir), rel_dirs=("kv",), filename=f"{key}.json", ensure_root=True)
    return spec, "kv", key


def _resolve_target_for_tool(
    arguments: dict[str, Any],
    context: dict[str, Any],
    data_dir: Path,
) -> tuple[str, TargetSpec, str, str, str]:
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

    target, storage_kind, display_path = _resolve_board_location(group_id, ws_root, data_dir)
    default_actor = str(
        arguments.get("updated_by")
        or arguments.get("updatedBy")
        or ctx_bot
        or ctx_group
        or "bot"
    ).strip() or "bot"
    return group_id, target, storage_kind, display_path, default_actor


def _resolve_target_for_ui(params: dict[str, Any], data_dir: Path) -> tuple[str, TargetSpec, str, str, str]:
    raw_group = params.get("groupId") or params.get("group_id") or params.get("botId") or "default"
    group_id = validate_identifier(raw_group, "groupId")
    ws_root = _lookup_workspace_binding(data_dir, group_id)
    target, storage_kind, display_path = _resolve_board_location(group_id, ws_root, data_dir)
    actor = str(params.get("updatedBy") or params.get("updated_by") or "user").strip() or "user"
    return group_id, target, storage_kind, display_path, actor


def _column_counts(board: dict[str, Any]) -> dict[str, int]:
    counts = {col: 0 for col in COLUMNS}
    for card in board.get("cards", []):
        col = card.get("column")
        if col in counts:
            counts[col] += 1
    return counts


def op_get_board(group_id: str, target: TargetSpec, storage_kind: str, display_path: str) -> dict[str, Any]:
    with _locked_target(target, create=False) as dir_fd:
        raw = _read_json_or_none(dir_fd, target.filename)
        board = _normalize_board(raw, group_id)
    return {
        "ok": True,
        "storage": storage_kind,
        "path": display_path,
        "counts": _column_counts(board),
        "board": board,
    }


def op_set_goal(
    group_id: str,
    target: TargetSpec,
    storage_kind: str,
    display_path: str,
    goal: Any,
    actor: str,
) -> dict[str, Any]:
    if not isinstance(goal, str):
        raise ValidationError("`goal` must be a string")
    cleaned_goal = goal.strip()
    if len(cleaned_goal) > 2000:
        raise ValidationError("`goal` must be <= 2000 characters")
    with _locked_target(target, create=True) as dir_fd:
        assert dir_fd is not None
        raw = _read_json_or_none(dir_fd, target.filename)
        board = _normalize_board(raw, group_id)
        board["goal"] = cleaned_goal
        board["updatedAt"] = now_ms()
        board["updatedBy"] = actor
        _atomic_write_json(dir_fd, target.filename, board)
    return {
        "ok": True,
        "storage": storage_kind,
        "path": display_path,
        "counts": _column_counts(board),
        "board": board,
    }


def op_upsert_card(
    group_id: str,
    target: TargetSpec,
    storage_kind: str,
    display_path: str,
    params: dict[str, Any],
    actor: str,
) -> dict[str, Any]:
    raw_title = params.get("title")
    if not isinstance(raw_title, str) or not raw_title.strip():
        raise ValidationError("`title` must be a non-empty string")
    title = raw_title.strip()
    if len(title) > 300:
        raise ValidationError("`title` must be <= 300 characters")

    raw_id = params.get("id")
    card_id = validate_identifier(raw_id, "id", max_len=64) if raw_id is not None else None
    has_column = "column" in params and params["column"] is not None
    column = validate_column(params["column"]) if has_column else None

    has_owner_id = "owner_bot_id" in params or "ownerBotId" in params
    raw_owner_id = params.get("owner_bot_id") if "owner_bot_id" in params else params.get("ownerBotId")
    owner_bot_id = validate_identifier(raw_owner_id, "owner_bot_id") if raw_owner_id not in (None, "") else None

    has_owner_name = "owner_name" in params or "ownerName" in params
    raw_owner_name = params.get("owner_name") if "owner_name" in params else params.get("ownerName")
    owner_name = str(raw_owner_name).strip() if isinstance(raw_owner_name, str) and raw_owner_name.strip() else None

    has_summary = "summary" in params and params["summary"] is not None
    summary = str(params.get("summary") or "").strip() if has_summary else None
    if summary is not None and len(summary) > 4000:
        raise ValidationError("`summary` must be <= 4000 characters")

    has_blocker = "blocker" in params
    raw_blocker = params.get("blocker")
    if raw_blocker is None:
        blocker = None
    elif isinstance(raw_blocker, str):
        blocker = raw_blocker.strip() or None
    else:
        raise ValidationError("`blocker` must be a string or null")

    has_artifacts = "artifacts" in params and params["artifacts"] is not None
    artifacts = validate_artifacts(params.get("artifacts")) if has_artifacts else None

    ts = now_ms()
    with _locked_target(target, create=True) as dir_fd:
        assert dir_fd is not None
        raw = _read_json_or_none(dir_fd, target.filename)
        board = _normalize_board(raw, group_id)
        cards: list[dict[str, Any]] = board["cards"]

        existing_idx = None
        if card_id is not None:
            for idx, item in enumerate(cards):
                if item["id"] == card_id:
                    existing_idx = idx
                    break

        if existing_idx is not None:
            card = dict(cards[existing_idx])
            card["title"] = title
            if column is not None:
                card["column"] = column
            if has_owner_id:
                card["ownerBotId"] = owner_bot_id
            if has_owner_name:
                card["ownerName"] = owner_name
            elif has_owner_id and owner_bot_id and not card.get("ownerName"):
                card["ownerName"] = owner_bot_id
            if summary is not None:
                card["summary"] = summary
            if has_blocker:
                card["blocker"] = blocker
            elif column is not None and column != "blocked_waiting_user":
                card["blocker"] = None
            if artifacts is not None:
                card["artifacts"] = artifacts
            card["updatedAt"] = ts
            cards[existing_idx] = card
            created = False
        else:
            new_id = card_id or f"card-{uuid.uuid4().hex[:8]}"
            while any(c["id"] == new_id for c in cards):
                new_id = f"card-{uuid.uuid4().hex[:8]}"
            resolved_col = column or "todo"
            card = {
                "id": new_id,
                "title": title,
                "column": resolved_col,
                "ownerBotId": owner_bot_id,
                "ownerName": owner_name or owner_bot_id,
                "summary": summary or "",
                "blocker": blocker,
                "artifacts": artifacts if artifacts is not None else [],
                "updatedAt": ts,
            }
            cards.append(card)
            created = True

        board["updatedAt"] = ts
        board["updatedBy"] = actor
        _atomic_write_json(dir_fd, target.filename, board)

    return {
        "ok": True,
        "created": created,
        "storage": storage_kind,
        "path": display_path,
        "card": card,
        "counts": _column_counts(board),
        "board": board,
    }


def op_move_card(
    group_id: str,
    target: TargetSpec,
    storage_kind: str,
    display_path: str,
    params: dict[str, Any],
    actor: str,
) -> dict[str, Any]:
    card_id = validate_identifier(params.get("id"), "id", max_len=64)
    column = validate_column(params.get("column"))

    has_blocker = "blocker" in params
    raw_blocker = params.get("blocker")
    if raw_blocker is None:
        blocker = None
    elif isinstance(raw_blocker, str):
        blocker = raw_blocker.strip() or None
    else:
        raise ValidationError("`blocker` must be a string or null")

    has_summary = "summary" in params and params["summary"] is not None
    summary = str(params.get("summary") or "").strip() if has_summary else None

    ts = now_ms()
    with _locked_target(target, create=True) as dir_fd:
        assert dir_fd is not None
        raw = _read_json_or_none(dir_fd, target.filename)
        board = _normalize_board(raw, group_id)
        cards: list[dict[str, Any]] = board["cards"]
        match_idx = next((idx for idx, item in enumerate(cards) if item["id"] == card_id), None)
        if match_idx is None:
            raise NotFoundError(f"card `{card_id}` not found on blackboard `{group_id}`")

        card = dict(cards[match_idx])
        card["column"] = column
        if has_blocker:
            card["blocker"] = blocker
        elif column != "blocked_waiting_user":
            card["blocker"] = None
        if summary is not None:
            card["summary"] = summary
        card["updatedAt"] = ts
        cards[match_idx] = card

        board["updatedAt"] = ts
        board["updatedBy"] = actor
        _atomic_write_json(dir_fd, target.filename, board)

    return {
        "ok": True,
        "storage": storage_kind,
        "path": display_path,
        "card": card,
        "counts": _column_counts(board),
        "board": board,
    }


def op_delete_card(
    group_id: str,
    target: TargetSpec,
    storage_kind: str,
    display_path: str,
    params: dict[str, Any],
    actor: str,
) -> dict[str, Any]:
    card_id = validate_identifier(params.get("id"), "id", max_len=64)
    ts = now_ms()
    with _locked_target(target, create=True) as dir_fd:
        assert dir_fd is not None
        raw = _read_json_or_none(dir_fd, target.filename)
        board = _normalize_board(raw, group_id)
        before = len(board["cards"])
        board["cards"] = [c for c in board["cards"] if c["id"] != card_id]
        if len(board["cards"]) == before:
            raise NotFoundError(f"card `{card_id}` not found on blackboard `{group_id}`")
        board["updatedAt"] = ts
        board["updatedBy"] = actor
        _atomic_write_json(dir_fd, target.filename, board)
    return {
        "ok": True,
        "deletedId": card_id,
        "storage": storage_kind,
        "path": display_path,
        "counts": _column_counts(board),
        "board": board,
    }


def export_html_summary(board: dict[str, Any], title: str | None = None) -> str:
    """Renders a zero-dependency self-contained HTML summary for artifact sharing."""
    group_id = html.escape(str(board.get("groupId") or "default"))
    heading = html.escape(title or f"项目黑板 · {board.get('groupId') or 'Project'}")
    goal_text = html.escape(str(board.get("goal") or "（暂未设定总目标）"))
    updated_by = html.escape(str(board.get("updatedBy") or "-"))
    updated_at_ms = board.get("updatedAt") or 0
    try:
        ts_str = time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(int(updated_at_ms) / 1000.0))
    except Exception:
        ts_str = "-"

    cards_by_col: dict[str, list[dict[str, Any]]] = {col: [] for col in COLUMNS}
    for card in board.get("cards", []):
        col = card.get("column")
        if col in cards_by_col:
            cards_by_col[col].append(card)

    columns_html: list[str] = []
    for col in COLUMNS:
        items = cards_by_col[col]
        card_blocks: list[str] = []
        for card in items:
            c_title = html.escape(str(card.get("title") or card.get("id") or ""))
            c_owner = html.escape(str(card.get("ownerName") or card.get("ownerBotId") or "未认领"))
            c_summary = html.escape(str(card.get("summary") or ""))
            c_blocker = card.get("blocker")
            blocker_html = (
                f'<div class="blocker"><strong>阻塞/待拍板:</strong> {html.escape(str(c_blocker))}</div>'
                if c_blocker
                else ""
            )
            artifacts = card.get("artifacts") or []
            art_html = ""
            if artifacts:
                chips = "".join(f'<span class="chip">{html.escape(str(a))}</span>' for a in artifacts)
                art_html = f'<div class="chips">{chips}</div>'
            summary_html = f'<p class="summary">{c_summary}</p>' if c_summary else ""
            card_blocks.append(
                f'<article class="card">'
                f'<div class="card-title">{c_title}</div>'
                f'<div class="card-meta"><span>{c_owner}</span><code>{html.escape(str(card.get("id") or ""))}</code></div>'
                f"{summary_html}{blocker_html}{art_html}"
                f"</article>"
            )
        inner = "\n".join(card_blocks) if card_blocks else '<div class="empty">暂无卡片</div>'
        col_cls = "col col-blocked" if col == "blocked_waiting_user" else "col"
        columns_html.append(
            f'<section class="{col_cls}">'
            f'<header><span>{html.escape(COLUMN_LABELS[col])}</span><span class="badge">{len(items)}</span></header>'
            f'<div class="cards">{inner}</div>'
            f"</section>"
        )

    return f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>{heading}</title>
  <style>
    * {{ box-sizing: border-box; }}
    body {{ margin: 0; padding: 20px; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; background: #faf8f4; color: #1c1917; }}
    .wrap {{ max-width: 1200px; margin: 0 auto; }}
    .head {{ background: #fff; border: 1px solid #e7e5e4; border-radius: 14px; padding: 16px 20px; margin-bottom: 16px; }}
    h1 {{ margin: 0 0 6px; font-size: 18px; }}
    .meta {{ font-size: 12px; color: #78716c; margin-bottom: 10px; }}
    .goal {{ background: #f5f5f4; border-radius: 10px; padding: 10px 12px; font-size: 14px; }}
    .grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 14px; }}
    .col {{ background: #fff; border: 1px solid #e7e5e4; border-radius: 14px; padding: 12px; }}
    .col-blocked {{ border-color: #f59e0b; background: #fffbeb; }}
    .col header {{ display: flex; justify-content: space-between; align-items: center; font-weight: 600; font-size: 13px; margin-bottom: 10px; }}
    .badge {{ background: #e7e5e4; border-radius: 999px; padding: 1px 8px; font-size: 11px; }}
    .col-blocked .badge {{ background: #fde68a; color: #92400e; }}
    .cards {{ display: flex; flex-direction: column; gap: 10px; }}
    .card {{ background: #fff; border: 1px solid #e7e5e4; border-radius: 10px; padding: 10px 12px; }}
    .card-title {{ font-weight: 600; font-size: 13.5px; margin-bottom: 4px; }}
    .card-meta {{ display: flex; justify-content: space-between; font-size: 11px; color: #78716c; margin-bottom: 6px; }}
    .summary {{ margin: 0 0 6px; font-size: 12.5px; color: #44403c; line-height: 1.45; }}
    .blocker {{ background: #fef3c7; color: #92400e; border-radius: 8px; padding: 6px 8px; font-size: 12px; margin-bottom: 6px; }}
    .chips {{ display: flex; flex-wrap: wrap; gap: 4px; }}
    .chip {{ background: #f5f5f4; border: 1px solid #e7e5e4; border-radius: 6px; padding: 2px 6px; font-size: 11px; font-family: ui-monospace, monospace; }}
    .empty {{ font-size: 12px; color: #a8a29e; text-align: center; padding: 18px 8px; }}
  </style>
</head>
<body>
  <div class="wrap">
    <div class="head">
      <h1>{heading}</h1>
      <div class="meta">群组: {group_id} · 更新人: {updated_by} · 更新时间: {html.escape(ts_str)}</div>
      <div class="goal"><strong>总目标:</strong> {goal_text}</div>
    </div>
    <div class="grid">{"".join(columns_html)}</div>
  </div>
</body>
</html>
"""


def handle_tool_invoke(params: dict[str, Any], data_dir: Path) -> dict[str, Any]:
    tool_name = params.get("name")
    arguments = params.get("arguments")
    if arguments is None:
        arguments = {}
    if not isinstance(arguments, dict):
        raise ValidationError("tool arguments must be a JSON object")
    context = params.get("context") or {}
    if not isinstance(context, dict):
        raise ValidationError("tool context must be a JSON object")

    group_id, target, storage_kind, display_path, actor = _resolve_target_for_tool(arguments, context, data_dir)

    if tool_name == "board_get":
        return op_get_board(group_id, target, storage_kind, display_path)
    if tool_name == "board_set_goal":
        return op_set_goal(group_id, target, storage_kind, display_path, arguments.get("goal"), actor)
    if tool_name == "board_upsert_card":
        return op_upsert_card(group_id, target, storage_kind, display_path, arguments, actor)
    if tool_name == "board_move_card":
        return op_move_card(group_id, target, storage_kind, display_path, arguments, actor)
    raise NotFoundError(f"unknown tool `{tool_name}`")


def handle_ui_call(params: dict[str, Any], data_dir: Path) -> dict[str, Any]:
    rpc_method = params.get("method")
    rpc_params = params.get("params")
    if rpc_params is None:
        rpc_params = {}
    if not isinstance(rpc_params, dict):
        raise ValidationError("ui/call params must be a JSON object")

    if rpc_method == "health.ping":
        return {"ok": True, "pluginId": "project-blackboard"}

    if rpc_method == "board.exportHtml":
        raw_board = rpc_params.get("board")
        if isinstance(raw_board, dict):
            group_id = validate_identifier(raw_board.get("groupId") or rpc_params.get("groupId") or "default", "groupId")
            board = _normalize_board(raw_board, group_id)
        else:
            group_id, target, storage_kind, display_path, _ = _resolve_target_for_ui(rpc_params, data_dir)
            board = op_get_board(group_id, target, storage_kind, display_path)["board"]
        html_doc = export_html_summary(board, rpc_params.get("title"))
        counts = _column_counts(board)
        return {
            "ok": True,
            "html": html_doc,
            "cardCount": len(board.get("cards", [])),
            "blockedCount": counts["blocked_waiting_user"],
        }

    group_id, target, storage_kind, display_path, actor = _resolve_target_for_ui(rpc_params, data_dir)

    if rpc_method == "board.get":
        return op_get_board(group_id, target, storage_kind, display_path)
    if rpc_method == "board.setGoal":
        return op_set_goal(group_id, target, storage_kind, display_path, rpc_params.get("goal"), actor)
    if rpc_method == "board.upsertCard":
        return op_upsert_card(group_id, target, storage_kind, display_path, rpc_params, actor)
    if rpc_method == "board.moveCard":
        return op_move_card(group_id, target, storage_kind, display_path, rpc_params, actor)
    if rpc_method == "board.deleteCard":
        return op_delete_card(group_id, target, storage_kind, display_path, rpc_params, actor)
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
                    reply(req_id, {"ok": True, "pluginId": params.get("pluginId", "project-blackboard")})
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
