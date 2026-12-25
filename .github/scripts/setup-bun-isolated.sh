#!/bin/sh
# Install a pinned, SHA-256-verified Bun release into $RUNNER_TEMP so parallel
# jobs on the same Mac mini do not overwrite a shared ~/.bun.
#
# Both BUN_VERSION (e.g. 1.4.4) and BUN_SHA256 (SHASUMS256.txt entry for
# bun-darwin-aarch64.zip) are mandatory; fail closed if either is omitted.
set -eu

if [ -z "${BUN_VERSION:-}" ] || [ "${BUN_VERSION}" = "canary" ]; then
  echo "BUN_VERSION must be set to a pinned release version (unpinned canary is disallowed)" >&2
  exit 1
fi
if [ -z "${BUN_SHA256:-}" ]; then
  echo "BUN_SHA256 is required when installing Bun" >&2
  exit 1
fi

URL="https://github.com/oven-sh/bun/releases/download/bun-v${BUN_VERSION}/bun-darwin-aarch64.zip"

CACHE_DIR="${RUNNER_TOOL_CACHE:-$HOME/.cache/bloxwap-tools}/bun/${BUN_VERSION}/${BUN_SHA256}"
CACHED_ZIP="$CACHE_DIR/bun-darwin-aarch64.zip"
DEST="$RUNNER_TEMP/bun"
mkdir -p "$DEST"
if [ -f "$CACHED_ZIP" ]; then
  cp "$CACHED_ZIP" "$DEST/bun.zip" 2>/dev/null || true
fi
actual=""
if [ -f "$DEST/bun.zip" ]; then
  actual=$(shasum -a 256 "$DEST/bun.zip")
  actual=${actual%% *}
fi
if [ "$actual" != "$BUN_SHA256" ]; then
  curl --proto '=https' --tlsv1.2 --retry 5 --retry-all-errors --connect-timeout 20 --max-time 180 \
    -fsSL "$URL" -o "$DEST/bun.zip"
  actual=$(shasum -a 256 "$DEST/bun.zip")
  actual=${actual%% *}
  if [ "$actual" != "$BUN_SHA256" ]; then
    echo "bun archive checksum mismatch: got $actual want $BUN_SHA256" >&2
    exit 1
  fi
  if mkdir -p "$CACHE_DIR" 2>/dev/null; then
    tmp_zip=$(mktemp "$CACHE_DIR/bun-darwin-aarch64.zip.XXXXXX") || tmp_zip=""
    if [ -n "$tmp_zip" ]; then
      if cp "$DEST/bun.zip" "$tmp_zip" 2>/dev/null; then
        mv -f "$tmp_zip" "$CACHED_ZIP" 2>/dev/null || rm -f "$tmp_zip"
      else
        rm -f "$tmp_zip"
      fi
    fi
  fi
fi
unzip -o -q "$DEST/bun.zip" -d "$DEST"
BIN="$DEST/bun-darwin-aarch64/bun"
if [ ! -f "$BIN" ]; then
  echo "bun binary missing after extract" >&2
  exit 1
fi
chmod +x "$BIN"
# The zip ships only `bun`. setup-bun also linked `bunx`.
ln -sf bun "$(dirname "$BIN")/bunx"
# Isolate bun's own home (install cache, etc.) from the shared ~/.bun.
echo "BUN_INSTALL=$DEST/home" >> "$GITHUB_ENV"
dirname "$BIN" >> "$GITHUB_PATH"
"$BIN" --revision
