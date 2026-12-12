#!/usr/bin/env bash
# Update InfraPulse to the latest (or a given) release.
#
# Usage:
#   sudo /opt/infrapulse/update.sh                     # uses the URL saved by install.sh
#   sudo /opt/infrapulse/update.sh --release-url URL   # e.g. .../releases/download/v0.2.0
#   sudo /opt/infrapulse/update.sh --tarball FILE      # offline update
#   sudo /opt/infrapulse/update.sh --force             # reinstall the same version
#
# Configuration (/etc/infrapulse) and data (/var/lib/infrapulse) are kept.
# The database is copied before the new version starts; if the new version
# does not become healthy, the previous binary and database are restored.

set -euo pipefail

APP=infrapulse
PREFIX=/opt/infrapulse
CONF_DIR=/etc/infrapulse
DATA_DIR=/var/lib/infrapulse
UNIT=/etc/systemd/system/infrapulse.service

RELEASE_BASE_URL="${INFRAPULSE_RELEASE_BASE_URL:-}"
TARBALL=""
FORCE=0

say()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mWARNING:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31mERROR:\033[0m %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --release-url) RELEASE_BASE_URL="${2:?--release-url needs a value}"; shift 2 ;;
    --tarball)     TARBALL="${2:?--tarball needs a file}"; shift 2 ;;
    --force)       FORCE=1; shift ;;
    -h|--help)     sed -n '2,13p' "$0"; exit 0 ;;
    *)             die "unknown option: $1 (see --help)" ;;
  esac
done

[ "$(id -u)" -eq 0 ] || die "run as root, e.g. sudo $0"
[ -x "$PREFIX/infrapulse" ] || die "InfraPulse is not installed in $PREFIX; run install.sh first"
for tool in tar sha256sum install; do
  command -v "$tool" >/dev/null || die "missing required tool: $tool"
done

if [ -z "$RELEASE_BASE_URL" ] && [ -z "$TARBALL" ] && [ -f "$CONF_DIR/install.conf" ]; then
  RELEASE_BASE_URL="$( (grep -E '^RELEASE_BASE_URL=' "$CONF_DIR/install.conf" || true) | tail -n1 | cut -d= -f2-)"
fi

case "$(uname -m)" in
  x86_64|amd64)  ARCH=amd64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) die "unsupported architecture $(uname -m)" ;;
esac

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if [ -n "$TARBALL" ]; then
  [ -f "$TARBALL" ] || die "tarball not found: $TARBALL"
  tar -xzf "$TARBALL" -C "$WORK"
else
  [ -n "$RELEASE_BASE_URL" ] || die "no release URL known. Pass --release-url or --tarball."
  command -v curl >/dev/null || die "curl is required"
  ASSET="infrapulse-linux-${ARCH}.tar.gz"
  say "Downloading $ASSET from $RELEASE_BASE_URL"
  curl -fsSL --proto '=https' --tlsv1.2 -o "$WORK/$ASSET" "$RELEASE_BASE_URL/$ASSET" || die "download failed"
  curl -fsSL --proto '=https' --tlsv1.2 -o "$WORK/SHA256SUMS" "$RELEASE_BASE_URL/SHA256SUMS" || die "SHA256SUMS download failed"
  (cd "$WORK" && grep " $ASSET\$" SHA256SUMS | sha256sum -c --quiet -) || die "checksum mismatch"
  tar -xzf "$WORK/$ASSET" -C "$WORK"
fi
SRC="$WORK/infrapulse"
[ -x "$SRC/infrapulse" ] || die "archive does not contain the infrapulse binary"

NEW_VERSION="$("$SRC/infrapulse" version 2>/dev/null || true)"
[ -n "$NEW_VERSION" ] || die "the new binary does not run on this machine"
OLD_VERSION="$("$PREFIX/infrapulse" version 2>/dev/null || echo unknown)"
if [ "$NEW_VERSION" = "$OLD_VERSION" ] && [ "$FORCE" -eq 0 ]; then
  say "Already running $OLD_VERSION (use --force to reinstall)."
  exit 0
fi
say "Updating: $OLD_VERSION -> $NEW_VERSION"

WAS_ACTIVE=0
if systemctl is-active --quiet "$APP"; then WAS_ACTIVE=1; fi
say "Stopping $APP"
systemctl stop "$APP" || true

# Back up the binary and the database (SQLite closes its WAL on clean shutdown).
install -m 0755 "$PREFIX/infrapulse" "$PREFIX/infrapulse.previous"
BACKUP="$DATA_DIR/backup-before-update"
rm -rf "$BACKUP"
install -d -m 0700 -o "$APP" -g "$APP" "$BACKUP"
for f in infrapulse.db infrapulse.db-wal infrapulse.db-shm; do
  if [ -f "$DATA_DIR/$f" ]; then cp -p "$DATA_DIR/$f" "$BACKUP/$f"; fi
done

say "Installing new files"
install -m 0755 -o root -g root "$SRC/infrapulse" "$PREFIX/infrapulse"
for f in update.sh uninstall.sh install.sh; do
  if [ -f "$SRC/$f" ]; then install -m 0755 -o root -g root "$SRC/$f" "$PREFIX/$f"; fi
done
for f in README.md infrapulse.env.example; do
  if [ -f "$SRC/$f" ]; then install -m 0644 -o root -g root "$SRC/$f" "$PREFIX/$f"; fi
done
if [ -d "$SRC/docs" ]; then
  rm -rf "$PREFIX/docs" && cp -r "$SRC/docs" "$PREFIX/docs" && chmod -R a+rX "$PREFIX/docs"
fi
if [ -f "$SRC/infrapulse.service" ]; then
  install -m 0644 -o root -g root "$SRC/infrapulse.service" "$UNIT"
  systemctl daemon-reload
fi
if [ -n "$RELEASE_BASE_URL" ]; then
  printf 'RELEASE_BASE_URL=%s\n' "$RELEASE_BASE_URL" > "$CONF_DIR/install.conf"
fi

BIND_NOW="$( (grep -E '^INFRAPULSE_BIND=' "$CONF_DIR/infrapulse.env" 2>/dev/null || true) | tail -n1 | cut -d= -f2- | tr -d '"'"'"' ')"
BIND_NOW="${BIND_NOW:-127.0.0.1:8080}"
PORT="${BIND_NOW##*:}"
HOST="${BIND_NOW%:*}"
case "$HOST" in
  0.0.0.0) HOST=127.0.0.1 ;;
  "[::]")  HOST="[::1]" ;;
esac

healthy() {
  for _ in $(seq 1 20); do
    if command -v curl >/dev/null; then
      if curl -fsS "http://$HOST:$PORT/api/health" >/dev/null 2>&1; then return 0; fi
    elif systemctl is-active --quiet "$APP"; then
      return 0
    fi
    sleep 1
  done
  return 1
}

say "Starting $APP"
systemctl start "$APP" || true
if healthy; then
  say "InfraPulse $NEW_VERSION is running. A copy of the previous database is in $BACKUP."
  if [ "$WAS_ACTIVE" -eq 0 ]; then warn "the service was not running before the update; it is running now"; fi
  exit 0
fi

warn "the new version did not become healthy; rolling back to $OLD_VERSION"
journalctl -u "$APP" -n 30 --no-pager || true
systemctl stop "$APP" || true
install -m 0755 "$PREFIX/infrapulse.previous" "$PREFIX/infrapulse"
for f in infrapulse.db infrapulse.db-wal infrapulse.db-shm; do
  rm -f "$DATA_DIR/$f"
  if [ -f "$BACKUP/$f" ]; then cp -p "$BACKUP/$f" "$DATA_DIR/$f"; fi
done
systemctl start "$APP" || true
if healthy; then
  die "update failed; $OLD_VERSION was restored and is running"
fi
die "update failed and the rollback did not start cleanly; check: journalctl -u $APP"
