# resinBotRust

A Slack bot for Elegoo resin printers that speak SDCP v3 (developed with two Saturn 4
Ultras). It watches the printers on the LAN, answers mentions with their status and camera
snapshots, and posts print starts, pauses, completions and errors to a channel.

It is a Rust rewrite of [resinBot](https://github.com/Denhac/resinBot)'s printer server and
Slack bot, made to keep working when printers drop off and come back.
[docs/design.md](docs/design.md) has the design, the reasons for it, and the progress.

**Status:** phase 1 of 3. The printer part runs in **shadow mode**: it watches the
printers and writes each post it would make to its log. Slack comes in phase 2; until then
the Python bot keeps answering in Slack.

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
| `resinbot run --no-slack` | the service, in shadow mode (what the unit runs for now) |
| `resinbot discover` | finds the printers once and lists them |
| `resinbot snapshot <ip or name> [-o file.jpg]` | takes one camera snapshot. The printer allows two video streams at once, so it may be refused while another viewer is watching |

## Dependencies

| crate | why |
|---|---|
| tokio | timeouts and `select!` make each connection one readable loop; the process and signal handling |
| tokio-tungstenite, futures-util | the printers' websockets (and, in phase 2, Slack's) |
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
