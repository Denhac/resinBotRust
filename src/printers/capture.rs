//! Camera snapshots: switch the printer's video stream on (SDCP cmd 386), watch it with
//! ffmpeg for an intact keyframe, and switch the stream off again.
//!
//! The camera's 720p keyframes arrive as one burst of 100+ UDP packets, and on a weak WiFi
//! link losing any of them tears the frame. Rather than guess from pixels, this trusts
//! ffmpeg's own reports of what it concealed: it takes the first keyframe decoded whole,
//! or else the least damaged one.

use std::collections::VecDeque;
use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use regex::bytes::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message as Frame;

use super::Settings;
use super::sdcp;
use crate::supervise::AbortOnDrop;

/// One frame from a printer's camera.
#[derive(Clone, Debug, PartialEq)]
pub struct Screenshot {
    pub jpeg: Vec<u8>,
    /// The fraction of the frame ffmpeg had to conceal: 0.0 is intact. Above 0, no intact
    /// frame came through in time and this is the least damaged one.
    pub damage: f64,
}

/// Why there is no screenshot. Each one's text is what the Python showed.
#[derive(Debug, PartialEq)]
pub enum CaptureError {
    UnknownPrinter(Ipv4Addr),
    Busy,
    Unreachable(String),
    NoReply,
    /// The printer refused the stream; the reason is the printer's.
    Refused(String),
    NoFfmpeg,
    NoFrame,
    Failed(String),
    Crashed(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::UnknownPrinter(ip) => write!(f, "Printer {ip} not found"),
            CaptureError::Busy => f.write_str("Camera busy with another screenshot"),
            CaptureError::Unreachable(why) => write!(f, "Can't reach the printer: {why}"),
            CaptureError::NoReply => f.write_str("No response to video stream request"),
            CaptureError::Refused(why) => write!(f, "Printer refused video: {why}"),
            CaptureError::NoFfmpeg => f.write_str("ffmpeg is not installed"),
            CaptureError::NoFrame => f.write_str("ffmpeg produced no frame"),
            CaptureError::Failed(why) => f.write_str(why),
            CaptureError::Crashed(why) => write!(f, "The capture crashed: {why}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// How long the printer has to answer a video request.
const VIDEO_REPLY_LIMIT: Duration = Duration::from_secs(10);

/// How long one screenshot may watch the stream, and in how many ffmpeg sessions.
struct Window {
    /// The camera sends a keyframe every ~2 s, and the first few of a session often
    /// arrive torn, so 60 s allows ~25 tries.
    total: Duration,
    /// ffmpeg sessions, in case one dies (say RTSP setup fails) before the time is up.
    sessions: u32,
    /// No new session with less than this left.
    min_session: Duration,
    /// After SIGTERM, ffmpeg gets this long to exit before it is killed.
    stop_grace: Duration,
}

impl Default for Window {
    fn default() -> Self {
        Window {
            total: Duration::from_secs(60),
            sessions: 3,
            min_session: Duration::from_secs(5),
            stop_grace: Duration::from_secs(5),
        }
    }
}

/// Takes one screenshot from printer `ip`. The stream is switched off again however the
/// grab went, and also when "video on" got no answer: it may have got through all the same.
pub(super) async fn capture(
    settings: &Settings,
    ip: Ipv4Addr,
    mainboard_id: Option<&str>,
) -> Result<Screenshot, CaptureError> {
    let on = video_command(settings, ip, mainboard_id, true).await;
    let result = match on.and_then(|answer| video_url(&answer, ip)) {
        Ok(url) => grab(&settings.ffmpeg, &url, &Window::default()).await,
        Err(CaptureError::NoReply) => Err(CaptureError::NoReply),
        // Unreachable, or refused: the stream isn't on.
        Err(e) => return Err(e),
    };
    if let Err(e) = video_command(settings, ip, mainboard_id, false).await {
        log::warn!("Failed to disable video stream for {ip}: {e}");
    }
    result
}

/// Sends cmd 386 on a short-lived connection of its own, and returns the response's payload.
async fn video_command(
    settings: &Settings,
    ip: Ipv4Addr,
    mainboard_id: Option<&str>,
    enable: bool,
) -> Result<Value, CaptureError> {
    let url = format!("ws://{ip}:{}/websocket", settings.ws_port);
    let mut socket = match timeout(
        settings.connect_timeout,
        tokio_tungstenite::connect_async(&url),
    )
    .await
    {
        Ok(Ok((socket, _))) => socket,
        Ok(Err(e)) => return Err(CaptureError::Unreachable(e.to_string())),
        Err(_) => return Err(CaptureError::Unreachable("no answer".into())),
    };
    let request = sdcp::request(
        mainboard_id,
        sdcp::CMD_VIDEO,
        json!({"Enable": u8::from(enable)}),
    );
    let exchange = async {
        socket
            .send(Frame::text(request.text))
            .await
            .map_err(|e| CaptureError::Unreachable(e.to_string()))?;
        while let Some(frame) = socket.next().await {
            match frame {
                Ok(Frame::Text(text)) => {
                    if let Some(payload) = sdcp::response_to(&text, &request.id, sdcp::CMD_VIDEO) {
                        return Ok(payload);
                    }
                }
                Ok(Frame::Close(_)) => break,
                Ok(_) => {}
                Err(e) => return Err(CaptureError::Unreachable(e.to_string())),
            }
        }
        Err(CaptureError::NoReply)
    };
    let result = timeout(VIDEO_REPLY_LIMIT, exchange)
        .await
        .unwrap_or(Err(CaptureError::NoReply));
    let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
    result
}

/// Where to watch the stream, from the printer's answer to "video on".
fn video_url(answer: &Value, ip: Ipv4Addr) -> Result<String, CaptureError> {
    let fields = answer
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or(CaptureError::NoReply)?;
    match fields.get("Ack") {
        None | Some(Value::Null) => {}
        Some(ack) if ack.as_f64() == Some(0.0) => {}
        Some(ack) => {
            let why = match ack.as_i64() {
                Some(1) => "stream limit exceeded".to_owned(),
                Some(2) => "camera not present".to_owned(),
                Some(3) => "unknown error".to_owned(),
                _ => format!("ack={ack}"),
            };
            return Err(CaptureError::Refused(why));
        }
    }
    let given = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    Ok(given("VideoUrl")
        .or_else(|| given("VideoURL"))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("rtsp://{ip}:554/video")))
}

/// ffmpeg's arguments, as the Python's, with the reasons it had.
#[rustfmt::skip]
fn ffmpeg_args(url: &str) -> Vec<&str> {
    vec![
        "-nostdin", "-hide_banner", "-nostats",
        "-loglevel", "info",        // showinfo and the decoder's concealment reports
        "-rtsp_transport", "udp",   // the camera rejects TCP ("Nonmatching transport")
        "-buffer_size", "8388608",  // a big UDP buffer, so a keyframe burst isn't dropped
                                    // (needs net.core.rmem_max raised; see deploy/remote.sh)
        "-threads", "1",            // keeps each decoder report ahead of its own frame
        "-skip_frame", "nokey",     // keyframes only: P-frames would inherit damage
        "-fpsprobesize", "0",       // don't probe 3 keyframes (~5 s) just to guess the fps
        "-i", url,
        "-vf", "showinfo",          // one log line per frame, delimiting the reports
        "-fps_mode", "passthrough", // one JPEG per keyframe, no duplicates
        "-c:v", "mjpeg", "-q:v", "3",
        "-f", "mpjpeg",             // length-prefixed JPEGs...
        "-flush_packets", "1",      // ...each written out as soon as it's encoded
        "pipe:1",
    ]
}

/// Watches the stream for an intact keyframe, in up to `window.sessions` ffmpeg runs.
async fn grab(ffmpeg: &Path, url: &str, window: &Window) -> Result<Screenshot, CaptureError> {
    let deadline = Instant::now() + window.total;
    let mut best: Option<Screenshot> = None;
    let mut tries = 0u32;
    let mut last_words = Vec::new();
    for _ in 0..window.sessions {
        if deadline.saturating_duration_since(Instant::now()) < window.min_session {
            break;
        }
        let mut session = Ffmpeg::start(ffmpeg, url)?;
        // At the deadline: SIGTERM, so the camera gets an RTSP TEARDOWN; then SIGKILL;
        // then stop waiting. Frames already decoded still count.
        let mut alarm = deadline;
        let mut stage = 0;
        loop {
            tokio::select! {
                frame = session.frames.recv() => {
                    let Some((jpeg, damage)) = frame else { break };
                    tries += 1;
                    if damage == 0.0 {
                        session.stop(window.stop_grace).await;
                        return Ok(Screenshot { jpeg, damage });
                    }
                    if best.as_ref().is_none_or(|b| damage < b.damage) {
                        best = Some(Screenshot { jpeg, damage });
                    }
                }
                _ = sleep_until(alarm) => {
                    match stage {
                        0 => session.terminate(),
                        1 => session.kill(),
                        _ => break,
                    }
                    stage += 1;
                    alarm += window.stop_grace;
                }
            }
        }
        last_words = session.stop(window.stop_grace).await;
    }
    let Some(best) = best else {
        // The reply says only "ffmpeg produced no frame", as the Python's did; why is here.
        log::warn!(
            "ffmpeg produced no frame from {url}; it last said: {}",
            if last_words.is_empty() {
                "nothing".to_owned()
            } else {
                last_words.join(" | ")
            }
        );
        return Err(CaptureError::NoFrame);
    };
    log::info!(
        "No intact keyframe from {url} in {tries} tries; using the least damaged ({:.0}% concealed)",
        best.damage * 100.0
    );
    Ok(best)
}

/// One running ffmpeg, with its frames paired with their damage.
struct Ffmpeg {
    child: Child,
    frames: mpsc::Receiver<(Vec<u8>, f64)>,
    _reader: AbortOnDrop<()>,
    /// Reads its log; ends when ffmpeg does, with the last lines.
    errors: AbortOnDrop<Vec<String>>,
}

/// How many of ffmpeg's last log lines are kept, and how much of each.
const LAST_WORDS: usize = 5;
const LAST_WORDS_LINE: usize = 300;

impl Ffmpeg {
    fn start(ffmpeg: &Path, url: &str) -> Result<Ffmpeg, CaptureError> {
        let mut child = Command::new(ffmpeg)
            .args(ffmpeg_args(url))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => CaptureError::NoFfmpeg,
                _ => CaptureError::Failed(format!("Can't start ffmpeg: {e}")),
            })?;
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(CaptureError::Failed(
                "ffmpeg's output isn't readable".into(),
            ));
        };

        // stderr: each frame's damage, in order. The channel closes when ffmpeg exits. The
        // last few lines are kept, to say why when there is no frame.
        let (damage_tx, mut damages) = mpsc::unbounded_channel();
        let errors = tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr);
            let mut parser = DamageParser::default();
            let mut line = Vec::new();
            let mut last = VecDeque::new();
            loop {
                line.clear();
                match (&mut stderr)
                    .take(MAX_LINE)
                    .read_until(b'\n', &mut line)
                    .await
                {
                    Ok(0) | Err(_) => return Vec::from(last),
                    Ok(_) => {
                        if let Some(damage) = parser.line(&line) {
                            let _ = damage_tx.send(damage);
                        }
                        let text = String::from_utf8_lossy(&line);
                        let text = text.trim();
                        if !text.is_empty() {
                            if last.len() == LAST_WORDS {
                                last.pop_front();
                            }
                            last.push_back(text.chars().take(LAST_WORDS_LINE).collect());
                        }
                    }
                }
            }
        });

        // stdout: the JPEGs, each paired with the next damage report. A frame whose report
        // never came (ffmpeg died first) counts as fully damaged.
        let (frame_tx, frames) = mpsc::channel(4);
        let reader = tokio::spawn(async move {
            let mut stdout = BufReader::new(stdout);
            while let Ok(Some(jpeg)) = read_mpjpeg(&mut stdout).await {
                let damage = damages.recv().await.unwrap_or(1.0);
                if frame_tx.send((jpeg, damage)).await.is_err() {
                    return;
                }
            }
        });

        Ok(Ffmpeg {
            child,
            frames,
            _reader: AbortOnDrop::new(reader),
            errors: AbortOnDrop::new(errors),
        })
    }

    fn terminate(&mut self) {
        let Some(pid) = self
            .child
            .id()
            .and_then(|pid| libc::pid_t::try_from(pid).ok())
        else {
            return; // already reaped
        };
        // SAFETY: kill() only sends a signal. The pid is our own child's, which can't be
        // reused before we reap it.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }

    fn kill(&mut self) {
        let _ = self.child.start_kill();
    }

    /// Ends ffmpeg: SIGTERM, then SIGKILL after `grace`; reaps it, and returns the last lines
    /// of its log.
    async fn stop(mut self, grace: Duration) -> Vec<String> {
        self.terminate();
        if timeout(grace, self.child.wait()).await.is_err() {
            self.kill();
            let _ = self.child.wait().await;
        }
        // Its log ends with it, unless something it started holds it open: don't wait long.
        match timeout(Duration::from_secs(1), self.errors.join()).await {
            Ok(Ok(last)) => last,
            _ => Vec::new(),
        }
    }
}

/// The longest log or header line read in one piece.
const MAX_LINE: u64 = 64 * 1024;
/// The largest JPEG accepted from ffmpeg.
const MAX_FRAME: usize = 32 * 1024 * 1024;

/// Reads the next JPEG from ffmpeg's mpjpeg output: `--ffmpeg`, headers with a
/// `Content-length`, a blank line, then the JPEG. `None` at the end.
async fn read_mpjpeg<R: AsyncBufRead + Unpin>(stream: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut length: Option<usize> = None;
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut *stream)
            .take(MAX_LINE)
            .read_until(b'\n', &mut line)
            .await?
            == 0
        {
            return Ok(None);
        }
        let line = line.trim_ascii();
        if line.len() >= 15 && line[..15].eq_ignore_ascii_case(b"content-length:") {
            length = std::str::from_utf8(&line[15..])
                .ok()
                .and_then(|n| n.trim().parse().ok());
        } else if line.is_empty()
            && let Some(length) = length
        {
            if length > MAX_FRAME {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "an implausibly large frame",
                ));
            }
            let mut jpeg = vec![0; length];
            return match stream.read_exact(&mut jpeg).await {
                Ok(_) => Ok(Some(jpeg)),
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
                Err(e) => Err(e),
            };
        }
    }
}

#[allow(clippy::expect_used)] // constant patterns, compiled in the tests
static SHOWINFO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"Parsed_showinfo.*\bn:\s*\d+\s+pts:.*\bs:(\d+)x(\d+)").expect("a valid pattern")
});
#[allow(clippy::expect_used)]
static CONCEALING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"concealing (\d+) DC").expect("a valid pattern"));

/// Reads ffmpeg's log for each frame's damage. The decoder logs "concealing N DC, ..."
/// when it patches over missing data, and ffmpeg logs "corrupt decoded frame" as it hands
/// such a frame on. showinfo then logs the frame itself, so whatever was reported since the
/// previous frame describes this one (checked with ffmpeg 7.1 in testdata/ffmpeg/).
#[derive(Default)]
struct DamageParser {
    concealed: u64,
    corrupt: bool,
}

impl DamageParser {
    /// Takes one log line. Returns a frame's damage when the line is that frame's.
    fn line(&mut self, line: &[u8]) -> Option<f64> {
        if line.windows(21).any(|w| w == b"corrupt decoded frame") {
            self.corrupt = true;
        } else if let Some(found) = CONCEALING.captures(line) {
            // The probe decoder may report first; the last report is ours.
            self.concealed = number(found.get(1)?.as_bytes())?;
        } else if let Some(found) = SHOWINFO.captures(line) {
            let width = number(found.get(1)?.as_bytes())?;
            let height = number(found.get(2)?.as_bytes())?;
            let total = (width / 16) * (height / 16);
            let damage = match (self.concealed, total) {
                (0, _) if self.corrupt => 1.0, // corrupt, with no count: assume the worst
                (0, _) => 0.0,
                (_, 0) => 1.0,
                (concealed, total) => (concealed as f64 / total as f64).min(1.0),
            };
            *self = DamageParser::default();
            return Some(damage);
        }
        None
    }
}

fn number(digits: &[u8]) -> Option<u64> {
    std::str::from_utf8(digits).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use tokio::net::TcpListener;

    use super::*;
    use crate::test_support::{golden, sdcp_messages, testdata_bytes, testdata_path};

    #[test]
    fn reads_damage_as_the_python_did() {
        let (_, cases) = golden("ffmpeg.json");
        for log in ["live-intact.log", "damaged.log"] {
            let mut parser = DamageParser::default();
            let ours: Vec<f64> = testdata_bytes(&format!("ffmpeg/{log}"))
                .split(|b| *b == b'\n')
                .filter_map(|line| parser.line(line))
                .collect();
            let theirs: Vec<f64> = cases[log]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d.as_f64().unwrap())
                .collect();
            assert_eq!(ours.len(), theirs.len(), "{log}: frames");
            for (o, t) in ours.iter().zip(&theirs) {
                assert!((o - t).abs() < 1e-12, "{log}: {ours:?} vs {theirs:?}");
            }
        }
    }

    #[tokio::test]
    async fn reads_mpjpeg_frames_as_the_python_did() {
        let (_, cases) = golden("ffmpeg.json");
        let bytes = testdata_bytes("ffmpeg/two-frames.mpjpeg");
        let mut stream = BufReader::new(bytes.as_slice());
        let mut frames = Vec::new();
        while let Some(frame) = read_mpjpeg(&mut stream).await.unwrap() {
            frames.push(frame.iter().map(|b| char::from(*b)).collect::<String>());
        }
        let theirs: Vec<&str> = cases["two-frames.mpjpeg"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f.as_str().unwrap())
            .collect();
        assert_eq!(frames, theirs);
    }

    #[test]
    fn maps_the_printers_answers() {
        let ip = Ipv4Addr::new(192, 0, 2, 11);
        let recorded = sdcp_messages("sdcp/video-enable.tsv");
        let answer = sdcp::response_to(&recorded[0], "", sdcp::CMD_VIDEO).unwrap();
        assert_eq!(
            video_url(&answer, ip).unwrap(),
            "rtsp://192.0.2.11:554/video"
        );
        assert_eq!(
            video_url(&json!({"Ack": 0}), ip).unwrap(),
            "rtsp://192.0.2.11:554/video"
        );
        assert_eq!(
            video_url(&json!({"VideoURL": "rtsp://x/y"}), ip).unwrap(),
            "rtsp://x/y"
        );
        assert_eq!(video_url(&json!({}), ip), Err(CaptureError::NoReply));
        let refused = |ack: Value| video_url(&json!({"Ack": ack}), ip).unwrap_err().to_string();
        assert_eq!(
            refused(json!(1)),
            "Printer refused video: stream limit exceeded"
        );
        assert_eq!(
            refused(json!(2)),
            "Printer refused video: camera not present"
        );
        assert_eq!(refused(json!(3)), "Printer refused video: unknown error");
        assert_eq!(refused(json!(7)), "Printer refused video: ack=7");
    }

    /// A stand-in ffmpeg: a script that writes `stderr` and `stdout` files, or runs `body`.
    fn fake_ffmpeg(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("resinbot-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn short() -> Window {
        Window {
            total: Duration::from_secs(3),
            sessions: 3,
            min_session: Duration::from_millis(200),
            stop_grace: Duration::from_millis(500),
        }
    }

    #[tokio::test]
    async fn takes_the_first_intact_frame() {
        let ffmpeg = fake_ffmpeg(
            "intact",
            &format!(
                "cat '{}' >&2; cat '{}'",
                testdata_path("ffmpeg/damaged.log").display(),
                testdata_path("ffmpeg/two-frames.mpjpeg").display()
            ),
        );
        let shot = grab(&ffmpeg, "rtsp://x", &short()).await.unwrap();
        assert_eq!(shot.damage, 0.0);
        assert!(shot.jpeg.ends_with(b"fake-jpeg-one\xff\xd9"));
    }

    #[tokio::test]
    async fn falls_back_to_the_least_damaged_frame() {
        let log = "[h264 @ 0x1] concealing 1800 DC, 1800 AC, 1800 MV errors in I frame\n\
                   [Parsed_showinfo_0 @ 0x2] n:   0 pts: 1 pts_time:1 s:1280x720 i:P iskey:1\n\
                   [h264 @ 0x1] concealing 900 DC, 900 AC, 900 MV errors in I frame\n\
                   [Parsed_showinfo_0 @ 0x2] n:   1 pts: 2 pts_time:2 s:1280x720 i:P iskey:1\n";
        let ffmpeg = fake_ffmpeg(
            "damaged",
            &format!(
                "printf '{log}' >&2; cat '{}'",
                testdata_path("ffmpeg/two-frames.mpjpeg").display()
            ),
        );
        let shot = grab(&ffmpeg, "rtsp://x", &short()).await.unwrap();
        assert_eq!(shot.damage, 0.25, "900 of 3600 macroblocks");
        assert!(shot.jpeg.ends_with(b"fake-jpeg-number-two\xff\xd9"));
    }

    #[tokio::test]
    async fn stops_a_hung_ffmpeg_at_the_deadline() {
        let ffmpeg = fake_ffmpeg("hung", "exec sleep 30");
        let started = Instant::now();
        let window = Window {
            sessions: 1,
            ..short()
        };
        assert_eq!(
            grab(&ffmpeg, "rtsp://x", &window).await,
            Err(CaptureError::NoFrame)
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn keeps_ffmpegs_last_words() {
        let ffmpeg = fake_ffmpeg(
            "failing",
            "for n in 1 2 3 4 5 6; do echo \"line $n\" >&2; done; \
             echo 'rtsp://x: Server returned 404 Not Found' >&2; echo >&2; exit 1",
        );
        let mut session = Ffmpeg::start(&ffmpeg, "rtsp://x").unwrap();
        assert!(session.frames.recv().await.is_none());
        assert_eq!(
            session.stop(Duration::from_millis(500)).await,
            [
                "line 3",
                "line 4",
                "line 5",
                "line 6",
                "rtsp://x: Server returned 404 Not Found"
            ]
        );
    }

    #[tokio::test]
    async fn says_when_ffmpeg_is_missing() {
        let missing = Path::new("/nonexistent/ffmpeg");
        assert_eq!(
            grab(missing, "rtsp://x", &short()).await,
            Err(CaptureError::NoFfmpeg)
        );
    }

    /// A printer on 127.0.0.1 that writes down each video request's `Enable`, and answers
    /// it, or hangs up on "on" without answering. Returns its port and what it saw.
    async fn fake_camera_printer(answer_on: bool) -> (u16, Arc<Mutex<Vec<u64>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let answer = sdcp_messages("sdcp/video-enable.tsv").remove(0);
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
                if let Some(Ok(Frame::Text(request))) = socket.next().await {
                    let request: Value = serde_json::from_str(&request).unwrap();
                    let enable = request["Data"]["Data"]["Enable"].as_u64().unwrap();
                    log.lock().unwrap().push(enable);
                    if enable == 1 && !answer_on {
                        let _ = socket.close(None).await;
                        continue;
                    }
                    socket.send(Frame::text(answer.clone())).await.unwrap();
                }
            }
        });
        (port, seen)
    }

    /// The whole capture against a fake printer, whose ffmpeg finds nothing: the stream is
    /// still switched off afterwards.
    #[tokio::test]
    async fn switches_the_stream_off_even_when_the_grab_fails() {
        let (port, seen) = fake_camera_printer(true).await;
        let settings = Settings {
            ws_port: port,
            ffmpeg: fake_ffmpeg("nothing", "exit 1"),
            ..Settings::default()
        };
        let result = capture(&settings, Ipv4Addr::LOCALHOST, Some("0123456789ab0011")).await;
        assert_eq!(result, Err(CaptureError::NoFrame));
        assert_eq!(*seen.lock().unwrap(), vec![1, 0], "on, then off");
    }

    #[tokio::test]
    async fn switches_the_stream_off_when_video_on_gets_no_answer() {
        let (port, seen) = fake_camera_printer(false).await;
        let settings = Settings {
            ws_port: port,
            ffmpeg: fake_ffmpeg("unused", "exit 1"),
            ..Settings::default()
        };
        let result = capture(&settings, Ipv4Addr::LOCALHOST, Some("0123456789ab0011")).await;
        assert_eq!(result, Err(CaptureError::NoReply));
        assert_eq!(*seen.lock().unwrap(), vec![1, 0], "on, then off in case");
    }
}
