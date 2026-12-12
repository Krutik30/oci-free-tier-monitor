#!/usr/bin/env bash
# Remove InfraPulse.
#
# Usage:
#   sudo /opt/infrapulse/uninstall.sh              # asks whether to delete data
#   sudo /opt/infrapulse/uninstall.sh --keep-data  # keep config, database and user
#   sudo /opt/infrapulse/uninstall.sh --purge      # delete everything (no prompt)
#
# Always removed: the service, the binary and scripts in /opt/infrapulse.
# Your data: /etc/infrapulse (config, initial password) and
# /var/lib/infrapulse (metrics history, settings, accounts, tokens),
# plus the 'infrapulse' system user.

set -euo pipefail

APP=infrapulse
PREFIX=/opt/infrapulse
CONF_DIR=/etc/infrapulse
DATA_DIR=/var/lib/infrapulse
UNIT=/etc/systemd/system/infrapulse.service
MODE=ask

say() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31mERROR:\033[0m %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --keep-data) MODE=keep; shift ;;
    --purge)     MODE=purge; shift ;;
    -h|--help)   sed -n '2,12p' "$0"; exit 0 ;;
    *)           die "unknown option: $1 (see --help)" ;;
  esac
done

[ "$(id -u)" -eq 0 ] || die "run as root, e.g. sudo $0"

if [ "$MODE" = ask ]; then
  echo "This removes the InfraPulse service and program files."
  echo "Your data is in:"
  echo "  $CONF_DIR    (configuration)"
  echo "  $DATA_DIR  (metrics history, settings, admin account, API tokens)"
  answer=""
  if [ -r /dev/tty ]; then
    read -r -p "Delete this data as well? Type 'delete' to delete, anything else keeps it: " answer < /dev/tty || true
  fi
  if [ "$answer" = "delete" ]; then MODE=purge; else MODE=keep; fi
fi

if systemctl list-unit-files "$APP.service" >/dev/null 2>&1; then
  say "Stopping and disabling the service"
  systemctl disable --now "$APP" >/dev/null 2>&1 || true
fi
rm -f "$UNIT"
rm -rf "/etc/systemd/system/$APP.service.d"
systemctl daemon-reload || true
systemctl reset-failed "$APP" >/dev/null 2>&1 || true

say "Removing $PREFIX"
rm -rf "$PREFIX"

if [ "$MODE" = purge ]; then
  say "Deleting configuration and data"
  rm -rf "$CONF_DIR" "$DATA_DIR"
  if id "$APP" >/dev/null 2>&1; then
    userdel "$APP" >/dev/null 2>&1 || true
  fi
  if getent group "$APP" >/dev/null 2>&1; then
    groupdel "$APP" >/dev/null 2>&1 || true
  fi
  say "InfraPulse has been removed completely."
else
  say "InfraPulse has been removed. Kept:"
  echo "  $CONF_DIR"
  echo "  $DATA_DIR"
  echo "  system user '$APP'"
  echo "Reinstalling later reuses them. To delete them now: sudo rm -rf $CONF_DIR $DATA_DIR && sudo userdel $APP"
fi
