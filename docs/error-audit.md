# Error handling audit

A first pass over how resinbot fails. It was done on 2026-12-13 against the code at
`5765520` (unchanged since `f116565`), which is the version live on `connect-pi`. It is for
whoever maintains the code.
[design.md](design.md)'s "Failures and how they show" says what was intended. This checks
that against the code and the tests, and lists what neither covers.

**Method:**
- Every source file was read for each way something outside the program can fail: the
  printers, ffmpeg, Slack, the network, systemd, the clock, and the program's own bugs.
- Each `.await` in the service was checked for a time limit, and each `?` and `unwrap_or`
  for what it hides.
- Each claim below is marked:
  - **confirmed:** run on purpose for this audit
  - **tested:** a unit test or a live check from phases 1 and 2 covers it
  - **read:** taken from the code only

## Summary

The structure holds up:
- Every long-lived part is a loop that retries with backoff.
- Every network wait but one has a limit (finding 7).
- A panic in a connection ends only that connection.
- If a main task stops, the process exits and systemd restarts it.

No case was found where a printer or Slack stays lost until someone steps in, the failure
that started the rewrite.

What was found:
- one crash caused by printer data (finding 1)
- one gap in the same family as the Python's bug: old status shown as live (finding 2)
- a few smaller gaps (findings 3 to 7)

None of these has happened in production. Findings 1 to 3 were fixed in 0.2.1, and 4 to
7 in 0.2.2. Each fix has a test that fails when the fix is undone. The live checks from
the first pass were run on 2026-12-13, and all passed ("Live checks", below).

## Findings, most serious first

### 1. A huge print-time estimate crashes the watcher (confirmed; fixed in 0.2.1)

- **The cause:**
  - `render::format_eta` adds the remaining time to now with chrono's `+`, which panics
    past chrono's last year, 262142.
  - `sdcp::int` reads numbers leniently, so a float or a u64 too large for i64 becomes
    `i64::MAX`. A `TotalTicks` of `1e30`, or of `18446744073709551615` (−1 as a u64, a
    plausible firmware placeholder), is enough.
  - A check with the same chrono version found the panic starts at about 8.2 × 10¹⁵ ms of
    remaining time.
- **What happens:**
  - It runs when a print starts, in the watcher task, so the task dies and the process
    exits.
  - systemd restarts it 5 s later, and the new watcher takes a baseline without posting.
  - The cost is one restart, and that print's "started" post is lost. Shadow mode is the
    same.
- **Fix:** use `checked_add_signed`, and leave the ETA out when the sum overflows. Three
  lines and a test.
- **Done in 0.2.1:** the "started" post leaves the estimate out instead. The test
  `a_nonsense_estimate_leaves_out_the_estimate` feeds it −1 as a u64, and fails with the
  old code's panic.

### 2. Status can still be shown as live when it isn't (read; fixed in 0.2.1)

There are three ways this happens, all from one rule: a connection counts as live from the
websocket handshake, and any frame keeps it live.

- **Right after connecting:**
  - `connected` is set before the printer has sent a status. A status normally arrives in
    under a second.
  - A printer that accepts the websocket and then says nothing shows its last status from
    before the gap as live for up to 90 s. That applies both to replies and to the watcher.
- **Acknowledgements without a status:**
  - Every 30 s the bot asks for status, and the printer sends an `sdcp/response`
    acknowledgement, then the status (`testdata/sdcp/session-idle.tsv`).
  - The silence limit counts any frame. Firmware that kept acknowledging but stopped
    sending status would therefore stay "connected", with a frozen status, indefinitely.
  - This has not been seen, but it is the same kind of failure as the Python's.
- **Flapping:**
  - A printer that accepts and then closes at once, for example because its connection
    table is full, counts as "Lost" each time, which resets the backoff.
  - That means a reconnect and two log lines every 5 s, about 35,000 lines a day. The
    printer also flips between connected and not.
- **Fix, one change in `connection.rs`:**
  - A session counts as live from its first status message, and the 90 s silence limit
    counts only status messages.
  - A session that ends before its first status counts as a failed attempt: it backs off
    and is logged once.
  - About 20 lines. For tests, the fake printer already has `Silent` and `Close`; it needs
    one more behaviour that acknowledges without sending status.
- **Done in 0.2.1, as proposed:**
  - Each of the three cases has a test against the fake printer. Each test fails when
    only its own part of the fix is undone.
  - Live, with one printer's route blackholed for 150 s, it logged "Lost connection …
    no status for 90s" 90 s after the last status, warned once while it retried, and
    reconnected 56 s after the route came back ("after 5 failed attempt(s)").

### 3. An empty or unreadable `CurrentStatus` reads as idle (read; fixed in 0.2.1)

- **The cause:**
  - `print_phase` calls a printer idle when no code is 1 and all codes are 0. An empty list
    passes "all codes are 0".
  - The lenient parser also drops codes that aren't numbers, so `["x"]` becomes `[]`.
- **What happens:** mid-print, one such status would post a false "cancelled", and the next
  good one a false "started".
- **The Python:** it also read an empty list as idle, but read a code that isn't a number as
  busy.
- **Fix:** an empty list after parsing reads as unknown (`None`), and the watcher skips that
  sample. Two lines and a golden case.
- **Done in 0.2.1, as proposed:**
  - The golden file keeps the Python's answer, and the golden test expects the change for
    that one case.
  - `a_status_without_readable_codes_changes_nothing` checks that the watcher posts
    nothing for such statuses mid-print.

### 4. A transition post that fails is lost (read; fixed in 0.2.2)

- **What happens:**
  - `watch` logs `Failed to post to …` and moves on, and the watcher has already passed the
    transition.
  - A Slack or network outage at the moment a print completes therefore loses the completion
    post. The Python did the same.
- **Fix, if wanted:**
  - Retry posts that failed for a network reason, but not ones Slack refused, a few times
    over a few minutes.
  - Transitions during the retries are still caught by the next sample.
  - Or leave it: the log has the text that would have been posted.
- **Done in 0.2.2:**
  - Retries after 30 s, 1 and 2 minutes, with the text and snapshot from the first try.
  - The cost: if a post got through but its answer was lost, it shows twice.
  - Tests cover: a retry that then succeeds, giving up after the last retry, a refusal
    that isn't retried, and a completion that keeps its snapshot.

### 5. Reconnecting after Slack's `disconnect` has no pause (read; fixed in 0.2.2)

- **What happens:**
  - A `disconnect` from Slack reconnects at once, which is right for its routine renewals.
  - If Slack ended every connection at once, the bot would reconnect as fast as Slack
    answers. That would happen with Slack's `link_disabled` reason, which it sends when
    Socket Mode is switched off for the app.
- **Fix:** a `disconnect` that comes within a few seconds of `hello` counts as a failed
  attempt, so the backoff applies.
- **Done in 0.2.2,** with 30 s as the line. Routine renewals come hours apart, or minutes
  with `debug_reconnects`. There are two tests: one for the backoff, and one that a routine
  renewal still reconnects at once. Each catches the mistake the other can't.

### 6. ffmpeg's own errors are thrown away (read; fixed in 0.2.2)

- **What happens:**
  - Only the damage reports are read from ffmpeg's log.
  - When ffmpeg produces no frame (no RTSP answer, say, or a wrong URL), the reply says
    "ffmpeg produced no frame", and the log gives no reason.
- **Fix:** keep ffmpeg's last few log lines, and log them with `NoFrame`. This only helps
  diagnosis.
- **Done in 0.2.2:**
  - The last 5 lines go into the warning "ffmpeg produced no frame from …; it last said:
    …".
  - The reply in Slack keeps the Python's text.

### 7. Smaller gaps (read; all fixed in 0.2.2)

- **A discovery pass has no overall limit:**
  - A pass ends after 5 s without a reply, and every reply restarts that wait, a duplicate
    one included.
  - A device that repeats its reply every few seconds would hold up discovery for as long
    as it kept doing so, and every `refresh` would time out.
  - **Fix:** a deadline for the whole pass, say 30 s.
  - **Done:** 30 s (`discovery_limit`), with a test whose printer never stops replying.
- **Stopping during a snapshot:**
  - Stop waits 10 s for a capture in progress, but a capture can take up to about two
    minutes.
  - After that, ffmpeg is killed without its RTSP teardown, and the printer isn't told to
    switch the stream off.
  - systemd allows 90 s to stop, so the wait could be longer, at the cost of a slower deploy
    when this happens.
  - **Done:**
    - The wait is now 80 s, and the unit states `TimeoutStopSec=90`.
    - A capture that runs past 80 s, on a poor link, is still cut short.
    - This one has no test: it's a constant.
- **"Video on" with no answer:**
  - If the answer to "video on" is lost, the printer may have switched the stream on anyway,
    and the bot never sends "video off".
  - This is probably harmless if the stream limit counts viewers rather than requests. That
    hasn't been checked.
  - **Done:**
    - "Video off" now follows a "video on" that got no answer, in case it got through.
    - It isn't sent when the printer was unreachable or refused, since the stream is off
      then.
    - Tested with a fake printer that hangs up on "video on".

## Checked: works as designed

| failure | what happens | how we know |
|---|---|---|
| Printer off, unreachable or silent | counted as lost after 90 s without a status. Retries start at 5 s and double to 60 s, with one warning. Replies show the old status with a warning, and the watcher skips the printer | tested: the fake printer's `Silent`, `Close`, `Hang` and `StatusOnce`, and the live blackhole check (again for 0.2.1) |
| Printer at a new address | the same mainboard replaces its entry | tested: goldens |
| Printer gone for good | the regular passes keep it; `refresh` drops it if it isn't connected | tested: goldens |
| Malformed printer messages | unreadable fields read as missing. Text that isn't JSON counts as traffic and is ignored | tested: status parsing; read for the rest |
| A panic in a printer or Slack session | that session ends, and the loop reconnects | in part: a test shows a panic in a task comes back as an error (`supervise.rs`); read for the loops |
| A panic in a mention's answer | that mention goes unanswered and the panic is in the journal. Nothing else is affected | read |
| A main task panics or ends | the process exits non-zero, and systemd restarts it after 5 s | read; finding 1 is such a case |
| Slack unreachable | retries start at 1 s and double to 60 s, with one warning | tested, live (`IPAddressDeny`) |
| Slack connection half-open | a ping every 30 s; counted as lost after 120 s | tested (`Mute`) |
| Slack renews the connection | the bot reconnects at once | tested, and live with `debug_reconnects` |
| Duplicate or retried events | answered once (the last 100 IDs are kept) | tested |
| Slow answers | each envelope is acknowledged before any work | tested |
| Rate limit (429) | waits `Retry-After` (at most 60 s) once, then fails the call | tested |
| App token refused | the process exits, and systemd retries every 5 s | tested |
| Bot token refused at start | the process exits | read |
| Bot token revoked while running | each post fails with a warning. Mentions still arrive but go unanswered | read |
| Bot not in the channel | the warning shows `not_in_channel` | read |
| Upload fails | the text is posted with the reason | tested (goldens) |
| Camera refuses, is busy, or is unreachable | the reply uses the Python's texts | tested (goldens) |
| No intact keyframe | the least damaged frame, with the "smeared" note | tested (ffmpeg fixtures), and live |
| ffmpeg missing, hung or crashing | "ffmpeg is not installed", or SIGTERM, then SIGKILL, then give up. A snapshot uses up to 3 ffmpeg sessions | tested (a fake ffmpeg) |
| Two snapshots at once | the second waits up to 60 s, then replies "Camera busy" | read |
| A lock poisoned by a panic | the program carries on with the data | read |
| Every other network wait | all have limits: connecting 10–15 s, a Slack call 30 s, silence 90 s (printers) or 120 s (Slack), a capture about 2 minutes | read: every `.await` in the service was checked |
| No network when the service starts | the token check warns, and Slack and discovery retry. Everything connects once the network is back | tested live, 2026-12-13 |
| A stuck runtime | the watchdog pings stop, and systemd restarts the service after 60 s | tested live, 2026-12-13 |
| A failed deploy | the previous build is put back | tested live, 2026-12-13 |
| A reboot | the service starts once the network is up, WiFi included | tested live, 2026-12-13 |

## Considered, and left as they are

- **A refused token restarts the service every 5 s, indefinitely:**
  - It is noisy, and each restart makes one `auth.test` call, but it does no harm and
    shows in `systemctl status`.
  - systemd 257's `RestartSteps=` and `RestartMaxDelaySec=` could slow the restarts down.
    However, the restart count goes back to 0 only on a manual start, so months of rare
    crashes would each end up waiting the longest delay.
  - Exiting later instead would break the deploy's health check, which relies on a quick
    exit.
- **No memory limit:** the Pi's kernel runs with `cgroup_disable=memory`, so `MemoryMax=`
  would do nothing. The bot's RSS is about 6 MB.
- **No real-time clock:**
  - At boot the clock starts from timesyncd's saved time, until NTP answers.
  - Timers use the monotonic clock. Only the times shown in posts and replies could be
    wrong during those first seconds.
- **Anything that answers discovery counts as a printer.** If its reply isn't JSON, it is
  listed without a name. The Python did the same.
- **A restart forgets the watcher's baseline.** `operations.md` says so.
- **The deploy's health check** proves that the process stays up for 20 s, not that Slack
  connects. The log shows whether Slack connected.

## Live checks, run 2026-12-13 with 0.2.1

`operations.md` has each one as a recipe, under "Checks after a change".
1. **The watchdog:**
   - The process was frozen with `kill -STOP` at 15:06:46.
   - At 15:07:35 systemd logged "Watchdog timeout (limit 1min)!" and killed it (ABRT).
     That was 60 s after the last ping.
   - It restarted at 15:07:41, and Slack and both printers were back by 15:07:46.
2. **A failed deploy:**
   - A stand-in binary that exits at once was deployed with `--skip-build`.
   - The unit failed to start, the health check put 0.2.1 back, and `deploy.sh` exited 1
     with "the new version failed; the previous one (…) is running again".
   - A failed deploy also overwrites the kept previous build, here with 0.2.1. 0.2.0 was
     copied aside first and put back, so `previous/` still holds 0.2.0.
3. **A reboot:**
   - The Pi was back in 25 s.
   - systemd waits for `network-online.target`, WiFi included, so the bot started with
     the network up. It reached Slack 1.6 s later and both printers 6 s after that, with
     no warnings.
   - So a reboot doesn't test a start without the network; check 4 does.
4. **No network at start:**
   - The service was restarted with `IPAddressDeny=any`, lifted 60 s later by a timer.
   - It warned about the token check, Slack and discovery once each. Discovery retried
     every 30 s.
   - Both printers were back 30 s after the block lifted, and Slack 3 s after them, "after
     6 failed attempt(s)". No restarts.
   - The token check took 5 s to give up without the network, which delayed "started" by
     that much. Its limit is 30 s, well inside systemd's 90 s for a start.

Not checked: a boot after the Pi has been off for long. Without a real-time clock, it would
start with an old time until NTP answers.
