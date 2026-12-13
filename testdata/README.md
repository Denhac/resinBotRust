# Test data

Every name, address and ID here is made up. Each file was recorded from the real printers
on 2026-12-13 (phase 0), or generated from such a recording, and then edited into made-up
values:

| made up | stands for |
|---|---|
| `resin-left`, `resin-right` | the printers' names |
| `192.0.2.11`, `192.0.2.12` (and `.13`, `.14`, `.21` in cases) | their LAN addresses |
| `0123456789ab0011`, `0123456789ab0012` | their mainboard IDs |
| `example_part.goo`, `00000000-0000-4000-8000-0000000000nn` | the file printing and its task ID |
| `C0000000001`, `U0000BOT` | Slack channel and user IDs |

## `sdcp/`: what the printers send (Saturn 4 Ultra, firmware V1.5.2, SDCP V3.0.0)

- `discovery-*.json`: one reply to the `M99999` broadcast each.
- `session-idle.tsv`, `session-printing.tsv`: 40 s on one websocket, as `seconds<TAB>message`
  per line.
  - The recorder sent cmd 1 and cmd 0 at once, and cmd 0 again at 30 s.
  - Every request is answered with an `sdcp/response` (`Ack` 0) before any status or
    attributes.
  - The idle printer sends nothing else. The printing one also pushes status by itself.
- `video-enable.tsv`, `video-disable.tsv`: cmd 386 on a short-lived socket, with its
  response and its `VideoUrl`. When the stream count changes, the printer also pushes
  attributes.

## `ffmpeg/`: what ffmpeg 7.1.5 writes (Debian 13 on the Pi)

These were made with the capture command line of `printer_server.py`.
- `live-intact.log`: stderr of a 25 s capture from a printer's camera, ended by SIGTERM.
  It has 12 keyframes, all intact.
- `damaged.log`: stderr of the same pipeline on a recorded stream whose 2nd, 4th and 6th
  keyframes lost the last 75%, 50% and 25% of their bytes. It was decoded as fast as
  ffmpeg could go, the worst case for the order of log lines. Each frame's `concealing …`
  and `corrupt decoded frame` lines still come before its `Parsed_showinfo` line.
- `two-frames.mpjpeg`: ffmpeg's real mpjpeg framing around two tiny stand-in JPEGs. No
  camera picture is kept in the repository.

## `golden/`: what the Python did

Made by `python/make_goldens.py`, which runs the Python resinBot's own functions on made-up
printers built from `sdcp/`.
- Slack, HTTP, Flask and threads are stubbed out.
- The clock is fixed at 2026-12-13 11:32:07 MST, in America/Denver, the Pis' zone.

Each file holds its inputs and the Python's outputs, so the Rust tests need nothing else:

| file | Python function | covers |
|---|---|---|
| `render.json` | `format_printer_text` | a status reply for every phase, odd field types, stale and missing data, labels |
| `events.json` | `format_event_text` | every transition post |
| `refresh_text.json` | `format_refresh_text` | the `refresh` reply |
| `commands.json` | `parse_command` | keywords, filters, Slack entities, punctuation |
| `misc.json` | `help_text`, `format_duration`, `format_progress`, `format_eta`, `format_slack_time` | the help text and small formatters; which channels count as IDs |
| `phases.json` | `print_phase` | each status code combination |
| `watcher.json` | `PrintWatcher.update` | sequences of samples and the posts they make |
| `mentions.json` | `handle_mention` | the Slack calls one mention makes, in order |
| `post_event.json` | `post_event` | the #bots post, upload, and learning the channel ID |
| `reconcile.json` | `refresh_printers` | discovery against known printers: new, moved, dropped, kept |
| `ffmpeg.json` | `_frame_damage`, `_read_mpjpeg` | damage per frame from `ffmpeg/*.log`, frames from the mpjpeg |

To regenerate on purpose, then read the diff:

```shell
python3 -I testdata/python/make_goldens.py ~/SW/resinBot testdata/golden
git diff testdata/golden
```

## Rules

- Never real printer names, mainboard IDs, IP addresses, file names, channel IDs or tokens.
  A new recording is edited into made-up values before it is saved here.
- No camera pictures.
