# Design: resinBot in Rust

Status: draft 3, 2026-12-13. The user settled draft 2's open questions the same day (see
"Settled with the user"). All three phases are done, and the bot is live (see "Progress").

Rewrites the Slack-to-printer pipeline of the Python resinBot (`Denhac/resinBot`, at
`ded6401`) in Rust. That is the printer server (`printer_server.py`) and the Slack bot
(`slack_bot.py`). Sister projects: prusaConnectCamera (Rust, `Denhac/prusaConnectPiCamRs`)
and prusa-connect-local-bot (Go). They are all part of the same 3D printing setup.

Real host names, addresses and IDs are kept out of this file (see "Site details").

## Progress

**Phase 0, done on 2026-12-13.** The milestone is the user's review and commit.
- **Toolchain.**
  - A throwaway probe was cross-compiled for `aarch64-unknown-linux-musl` with the planned
    TLS stack. It ran on `connect-pi`: a 3.8 MB static binary.
  - It got `ok: true` from `https://slack.com/api/api.test`, completed a TLS handshake with
    Slack's websocket host, received both printers' discovery replies, and exchanged
    messages with both over `ws://`.
  - `Cargo.lock` has ring and no aws-lc (see D5).
- **Recordings on `connect-pi`, from both printers:**
  - discovery replies
  - 40 s of websocket traffic each, one idle and one printing
  - cmd 386 on and off
  - a 25 s ffmpeg 7.1.5 capture each
  - one raw H.264 recording, used for the damage test below

  Everything was edited into made-up values in `testdata/`, and `testdata/README.md` lists
  it. The new facts are under "Checked on the Pis".
- **ffmpeg 7.1 keeps the order the capture code needs.** ffmpeg 7 decodes and filters on
  separate threads, which could have broken it. A stream with three keyframes cut short
  was decoded at full speed. Each damaged frame's `concealing N DC …` and
  `corrupt decoded frame` lines still came before its `Parsed_showinfo` line, with 81%,
  58% and 32% of the frame concealed.
- **Slack app checked.** Its bot token has exactly `files:write`, `app_mentions:read` and
  `chat:write`, and `apps.connections.open` works with the app token. Neither token was
  displayed.
- **Python goldens.** `testdata/python/make_goldens.py` ran the Python's own functions on
  made-up printers, with a fixed clock and the Pis' time zone. It wrote 11 golden files:
  - every reply and post text
  - whole mention flows
  - watcher sequences
  - discovery reconcile
  - the ffmpeg damage and mpjpeg readers
- **Nothing was changed on either Pi.** Every probe and recording was removed from
  `connect-pi` afterwards.

The user committed phase 0 the same day.

**Phase 1, built and deployed in shadow mode on 2026-12-13.** What is left is the few
days of shadow running and the comparison with #bots.
- **Built:**
  - `printers/`: sdcp, discovery, the registry with the reconcile, connections, capture
  - `supervise.rs`
  - the watcher and every text, `bot/render.rs` and `bot/watcher.rs`
  - the CLI: `run --no-slack`, `discover`, `snapshot`
  - `packaging/`, and `deploy/deploy.sh` with `deploy/remote.sh`
- **Checks:** 30 tests pass; `cargo clippy --all-targets -- -D warnings` and `cargo fmt
  --check` are clean. Code that phase 2 will call carries
  `#[expect(dead_code, reason = …)]`, so the build errors once that code is used and the
  attribute can come off.
- **Each test was checked by breaking what it covers.** Five behaviours were broken on
  purpose:
  - the silence limit
  - the idle-and-done rule
  - the progress format
  - switching the stream off
  - the moved-printer rule

  All five are now caught. Getting there took two fixes: the first silence breakage was
  itself wrong (zero times 1000 is zero), and the goldens lacked a printer dropping to idle
  with every layer done but print status 0. `make_goldens.py` gained that case; only
  `watcher.json` changed.
- **Deployed to `connect-pi`** with `deploy.sh --shadow`:
  - Both printers were found and connected within seconds.
  - `rmem_max` is now 8 MiB, and WiFi power save is off.
  - The service uses 2.2 MiB of memory.
  - `snapshot` took an intact frame from each printer: 10 s and 16 s, each including 5 s
    of discovery.
- **The outage the Python missed, recreated.** One printer's route was blackholed on
  `connect-pi` for 150 s. TCP sees no error in that case, so only the silence limit can
  notice.

  | time | event |
  |---|---|
  | 12:09:23 | route blackholed |
  | 12:10:26 | "Lost connection … no message for 90s", 90 s after the last message |
  | 12:10:31 | the first failed retry, logged once (then retries at 5, 10, 20, 40, 60 s, quietly) |
  | 12:11:53 | route back |
  | 12:12:46 | "Connected to printer …, after 5 failed attempt(s)" |

  The service restarted 0 times.
- **The first real transition matched.** The right printer finished a print at about
  12:44.
  - The shadow log's "finished a print" post matched the Python's #bots post word for
    word: file, layers and print time.
  - It was seen 23 s before the Python saw it; both sample every 10 s.
  - The channel differs only because `connect-pi` still has the example settings file
    (`#bots`, not its ID). Cutover copies the real file.
- **Left for the milestone:** a few days of shadow running. Then compare its
  `[shadow] would post` lines (`journalctl -u resinbot -g shadow`) with what the Python
  posted to #bots over the same days. The user committed phase 1 and moved on to phase 2
  after the first match.

**Phase 2, built and live on `connect-pi` on 2026-12-13.** Python's `resinbot-bot` is
stopped and disabled on `resin-pi`. Its `resinbot-server` ran on for a quick rollback until
the Pi was retired later that day (phase 3).
- **Built:**
  - `slack.rs`: the Socket Mode client, `chat.postMessage` and the three-step upload
  - `bot/commands.rs`, `bot/mention.rs`, and `post_event` with `watch` in `bot/mod.rs`
  - the `Fleet` and `Chat` interfaces, with fakes for the tests
  - the `test` command
- **Checks:** 43 tests pass; clippy and fmt are clean. The phase 1 `expect(dead_code)`
  markers are gone.
  - **The goldens:** every mention flow, every #bots post, the parser, the help text and
    the channel-ID rule match the Python's. They caught one real difference: the help
    text lists each keyword set alphabetically, and "rediscover" sorts before "refresh".
  - **Each Slack test was checked by breaking what it covers:**
    - acknowledging
    - answering a repeated event once
    - honouring `disconnect`
    - the silence limit
    - waiting out a 429
    - stopping on a refused token

    All six are caught. The `disconnect` test first passed for the wrong reason: its fake
    went quiet, so the silence limit reconnected instead. The fake now keeps pinging
    after it asks for a new connection.
- **The live window,** with the user's leave to stop the Python bot and post tests in
  #bots:
  1. The Python bot was stopped and disabled before the Rust one connected (D12).
  2. `/etc/resinbot/resinbot.env` was copied Pi to Pi over SSH without being shown.
  3. `deploy.sh --live`. Within a second the service was connected to Slack and both
     printers, and posting to #bots by its ID.
  4. `resinbot test left` checked both tokens, took a snapshot, posted, learned the
     channel ID, and uploaded. The user saw the post and the snapshot in #bots and
     called them sane.
- **Outage, the whole service.** `IPAddressDeny=any` on the unit dropped all its traffic,
  printers and Slack alike, for 180 s. That is a WiFi drop that leaves SSH up.

  | time | event |
  |---|---|
  | 13:20:55 | traffic blocked |
  | 13:22:01 | both printers: "no message for 90s" |
  | 13:22:49 | Slack: "no frame for 120s" |
  | 13:23:55 | block lifted |
  | 13:24:01 | both printers reconnected, after 4 failed attempts |
  | 13:24:23 | Slack reconnected, after 6 failed attempts |

  The service restarted 0 times.
- **Renewals:** Slack's routine renewals are now logged at info ("Connected to Slack
  again, as it asked"), so the journal shows them working.
- **A renewal against the real Slack.** With `SLACK_DEBUG_RECONNECTS=1` in a temporary
  runtime drop-in, Slack asked for a new connection 5 minutes after the start (13:33:18).
  The bot reconnected at once, with 0 restarts. The drop-in is gone again.
- **Mentions in Slack:** the user tried the commands and confirmed every reply.
- **Deployed as 0.2.0,** live.
- The user committed phase 2 the same day.

**Phase 3, done on 2026-12-13.**
- `docs/operations.md`:
  - what is installed where, and how to check the bot works
  - what each log line means, and what each failure looks like in Slack and in the
    journal
  - the settings
  - deploying and the three kinds of rollback: automatic, the previous build, and the
    Python bot
  - shadow mode
  - the checks after a change: today's live tests as recipes
  - retiring the old Pi
- The README points to it.
- The service had run from 13:33 with 0 restarts and no warnings when this was written.
- **`resin-pi` retired, 2026-12-13,** at the user's word: `resinbot-server` stopped and
  disabled too. The Python stays installed, so the rollback is both units enabled again.
  The live bot didn't notice: 0 restarts.

**After phase 3: the error audit, 2026-12-13.** `docs/error-audit.md` has the findings.
- At the user's word, findings 1 to 3 were fixed as 0.2.1, which is live:
  - a crash on a nonsense print-time estimate
  - status shown as live before, or after, the printer had refreshed it
  - an unreadable machine status read as idle
- Each fix has a test that fails when the fix is undone.
- Live checks, all passed, and each now a recipe in `docs/operations.md`:
  - a blackholed printer, again
  - the watchdog, with the process frozen
  - a failed deploy rolled back
  - a reboot
  - a start with no network
- Findings 4 to 7 were fixed next, as 0.2.2, each with tests that fail when it is undone.

## Summary

- **The same bot for Slack users.** It has the same mention commands, the same replies and
  the same posts in #bots. It uses the same Slack app and tokens.
- **One process, one binary,** `resinbot run`.
  - The part that talks to printers and the part that talks to Slack are separate
    modules, with a small in-code interface between them (`Fleet`).
  - The HTTP hop between the Python server and bot goes away, along with its failure
    modes.
- **It moves to `connect-pi`,** the aarch64 Pi 4 that runs the prusa-connect server and a
  camera. It is a static binary cross-compiled like the camera project's. The old Pi
  Zero W (`resin-pi`) keeps running the Python, untouched, until cutover. After cutover it
  is the rollback.
- **The reason for Rust is failure handling.**
  - Every connection, to printers and to Slack, has one loop that brings it back.
  - Every wait has a timeout.
  - A field a printer sends in an unexpected form shows as unknown, and never ends a task.
  - A task that does end is noticed: the process exits, and systemd restarts it. A
    watchdog catches a stalled process.
- **Not in scope:** `getFirmware.py` and `relay/`. They stay in the Python repository.

## Requirements

From the user, 2026-12-13:

1. Rewrite `resinbot-server` and `resinbot-bot` in Rust, as a **1-1 replacement** for
   Slack users.
2. Only the Slack-to-printer pipeline. No firmware download, no relay.
3. **Error handling through Rust's type system and ownership.** No more failures like the
   one `ded6401` fixed: printers that dropped off were never reconnected, and the bot
   reported weeks-old status as live.
4. **It runs on `connect-pi`** (aarch64), not on the old Pi Zero W.
5. **It reuses the Slack app and tokens** deployed on the old Pi.
6. **Separate processes are not required.** An in-code interface between the printer part
   and the Slack part is welcome. Small deliberate behaviour changes are fine.
7. **The repository:** `Denhac/resinBotRust`, new, not yet created on GitHub.
8. **The same project standards as the sister projects:**
   - The user reviews every change and makes every commit. Claude never commits.
   - Work stops at milestones for review.
   - Don't overengineer. Components stay small and simple to maintain.
   - Site details stay out of tracked files.

## Facts the design rests on

### What the Python does (read from the source at `ded6401`)

The Rust version keeps all of this unless "Deliberate changes" says otherwise.

- **Discovery.** It broadcasts `M99999` to UDP port 3000 and collects replies until none
  arrive for 5 s. Each reply's JSON (under `Data`, or bare) gives `MainboardID`, `Name`
  and `MachineName`. Printers are keyed by IP.
- **Background discovery.** It runs at start, then every 5 min, or every 30 s while no
  printer is known. A background pass never drops a printer. A manual `refresh` drops
  printers that neither answer nor are connected. A printer seen at a new IP (same
  mainboard ID) replaces its old entry. A reply without names never erases known names.
- **One websocket per printer,** to `ws://<ip>:3030/websocket`, with a 10 s connect
  timeout.
  - On connect it sends SDCP cmd 1 (attributes). It sends cmd 0 (status) every 30 s,
    because an idle printer pushes only attributes.
  - Any message counts as traffic. 90 s with no message counts as a dead connection.
  - A message is status if its `Topic` contains `status` or it has a `Status` key. It is
    attributes if its topic contains `attributes` or it has an `Attributes` key. Anything
    else is ignored.
  - After a lost connection it retries in 5 s. After failed connects it waits 5 s,
    doubling to 60 s. It logs the first failure only. A refresh skips the wait.
- **Request envelope:**
  `{"Id":"","Data":{"Cmd":n,"Data":{…},"RequestID":<uuid hex>,"MainboardID":…,"TimeStamp":<unix s>,"From":0},"Topic":"sdcp/request/<mainboard>"}`.
- **Screenshots.**
  - It opens a second, short-lived websocket and sends cmd 386 `{"Enable":1}`. It waits
    10 s for a reply that echoes the RequestID or has `Cmd` 386.
  - `Ack` 1, 2 and 3 are refusals: stream limit exceeded, camera not present, unknown
    error. `VideoUrl` (or `VideoURL`) defaults to `rtsp://<ip>:554/video`.
  - It runs ffmpeg on the stream: UDP transport, an 8 MiB buffer, keyframes only, one
    thread, showinfo, mpjpeg to stdout. It reads each frame's damage from ffmpeg's
    stderr ("concealing N DC", "corrupt decoded frame").
  - It takes the first intact keyframe, or the least damaged one. That is up to 3 ffmpeg
    sessions within 60 s, and no new session with under 5 s left.
  - It stops ffmpeg with SIGTERM, so the camera gets an RTSP TEARDOWN, and kills it after
    5 s.
  - It always sends cmd 386 `{"Enable":0}` afterwards.
- **Slack.**
  - **Mentions** (`app_mention`):
    - The bot replies in the mention's thread, or starts one on the mention.
    - Tokens are taken from the text with Slack entities removed, lower-cased.
    - Keywords:
      - help: `help`, `usage`, `commands`
      - refresh: `refresh`, `rediscover`, `rescan`
      - screenshot: `screenshot`, `webcam`, `cam`, `snapshot`, `picture`
      - status: `status`, `all`
    - Every other token is a substring filter on name, model or IP; any one match counts.
    - The reply is a header, then one post per printer, one at a time.
  - **The watcher** samples every printer's status every 10 s.
    - It turns each change of phase into a post in `NOTIFY_CHANNEL`: started, paused,
      resumed, completed (with a snapshot), cancelled, error.
    - A printer's first sample only sets the baseline. Disconnected printers are skipped.
    - Only status codes that every source agrees on are trusted, and the layer count
      settles how a print ended (see the comments in `slack_bot.py`).
  - **File uploads** need the channel's ID. If `NOTIFY_CHANNEL` is a name, the ID is
    learned from the first `chat.postMessage` reply.
- **Config:** `/etc/resinbot/resinbot.env` holds `SLACK_BOT_TOKEN`, `SLACK_APP_TOKEN` and
  `NOTIFY_CHANNEL`. In the live file, `NOTIFY_CHANNEL` is #bots' ID. `PRINTER_SERVER_URL`
  is the only other variable.

### Checked on the Pis, 2026-12-13

- **`resin-pi`** (old):
  - Pi Zero W, armv6l, Raspbian 12, ffmpeg 5.1.9, Python `ded6401`, both units active.
  - Both printers are connected, on the same /20 as the Pi.
  - Status messages also carry `ReleaseFilm` and `TimeLapseStatus`, which the bot doesn't
    use.
- **`connect-pi`** (new):
  - Raspberry Pi 4 Model B, 4 cores, 3.8 GB (0.8 GB used), Debian 13 Trixie, aarch64,
    systemd 257.
  - Runs `prusa-connect` (TCP 8080) and `prusa-connect-camera` (8554, 8555).
  - **It is on the printers' /20 over WiFi.** Both printers answer its `M99999` broadcast
    (Saturn 4 Ultra, firmware V1.5.2, SDCP V3.0.0), ping, and accept TCP on 3030.
  - **ffmpeg 7.1.5** is installed. The damage parsing was written against 5.1's log lines
    and must be checked on 7.1 (phase 0).
  - **`net.core.rmem_max` is 4 MiB.** ffmpeg's 8 MiB `-buffer_size` needs 8 MiB, which
    the Python's `install.sh` sets (as `deploy/remote.sh` now does).
  - **WiFi power save is on.** On the old Pi it caused about 5x more lost packets in
    camera keyframes. Turning it off is Pi-wide (see "Install").
  - SSH: user `rpi`, password only, the same password for sudo (`SSHPASS`, as in the
    sister projects).
  - Its time zone is America/Denver, as on `resin-pi`.

### What the printers send (recorded from `connect-pi`, 2026-12-13)

Saturn 4 Ultra, firmware V1.5.2, SDCP V3.0.0. Samples are in `testdata/sdcp/`.
- **Discovery replies** are `{"Id": …, "Data": {BrandName, FirmwareVersion, MachineName,
  MainboardID, MainboardIP, Name, ProtocolVersion}}`.
- **Every request is answered** with `sdcp/response/<mainboard>`: `Data.Cmd`,
  `Data.RequestID` and `Data.Data.Ack` (0). Status or attributes follow it.
  - For cmd 386, `Data.Data` also has `VideoUrl`, `rtsp://<ip>:554/video`, with the
    scheme.
  - The Python ignores responses, except during a capture. The Rust does the same.
- **An idle printer sends nothing unasked** apart from attributes when they change. The
  30 s status request is therefore what keeps an idle connection talking. It is answered
  at once, so the 90 s silence limit has a wide margin. A printing printer also pushes
  status by itself.
- **Attributes are pushed when they change,** for example when the video stream count
  goes up.
  - They carry `MaximumVideoStreamAllowed: 2` and `NumberOfVideoStreamConnected`.
  - Two cameras' worth of RTSP at once is the printer's limit. That is one more reason to
    capture one at a time.
- **Status** has `CurrentStatus` (a list), `PrintInfo` (`Status`, layers, ticks,
  `ErrorNumber`, `Filename`, `TaskId`), `TempOfUVLED` (a float), `ReleaseFilm` and
  `TimeLapseStatus`.

### ffmpeg 7.1.5 on `connect-pi` (recorded 2026-12-13)

- The capture command line works unchanged. `-fps_mode`, `-fpsprobesize` and
  `-buffer_size` are all accepted.
- Startup logs `decode_slice_header error` and `non-existing PPS` until the first
  parameter sets arrive. These lines come before the first frame and don't count as
  damage.
- **showinfo now logs two lines per frame:**
  - `… n: 0 pts: … s:1280x720 i:P iskey:1 type:I …`, which the Python's regex matches
  - `… color_range:unknown …`, which it rightly ignores
- **`corrupt decoded frame` now has the prefix `[vist#0:0/h264] [dec:h264 @ …]`,** and
  the line is otherwise unchanged. The damage lines come before their frame's showinfo
  line, as shown above.
- **A keyframe comes about every 2 s:** 12 in a 25 s capture.
- **SIGTERM** makes ffmpeg log `Exiting normally, received signal 15.` and exit with
  status 255. That is not a failure.
- **The mpjpeg framing:** each part is `--ffmpeg\r\nContent-type: image/jpeg\r\n`
  `Content-length: N\r\n\r\n`, then the JPEG and `\r\n`. The stream ends with
  `--ffmpeg\r\n`.
- **No damage in the live captures.** All 24 keyframes from both printers were intact,
  with WiFi power save still on. The loss the old Pi saw depends on the link.

### Slack Socket Mode (from Slack's documentation)

- `apps.connections.open` with the app token (`xapp-…`) gives a `wss://` URL.
  - The server sends `hello`, then envelopes. Each envelope with an `envelope_id` must be
    acked (`{"envelope_id": …}`) within 3 s, or Slack retries it.
  - Slack refreshes connections every few hours with a `disconnect` envelope.
  - Adding `debug_reconnects=true` to the URL makes it do so every 360 s, for testing.
- **An app may hold up to 10 connections, and Slack sends each event to one of them.** If
  the Python bot and the Rust bot run at once on the same tokens, each gets only some of
  the mentions, and both watchers post every transition. **The two must never run at
  once on the same app** (D12).
- File upload is `files.getUploadURLExternal`, a POST of the bytes, then
  `files.completeUploadExternal` with `channel_id`, `initial_comment` and `thread_ts`.
- `chat.postMessage` accepts a channel name or ID.

## Slack client: slack-morphism or our own

The user asked for this to be weighed on reliability and maintenance. Evidence, read on
2026-12-13 from slack-morphism-rust's repository at v2.35.0:

**For slack-morphism:**
- It is **actively maintained.** v2.35.0 came out on 2026-12-11; eight releases since
  September. Apache-2.0, 1.8 M recent downloads, 2 open issues.
- **Socket Mode handles the main cases**
  (`src/hyper_tokio/socket_mode/tungstenite_wss_client.rs`):
  - it reconnects on a `disconnect` envelope, a close, a read error, or 5 missed pongs
    (a ping every 15 s, so about 75 s)
  - it retries forever, every 30 s
  - it keeps 2 connections by default
  - since September it acks envelopes it can't parse
- **It has been fixing exactly these paths this year:**
  - #375 (July): the pong timestamp wasn't being updated
  - #394 (October): panics removed from library code paths
  - #403 and #404 (December): pong age on tokio's clock, and immediate reconnect
  - #402 (December): its timers couldn't be driven by a test clock until then

**Against it, for this project:**
- **No timeout around `apps.connections.open` or the TLS and websocket handshake**
  (`try_to_connect`). The hyper connector sets no request timeouts either. A stalled
  handshake stalls that connection's reconnect for good. The second connection hides
  this, but doesn't fix it.
- **The ack is sent only after our callback returns**
  (`clients_manager_listener.rs`). Workable: we'd spawn and return at once.
- **After a missed-pong reconnect,** the old reader task stays blocked on the dead socket.
- **Size and logging:** 16,900 lines plus a hyper stack, for the four calls we make. It
  logs through `tracing`, while the sister Rust project uses `log`.
- **One maintainer** wrote about 85% of the commits.

**Decided (the user, 2026-12-13): our own client, in one module (`slack.rs`).**
- We need the same supervisor for printer connections anyway: connect under a timeout, a
  session with a silence limit, then backoff.
- Socket Mode then adds only envelope parsing, the ack, and four Web API calls, perhaps
  300 lines.
- We get timeouts on every step, the ack before any work, one logging setup, and tests
  on a paused tokio clock against a fake Slack.

If our client ever proves harder to keep than expected, slack-morphism's Socket Mode would
work as a fallback. It needs our own timeouts wrapped around every call, and `tracing`'s
`log` bridge turned on.

## What went wrong in Python, and how the Rust design closes it

| Python failure (or risk) | Rust design |
|---|---|
| A printer's thread exited on any error, and only a manual `refresh` restarted it (fixed in `ded6401`) | One task per printer loops for as long as the printer is known. Errors and panics in a session both lead to the same backoff and retry. The only way out is removal from the registry |
| A half-open socket never errors | The silence limit is a `timeout` on every read, measured from the last message. Sends and connects have timeouts too. The Slack connection uses the same loop |
| The watcher thread or Socket Mode handler can die silently while the rest keeps answering | Every long-running task is held by `main`. If one ends, the process exits non-zero and systemd restarts it. A systemd watchdog catches a stalled runtime |
| Weeks-old status shown as live | A printer's link is an enum, `Connected` or `Disconnected { since, last_status_at }`. Code that renders a status has to `match` on it, so "not live" can't be forgotten |
| The bot↔server HTTP hop: the server down, timeouts of 5, 60 and 120 s, a JSON contract kept in step by hand | One process. The bot calls `Fleet` methods, whose errors are typed enums all the way to the reply text |
| `int(...)` in `try`/`except` everywhere. A missing key raises `KeyError`, and `format_duration` can render `~None` | SDCP status is parsed one field at a time, leniently. A field we can't read becomes `None` and shows as unknown, and never fails the whole message. Arithmetic on ticks and layers is checked |
| `EVENT_HEADLINES[event]` is a dict lookup that can miss | Phases and events are enums; `match` makes the compiler check every case |
| Two captures at once (a mention and a completed print): one ffmpeg disables the video under the other | One capture at a time |
| Cancellation: in async Rust, dropping a capture midway would skip the "disable video" step | The capture runs as its own spawned task, which callers await, so it always finishes and always disables the video |
| Locks held across slow I/O | A `std::sync::Mutex` guards the registry, and is never held across `.await` (clippy's `await_holding_lock`) |

## Decisions

| # | decision | why | rejected |
|---|---|---|---|
| D1 | **One process, one binary,** `resinbot run`. The printer part (`printers/`) and the Slack part (`slack.rs`, `bot/`) are separate modules, joined only by the `Fleet` interface | The HTTP hop was itself a source of failures, and the cutover to a new Pi swaps everything at once anyway. The interface keeps the two parts as separable as the processes were, with typed errors across it | Two processes over HTTP, as in Python and in draft 1 |
| D2 | **Runs on `connect-pi`.** A static `aarch64-unknown-linux-musl` binary, cross-compiled with the camera project's `.cargo/config.toml` (`rust-lld`, clang for ring) | The user's choice. The toolchain is already proven for this Pi | Building on the Pi |
| D3 | **tokio, current-thread runtime** | Timeouts and `select!` make each connection one readable loop. ffmpeg runs in its own process, so one thread is plenty | One OS thread per printer, as in Python |
| D4 | **Our own Slack client** in `slack.rs` (settled 2026-12-13) | See "Slack client" above | slack-morphism |
| D5 | **tokio-tungstenite** for both websockets, and **reqwest 0.13** (`default-features = false`, `rustls-no-provider`, `json`) for the Web API. All Slack TLS uses **one `rustls::ClientConfig`**: ring as the provider, webpki-roots as the trust store. It is handed to reqwest (`use_preconfigured_tls`) and to tokio-tungstenite (`Connector::Rustls`). No HTTP server | Common, maintained crates; the camera project uses tokio-tungstenite and ring. reqwest's plain `rustls` feature would bring aws-lc-rs, a harder cross-compile. Compiled-in roots don't depend on the Pi's CA files. Proven on `connect-pi` in phase 0. Since 0.23.48 rustls marks ring's provider deprecated (no post-quantum key exchange), to steer users to aws-lc-rs; ring stays for now, with an `allow` and a comment in `slack.rs`. Revisit if rustls drops it, or if the camera project moves | ureq in `spawn_blocking`, as the camera project does. It works, but is awkward next to async timeouts |
| D6 | **The printer module parses SDCP status once, leniently,** into types where every field is an `Option`. Numbers accept ints, floats or numeric strings. Unknown codes are kept as `Unknown(n)` | One place interprets firmware data. A firmware change shows as unknown instead of a crash | Strict serde structs, where one odd field fails the whole status. Raw JSON passed through, which only made sense with an HTTP API |
| D7 | **Failure policy.** Errors are values: `anyhow` at the edges, small enums where the caller decides something. No `unwrap` or `expect` outside tests, enforced by clippy. A panic in a printer session is caught and retried. Any other task ending exits the process, and systemd restarts it | Rust can make "what can fail" visible. The backstop covers what we miss | `panic = "abort"` alone. In-process restarts of every task |
| D8 | **Config:** the same `/etc/resinbot/resinbot.env`, copied Pi to Pi without being displayed. `PRINTER_SERVER_URL` is ignored | Cutover is a file copy | systemd credentials, as in the camera project. Possible later |
| D9 | **systemd:** one unit, `resinbot.service`. `Type=notify`, `WatchdogSec=60`, `Restart=always`, and the camera project's sandboxing (`DynamicUser=yes`, `ProtectSystem=strict` and the rest) | Matches the sister project on the same Pi. No account to create | A `resinbot` system account, as on the old Pi |
| D10 | **Logs** via `log` and `env_logger` to stderr, so they land in the journal | As in the camera project | `tracing` |
| D11 | **Shadow mode:** `resinbot run --no-slack` runs everything but Slack. It writes each post it would make to the log, and takes no screenshots | Lets the Rust version watch the real printers next to the Python for days, before cutover, without touching Slack or competing for the cameras | Comparing only at cutover |
| D12 | **Never two bots on one Slack app at once.** For a live test in phase 2, `resinbot-bot` on `resin-pi` is stopped first and started again after. Cutover stops and disables both Python units. The rollback stops the Rust unit first | Slack spreads events across connections, and both watchers would post. The user chose to reuse the one app rather than make a test app. Only `resinbot-bot` holds the Slack connection and the watcher; the Python server takes no screenshots without it | A second Slack app for testing |

## Architecture

```
                 Slack (wss + https)
                        ▲
┌────────────────── resinbot run ───────────────────┐
│ slack.rs   socket · ack · post · upload           │
│    ▲ Mention                     ▲ Post           │
│    ▼                             │                │
│ bot/  mention.rs · commands.rs · render.rs ·      │
│       watcher.rs (pure)                           │
│    │                                              │
│    ▼  Fleet: printers() · refresh() · screenshot()│
│ printers/  registry · connection · discovery ·    │
│            capture (cmd 386, ffmpeg) · sdcp       │
└───────┼──────────────────────┼────────────────────┘
   UDP :3000, ws :3030     RTSP :554 (ffmpeg)
              SDCP resin printers (LAN)
```

### The `Fleet` interface

```rust
/// What the Slack side may ask of the printers. `printers::Fleet` implements it;
/// the bot's tests use a fake.
pub trait Fleet {
    /// Every known printer as it is now, from the cache. Never waits on the network.
    fn printers(&self) -> Vec<Printer>;
    /// Runs discovery now, waiting out one already running. Drops printers that
    /// neither answer nor are connected.
    async fn refresh(&self) -> Result<Refresh, RefreshError>;
    /// One frame from a printer's camera. Takes up to about 75 s.
    async fn screenshot(&self, ip: Ipv4Addr) -> Result<Screenshot, CaptureError>;
}

pub struct Printer {
    pub ip: Ipv4Addr,
    pub name: Option<String>,
    pub machine_name: Option<String>,
    pub mainboard_id: Option<String>,
    pub link: Link,
    pub status: Option<Status>, // sdcp::Status, every field optional
}
pub enum Link { Connected, Disconnected { last_status_at: Option<SystemTime> } }
pub struct Refresh { pub kept: Vec<(Printer, RefreshState)>, pub removed: Vec<Printer> }
pub enum RefreshState { New, Reconnected, Active, NoReply }
pub struct Screenshot { pub jpeg: Vec<u8>, pub damage: f32 } // 0.0 = intact
pub enum CaptureError { UnknownPrinter, Busy, NoReply, Refused(VideoRefusal), NoFrame, NoFfmpeg, Connect(String) }
```

- The trait uses native `async fn`, and the bot is generic over it (no `dyn`).
- Each error's `Display` text is the one the Python showed, such as "Printer refused
  video: stream limit exceeded" and "ffmpeg is not installed".

### Modules and what each may know

| module | knows | must not know |
|---|---|---|
| `main.rs` | the CLI, logging, starting tasks, the watchdog, stop signals | protocols |
| `printers/sdcp.rs` | SDCP: the probe and reply, the request envelope, telling message kinds apart, the lenient `Status`, the codes | sockets, Slack |
| `printers/registry.rs` | the known printers, reconcile, the per-printer tasks, `impl Fleet` | Slack |
| `printers/connection.rs` | one printer's session, its timers and backoff | other printers |
| `printers/discovery.rs` | the UDP broadcast | the registry's state |
| `printers/capture.rs` | cmd 386, ffmpeg's arguments and output, damage, the capture lock | Slack |
| `slack.rs` | Socket Mode, the Web API calls, rate limits, the channel ID | printers, SDCP |
| `bot/commands.rs` | parsing mentions, keywords, help, filtering | I/O |
| `bot/render.rs` | every message's text, Slack date tokens | I/O |
| `bot/watcher.rs` | phases and transitions | I/O, clocks (time is passed in) |
| `bot/mention.rs` | answering one mention through `Fleet` and `slack.rs` | SDCP wire details |
| `supervise.rs` | backoff, the session loop shared by printers and Slack, the watchdog | everything else |

The SDCP wire stays inside `printers/`, and only `Fleet` and its types are `pub` from it.
Slack stays inside `slack.rs`. The `bot/` modules other than `mention.rs` do no I/O.

### What runs

| task | does |
|---|---|
| discovery | at start, then every 5 min, or every 30 s while no printer is known |
| one per printer | keeps its websocket up for as long as the printer is known |
| capture | a spawned task per screenshot, one at a time |
| slack | connect, ack at once, hand mentions on; reconnect on `disconnect`, close, error or silence |
| one per mention | answers it. A screenshot can take over a minute, so mentions don't wait on each other |
| watcher | every 10 s reads `fleet.printers()` and posts transitions |
| watchdog | pings systemd while discovery, slack and the watcher are running. A stalled runtime stops the pings |

**On SIGTERM:** stop taking mentions, let a running capture disable the video (up to
10 s), and exit.

## The printer part

### Connections

The registry is a `Mutex<HashMap<Ipv4Addr, Entry>>`. Each entry holds:
- the cached `Printer`
- a `Notify` for "retry now"
- its task's `JoinHandle`

Forgetting a printer aborts its task. Each printer's task:

```
loop {
    session = spawn(run_session(ip, entry))   // a panic becomes a JoinError
    match session.await {
        connected, then ended -> log "lost connection: <why>", delay = 5 s
        never connected       -> log only the first failure, delay doubles 5 s → 60 s
        panicked              -> log it, treated as never connected
    }
    mark Disconnected
    select! { sleep(delay), retry_now.notified() }
}
```

`run_session`:
1. Connect, with a 10 s timeout over the TCP connect and the handshake together.
2. Send cmd 1.
3. `select!` over:
   - the 30 s interval: send cmd 0, with a 10 s send timeout
   - the next frame, under `timeout(silence left)`. Only a status resets the silence
     clock: other frames, such as the acknowledgement each request gets, don't show the
     status is current. On timeout the session ends with "no status for 90s".
   - The first status marks the printer `Connected` (since 0.2.1; before, the handshake
     did, and any frame reset the clock). A session that ends before it counts as a
     failed attempt.
4. A close frame, an error, or the silence limit ends the session, and the reason goes
   into the log line. Recovery is logged too ("connected again after N failed
   attempts").

The constants keep the Python values, each defined in one place.

### Discovery and refresh

- **The broadcast.** A tokio `UdpSocket` on `0.0.0.0:0`, broadcast on, sends `M99999` to
  `255.255.255.255:3000`. It reads with a 5 s quiet timeout. Socket errors are returned,
  never panicked on.
- **Reconcile** is a pure function from (known printers, replies, `drop_missing`) to
  actions and the `Refresh` report. It is unit-tested without sockets, then applied under
  the lock. Its rules are the Python's.
- **Serialized.** A `tokio::sync::Mutex` makes discovery passes run one at a time, as
  `discovery_lock` did. `refresh()` waits at most 60 s in total ("Printer discovery
  timed out.").

### Screenshots

- **One capture at a time.** A tokio `Mutex`. A request that waits 60 s for it gets
  `CaptureError::Busy`.
- **The capture is a spawned task,** awaited by the caller, so it always finishes. Its
  steps:
  1. **Enable.** A new short-lived websocket, cmd 386 `{"Enable":1}`, and a 10 s wait for
     the reply by RequestID or `Cmd` 386. `Ack` maps to `VideoRefusal`.
  2. **Grab.** Up to 3 ffmpeg sessions within 60 s, with the **same arguments**, copied
     with their comments.
     - `tokio::process::Child` with `kill_on_drop(true)` as a last resort.
     - At the deadline it gets SIGTERM (`libc::kill`, so the camera gets a TEARDOWN),
       then SIGKILL after 5 s, then it is reaped.
     - stdout goes through an mpjpeg reader. stderr is parsed line by line in a task of
       its own, which sends each frame's damage on a channel.
  3. **Disable.** cmd 386 `{"Enable":0}`, always, whatever step 2 returned. A failure is
     logged and doesn't change the result.
- **Tests.** The mpjpeg reader and the damage parser are pure functions over bytes,
  tested on output recorded on `connect-pi`, with ffmpeg 7.1.

## The Slack part

### `slack.rs`

- **The session.** Run through the shared supervisor loop:
  - `apps.connections.open`, then connect, under one 15 s timeout.
  - **Ack each envelope at once,** before any work, and send mentions to a channel.
  - `disconnect` means reconnect now.
  - A close, an error, or no frame for 2 minutes means reconnect with backoff, 1 s
    doubling to 60 s.
  - A websocket ping every 30 s keeps a live connection talking.
  - The first failure is logged, and so is the recovery.
- **Bad tokens.** `invalid_auth` and similar answers end the process with a plain log
  line, and systemd retries. A wrong token shows in `systemctl status` and the journal.
- **Web API:**
  - `chat.postMessage` with `channel`, `text` and `thread_ts`
  - the three-step file upload
  - every call under a 30 s timeout
  - a 429 waits `Retry-After` once and tries again
  - `ok: false` becomes an error carrying Slack's `error` string
- **Scopes:** `app_mentions:read`, `chat:write`, `files:write`. The app doesn't change.

### Commands, rendering and the watcher

These are ported one function at a time, with the same texts and emoji:
- `parse_command`, with the same two regexes.
- `select_printers`.
- `help_text`, built from the keyword lists so it can't drift from the parser.
- Every `format_*` function.
- `print_phase` and `PrintWatcher`.

What changes is the types:
- `Phase` and `Event` are enums.
- Rendering a status matches on `Link`.
- The current time and time zone are passed in, so date tokens and ETAs can be tested.
  The fallback text in Slack date tokens uses the Pi's local time zone, through `chrono`.

The watcher keeps sampling every 10 s, as in Python. It doesn't react to every status
message, which would change which transitions get seen. Its state is in memory, so a
restart takes a new baseline and never announces a print already underway.

## Deliberate changes from the Python

1. **One process on `connect-pi`.** It has no HTTP API on port 5000 (the user agreed that
   API was only for testing), and no "Could not reach the printer server" reply.
2. **Screenshots one at a time.** A request that waits 60 s gets "Camera busy with
   another screenshot".
3. **A capture always finishes** and disables the video.
4. **systemd:** `Type=notify`, `WatchdogSec=60`, `Restart=always`, `DynamicUser`.
5. **The Slack connection** has timeouts, a silence limit and pings of our own.
6. **An event Slack delivers twice is answered once.** The last 100 event IDs are
   remembered.
7. **A snapshot that won't upload,** in a mention's reply, posts the status with
   "Screenshot upload failed: …". The Python's watcher already did this, but its
   mentions then lost the rest of the reply.
8. **The `test` command** checks the whole Slack path, with a test post in
   `NOTIFY_CHANNEL`.
9. **A printer is live only while its statuses keep coming** (0.2.1, from the error
   audit). The Python counted any message.
10. **A status with no readable machine status code is skipped** (0.2.1). The Python read
    an empty list as idle, which mid-print would post a false "cancelled".
11. **A transition's post Slack doesn't answer is tried again** (0.2.2) after 30 s, 1 and 2
    minutes. The Python lost it.

Nothing else a Slack user sees changes.

## Failures and how they show

| failure | behaviour | where it shows |
|---|---|---|
| Printer off or unreachable | its task retries, 5 s doubling to 60 s; it stays listed | "No live connection … last status from …" in replies; one log line when it starts failing, one when it recovers |
| Half-open printer socket, or a printer that stops sending status | the silence limit ends the session after 90 s without a status; it reconnects | the log |
| Printer at a new IP | the next discovery (≤ 5 min) replaces the entry | the log; `refresh` shows it at once |
| No network at boot | discovery retries every 30 s | the log |
| Camera refuses video | `CaptureError::Refused` | "Screenshot unavailable: Printer refused video: …" |
| No intact keyframe | the least damaged frame | the "smeared" note |
| ffmpeg missing or hung | an error, or SIGTERM then SIGKILL at the deadline. With no frame, the log has ffmpeg's last lines | "Screenshot unavailable: …" |
| Slack connection drops | reconnect with backoff; Slack redelivers unacked envelopes. Slack ending connections at once is backed off too | the log |
| Slack token wrong | the process exits non-zero; systemd retries | `systemctl status`, the journal |
| A Slack call fails | the error is logged; a mention's reply says what failed when it can still post. A transition's post that got no answer is tried again for 3.5 minutes | the log, the thread |
| A panic in a printer session | retried like a failed connect | the journal |
| Any other task ends | the process exits; systemd restarts it in 5 s; printers reconnect at once | the journal |
| A stuck runtime | no watchdog pings; systemd restarts the service after 60 s | the journal |

## Config, files and the CLI

- **Environment** (`/etc/resinbot/resinbot.env`): `SLACK_BOT_TOKEN`, `SLACK_APP_TOKEN`,
  `NOTIFY_CHANNEL` (default `#bots`; empty turns the posts off), and `RUST_LOG` (default
  `info`). Missing tokens are an error unless `--no-slack` is given.
- **CLI:**
  - `resinbot run [--no-slack]`: the service.
  - `resinbot discover`: one discovery, printed.
  - `resinbot snapshot <ip or name> [-o file.jpg]`: one capture, with its damage. It may
    be refused while the service's own capture is running.
  - `resinbot --version`.
- **Repository layout:**

  ```
  Cargo.toml  Cargo.lock  .cargo/config.toml  clippy.toml  README.md  CHANGELOG.md  LICENSE
  src/main.rs  src/supervise.rs  src/slack.rs
  src/printers/{mod,sdcp,registry,connection,discovery,capture}.rs
  src/bot/{mod,mention,commands,render,watcher}.rs
  testdata/{sdcp,ffmpeg,golden,python}/   (made-up values only; see testdata/README.md)
  deploy/{deploy.sh,remote.sh}
  packaging/{resinbot.service,shadow.conf,resinbot.env.example}
  docs/design.md
  local/      (gitignored site details)
  ```

- **Lints** (`Cargo.toml` `[lints]`): `clippy::unwrap_used` and `clippy::expect_used` are
  denied, and `clippy.toml` allows them in tests. `cargo clippy --all-targets -- -D warnings`
  must pass.

## Build, install and deploy

- **Build:** stable Rust, edition 2024. Cross-compile with
  `cargo build --release --target aarch64-unknown-linux-musl`, as in the camera project.
  That target is already installed here.
- **The unit,** `packaging/resinbot.service`:
  - `Type=notify`, `ExecStart=/usr/local/bin/resinbot run`
  - `EnvironmentFile=/etc/resinbot/resinbot.env`
  - `Restart=always`, `RestartSec=5`, `WatchdogSec=60`
  - `DynamicUser=yes`, `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ProtectHome=yes`,
    `PrivateTmp=yes`

  UDP broadcast and running ffmpeg need no extra rights.
- **Deploying,** shaped like the camera project's deploy (the same kind of Rust service on
  the same kind of Pi), not the Python's:
  `deploy/deploy.sh [--shadow | --live] [--user USER] [--skip-build] HOST`.
  - **SSH and sudo:** one shared connection (`ControlMaster`). The password comes from
    `SSHPASS` through `sshpass -e`; sudo uses `PI_SUDO_PASSWORD`, falling back to
    `SSHPASS`, sent to `sudo -S` on stdin, never on a command line.
  - **`deploy.sh`, on this machine:**
    1. Builds the release binary.
    2. Bundles it with the unit, `shadow.conf`, the env example, `deploy/remote.sh`, a
       `REVISION` (the commit, `-dirty` when there are uncommitted changes) and
       `SHA256SUMS`.
    3. Copies the bundle to a temporary directory on the Pi and runs `remote.sh` there
       with sudo.
  - **`deploy/remote.sh`, on the Pi as root:**
    1. Checks the copy against `SHA256SUMS`. It refuses if ffmpeg is missing.
    2. **The socket buffer.** Writes `/etc/sysctl.d/99-resinbot.conf` with
       `net.core.rmem_max = 8388608`. It was 4 MiB on `connect-pi`, and raising it
       harms no other service.
    3. **WiFi power save.** Turns it off, through the NetworkManager conf.d file and
       `iw`, as the Python `install.sh` does. It is Pi-wide; the user agreed on
       2026-12-13, since nothing else on `connect-pi` is critical. It should help the
       camera's own stream too.
    4. **The env file.** Creates `/etc/resinbot/resinbot.env` from the example (root
       0600) only if it is missing, and never overwrites it. `--live` refuses while it
       still holds the example's tokens.
    5. Keeps the installed binary, unit, drop-in and `REVISION` in
       `/usr/local/share/resinbot/previous/`.
    6. Installs the new ones. `--shadow` adds the drop-in, `--live` removes it, and
       neither keeps it as it is. It then restarts the unit.
    7. **Healthy** means the unit reported ready (`Type=notify`) and is still the same
       process 20 s later. If it isn't healthy, the previous version is put back and
       started, and the deploy fails.
  - **What was dropped from the Python script:** `-n` and deploying a `<ref>`. To go
    back a version, check it out and deploy it; a failed deploy rolls itself back.
- **Shadow mode while the Python still runs:** `deploy.sh --shadow` adds a drop-in
  (`resinbot.service.d/shadow.conf`) that runs `resinbot run --no-slack`. Cutover is
  `deploy.sh --live`, which removes it.
- **Versions:** `Cargo.toml`'s version, a `CHANGELOG.md` entry per release, and
  `REVISION`.
- **Dependencies:**
  - async and network: tokio, tokio-tungstenite, futures-util, reqwest
  - TLS: rustls (with ring), webpki-roots
  - data: serde, serde_json, regex, chrono, uuid
  - program: clap, log, env_logger, anyhow, sd-notify, libc

  Versions are pinned in `Cargo.lock`, and the README says why each is there.

### Cutover and rollback

1. **Cutover** (D12):
   1. On `resin-pi`, stop and disable `resinbot-bot` and `resinbot-server`.
   2. Copy `/etc/resinbot/resinbot.env` straight from Pi to Pi over SSH (never shown).
   3. `deploy.sh --live connect-pi`, which removes the shadow drop-in and restarts
      `resinbot`.
2. **Rollback:**
   1. On `connect-pi`, stop and disable `resinbot`.
   2. On `resin-pi`, enable and start the two Python units.

   Nothing on `resin-pi` changes in between, so this takes seconds.
3. **Retiring `resin-pi`:** done 2026-12-13, at the user's word. Both Python units are
   stopped and disabled, and its files are left, so the rollback still works.

## Testing

| level | what | how |
|---|---|---|
| pure | `parse_command`, filtering, help, every `format_*`, `print_phase`, the watcher, reconcile, the SDCP classifier and lenient parsing | table tests, with time passed in |
| parity with Python | every rendered text, whole mention flows, the watcher, reconcile, the ffmpeg readers | the 11 files in `testdata/golden/`, made once in phase 0 by running the Python's own functions (see `testdata/README.md`). The Rust tests read each case's inputs from the file and compare with the Python's output |
| printer sessions | connect, silence, close, backoff, retry now, forget | a fake printer: a tokio websocket server in the tests that answers cmd 0 and 1 from the recorded idle session, and can go silent, close, or never finish the handshake. `Settings` shortens the times to milliseconds. A real paused clock would also jump while real loopback sockets wait, so it isn't used. A panicking session isn't tested end to end: `supervise.rs` tests that a panic comes back as an error, and `keep_connected` treats that error as a failed connect |
| discovery | replies with and without `Data`, names, moved IPs | pure reconcile, plus one fake UDP responder on loopback |
| capture | the mpjpeg reader, damage parsing, the Ack mapping | `testdata/ffmpeg/` (ffmpeg 7.1.5, intact and damaged) and `testdata/sdcp/video-*.tsv`; live runs on the Pi |
| Slack | ack before work, a repeated event, `disconnect`, silence, Slack down, a refused token, 429, `ok: false`, the upload steps | a fake Socket Mode server (tokio-tungstenite) and a fake Web API (a few lines of HTTP/1.1) on loopback, with millisecond timings |
| the mention flow, #bots posts | every Slack call, in order | `mentions.json` and `post_event.json` against a fake `Fleet` and a fake `Chat` that records calls as the Python goldens did |
| on the Pi | the checklist per phase below | the real printers and Slack |

**Rules for test data**, as in the sister projects:
- Never real printer names, mainboard IDs, IPs, channel IDs or tokens. Use `192.0.2.x`
  and made-up names and IDs.
- Recorded fixtures are edited into made-up ones before they enter `testdata/`.
- Before trusting a new test that passed the first time, break the code it covers once
  and watch it fail.

`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass
before each milestone.

## Phases and milestones

The user reviews and commits at each milestone.

| phase | scope | done when |
|---|---|---|
| — | this design | the user has reviewed it |
| 0 | **Facts and fixtures.** Done 2026-12-13 (see "Progress") | done; committed |
| 1 | **The printer part:** `printers/`, `supervise.rs`, the watcher and render (logging only), `discover`, `snapshot`, `run --no-slack`, `deploy.sh` and `remote.sh` | **Shadow on `connect-pi` for a few days,** next to the Python. Discovers both printers. Its logged transitions match what the Python posted to #bots. A blackholed printer route (as tested on the old Pi) shows `Disconnected` within 90 s, and it reconnects by itself within a minute of the route's return. `snapshot` works for both printers. The Python is unaffected |
| 2 | **The Slack part:** `slack.rs`, `bot/mention.rs`, uploads; then the cutover. Live since 2026-12-13 (see "Progress"); left: mentions tried in Slack, and the user's call on retiring the Python | Tests pass against the fake Slack. Live tests run in windows with `resinbot-bot` stopped on `resin-pi` (D12). **Cutover** as above. Every command matches the Python's replies (goldens, plus a look in Slack). A real print posts started and completed with a snapshot. `debug_reconnects` and a dropped WiFi both recover without a restart |
| 3 | README, `docs/operations.md` (logs, rollback, what each failure looks like) | done 2026-12-13; `resin-pi` retired the same day |

## Settled with the user (2026-12-13)

- **One process** (D1), with the `Fleet` interface between the printer and Slack parts.
- **Our own Slack client** (D4), after the evaluation above.
- **`connect-pi` may be updated and rebooted as needed.** Nothing it runs today is
  critical. WiFi power save goes off there.
- **No second Slack app.** Live tests stop the Python bot on `resin-pi` for their
  duration (D12).
- **Licence: MIT** (`LICENSE`).
- **Repository:** `Denhac/resinBotRust`, new; the user will create it on GitHub.
- **Access:** both Pis are reached over Tailscale. `resin-pi` uses the root key alias;
  `connect-pi` uses `rpi` with `SSHPASS`, as the sister projects do.

## Site details

The repository may be public, like the camera project's, so tracked files use placeholders:
- `resin-pi` and `connect-pi` for the Pis
- `10.0.0.0/20` for the printer LAN
- `192.0.2.x` and made-up names for printers
- `C0000000000` for channel IDs

Real values are in `local/site.md`, which is gitignored.

## Not in this rewrite

- `getFirmware.py`, `relay/`.
- New behaviour, for later:
  - a post to #bots when a printer has been unreachable for a long time (the outage
    `ded6401` describes went unnoticed for weeks)
  - a watcher driven by every status message instead of 10 s samples
  - capturing over the printer's existing connection instead of a second websocket
  - tokens as systemd credentials

## Alternatives considered

- **Two processes over HTTP** (the Python layout, and draft 1). It kept a byte-for-byte
  API so the halves could be swapped one at a time. With the move to a new Pi, the
  cutover swaps everything at once, and the old Pi is the rollback. That makes the hop
  pure cost: a port, a JSON contract, three timeouts, and an "unreachable" failure.
- **Keep the Python and harden it more.** `ded6401` fixed the known failure. The Python
  still has silent thread deaths, waits without timeouts and stringly typed status. The
  user chose Rust for error handling.
- **Go, like prusa-connect-local-bot.** Go was chosen there for the prusa-connect SDK,
  which doesn't apply here. The camera project is the nearer sibling: Rust, tokio, a
  subprocess, the same Pi.
