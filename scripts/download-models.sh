#!/usr/bin/env bash
set -euo pipefail

TINYASR_REV="c2e03f26442ab2e4b9e14c3919a85eede2f86d84"
BASE_URL="https://raw.githubusercontent.com/dkaraush/tinyasr/${TINYASR_REV}/models"
DEST_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/tinyasr-dictate/models"

mkdir -p "$DEST_DIR"

fetch_gz() {
  local gz_name="$1"
  local out_name="${gz_name%.gz}"
  local out_path="${DEST_DIR}/${out_name}"

  if [[ -s "$out_path" ]]; then
    echo "already present: $out_path ($(du -h "$out_path" | cut -f1))"
    return 0
  fi

  local tmp_gz
  tmp_gz="$(mktemp "${DEST_DIR}/${gz_name}.XXXXXX")"
  local tmp_out
  tmp_out="$(mktemp "${DEST_DIR}/${out_name}.XXXXXX")"
  trap 'rm -f "$tmp_gz" "$tmp_out"' RETURN

  echo "downloading ${gz_name}..."
  curl -fL --retry 3 --progress-bar "${BASE_URL}/${gz_name}" -o "$tmp_gz"

  local size
  size="$(stat -c%s "$tmp_gz")"
  if (( size < 100000 )); then
    echo "error: ${gz_name} is unexpectedly small (${size} bytes)" >&2
    exit 1
  fi

  gzip -dc "$tmp_gz" > "$tmp_out"
  mv "$tmp_out" "$out_path"
  rm -f "$tmp_gz"
  trap - RETURN
  echo "installed: $out_path ($(du -h "$out_path" | cut -f1))"
}

fetch_gz "en-ru-uk.tzf.gz"
fetch_gz "silero_vad.onnx.gz"
fetch_gz "tinypar.tpar.gz"
