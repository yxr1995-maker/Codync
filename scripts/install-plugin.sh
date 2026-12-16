#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"

PLUGIN_ID="${1:-org-chart}"
SRC_DIR="${REPO_ROOT}/plugins/${PLUGIN_ID}"
CODYNC_HOME_DIR="${CODYNC_HOME:-${HOME}/.codync}"
DEST_ROOT="${CODYNC_HOME_DIR}/plugins"
DEST_DIR="${DEST_ROOT}/${PLUGIN_ID}"

if [[ ! -f "${SRC_DIR}/plugin.json" ]]; then
  echo "error: plugin source not found at ${SRC_DIR}/plugin.json" >&2
  exit 1
fi

if [[ ! -f "${SRC_DIR}/bin/run.sh" ]]; then
  echo "error: plugin entry not found at ${SRC_DIR}/bin/run.sh" >&2
  exit 1
fi

mkdir -p "${DEST_DIR}"

# Replace code/asset directories cleanly while preserving existing `data/` (KV state).
rm -rf "${DEST_DIR}/bin" "${DEST_DIR}/ui"
cp "${SRC_DIR}/plugin.json" "${DEST_DIR}/plugin.json"
cp -R "${SRC_DIR}/bin" "${DEST_DIR}/bin"
if [[ -d "${SRC_DIR}/ui" ]]; then
  cp -R "${SRC_DIR}/ui" "${DEST_DIR}/ui"
fi

chmod +x "${DEST_DIR}/bin/run.sh"
if [[ -f "${DEST_DIR}/bin/plugin.py" ]]; then
  chmod +x "${DEST_DIR}/bin/plugin.py"
fi

echo "Installed plugin '${PLUGIN_ID}' -> ${DEST_DIR}"
