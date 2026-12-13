# Changelog

## 0.2.2: the rest of the error audit (findings 4 to 7)

- A transition's post that Slack doesn't answer is tried again after 30 s, 1 and 2
  minutes, with the same text and snapshot. One Slack refuses isn't. Before, a Slack or
  network outage as a print finished lost the post.
- When Slack ends a connection less than 30 s after opening it, as it would with Socket
  Mode switched off for the app, the bot backs off as after a failed attempt instead of
  reconnecting at once, over and over. Routine renewals still reconnect at once.
- When ffmpeg produces no frame, the log has its last few lines, which say why.
- A discovery pass ends after 30 s even if replies keep coming.
- Stopping waits up to 80 s, not 10, for a snapshot in progress, so its stream is
  switched off; the unit's `TimeoutStopSec=90` is now explicit.
- A "video on" with no answer is followed by "video off", in case it got through.

## 0.2.1: fixes from the error audit (docs/error-audit.md)

- A printer counts as connected from its first status, not from the websocket handshake,
  and the 90 s silence limit counts only statuses. Before, its last status could show as
  live for up to 90 s after a reconnect, or for good if it kept acknowledging requests but
  stopped sending status. A printer that hangs up before its first status now backs off
  like one that can't be reached, and is logged once, instead of every 5 s.
- A nonsense print-time estimate from a printer no longer crashes the watcher (and with it
  the service); the "started" post leaves the estimate out.
- A status with no readable machine status code, an empty list included, is skipped. It
  used to read as idle, and mid-print would have posted a false "cancelled".

## 0.2.0: phase 2, Slack

- Answers mentions as the Python bot did: status, snapshots (`cam`, `snapshot`, …),
  printer filters, `refresh` and `help`, in the mention's thread.
- Posts print transitions to `NOTIFY_CHANNEL`, with a snapshot of a completed print, and
  learns the channel's ID for uploads as the Python did.
- Its own Socket Mode client:
  - acknowledges each envelope before any work
  - answers an event Slack sends twice only once
  - reconnects when Slack asks, when the connection closes or fails, and after two
    minutes of silence (it pings every 30 s)
  - ends only on a refused app token, so systemd shows why
- `resinbot test <printer>` checks both tokens, posting and uploading, in
  `NOTIFY_CHANNEL`.
- A snapshot that won't upload in a mention's reply posts the status with the reason,
  instead of losing the rest of the reply.

## 0.1.0: phase 1, the printer part (shadow mode)

- Finds the printers by SDCP broadcast at start, every 5 minutes, and every 30 s until one
  is known. A printer that moves to a new IP replaces its old entry.
- Keeps one websocket to each printer for as long as it is known. A connection that
  closes, fails, or goes 90 s without a message is reopened, with a wait that doubles from
  5 s to 60 s. A discovery reply cuts the wait short.
- Camera snapshots, one at a time: video on (cmd 386), the first intact keyframe through
  ffmpeg (or the least damaged one within 60 s), video off again, always.
- The print watcher and every post's text, as the Python wrote them, logged as
  `[shadow] would post to …`.
- `resinbot run --no-slack`, `discover` and `snapshot`.
- `deploy/deploy.sh --shadow | --live`, with an automatic rollback if the new version
  doesn't stay up.
