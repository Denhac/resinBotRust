#!/usr/bin/env python3
"""Makes the golden files the Rust version is tested against, by running the Python
resinBot's own functions (slack_bot.py and printer_server.py at ded6401) on made-up printers.

    python3 testdata/python/make_goldens.py ~/SW/resinBot testdata/golden

- Slack, HTTP, Flask and threads are stubbed out, so nothing leaves this machine.
- The clock is fixed at NOW, and the time zone at America/Denver, the Pis' zone.
- Each golden file holds its inputs next to the Python's output, so the Rust tests need
  nothing else.
- The status messages are the made-up ones in testdata/sdcp/, varied per case.

Run it once and commit the result. Regenerate only on purpose, and read the diff.
"""

import copy
import io
import json
import os
import pathlib
import queue
import sys
import time
import types

NOW = 1797186727  # 2026-12-13 11:32:07 MST
TZ = "America/Denver"
HERE = pathlib.Path(__file__).resolve().parent
SDCP = HERE.parent / "sdcp"

LEFT, RIGHT = "192.0.2.11", "192.0.2.12"
LEFT_MB, RIGHT_MB = "0123456789ab0011", "0123456789ab0012"


def stub_modules():
    """Stand-ins for the third-party modules both files import at load time."""

    class App:
        def __init__(self, *_, **__):
            self.client = None

        def event(self, _name):
            return lambda f: f

        def route(self, *_a, **_k):
            return lambda f: f

    bolt = types.ModuleType("slack_bolt")
    bolt.App = App
    socket_mode = types.ModuleType("slack_bolt.adapter.socket_mode")
    socket_mode.SocketModeHandler = object
    requests = types.ModuleType("requests")
    requests.exceptions = types.SimpleNamespace(
        ConnectionError=type("ConnectionError", (Exception,), {}),
        Timeout=type("Timeout", (Exception,), {}),
    )
    flask = types.ModuleType("flask")
    flask.Flask = App
    flask.jsonify = lambda *a, **k: None
    flask.Response = object
    websocket = types.ModuleType("websocket")
    websocket.create_connection = None
    websocket.WebSocketTimeoutException = type("WebSocketTimeoutException", (Exception,), {})
    sys.modules.update({
        "slack_bolt": bolt,
        "slack_bolt.adapter": types.ModuleType("slack_bolt.adapter"),
        "slack_bolt.adapter.socket_mode": socket_mode,
        "requests": requests,
        "flask": flask,
        "websocket": websocket,
    })


def fix_clock():
    os.environ["TZ"] = TZ
    time.tzset()
    real_localtime = time.localtime
    time.time = lambda: float(NOW)
    time.localtime = lambda secs=None: real_localtime(NOW if secs is None else secs)


def recorded(name, key):
    for line in (SDCP / name).read_text().splitlines():
        message = json.loads(line.split("\t", 1)[1])
        if key in message:
            return message
    raise SystemExit(f"no {key} message in {name}")


IDLE = recorded("session-idle.tsv", "Status")
PRINTING = recorded("session-printing.tsv", "Status")


def status(base, current=None, drop=(), **print_info):
    """A status message varied from a recorded one. drop removes keys from Status."""
    message = copy.deepcopy(base)
    if current is not None:
        message["Status"]["CurrentStatus"] = current
    message["Status"]["PrintInfo"].update(print_info)
    for key in drop:
        message["Status"].pop(key, None)
    return message


def view(status_message, name="resin-right", machine="Saturn 4 Ultra", mb=RIGHT_MB,
         connected=True, status_time=NOW - 12):
    """A printer as the server's /status answered it."""
    return {
        "name": name,
        "machine_name": machine,
        "mainboard_id": mb,
        "connected": connected,
        "status_time": status_time,
        "status": status_message,
    }


def render_cases(bot):
    cases = {
        "idle": (LEFT, view(IDLE, name="resin-left", mb=LEFT_MB)),
        "printing": (RIGHT, view(PRINTING)),
        "pausing": (RIGHT, view(status(PRINTING, Status=5))),
        "paused": (RIGHT, view(status(PRINTING, Status=6))),
        "stopping": (RIGHT, view(status(PRINTING, Status=7))),
        "stopped": (RIGHT, view(status(PRINTING, Status=8))),
        "complete": (RIGHT, view(status(PRINTING, Status=9, CurrentLayer=722, CurrentTicks=6800000))),
        "file_checking": (RIGHT, view(status(PRINTING, Status=10, CurrentLayer=0, CurrentTicks=0))),
        "unknown_print_code": (RIGHT, view(status(PRINTING, Status=13))),
        "error_known": (RIGHT, view(status(PRINTING, ErrorNumber=2))),
        "error_unknown": (RIGHT, view(status(PRINTING, ErrorNumber=42))),
        "upload_mid_print": (RIGHT, view(status(PRINTING, current=[1, 2]))),
        "status_as_int": (RIGHT, view(status(PRINTING, current=1))),
        "unknown_machine_code": (RIGHT, view(status(PRINTING, current=[7]))),
        "empty_status_list": (RIGHT, view(status(PRINTING, current=[]))),
        "no_current_status": (RIGHT, view(status(PRINTING, drop=["CurrentStatus"]))),
        "no_print_info": (RIGHT, view(status(PRINTING, drop=["PrintInfo"]))),
        "no_temperature": (RIGHT, view(status(PRINTING, drop=["TempOfUVLED"]))),
        "string_numbers": (RIGHT, view(status(PRINTING, CurrentLayer="268", TotalLayer="722",
                                              CurrentTicks="3413043", TotalTicks="6777607"))),
        "bad_numbers": (RIGHT, view(status(PRINTING, CurrentLayer="abc", TotalTicks="soon"))),
        "ticks_overrun": (RIGHT, view(status(PRINTING, CurrentTicks=7000000))),
        "zero_total_layers": (RIGHT, view(status(PRINTING, TotalLayer=0))),
        "no_filename": (RIGHT, view(status(PRINTING, Filename=""))),
        "bare_status": (RIGHT, view(copy.deepcopy(PRINTING["Status"]))),
        "disconnected_stale": (RIGHT, view(PRINTING, connected=False, status_time=NOW - 3 * 86400)),
        "disconnected_no_time": (RIGHT, view(PRINTING, connected=False, status_time=None)),
        "no_data_connected": (RIGHT, view({}, status_time=None)),
        "no_data_disconnected": (RIGHT, view({}, connected=False, status_time=None)),
        "label_name_only": (RIGHT, view(IDLE, machine=None)),
        "label_machine_only": (RIGHT, view(IDLE, name=None)),
        "label_neither": (RIGHT, view(IDLE, name=None, machine=None)),
    }
    m = status(PRINTING)
    m["Status"]["TempOfUVLED"] = "37.5"
    cases["temperature_as_string"] = (RIGHT, view(m))
    m = status(PRINTING)
    m["Status"]["TempOfUVLED"] = "hot"
    cases["temperature_unreadable"] = (RIGHT, view(m))
    return [
        {"case": name, "ip": ip, "printer": printer, "text": bot.format_printer_text(ip, printer)}
        for name, (ip, printer) in cases.items()
    ]


def event_cases(bot):
    info = PRINTING["Status"]["PrintInfo"]
    cases = [
        ("started", "started", info),
        ("started_no_estimate", "started", dict(info, TotalTicks=0, CurrentTicks=0)),
        ("started_tomorrow", "started", dict(info, CurrentTicks=0, TotalTicks=20 * 3600 * 1000)),
        ("started_no_layers", "started", dict(info, TotalLayer=0)),
        ("paused", "paused", info),
        ("resumed", "resumed", info),
        ("cancelled", "cancelled", info),
        ("cancelled_no_layers", "cancelled", dict(info, TotalLayer=0)),
        ("completed_overran", "completed", dict(info, CurrentLayer=722, CurrentTicks=6900000)),
        ("completed_as_estimated", "completed", dict(info, CurrentLayer=722, CurrentTicks=6777607)),
        ("completed_no_ticks", "completed", dict(info, CurrentLayer=722, CurrentTicks=None)),
        ("error_known", "error", dict(info, ErrorNumber=1)),
        ("error_unknown", "error", dict(info, ErrorNumber=42)),
        ("no_filename", "paused", dict(info, Filename="")),
    ]
    return [
        {"case": case, "event": event, "name": "resin-right", "info": i,
         "text": bot.format_event_text(event, "resin-right", i)}
        for case, event, i in cases
    ]


def refresh_cases(bot):
    def kept(ip, name, state, connected=True):
        return {"name": name, "machine_name": "Saturn 4 Ultra", "mainboard_id": None,
                "connected": connected, "status_time": None, "state": state}

    results = {
        "all_states": {
            "printers": {
                LEFT: kept(LEFT, "resin-left", "active"),
                RIGHT: kept(RIGHT, "resin-right", "new"),
                "192.0.2.13": kept("192.0.2.13", None, "reconnected", connected=False),
                "192.0.2.14": kept("192.0.2.14", "resin-spare", "no_reply"),
            },
            "removed": {},
        },
        "with_removed": {
            "printers": {LEFT: kept(LEFT, "resin-left", "active")},
            "removed": {
                RIGHT: {"name": "resin-right", "machine_name": "Saturn 4 Ultra",
                        "mainboard_id": None, "connected": False, "status_time": None},
                "192.0.2.13": {"name": None, "machine_name": None, "mainboard_id": None,
                               "connected": False, "status_time": None},
            },
        },
        "nothing_found": {"printers": {}, "removed": {}},
        "nothing_found_some_removed": {
            "printers": {},
            "removed": {RIGHT: {"name": "resin-right", "machine_name": None,
                                "mainboard_id": None, "connected": False, "status_time": None}},
        },
    }
    return [{"case": k, "result": v, "text": bot.format_refresh_text(v)} for k, v in results.items()]


def command_cases(bot):
    texts = [
        "<@U0000BOT>",
        "<@U0000BOT> status",
        "<@U0000BOT> all",
        "<@U0000BOT> help",
        "<@U0000BOT> HELP me please",
        "<@U0000BOT> refresh",
        "<@U0000BOT> rescan left",
        "<@U0000BOT> cam",
        "<@U0000BOT> Webcam LEFT right",
        "<@U0000BOT> snapshot left left",
        "<@U0000BOT> left.",
        "<@U0000BOT> resin-left",
        "<@U0000BOT> 192.0.2.11",
        "<@U0000BOT> -left- _right_",
        "<@U0000BOT> <#C0000000001|bots> right",
        "<@U0000BOT> <https://example.org|a link> picture",
        "<@U0000BOT> what's up?",
        "<@U0000BOT> café ünïcode right",
        "",
        "   ",
        "status, cam; left!",
    ]
    out = []
    for text in texts:
        show_help, refresh, with_screenshot, filters = bot.parse_command(text)
        out.append({"text": text, "help": show_help, "refresh": refresh,
                    "screenshot": with_screenshot, "filters": filters})
    return out


def misc_cases(bot):
    return {
        "help": bot.help_text(),
        "format_duration": [{"ms": ms, "text": bot.format_duration(ms)} for ms in
                            [0, 59_999, 60_000, 3_599_999, 3_600_000, 7_530_000, -5, "120000", "x", None]],
        "format_progress": [{"info": i, "text": bot.format_progress(i)} for i in [
            {"CurrentLayer": 268, "TotalLayer": 722}, {"CurrentLayer": 0, "TotalLayer": 722},
            {"CurrentLayer": 722, "TotalLayer": 722}, {"CurrentLayer": 1, "TotalLayer": 3},
            {"CurrentLayer": 2, "TotalLayer": 3}, {"CurrentLayer": 5, "TotalLayer": 0},
            {"CurrentLayer": None, "TotalLayer": 10}, {"TotalLayer": 10}, {}]],
        "format_eta": [{"ms": ms, "text": bot.format_eta(ms)} for ms in
                       [60_000, 3_600_000, 12 * 3600 * 1000, 30 * 3600 * 1000]],
        "format_slack_time": [{"ts": ts, "text": bot.format_slack_time(ts)} for ts in
                              [NOW, NOW - 3 * 86400, NOW - 0.5, None, 0]],
        "is_channel_id": [{"channel": c, "id": bool(__import__("re").fullmatch(r"[CGD][A-Z0-9]{6,}", c))}
                          for c in ["#bots", "bots", "C0000000001", "G0123ABC", "D01234", "c0000000001", ""]],
    }


def phase_cases(bot):
    inners = {
        "idle": IDLE["Status"],
        "printing": PRINTING["Status"],
        "paused": status(PRINTING, Status=6)["Status"],
        "pausing": status(PRINTING, Status=5)["Status"],
        "stopped": status(PRINTING, Status=8)["Status"],
        "complete": status(PRINTING, Status=9)["Status"],
        "layers_done": status(PRINTING, CurrentLayer=722)["Status"],
        "stopping_at_end": status(PRINTING, Status=7, CurrentLayer=722)["Status"],
        "stopping_mid": status(PRINTING, Status=7)["Status"],
        "file_checking": status(PRINTING, Status=10)["Status"],
        "code_13": status(PRINTING, Status=13)["Status"],
        "code_16": status(PRINTING, Status=16)["Status"],
        "transferring": status(IDLE, current=[2])["Status"],
        "idle_and_zero": status(IDLE, current=[0, 0])["Status"],
        "upload_mid_print": status(PRINTING, current=[1, 2])["Status"],
        "status_as_int": status(PRINTING, current=1)["Status"],
        "no_current_status": status(PRINTING, drop=["CurrentStatus"])["Status"],
        "empty_list": status(PRINTING, current=[])["Status"],
        "no_print_info": status(PRINTING, drop=["PrintInfo"])["Status"],
    }
    return [{"case": k, "status": v, "phase": bot.print_phase(v)} for k, v in inners.items()]


def watcher_cases(bot):
    def snap(*printers):
        return {ip: p for ip, p in printers}

    def right(message, **kw):
        return (RIGHT, view(message, **kw))

    printing = PRINTING
    done_idle = status(IDLE, CurrentLayer=722, TotalLayer=722, Status=9)
    stopped_idle = status(IDLE, CurrentLayer=300, TotalLayer=722, Status=0)
    scenarios = {
        "full_print": [
            snap(right(IDLE)), snap(right(printing)), snap(right(status(printing, Status=6))),
            snap(right(printing)), snap(right(status(printing, Status=9, CurrentLayer=722))),
            snap(right(IDLE)),
        ],
        "baseline_mid_print_then_idle_done": [snap(right(printing)), snap(right(printing)), snap(right(done_idle))],
        "drop_to_idle_not_done": [snap(right(printing)), snap(right(stopped_idle))],
        "drop_to_idle_layers_done": [snap(right(printing)),
                                     snap(right(status(IDLE, CurrentLayer=722, TotalLayer=722, Status=0)))],
        "stopped_code": [snap(right(printing)), snap(right(status(printing, Status=8))), snap(right(IDLE))],
        "stopping_at_end": [snap(right(printing)), snap(right(status(printing, Status=7, CurrentLayer=722))),
                            snap(right(done_idle))],
        "file_check_then_start": [snap(right(IDLE)), snap(right(status(printing, Status=10))), snap(right(printing))],
        "baseline_busy": [snap(right(status(printing, Status=10))), snap(right(printing)),
                          snap(right(status(printing, Status=9, CurrentLayer=722)))],
        "disconnected_gap": [snap(right(printing)), snap(right(printing, connected=False)),
                             snap(right(printing, connected=False)), snap(right(done_idle))],
        "errors": [snap(right(printing)), snap(right(status(printing, ErrorNumber=2))),
                   snap(right(status(printing, ErrorNumber=2))), snap(right(status(printing, ErrorNumber=0))),
                   snap(right(status(printing, ErrorNumber=42)))],
        "unknown_codes_count_as_printing": [snap(right(IDLE)), snap(right(status(printing, Status=13))),
                                            snap(right(status(printing, Status=16)))],
        "upload_mid_print": [snap(right(printing)), snap(right(status(printing, current=[1, 2]))),
                             snap(right(printing))],
        "no_data_skipped": [snap(right({})), snap(right(IDLE)), snap(right({})), snap(right(printing))],
        "two_printers": [
            snap((LEFT, view(IDLE, name="resin-left", mb=LEFT_MB)), right(IDLE)),
            snap((LEFT, view(printing, name="resin-left", mb=LEFT_MB)), right(printing)),
            snap((LEFT, view(done_idle, name="resin-left", mb=LEFT_MB)), right(stopped_idle)),
        ],
        "keyed_by_mainboard_across_ips": [
            snap(right(printing)),
            snap(("192.0.2.21", view(done_idle))),
        ],
        "no_mainboard_keyed_by_ip": [
            snap((RIGHT, view(printing, mb=None, name=None))),
            snap((RIGHT, view(done_idle, mb=None, name=None, machine=None))),
        ],
    }
    out = []
    for name, snapshots in scenarios.items():
        watcher = bot.PrintWatcher()
        steps = []
        for s in snapshots:
            events = watcher.update(s)
            steps.append({
                "statuses": s,
                "events": [{"event": e, "ip": ip, "name": n,
                            "text": bot.format_event_text(e, n, info)} for e, ip, n, info in events],
            })
        out.append({"case": name, "steps": steps})
    return out


class Recorder:
    """A Slack client and `say` that write down what they are asked to send."""

    def __init__(self, channel="C0000000001", fail_upload=False):
        self.calls = []
        self.channel = channel
        self.fail_upload = fail_upload

    def say(self, text, thread_ts=None):
        self.calls.append({"call": "say", "text": text, "thread_ts": thread_ts})

    def chat_postMessage(self, **kw):
        self.calls.append(dict(kw, call="chat.postMessage"))
        return {"channel": self.channel}

    def files_upload_v2(self, **kw):
        kw = dict(kw)
        kw["file"] = kw["file"].getvalue().decode()
        self.calls.append(dict(kw, call="files.upload"))
        if self.fail_upload:
            raise RuntimeError("upload refused")


def mention_cases(bot):
    both = {LEFT: view(IDLE, name="resin-left", mb=LEFT_MB), RIGHT: view(PRINTING)}
    stale = {LEFT: view(IDLE, name="resin-left", mb=LEFT_MB, connected=False, status_time=NOW - 86400),
             RIGHT: view(PRINTING)}
    shots = {
        LEFT: (b"jpeg-left", 0.0, None),
        RIGHT: (b"jpeg-right", 0.312, None),
    }
    refused = {
        LEFT: (b"jpeg-left", 0.0, None),
        RIGHT: (None, 0.0, "Printer refused video: stream limit exceeded"),
    }
    refresh_result = {
        "printers": {LEFT: dict(view(IDLE, name="resin-left", mb=LEFT_MB), state="active"),
                     RIGHT: dict(view(PRINTING), state="reconnected", connected=False)},
        "removed": {},
    }
    for p in refresh_result["printers"].values():
        p.pop("status")
    cases = [
        ("everything", "<@U0000BOT>", None, both, None, None),
        ("in_a_thread", "<@U0000BOT> status", "1797186000.000050", both, None, None),
        ("filter_one", "<@U0000BOT> left", None, both, None, None),
        ("filter_many_terms", "<@U0000BOT> left right", None, both, None, None),
        ("filter_none_match", "<@U0000BOT> green", None, both, None, None),
        ("no_printers", "<@U0000BOT>", None, {}, None, None),
        ("stale_printer", "<@U0000BOT> left", None, stale, None, None),
        ("help", "<@U0000BOT> help", None, both, None, None),
        ("help_wins_over_refresh", "<@U0000BOT> help refresh", None, both, None, None),
        ("refresh", "<@U0000BOT> refresh", None, both, refresh_result, None),
        ("refresh_timed_out", "<@U0000BOT> refresh", None, both, None, "Printer discovery timed out."),
        ("snapshots", "<@U0000BOT> cam", None, both, None, None, shots),
        ("snapshot_refused", "<@U0000BOT> picture", None, both, None, None, refused),
    ]
    out = []
    for case in cases:
        name, text, thread_ts, statuses, refresh, refresh_error = case[:6]
        screenshots = case[6] if len(case) > 6 else shots
        rec = Recorder()
        bot.fetch_printer_statuses = lambda: (copy.deepcopy(statuses), None)
        bot.request_refresh = lambda: (copy.deepcopy(refresh), refresh_error)
        bot.fetch_screenshot = lambda ip: screenshots[ip]
        event = {"channel": "C0000000002", "ts": "1797186100.000100", "text": text}
        if thread_ts:
            event["thread_ts"] = thread_ts
        bot.handle_mention(event, rec.say, rec)
        out.append({
            "case": name, "event": event, "printers": statuses, "refresh": refresh,
            "refresh_error": refresh_error,
            "screenshots": {ip: {"jpeg": j.decode() if j else None, "damage": d, "error": e}
                            for ip, (j, d, e) in screenshots.items()},
            "calls": rec.calls,
        })
    return out


def post_event_cases(bot):
    info = dict(PRINTING["Status"]["PrintInfo"], CurrentLayer=722, CurrentTicks=6900000)
    cases = [
        ("started_plain_post", "started", None, (None, 0.0, None), False),
        ("completed_channel_unknown", "completed", None, (b"jpeg-right", 0.0, None), False),
        ("completed_channel_known", "completed", "C0000000009", (b"jpeg-right", 0.0, None), False),
        ("completed_smeared", "completed", "C0000000009", (b"jpeg-right", 0.25, None), False),
        ("completed_no_screenshot", "completed", "C0000000009",
         (None, 0.0, "Printer refused video: camera not present"), False),
    ]
    out = []
    for name, event, channel_id, shot, fail in cases:
        rec = Recorder(fail_upload=fail)
        bot.fetch_screenshot = lambda ip: shot
        returned = bot.post_event(rec, channel_id, event, RIGHT, "resin-right", info)
        out.append({"case": name, "event": event, "channel_id": channel_id, "info": info,
                    "screenshot": {"jpeg": shot[0].decode() if shot[0] else None,
                                   "damage": shot[1], "error": shot[2]},
                    "notify_channel": bot.NOTIFY_CHANNEL, "calls": rec.calls, "returned": returned})
    return out


def reconcile_cases(server):
    class AliveThread:
        def is_alive(self):
            return True

    def started(ip):
        server.printers[ip]["thread"] = AliveThread()

    server._start_connection = started

    def known(name, mb, connected, thread=True):
        return {"status": {}, "attributes": {}, "ws": None,
                "thread": AliveThread() if thread else None,
                "wake": types.SimpleNamespace(set=lambda: None),
                "connected": connected, "name": name, "machine_name": "Saturn 4 Ultra",
                "mainboard_id": mb, "status_time": None}

    def reply(name, mb):
        return {"mainboard_id": mb, "name": name, "machine_name": "Saturn 4 Ultra" if name else None}

    scenarios = [
        ("all_new", {}, {LEFT: reply("resin-left", LEFT_MB), RIGHT: reply("resin-right", RIGHT_MB)}, True),
        ("active_and_reconnected", {LEFT: known("resin-left", LEFT_MB, True), RIGHT: known("resin-right", RIGHT_MB, False)},
         {LEFT: reply("resin-left", LEFT_MB), RIGHT: reply("resin-right", RIGHT_MB)}, True),
        ("missing_dropped", {LEFT: known("resin-left", LEFT_MB, True), RIGHT: known("resin-right", RIGHT_MB, False)},
         {LEFT: reply("resin-left", LEFT_MB)}, True),
        ("missing_kept_in_background", {LEFT: known("resin-left", LEFT_MB, True), RIGHT: known("resin-right", RIGHT_MB, False)},
         {LEFT: reply("resin-left", LEFT_MB)}, False),
        ("connected_but_silent_kept", {LEFT: known("resin-left", LEFT_MB, True)}, {}, True),
        ("moved_ip", {RIGHT: known("resin-right", RIGHT_MB, False)}, {"192.0.2.21": reply("resin-right", RIGHT_MB)}, True),
        ("moved_ip_while_connected", {RIGHT: known("resin-right", RIGHT_MB, True)},
         {"192.0.2.21": reply("resin-right", RIGHT_MB)}, True),
        ("both_ips_answer", {RIGHT: known("resin-right", RIGHT_MB, False)},
         {RIGHT: reply("resin-right", RIGHT_MB), "192.0.2.21": reply("resin-right", RIGHT_MB)}, True),
        ("reply_without_names", {LEFT: known("resin-left", LEFT_MB, True)}, {LEFT: reply(None, None)}, True),
        ("dead_thread_restarted", {LEFT: known("resin-left", LEFT_MB, False, thread=False)},
         {LEFT: reply("resin-left", LEFT_MB)}, True),
    ]
    out = []
    for name, before, found, drop_missing in scenarios:
        server.printers.clear()
        server.printers.update(copy.deepcopy({ip: {k: v for k, v in p.items() if k not in ("thread", "wake")}
                                              for ip, p in before.items()}))
        for ip, p in before.items():
            server.printers[ip]["thread"] = p["thread"]
            server.printers[ip]["wake"] = p["wake"]
        server.discover_printers = lambda: copy.deepcopy(found)
        result = server.refresh_printers(drop_missing=drop_missing)
        out.append({
            "case": name,
            "known": {ip: {k: p[k] for k in ("name", "machine_name", "mainboard_id", "connected")}
                      for ip, p in before.items()},
            "replies": found, "drop_missing": drop_missing, "result": result,
            "after": sorted(server.printers),
        })
    return out


def ffmpeg_cases(server):
    out = {}
    for log in ["live-intact.log", "damaged.log"]:
        damages = queue.Queue()
        lines = io.BytesIO((HERE.parent / "ffmpeg" / log).read_bytes())
        server._frame_damage(lines, damages)
        values = []
        while (d := damages.get()) is not None:
            values.append(d)
        out[log] = values
    stream = io.BytesIO((HERE.parent / "ffmpeg" / "two-frames.mpjpeg").read_bytes())
    frames = []
    while (jpg := server._read_mpjpeg(stream)) is not None:
        frames.append(jpg.decode("latin-1"))
    out["two-frames.mpjpeg"] = frames
    return out


def main():
    repo, target = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    stub_modules()
    fix_clock()
    os.environ.setdefault("SLACK_BOT_TOKEN", "xoxb-not-a-token")
    os.environ.pop("NOTIFY_CHANNEL", None)
    sys.path.insert(0, str(repo))
    import printer_server
    import slack_bot

    target.mkdir(parents=True, exist_ok=True)
    goldens = {
        "render.json": render_cases(slack_bot),
        "events.json": event_cases(slack_bot),
        "refresh_text.json": refresh_cases(slack_bot),
        "commands.json": command_cases(slack_bot),
        "misc.json": misc_cases(slack_bot),
        "phases.json": phase_cases(slack_bot),
        "watcher.json": watcher_cases(slack_bot),
        "mentions.json": mention_cases(slack_bot),
        "post_event.json": post_event_cases(slack_bot),
        "reconcile.json": reconcile_cases(printer_server),
        "ffmpeg.json": ffmpeg_cases(printer_server),
    }
    header = {"made_by": "testdata/python/make_goldens.py", "python_source": "resinBot ded6401",
              "now": NOW, "tz": TZ}
    for name, cases in goldens.items():
        (target / name).write_text(json.dumps({"about": header, "cases": cases},
                                              indent=1, ensure_ascii=False) + "\n")
        print(f"{name}: {len(cases)} cases")


if __name__ == "__main__":
    main()
