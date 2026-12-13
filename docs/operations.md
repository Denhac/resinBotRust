# Running resinbot

For whoever looks after the bot. [README.md](../README.md) covers building and deploying,
and [design.md](design.md) covers why it works as it does.

`connect-pi` is the Pi it runs on, and `resin-pi` is the old Pi, retired, with the Python
bot still installed. The real host names are in `local/site.md`, which isn't in git.

## What is where

| | |
|---|---|
| the program | `/usr/local/bin/resinbot` (a static binary) |
| the service | `resinbot.service`, as `/etc/systemd/system/resinbot.service`. It runs as a dynamic user and needs no account |
| the settings | `/etc/resinbot/resinbot.env`: the Slack tokens and `NOTIFY_CHANNEL`. root only, mode 600 |
| what is deployed | `/usr/local/share/resinbot/REVISION`: the commit, with `-dirty` when there were uncommitted changes |
| the version before | `/usr/local/share/resinbot/previous/` |
| shadow mode, when on | `/etc/systemd/system/resinbot.service.d/shadow.conf` |
| host settings for snapshots | `/etc/sysctl.d/99-resinbot.conf` and `/etc/NetworkManager/conf.d/99-resinbot-wifi.conf` |

It keeps no state on disk. A restart forgets the watcher's baseline: a print already
underway isn't announced, and its end is still posted.

## Is it working?

```shell
ssh connect-pi systemctl status resinbot          # active (running), and how long
ssh connect-pi journalctl -u resinbot -f          # what it is doing
ssh connect-pi resinbot discover                  # which printers answer the broadcast
```

To check Slack end to end: both tokens, a post and a snapshot in `NOTIFY_CHANNEL`:

```shell
ssh -t connect-pi "sudo sh -c 'set -a; . /etc/resinbot/resinbot.env; resinbot test left'"
```

It prints an `ok` line per step and leaves two test messages in the channel.

## What the log says

The journal has one line per change, not per poll. A quiet log means nothing has changed.

| line | means | do |
|---|---|---|
| `resinbot <version> started` and `Posting print transitions to <channel id>.` | it started | — |
| `Connected to Slack` | Socket Mode is up | — |
| `Connected to Slack again, as it asked` | Slack's routine renewal, every few hours | — |
| `Found printer resin-left at <ip>` | a discovery pass found a new printer | — |
| `Connected to printer at <ip>` | its first status over a new connection has arrived; status from now on is live | — |
| `Lost connection to printer at <ip>: no status for 90s` | the printer stopped sending status: switched off, off the WiFi, a dead socket, or stuck firmware | nothing: it retries by itself. If the printer is on, see "A printer is unreachable" |
| `Can't connect to printer at <ip>, will keep retrying: …` | the first failed retry, including a printer that hangs up or says nothing before its first status. It keeps trying (5 s, doubling to 60 s) and only says so once | as above |
| `Connected to printer at <ip>, after N failed attempt(s)` | back | — |
| `Printer <id> moved from <ip> to <ip>` | the same mainboard answered from a new address | — |
| `Dropped printer at <ip>: …` | a `refresh` forgot a printer that neither answered nor was connected | — |
| `Posting to <channel>: …` | a print transition, as posted to #bots | — |
| `Lost the Slack connection: …; reconnecting` | the connection to Slack died | nothing, unless it keeps happening |
| `Can't connect to Slack, will keep retrying: …` | Slack or the internet is unreachable. It retries, from 1 s doubling to 60 s | check the Pi's internet |
| `… Slack ended the connection at once (link_disabled)` | Slack won't keep a connection. `link_disabled` means Socket Mode is off in the Slack app's settings. It keeps retrying, up to once a minute | turn Socket Mode back on |
| `No intact keyframe from … using the least damaged (N% concealed)` | the camera's WiFi lost packets; the snapshot is smeared, and the post says so | see "Snapshots come through smeared" |
| `ffmpeg produced no frame from …; it last said: …` | ffmpeg got nothing from the camera; its last log lines say why | read them; `resinbot snapshot` on the Pi tries again by hand |
| `Discovery: replies kept coming for 30s; stopped listening` | something on the network keeps answering the discovery broadcast | find it with `resinbot discover` |
| `Failed to post to …: …; trying again in Ns` | Slack didn't answer a print transition's post. It tries again after 30 s, 1 and 2 minutes | nothing, unless it ends in "giving up" |
| `Failed to post to …, giving up: …` or `Couldn't answer a mention in …` | a Slack call failed, with Slack's reason | read the reason; `not_in_channel` means the bot must be invited |
| `… exiting so that systemd starts the service again` | a part of it stopped. systemd restarts it 5 s later | look at the lines before it; tell the maintainer if it repeats |

For more detail, set `RUST_LOG=resinbot=debug` in the settings file and restart.

## When something goes wrong

**A printer shows "No live connection to this printer; this is its last status, from …".**
- The bot can't reach that printer now, and the status shown is old. It keeps retrying
  by itself, and the warning disappears once it reconnects.
- If the printer is on, check it from the Pi:
  - `ping <printer ip>`
  - `resinbot discover`
- If the printer has a new address, the next discovery pass picks it up within 5
  minutes. `@resinBot refresh` does it at once.

**No printers at all, or "No printers have been discovered yet".**
- Discovery is a UDP broadcast, so the Pi must be on the printers' network segment.
  `resinbot discover` on the Pi shows whether they answer.
- At boot it tries every 30 s until one does.

**Snapshots come through smeared**, with "about N% of this one is smeared".
- The camera's WiFi lost packets of a keyframe; the bot watches for up to 60 s for an
  intact one before using the least damaged.
- The usual causes are a weak WiFi link at the printer, and WiFi power saving on the Pi.
  The deploy turns power saving off; `iw dev wlan0 get power_save` should say `off`.

**"Screenshot unavailable: Printer refused video: stream limit exceeded".**
- The printer allows two video streams at once. Someone else is watching it, or a
  `resinbot snapshot` was running at the same time.
- Try again later.

**"Camera busy with another screenshot".** The bot takes one snapshot at a time; this
request waited a minute for another. Try again.

**The bot doesn't answer in Slack.**
1. Check that it's running: `systemctl status resinbot`, and `Connected to Slack` in the
   log.
2. Check that the Python bot isn't connected too. Two bots on one Slack app each get only
   some of the mentions.
3. Run `resinbot test` (above) to check the tokens.

**The service keeps restarting.**
- `journalctl -u resinbot -n 50` shows why. The usual cause is a refused token: `Slack
  refused SLACK_BOT_TOKEN: Slack refused it: invalid_auth`, or the same for
  `SLACK_APP_TOKEN`.
- Fix `/etc/resinbot/resinbot.env`, then `sudo systemctl restart resinbot`.

**It hangs.** systemd's watchdog restarts it if it stops answering for 60 s
(`Watchdog timeout` in the log). Report it if it happens.

## Settings

`/etc/resinbot/resinbot.env` (edit with `sudo nano`, then `sudo systemctl restart resinbot`):

| variable | |
|---|---|
| `SLACK_BOT_TOKEN` | `xoxb-…`; needs `app_mentions:read`, `chat:write`, `files:write` |
| `SLACK_APP_TOKEN` | `xapp-…`; Socket Mode (`connections:write`) |
| `NOTIFY_CHANNEL` | where print transitions go. Use the channel's ID, as now: with a name, the first completed print after a restart comes as two messages. Empty turns the posts off |
| `RUST_LOG` | optional: `resinbot=debug` for more detail |
| `SLACK_DEBUG_RECONNECTS` | optional, for testing: `1` makes Slack renew the connection every 6 minutes |

The deploy never overwrites this file.

## Deploying and rolling back

Deploy from a checkout, as the README says: `deploy/deploy.sh connect-pi` keeps the Pi in
its mode, whether live or shadow.
- **A failed deploy rolls itself back.** If the new version doesn't stay up for 20 s, the
  previous one is put back.
- **Going back to the previous version later:**

  ```shell
  ssh connect-pi
  sudo install -m 755 /usr/local/share/resinbot/previous/resinbot /usr/local/bin/resinbot
  sudo systemctl restart resinbot
  ```

- **Going back to the Python bot.** Only one bot may be connected to the Slack app at a
  time, so stop this one first:

  ```shell
  ssh -t connect-pi sudo systemctl disable --now resinbot
  ssh -t resin-pi sudo systemctl enable --now resinbot-server resinbot-bot
  ```

  `resinbot-server` is the Python's printer server, which its bot asks. The Python bot
  reaches Slack 30 to 80 s after it starts. To come back, stop and disable both Python
  units, then enable `resinbot` again.

## Shadow mode

`deploy/deploy.sh --shadow connect-pi` runs everything but Slack:
- each post it would make goes to the journal as `[shadow] would post to …`
- no snapshots are taken

It lets a new version watch the printers next to the live bot before taking over.
`deploy/deploy.sh --live connect-pi` switches back.

```shell
ssh connect-pi journalctl -u resinbot -g shadow
```

## Checks after a change

Each is how the current version was checked on 2026-12-13. Run the ones that touch what
changed.

1. **Slack, end to end:** `resinbot test left` (above). Then mention the bot in Slack:
   - `@resinBot`
   - `help`
   - `cam left`
   - `refresh`
   - a word that matches no printer
2. **A printer that goes silent** (TCP sees no error, so only the 90 s silence limit can
   notice). As root on `connect-pi`:

   ```shell
   ip route add blackhole <printer ip>/32
   systemd-run --on-active=150 ip route del blackhole <printer ip>/32   # undone even if SSH drops
   journalctl -u resinbot -f
   ```

   Expect "Lost connection … no status for 90s", then a reconnect within a minute of
   the route coming back.
3. **The whole service losing the network,** like a WiFi drop, but without losing SSH. As
   root:

   ```shell
   systemctl set-property --runtime resinbot IPAddressDeny=any IPAddressAllow=localhost
   systemd-run --on-active=180 systemctl set-property --runtime resinbot IPAddressDeny= IPAddressAllow=
   journalctl -u resinbot -f
   ```

   Expect:
   - the printers lost after 90 s, and Slack after 120 s
   - both back within a minute of the block lifting
   - `systemctl show -P NRestarts resinbot` unchanged
4. **Slack renewing the connection.** Set `SLACK_DEBUG_RECONNECTS=1` in a runtime drop-in
   (`/run/systemd/system/resinbot.service.d/`), then run `daemon-reload` and restart.
   Within about 6 minutes, expect "Connected to Slack again, as it asked". Remove the
   drop-in afterwards.
5. **Starting with no network.** As root, block it, restart, and let a timer lift the
   block:

   ```shell
   systemctl set-property --runtime resinbot IPAddressDeny=any IPAddressAllow=localhost
   systemd-run --on-active=60 systemctl set-property --runtime resinbot IPAddressDeny= IPAddressAllow=
   systemctl restart resinbot
   journalctl -u resinbot -f
   ```

   Expect:
   - one warning each for the token check, Slack and discovery
   - discovery retrying every 30 s
   - everything connected within about 30 s of the block lifting, with no restarts

   The empty settings left in `/run/systemd/system.control/resinbot.service.d/` go at the
   next boot.
6. **The watchdog.** As root:

   ```shell
   kill -STOP $(systemctl show -P MainPID resinbot)
   journalctl -u resinbot -f
   ```

   Expect "Watchdog timeout (limit 1min)!" within a minute, then a restart 5 s later.
7. **A failed deploy.** A failed deploy leaves the version it restored as "the version
   before", so first copy `/usr/local/share/resinbot/previous/` aside on the Pi. Then, on
   the build machine, with the real build copied aside:

   ```shell
   printf '#!/bin/sh\nexit 1\n' > target/aarch64-unknown-linux-musl/release/resinbot
   deploy/deploy.sh --skip-build connect-pi
   ```

   Expect "the new version failed; the previous one (…) is running again", and exit
   status 1. Afterwards:
   - put the real build back in `target/`
   - put the copy back as `previous/` on the Pi
8. **A reboot:** `sudo systemctl reboot`. Expect the bot to start once the network is
   online, then reach Slack and both printers within seconds, with no warnings.

## Retiring the old Pi

Done on 2026-12-13, the day of the cutover: both Python units on `resin-pi` are stopped
and disabled (`systemctl disable --now resinbot-server`, after `resinbot-bot` at the
cutover). Its `/opt/resinBot` and `/etc/resinbot` are left in place, so the rollback above
still works.

If the Pi is reused or thrown away, delete `/etc/resinbot/resinbot.env` first: it holds
the Slack tokens.
