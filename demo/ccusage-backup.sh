#!/usr/bin/env bash
# Save `ccusage monthly --json` into a dated file in Dropbox.
set -euo pipefail

# anacron runs with a minimal PATH: make pnpx (pnpm) and Volta-managed node reachable.
export PATH="$HOME/.local/share/pnpm/bin:$HOME/.volta/bin:$PATH"

DEST_DIR="$HOME/Dropbox/your-backup-folder-for-claude-stuff"
STAMP="$(date +%Y-%m-%d_%H%M%S)"
OUT="$DEST_DIR/ccusage-monthly-$STAMP.json"

# Recreate the folder every run, so a moved/deleted folder never loses a report.
mkdir -p "$DEST_DIR"

# Write outside Dropbox first, validate, then copy: no partial or broken file gets synced.
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "[$(date -Is)] ccusage monthly --json"
pnpx ccusage@latest monthly --json > "$TMP/report.json"
node -e 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"))' "$TMP/report.json"

cp "$TMP/report.json" "$OUT"
echo "[$(date -Is)] wrote $OUT ($(du -h "$OUT" | cut -f1))"
