#!/usr/bin/env bash
# Run a strate binary against a synthetic home on a private X display.
# usage: app.sh BIN ROOT [DB]   (needs DISPLAY; prints the pid; log in ROOT/app.log)
# ROOT holds projects/ and agents.json. No real ~/.claude, no gh, no real claude.
set -eu
BIN=$1 ROOT=$(realpath "$2") DB=${3:-$2/strate.db}
mkdir -p "$ROOT/home" "$ROOT/bin" "$(dirname "$DB")"
printf '#!/bin/sh\nexec /bin/cat "%s/agents.json"\n' "$ROOT" > "$ROOT/bin/claude"
chmod +x "$ROOT/bin/claude"
[ -f "$ROOT/agents.json" ] || echo '[]' > "$ROOT/agents.json"
env -i HOME="$ROOT/home" PATH="$ROOT/bin" DISPLAY="${DISPLAY}" XDG_RUNTIME_DIR="$ROOT/home" \
  CLAUDE_CONFIG_DIR="$ROOT" STRATE_DB="$(realpath -m "$DB")" TZ=UTC \
  WEBKIT_DISABLE_COMPOSITING_MODE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 \
  "$BIN" >>"$ROOT/app.log" 2>&1 &
echo $!
