#!/usr/bin/env bash
# Mirror ~/.claude/projects into ~/.claude-backups/projects, then drop a dated zip in Dropbox.
set -euo pipefail

SRC="$HOME/.claude/projects/"
MIRROR_ROOT="$HOME/.claude-backups"
DROPBOX_DIR="$HOME/Dropbox/claude-backups"
STAMP="$(date +%Y-%m-%d_%H%M%S)"
ZIP_NAME="claude-projects-$STAMP.zip"

mkdir -p "$MIRROR_ROOT/projects" "$DROPBOX_DIR"

echo "[$(date -Is)] rsync $SRC -> $MIRROR_ROOT/projects/"
rsync -a "$SRC" "$MIRROR_ROOT/projects/"

# Build the zip outside Dropbox so it never syncs a half-written file.
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
(cd "$MIRROR_ROOT" && zip -qr "$TMP/$ZIP_NAME" projects)
cp "$TMP/$ZIP_NAME" "$DROPBOX_DIR/$ZIP_NAME"

echo "[$(date -Is)] wrote $DROPBOX_DIR/$ZIP_NAME ($(du -h "$DROPBOX_DIR/$ZIP_NAME" | cut -f1))"
