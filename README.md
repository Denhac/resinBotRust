# resinBotRust

A Slack bot for Elegoo resin printers that speak SDCP v3 (developed with two Saturn 4
Ultras). It watches the printers on the LAN, answers mentions with their status and camera
snapshots, and posts print starts, pauses, completions and errors to a channel.

It is a Rust rewrite of [resinBot](https://github.com/Denhac/resinBot)'s printer server and
Slack bot, made to keep working when printers drop off and come back.
[docs/operations.md](docs/operations.md) is for whoever looks after it: logs, failures,
rollback. [docs/design.md](docs/design.md) has the design, the reasons for it, and the
progress.

**Status:** live in Slack since 2026-12-13, replacing the Python bot. The old Pi was
retired the same day, with the Python left installed for a rollback (below).

## Requirements

- A Raspberry Pi (or any Linux machine) on the same network segment as the printers:
  discovery is a UDP broadcast.
- `ffmpeg`, for camera snapshots: `sudo apt install ffmpeg`.
- To build: Rust (stable), and for the Pi the `aarch64-unknown-linux-musl` target and
  `clang`, as in [.cargo/config.toml](.cargo/config.toml).

## Build and test

```shell
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release --target aarch64-unknown-linux-musl   # a static binary for the Pi
```

The tests compare every text and decision with the Python's own output, kept in
[testdata/golden/](testdata/README.md). They also run a fake printer over websockets and
a stand-in ffmpeg.

## Deploy

```shell
SSHPASS=… deploy/deploy.sh --shadow connect-pi   # without Slack: posts go to the journal
SSHPASS=… deploy/deploy.sh --live connect-pi     # with Slack (phase 2)
SSHPASS=… deploy/deploy.sh connect-pi            # a new build, keeping the Pi's mode
```

- **What it installs:** it builds the program and installs it on the Pi as
  `resinbot.service`. It also raises the UDP receive buffer and turns WiFi power saving
  off, both for snapshots.
- **If the new version fails:** it waits for the service to stay up, and if it doesn't,
  the previous version is put back.
- **The settings,** `/etc/resinbot/resinbot.env`, are created from
  [packaging/resinbot.env.example](packaging/resinbot.env.example) only when missing, and
  never overwritten.
- **Options:** `--help` lists them.
- **Passwords:** `SSHPASS` logs in with a password, through `sshpass`. sudo uses
  `PI_SUDO_PASSWORD`, or `SSHPASS`.

Logs:

```shell
ssh connect-pi journalctl -u resinbot -f
ssh connect-pi journalctl -u resinbot -g shadow      # the posts shadow mode would have made
```

## Commands

| command | does |
|---|---|
| `resinbot run` | the service: answers mentions, posts print transitions to `NOTIFY_CHANNEL` |
| `resinbot run --no-slack` | the same in shadow mode: posts go to the journal, and no snapshots are taken |
| `resinbot discover` | finds the printers once and lists them |
| `resinbot snapshot <ip or name> [-o file.jpg]` | takes one camera snapshot. The printer allows two video streams at once, so it may be refused while another viewer is watching |
| `resinbot test <ip or name>` | checks the Slack setup end to end: both tokens, then a test post and a snapshot in `NOTIFY_CHANNEL`. It needs the settings: `sudo sh -c 'set -a; . /etc/resinbot/resinbot.env; resinbot test left'` |

## Rolling back to the Python bot

The Python resinBot stays installed on its old Pi, with both its units stopped and
disabled. Only one bot may be connected to the Slack app at a time, so stop this one first:

```shell
ssh -t connect-pi sudo systemctl disable --now resinbot
ssh -t resin-pi sudo systemctl enable --now resinbot-server resinbot-bot
```

To come back, run the same commands with the roles swapped.

## Dependencies

| crate | why |
|---|---|
| tokio | timeouts and `select!` make each connection one readable loop; the process and signal handling |
| tokio-tungstenite, futures-util | the printers' websockets, and Slack's Socket Mode |
| reqwest | Slack's Web API: posts and file uploads |
| rustls, webpki-roots | TLS for Slack, with ring and roots built into the binary, so it cross-compiles with clang alone and doesn't depend on the Pi's CA files |
| serde_json | the printers' messages; read leniently, field by field |
| regex | ffmpeg's log lines, for each frame's damage |
| chrono | Slack date tokens and their fallback text, in the Pi's time zone |
| uuid | SDCP request IDs |
| clap | the command line |
| log, env_logger | logging to the journal |
| anyhow | errors at the top level |
| sd-notify | systemd's readiness and watchdog |
| libc | SIGTERM for ffmpeg, so the camera gets an RTSP TEARDOWN |

## Licence

MIT; see [LICENSE](LICENSE).
