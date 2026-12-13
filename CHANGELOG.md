# Changelog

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
