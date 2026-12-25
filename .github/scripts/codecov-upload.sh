#!/bin/sh
# Pin-download the official macOS Codecov CLI and upload one lcov file.
# codecov-action requires host `gpg` to verify its downloaded CLI; these Mac minis
# do not have gpg. SHA256 of codecovcli_macos v11.3.1 matches cli.codecov.io.
set -eu

FILE=$1
if [ -z "${CODECOV_TOKEN:-}" ]; then
  exit 0
fi
VERSION=v11.3.1
EXPECTED_SHA256=ffb2b821551076b69d3267508b2d5dc10925c821c436521f2216f5ead62cb138
DEST="$RUNNER_TEMP/codecov"
BIN="$DEST/codecov"
CACHE_DIR="${RUNNER_TOOL_CACHE:-$HOME/.cache/bloxwap-tools}/codecov/${VERSION}/${EXPECTED_SHA256}"
CACHED_BIN="$CACHE_DIR/codecovcli_macos"

mkdir -p "$DEST"
if [ -f "$CACHED_BIN" ]; then
  cp "$CACHED_BIN" "$BIN" 2>/dev/null || true
fi
actual=""
if [ -f "$BIN" ]; then
  actual=$(shasum -a 256 "$BIN")
  actual=${actual%% *}
fi
if [ "$actual" != "$EXPECTED_SHA256" ]; then
  curl --proto '=https' --tlsv1.2 --retry 5 --retry-all-errors --connect-timeout 20 --max-time 180 -fsSL \
    "https://github.com/codecov/codecov-cli/releases/download/${VERSION}/codecovcli_macos" \
    -o "$BIN"
  actual=$(shasum -a 256 "$BIN")
  actual=${actual%% *}
  if [ "$actual" != "$EXPECTED_SHA256" ]; then
    echo "codecov CLI checksum mismatch: got $actual want $EXPECTED_SHA256" >&2
    exit 1
  fi
  if mkdir -p "$CACHE_DIR" 2>/dev/null; then
    tmp_bin=$(mktemp "$CACHE_DIR/codecovcli_macos.XXXXXX") || tmp_bin=""
    if [ -n "$tmp_bin" ]; then
      if cp "$BIN" "$tmp_bin" 2>/dev/null; then
        mv -f "$tmp_bin" "$CACHED_BIN" 2>/dev/null || rm -f "$tmp_bin"
      else
        rm -f "$tmp_bin"
      fi
    fi
  fi
fi
chmod +x "$BIN"

# codecov-cli reads CODECOV_TOKEN directly from the inherited environment variable;
# never pass the secret via `-t` on process argv.
"$BIN" upload-coverage   --file "$FILE"   --disable-search   --fail-on-error   --git-service github
