#!/usr/bin/env bash
# Builds resinbot for 64-bit Raspberry Pi OS and installs it on a Pi over SSH. Run with
# --help for usage.
set -euo pipefail
umask 077

readonly TARGET=aarch64-unknown-linux-musl
repo=$(cd "$(dirname "$0")/.." && pwd)
readonly repo

usage() {
  cat <<'EOF'
Usage:
  deploy/deploy.sh [--shadow | --live] [--user USER] [--skip-build] HOST

Builds the program, copies it to HOST with its systemd unit, and installs it there:
- the program in /usr/local/bin
- the unit as resinbot.service
- /etc/resinbot/resinbot.env, from the example, only if it doesn't exist yet

It also raises the UDP receive buffer limit and turns WiFi power saving off, both for
camera snapshots. It then restarts the service and waits for it to stay up. If the new
version fails, the previous one is put back.

--shadow    Run without Slack: each post goes to the journal instead.
--live      Run with Slack (needs the tokens in /etc/resinbot/resinbot.env).
            Neither keeps the Pi's current mode.

Options:
  --user USER   SSH user (default: rpi)
  --skip-build  Deploy the binary already built in target/
  -h, --help

Passwords: set SSHPASS to log in with a password instead of an SSH key (needs sshpass).
sudo on the Pi uses PI_SUDO_PASSWORD, or SSHPASS if that is unset, or asks.

Logs: ssh HOST journalctl -u resinbot -f
EOF
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

mode=keep
host=""
user=rpi
build=true
while (( $# )); do
  case $1 in
    -h | --help) usage; exit 0 ;;
    --shadow) mode=shadow ;;
    --live) mode=live ;;
    --user) user=${2:?--user needs a value}; shift ;;
    --skip-build) build=false ;;
    -*) die "unknown option: $1 (see --help)" ;;
    *) [[ -z $host ]] || die "one host at a time"; host=$1 ;;
  esac
  shift
done
[[ -n $host ]] || { usage >&2; exit 2; }
if [[ -n ${SSHPASS:-} ]] && ! command -v sshpass >/dev/null; then
  die "SSHPASS is set but sshpass isn't installed"
fi

work=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/resinbot-deploy.XXXXXX")
cleanup() {
  local socket
  for socket in "$work"/ssh-*; do
    [[ -S $socket ]] && ssh -o ControlPath="$socket" -O exit placeholder 2>/dev/null
  done
  rm -rf "$work"
}
trap cleanup EXIT

# One connection, shared by every command, so a password is typed at most once.
ssh_opts=(
  -o ConnectTimeout=10 -o ServerAliveInterval=15 -o ServerAliveCountMax=4
  -o StrictHostKeyChecking=accept-new
  -o ControlMaster=auto -o "ControlPath=$work/ssh-%C" -o ControlPersist=120
)

# Callers pass remote commands as strings built here, so expanding them locally is intended.
# shellcheck disable=SC2029
remote() {
  if [[ -n ${SSHPASS:-} ]]; then
    sshpass -e ssh -o PreferredAuthentications=password,keyboard-interactive "${ssh_opts[@]}" "$user@$host" "$@"
  else
    ssh "${ssh_opts[@]}" "$user@$host" "$@"
  fi
}

sudo_password=${PI_SUDO_PASSWORD:-${SSHPASS:-}}

# Runs COMMAND as root on the host, with whatever sudo needs. The password goes to sudo on
# standard input, never on a command line.
remote_sudo() {
  local command=$1
  if remote sudo -n true 2>/dev/null; then
    remote "sudo -n $command" </dev/null
    return
  fi
  if [[ -z $sudo_password ]]; then
    [[ -t 0 ]] || { echo "ERROR: sudo on $host needs a password; set PI_SUDO_PASSWORD" >&2; return 1; }
    read -rsp "sudo password for $user@$host: " sudo_password
    echo
  fi
  printf '%s\n' "$sudo_password" | remote "sudo -S -p '' $command"
}

if $build; then
  if command -v rustup >/dev/null && ! rustup target list --installed | grep -qx "$TARGET"; then
    die "the $TARGET target is missing; run: rustup target add $TARGET"
  fi
  echo "==> building for $TARGET"
  (cd "$repo" && cargo build --quiet --release --target "$TARGET")
fi
binary=$repo/target/$TARGET/release/resinbot
[[ -x $binary ]] || die "no binary at $binary; run without --skip-build"

# What is deployed: the commit, marked dirty when the working tree has changes.
revision=$(cd "$repo" && git rev-parse --short HEAD 2>/dev/null || echo unknown)
if [[ -n $(cd "$repo" && git status --porcelain 2>/dev/null) ]]; then
  revision+="-dirty"
fi
revision+=" $(cd "$repo" && git log -1 --format=%s 2>/dev/null || true)"

bundle=$work/bundle
mkdir -p "$bundle"
cp "$binary" "$repo/packaging/resinbot.service" "$repo/packaging/shadow.conf" \
  "$repo/packaging/resinbot.env.example" "$repo/deploy/remote.sh" "$bundle/"
printf '%s\n' "$revision" >"$bundle/REVISION"
(cd "$bundle" && sha256sum resinbot resinbot.service shadow.conf resinbot.env.example remote.sh REVISION >SHA256SUMS)
chmod -R go+rX "$bundle"

echo "==> deploying $revision to $host ($mode mode)"
dir=$(remote mktemp -d) || die "can't reach $host"
status=0
if tar -C "$bundle" -cf - . | remote tar -C "$dir" -xf -; then
  remote_sudo "bash $dir/remote.sh $mode" || status=$?
else
  echo "ERROR: copying to $host failed" >&2
  status=1
fi
# remote.sh deletes the files itself, but not if sudo or the copy failed.
remote rm -rf "$dir" || true
exit "$status"
