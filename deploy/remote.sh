#!/usr/bin/env bash
# Runs on the Pi as root, from the bundle deploy.sh copied there:
#   bash remote.sh shadow|live|keep
# Sets the host up for snapshots, installs resinbot and its unit, and restarts it. If the
# new version doesn't stay up, the previous one is put back.
set -euo pipefail
cd "$(dirname "$0")"
readonly bundle=$PWD
trap 'rm -rf "$bundle"' EXIT

readonly SERVICE=resinbot
readonly BIN=/usr/local/bin/resinbot
readonly UNIT=/etc/systemd/system/resinbot.service
readonly DROP_INS=/etc/systemd/system/resinbot.service.d
readonly SHADOW=$DROP_INS/shadow.conf
readonly ENV_FILE=/etc/resinbot/resinbot.env
readonly SHARE=/usr/local/share/resinbot
readonly PREVIOUS=$SHARE/previous

step() { printf '  - %s\n' "$*"; }
fail() {
  printf 'ERROR: %s\n' "$*" >&2
  exit 1
}

mode=${1:-keep}
case $mode in shadow | live | keep) ;; *) fail "usage: remote.sh shadow|live|keep" ;; esac
[[ $EUID -eq 0 ]] || fail "remote.sh must run as root"
sha256sum --quiet -c SHA256SUMS || fail "the copy is damaged; deploy again"
command -v ffmpeg >/dev/null || fail "ffmpeg is missing; install it first: sudo apt install ffmpeg"

# --- The host, set up for snapshots (idempotent) ---

# ffmpeg asks for an 8 MiB UDP receive buffer, so a keyframe's burst of packets isn't
# dropped; the kernel caps it at net.core.rmem_max.
echo "net.core.rmem_max = 8388608" >/etc/sysctl.d/99-resinbot.conf
sysctl -q -w net.core.rmem_max=8388608

# While WiFi dozes, the access point buffers frames for it and loses much of each camera
# keyframe's burst, so snapshots come through torn. NetworkManager's setting sticks across
# reconnects; iw applies it to the live link now.
if [[ -d /etc/NetworkManager/conf.d ]]; then
  printf '[connection]\nwifi.powersave = 2\n' >/etc/NetworkManager/conf.d/99-resinbot-wifi.conf
  nmcli general reload conf 2>/dev/null || true
fi
if command -v iw >/dev/null; then
  for iface in $(iw dev | awk '$1 == "Interface" { print $2 }'); do
    iw dev "$iface" set power_save off || true
  done
fi
step "UDP buffer raised, WiFi power saving off"

install -d -m 755 "$(dirname "$ENV_FILE")"
if [[ ! -f $ENV_FILE ]]; then
  install -m 600 resinbot.env.example "$ENV_FILE"
  step "created $ENV_FILE from the example; add the Slack tokens there before going live"
fi
if [[ $mode == live ]] && grep -q 'replace-me' "$ENV_FILE"; then
  fail "$ENV_FILE still has the example's tokens; add the real ones before --live"
fi

# --- The previous version, kept for a rollback ---

rm -rf "$PREVIOUS"
install -d -m 755 "$PREVIOUS"
for file in "$BIN" "$UNIT" "$SHADOW" "$SHARE/REVISION"; do
  [[ -f $file ]] && cp -p "$file" "$PREVIOUS/"
done

restore_previous() {
  [[ -f $PREVIOUS/resinbot ]] || return 1
  install -m 755 "$PREVIOUS/resinbot" "$BIN.new" && mv -f "$BIN.new" "$BIN"
  [[ -f $PREVIOUS/resinbot.service ]] && install -m 644 "$PREVIOUS/resinbot.service" "$UNIT"
  if [[ -f $PREVIOUS/shadow.conf ]]; then
    install -d -m 755 "$DROP_INS"
    install -m 644 "$PREVIOUS/shadow.conf" "$SHADOW"
  else
    rm -f "$SHADOW"
  fi
  [[ -f $PREVIOUS/REVISION ]] && install -m 644 "$PREVIOUS/REVISION" "$SHARE/REVISION"
  systemctl daemon-reload
  systemctl restart "$SERVICE" || true
}

# --- The new version ---

install -m 755 resinbot "$BIN.new" && mv -f "$BIN.new" "$BIN"
install -m 644 resinbot.service "$UNIT"
case $mode in
  shadow)
    install -d -m 755 "$DROP_INS"
    install -m 644 shadow.conf "$SHADOW"
    ;;
  live)
    rm -f "$SHADOW"
    rmdir "$DROP_INS" 2>/dev/null || true
    ;;
esac
install -m 644 REVISION "$SHARE/REVISION"
running=live
[[ -f $SHADOW ]] && running=shadow
systemctl daemon-reload
systemctl enable --quiet "$SERVICE"
step "installed $(head -n 1 REVISION | cut -c 1-80) in $running mode; restarting the service"
systemctl restart "$SERVICE" || true

# Ready (Type=notify), and still the same process 20 s later: no crash, no restart loop.
healthy() {
  systemctl is-active --quiet "$SERVICE" || return 1
  local pid
  pid=$(systemctl show -P MainPID "$SERVICE")
  for _ in $(seq 20); do
    sleep 1
    systemctl is-active --quiet "$SERVICE" || return 1
    [[ $(systemctl show -P MainPID "$SERVICE") == "$pid" ]] || return 1
  done
}

this_run() {
  journalctl --no-pager -o cat _SYSTEMD_INVOCATION_ID="$(systemctl show -P InvocationID "$SERVICE")" |
    tail -n 15 | sed 's/^/      /'
}

if healthy; then
  step "running and staying up:"
  this_run
  exit 0
fi
step "the new version didn't stay up:"
this_run
if restore_previous && healthy; then
  fail "the new version failed; the previous one ($(head -n 1 "$SHARE/REVISION" 2>/dev/null | cut -c 1-80)) is running again"
fi
fail "the new version failed, and there is no working previous version to go back to"
