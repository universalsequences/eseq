#!/usr/bin/env bash
# Install the local stem-separation + song-analysis tool (`eseq-stems`) pinned
# in content/stem-tools.lock: a uv-managed Python environment built from
# tools/stem-tools/uv.lock, plus every model weight the pipeline needs, so that
# running the tool never touches the network.
#
# Like scripts/fetch_dgenlisp.sh this is the one explicit place that downloads:
# every weight is sha256-verified against the lock (a mismatch is a hard
# error), RoFormer checkpoints are converted once to MLX safetensors and the
# conversion is verified against its own pin, and the tool is invoked at
#   <root>/bin/eseq-stems
# which this script prints on success.
#
# Install root (gitignored): crates/sequencer/tools/stem-tools/
#   override with ESEQ_STEM_TOOLS_ROOT=/abs/path (release builds: Application Support)
#   python/   uv-managed CPython        venv/   the locked environment
#   models/   weights (separator/, stem-fission/, allin1/, skey/) and .stamps/
#   bin/eseq-stems   launcher: sets ESEQ_STEM_MODELS + offline flags, execs venv
#
# Requires: uv (https://docs.astral.sh/uv/), curl, shasum. Size: ~3.1 GB models
# (+ ~1.3 GB transient during conversion) and ~1.4 GB environment + Python.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOCK_FILE="$ROOT_DIR/content/stem-tools.lock"
PROJECT_DIR="$ROOT_DIR/tools/stem-tools"
INSTALL_ROOT="${ESEQ_STEM_TOOLS_ROOT:-$ROOT_DIR/crates/sequencer/tools/stem-tools}"
FORCE=0
TARGET=""

usage() {
  cat <<EOF
Usage: $(basename "$0") [--target TARGET] [--force]

Installs eseq-stems pinned in:
  $LOCK_FILE
into:
  $INSTALL_ROOT   (ESEQ_STEM_TOOLS_ROOT overrides)

Idempotent: files whose pinned sha256 is already installed are skipped.

Options:
  --target TARGET   Lock stanza to install (default: host; only arm64-apple-macos exists).
  --force           Re-download every model and rebuild the environment.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target) TARGET="${2:?--target requires a value}"; shift 2 ;;
    --force) FORCE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

if [[ -z "$TARGET" ]]; then
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) TARGET="arm64-apple-macos" ;;
    *)
      echo "error: eseq-stems is only published for arm64-apple-macos (MLX); host is $(uname -s)-$(uname -m)" >&2
      exit 1
      ;;
  esac
fi

[[ -f "$LOCK_FILE" ]] || { echo "error: lock file not found: $LOCK_FILE" >&2; exit 1; }

# Print the lines of TARGET's stanza (comments and blank lines dropped).
stanza() {
  awk -v target="$TARGET" '
    /^[[:space:]]*(#|$)/ { next }
    $1 == "target" { in_target = ($2 == target); next }
    in_target { print }
  ' "$LOCK_FILE"
}
lock_field() { stanza | awk -v key="$1" '$1 == key { print $2; exit }'; }

PYTHON_VERSION="$(lock_field python)"
UV_LOCK_SHA256="$(lock_field uv_lock_sha256)"
if [[ -z "$PYTHON_VERSION" || -z "$UV_LOCK_SHA256" ]]; then
  echo "error: $LOCK_FILE has no complete \`target $TARGET\` stanza (need python and uv_lock_sha256)" >&2
  exit 1
fi

sha256() { shasum -a 256 "$1" | awk '{print $1}'; }

for tool in uv curl shasum; do
  command -v "$tool" >/dev/null 2>&1 || { echo "error: $tool is required" >&2; exit 1; }
done

ACTUAL_LOCK="$(sha256 "$PROJECT_DIR/uv.lock")"
if [[ "$ACTUAL_LOCK" != "$UV_LOCK_SHA256" ]]; then
  echo "error: $PROJECT_DIR/uv.lock does not match the pin in $LOCK_FILE" >&2
  echo "  pinned: $UV_LOCK_SHA256" >&2
  echo "  actual: $ACTUAL_LOCK" >&2
  echo "Update uv_lock_sha256 deliberately when you change the environment." >&2
  exit 1
fi

mkdir -p "$INSTALL_ROOT"/{bin,models/.stamps}
VENV="$INSTALL_ROOT/venv"
MODELS="$INSTALL_ROOT/models"
STAMPS="$MODELS/.stamps"

# ---------------------------------------------------------------- environment
# uv sync is a no-op when the environment already matches uv.lock, so it runs
# every time; --reinstall-package picks up edits to tools/stem-tools/src.
echo "Syncing the eseq-stems environment (Python $PYTHON_VERSION, uv.lock ${UV_LOCK_SHA256:0:12})..."
export UV_PYTHON_INSTALL_DIR="$INSTALL_ROOT/python"
REINSTALL=(--reinstall-package eseq-stems)
[[ "$FORCE" -eq 1 ]] && REINSTALL=(--reinstall)
uv python install --quiet "$PYTHON_VERSION"
# --no-editable: the venv must not depend on the checkout staying put.
UV_PROJECT_ENVIRONMENT="$VENV" uv sync --quiet --frozen --no-editable --no-dev "${REINSTALL[@]}" \
  --python "$PYTHON_VERSION" --managed-python --project "$PROJECT_DIR"

# ---------------------------------------------------------------- models
stamp_path() { printf '%s/%s.sha256' "$STAMPS" "$(printf '%s' "$1" | tr '/' '__')"; }

fetch_file() { # dest size sha256 url
  local dest="$1" size="$2" want="$3" url="$4"
  local path="$MODELS/$dest" stamp
  stamp="$(stamp_path "$dest")"
  if [[ "$FORCE" -eq 0 && -f "$path" && "$(cat "$stamp" 2>/dev/null)" == "$want" ]]; then
    return 0
  fi
  mkdir -p "$(dirname "$path")"
  local tmp="$path.download.$$"
  echo "Fetching $dest ($(( size / 1048576 )) MB)"
  echo "  $url"
  if ! curl --fail --location --silent --show-error --retry 3 --output "$tmp" "$url"; then
    rm -f "$tmp"
    echo "error: download failed: $url (pinned in $LOCK_FILE)" >&2
    exit 1
  fi
  local got
  got="$(sha256 "$tmp")"
  if [[ "$got" != "$want" ]]; then
    rm -f "$tmp"
    echo "error: sha256 mismatch for $dest" >&2
    echo "  pinned:     $want" >&2
    echo "  downloaded: $got" >&2
    echo "The download was discarded. Update the lock deliberately; never weaken this check." >&2
    exit 1
  fi
  mv -f "$tmp" "$path"
  printf '%s\n' "$want" > "$stamp"
}

convert_roformer() { # ckpt_dest safetensors_sha256
  local dest="$1" want="$2"
  local ckpt="$MODELS/$dest"
  local st="${ckpt%.*}.safetensors"
  local stamp
  stamp="$(stamp_path "${dest%.*}.safetensors")"
  if [[ "$FORCE" -eq 0 && -f "$st" && "$(cat "$stamp" 2>/dev/null)" == "$want" ]]; then
    return 0
  fi
  if [[ ! -s "$ckpt" ]]; then
    # The checkpoint was emptied after an earlier conversion; fetch it again.
    rm -f "$(stamp_path "$dest")"
    stanza | awk -v d="$dest" '$1 == "file" && $2 == d' | while read -r _ d size sha url; do
      fetch_file "$d" "$size" "$sha" "$url"
    done
  fi
  echo "Converting $dest to MLX safetensors (one time)..."
  rm -f "$st"
  # Offline: the separator's model index and the YAML config are already in place.
  HF_HUB_OFFLINE=1 "$VENV/bin/mlx-audio-separator" -m "$(basename "$ckpt")" \
    --model_file_dir "$MODELS/separator" --preconvert_only --save_converted_safetensors \
    --log_level warning >&2
  local got
  got="$(sha256 "$st")"
  if [[ "$got" != "$want" ]]; then
    echo "error: converted $st has sha256 $got, lock pins $want" >&2
    exit 1
  fi
  printf '%s\n' "$want" > "$stamp"
  # The checkpoint is only a conversion input: keep a zero-byte placeholder so
  # the separator still finds the model by name and loads the safetensors.
  : > "$ckpt"
}

while read -r kind a b c d; do
  case "$kind" in
    file) fetch_file "$a" "$b" "$c" "$d" ;;
  esac
done < <(stanza)
while read -r kind a b _; do
  case "$kind" in
    convert) convert_roformer "$a" "$b" ;;
  esac
done < <(stanza)

# ---------------------------------------------------------------- launcher
LAUNCHER="$INSTALL_ROOT/bin/eseq-stems"
cat > "$LAUNCHER.tmp" <<EOF
#!/bin/sh
# Generated by scripts/fetch_stem_tools.sh; regenerate rather than edit.
ESEQ_STEM_MODELS="$MODELS"
export ESEQ_STEM_MODELS
HF_HUB_OFFLINE=1; export HF_HUB_OFFLINE
TRANSFORMERS_OFFLINE=1; export TRANSFORMERS_OFFLINE
# The separator would otherwise consult a legacy model dir under /tmp.
AUDIO_SEPARATOR_MODEL_DIR="$MODELS/separator"; export AUDIO_SEPARATOR_MODEL_DIR
exec "$VENV/bin/python" -m eseq_stems "\$@"
EOF
chmod 0755 "$LAUNCHER.tmp"
mv -f "$LAUNCHER.tmp" "$LAUNCHER"

echo "eseq-stems installed:"
echo "$LAUNCHER"
