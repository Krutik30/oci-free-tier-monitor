#!/usr/bin/env bash
# InfraPulse installer for Ubuntu (and other systemd-based Linux).
#
# Usage:
#   sudo ./install.sh                       # from an extracted release archive
#   sudo ./install.sh --release-url URL     # download the matching release first
#   sudo ./install.sh --tarball FILE        # install from a downloaded archive
#
# Options:
#   --release-url URL   Base URL that contains the release assets, for example
#                       https://github.com/<owner>/<repo>/releases/latest/download
#                       (or set INFRAPULSE_RELEASE_BASE_URL)
#   --tarball FILE      Use a local infrapulse-linux-<arch>.tar.gz
#   --bind ADDR:PORT    Listen address written to a NEW config (default 127.0.0.1:8080)
#   --no-start          Install but do not start the service
#
# What it does: detects the CPU architecture, obtains and verifies the matching
# release, creates the 'infrapulse' system user and directories, writes a config
# if none exists, initialises SQLite and the admin account, installs and starts
# the systemd service. It never opens firewall ports and never prints passwords.
# Re-running it on an existing installation keeps the config and the data.

set -euo pipefail

# ----------------------------------------------------------------------------
# Release location. Leave empty here and pass --release-url, or set the
# default once your repository publishes releases, e.g.
#   RELEASE_BASE_URL_DEFAULT="https://github.com/<owner>/<repo>/releases/latest/download"
RELEASE_BASE_URL_DEFAULT=""
# ----------------------------------------------------------------------------

APP=infrapulse
PREFIX=/opt/infrapulse
CONF_DIR=/etc/infrapulse
DATA_DIR=/var/lib/infrapulse
UNIT=/etc/systemd/system/infrapulse.service

RELEASE_BASE_URL="${INFRAPULSE_RELEASE_BASE_URL:-$RELEASE_BASE_URL_DEFAULT}"
TARBALL=""
BIND=""
START=1

say()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mWARNING:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31mERROR:\033[0m %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --release-url) RELEASE_BASE_URL="${2:?--release-url needs a value}"; shift 2 ;;
    --tarball)     TARBALL="${2:?--tarball needs a file}"; shift 2 ;;
    --bind)        BIND="${2:?--bind needs ADDR:PORT}"; shift 2 ;;
    --no-start)    START=0; shift ;;
    -h|--help)     sed -n '2,22p' "$0"; exit 0 ;;
    *)             die "unknown option: $1 (see --help)" ;;
  esac
done

# 0. Prerequisites ------------------------------------------------------------
[ "$(id -u)" -eq 0 ] || die "run as root, e.g. sudo $0"
[ "$(uname -s)" = "Linux" ] || die "InfraPulse supports Linux only"
if ! command -v systemctl >/dev/null || [ ! -d /run/systemd/system ]; then die "systemd is required"; fi
for tool in tar sha256sum install runuser useradd; do
  command -v "$tool" >/dev/null || die "missing required tool: $tool"
done

# 1. Architecture -------------------------------------------------------------
case "$(uname -m)" in
  x86_64|amd64)  ARCH=amd64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) die "unsupported architecture $(uname -m); releases exist for amd64 and arm64" ;;
esac
say "Architecture: $ARCH"

# 2. Obtain the release -------------------------------------------------------
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ -n "$TARBALL" ]; then
  [ -f "$TARBALL" ] || die "tarball not found: $TARBALL"
  say "Using local archive $TARBALL"
  tar -xzf "$TARBALL" -C "$WORK"
  SRC="$WORK/infrapulse"
elif [ -x "$SCRIPT_DIR/infrapulse" ] && [ -f "$SCRIPT_DIR/infrapulse.service" ]; then
  say "Using files next to this script ($SCRIPT_DIR)"
  SRC="$SCRIPT_DIR"
else
  [ -n "$RELEASE_BASE_URL" ] || die "no release location configured.
  Pass --release-url https://github.com/<owner>/<repo>/releases/latest/download
  (or set INFRAPULSE_RELEASE_BASE_URL, or edit RELEASE_BASE_URL_DEFAULT in this script)."
  command -v curl >/dev/null || die "curl is required to download releases"
  ASSET="infrapulse-linux-${ARCH}.tar.gz"
  say "Downloading $ASSET"
  curl -fsSL --proto '=https' --tlsv1.2 -o "$WORK/$ASSET" "$RELEASE_BASE_URL/$ASSET" \
    || die "download failed: $RELEASE_BASE_URL/$ASSET"
  curl -fsSL --proto '=https' --tlsv1.2 -o "$WORK/SHA256SUMS" "$RELEASE_BASE_URL/SHA256SUMS" \
    || die "could not download SHA256SUMS from $RELEASE_BASE_URL"
  say "Verifying checksum"
  (cd "$WORK" && grep " $ASSET\$" SHA256SUMS | sha256sum -c --quiet -) || die "checksum mismatch for $ASSET"
  tar -xzf "$WORK/$ASSET" -C "$WORK"
  SRC="$WORK/infrapulse"
fi
[ -x "$SRC/infrapulse" ] || die "release archive does not contain the infrapulse binary"
VERSION="$("$SRC/infrapulse" version 2>/dev/null || true)"
[ -n "$VERSION" ] || die "the binary does not run on this machine (wrong architecture or glibc too old?)"
say "Installing $VERSION"

# 3. Service user -------------------------------------------------------------
if ! id "$APP" >/dev/null 2>&1; then
  say "Creating system user '$APP'"
  useradd --system --user-group --home-dir "$DATA_DIR" --no-create-home \
    --shell /usr/sbin/nologin --comment "InfraPulse monitor" "$APP"
fi

# 4. Directories --------------------------------------------------------------
install -d -m 0755 -o root -g root "$PREFIX"
install -d -m 0750 -o root -g "$APP" "$CONF_DIR"
install -d -m 0700 -o "$APP" -g "$APP" "$DATA_DIR"

# 5. Files ---------------------------------------------------------------------
if systemctl is-active --quiet "$APP"; then
  say "Stopping the running service for the upgrade"
  systemctl stop "$APP"
fi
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

# Remember where releases come from, for update.sh.
if [ -n "$RELEASE_BASE_URL" ]; then
  printf 'RELEASE_BASE_URL=%s\n' "$RELEASE_BASE_URL" > "$CONF_DIR/install.conf"
  chmod 0644 "$CONF_DIR/install.conf"
fi

# 6. Configuration (never overwritten) ---------------------------------------
if [ ! -f "$CONF_DIR/infrapulse.env" ]; then
  say "Writing default configuration to $CONF_DIR/infrapulse.env"
  install -m 0640 -o root -g "$APP" "$SRC/infrapulse.env.example" "$CONF_DIR/infrapulse.env"
  if [ -n "$BIND" ]; then
    sed -i "s|^INFRAPULSE_BIND=.*|INFRAPULSE_BIND=$BIND|" "$CONF_DIR/infrapulse.env"
  fi
else
  say "Keeping existing configuration $CONF_DIR/infrapulse.env"
  if [ -n "$BIND" ]; then warn "--bind ignored because a configuration already exists; edit the file instead"; fi
fi

# 7. Database + admin account -------------------------------------------------
say "Initialising the database"
PASSWORD="$(runuser -u "$APP" -- "$PREFIX/infrapulse" init --config "$CONF_DIR/infrapulse.env")" \
  || die "initialisation failed; see the messages above"
if [ -n "$PASSWORD" ]; then
  ( umask 077; printf '%s\n' "$PASSWORD" > "$CONF_DIR/initial-admin-password" )
  chown root:root "$CONF_DIR/initial-admin-password"
  NEW_PASSWORD=1
else
  NEW_PASSWORD=0
fi
unset PASSWORD

# 8. systemd service ------------------------------------------------------------
install -m 0644 -o root -g root "$SRC/infrapulse.service" "$UNIT"
systemctl daemon-reload
systemctl enable "$APP" >/dev/null 2>&1

BIND_NOW="$( (grep -E '^INFRAPULSE_BIND=' "$CONF_DIR/infrapulse.env" || true) | tail -n1 | cut -d= -f2- | tr -d '"'"'"' ')"
BIND_NOW="${BIND_NOW:-127.0.0.1:8080}"
PORT="${BIND_NOW##*:}"
HOST="${BIND_NOW%:*}"
case "$HOST" in
  0.0.0.0) HOST=127.0.0.1 ;;
  "[::]")  HOST="[::1]" ;;
esac

if [ "$START" -eq 1 ]; then
  say "Starting $APP"
  systemctl restart "$APP"
  ok=0
  if command -v curl >/dev/null; then
    for _ in $(seq 1 20); do
      if curl -fsS "http://$HOST:$PORT/api/health" >/dev/null 2>&1; then ok=1; break; fi
      sleep 1
    done
  else
    sleep 3
    if systemctl is-active --quiet "$APP"; then ok=1; fi
  fi
  [ "$ok" -eq 1 ] || { journalctl -u "$APP" -n 30 --no-pager || true; die "the service did not become healthy"; }
fi

# 9. Next steps -----------------------------------------------------------------
cat <<EOF

InfraPulse $VERSION is installed.

  Listening on : http://$BIND_NOW   (from $CONF_DIR/infrapulse.env)
  Data         : $DATA_DIR
  Logs         : journalctl -u $APP -f
  Update       : sudo $PREFIX/update.sh
  Uninstall    : sudo $PREFIX/uninstall.sh

EOF
if [ "$NEW_PASSWORD" -eq 1 ]; then
  cat <<EOF
Sign in as 'admin'. The initial password is stored in a root-only file:
  sudo cat $CONF_DIR/initial-admin-password
Change it under Settings, then delete the file:
  sudo rm $CONF_DIR/initial-admin-password

EOF
else
  cat <<EOF
Existing admin account kept. Forgot the password?
  sudo -u $APP $PREFIX/infrapulse reset-password --config $CONF_DIR/infrapulse.env

EOF
fi
cat <<EOF
Open the dashboard from your own computer (no ports are opened by this script):
  * SSH tunnel:  ssh -L 8080:127.0.0.1:$PORT ubuntu@<vm-public-ip>   then http://localhost:8080
  * Tailscale:   sudo tailscale serve --bg $PORT                    then https://<vm-name>.<tailnet>.ts.net
See docs/INSTALLATION.md and docs/SECURITY.md for details.
EOF
