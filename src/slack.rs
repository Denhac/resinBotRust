//! Slack: Socket Mode for the mentions coming in, and the Web API calls the bot makes.
//!
//! The connection is kept the way a printer's is: one loop that never gives up. A session
//! ends on Slack's `disconnect` (it renews connections every few hours), a close, an error,
//! or two minutes without a frame (the bot pings every 30 s, so a live connection always
//! talks), and then a new one starts. Each envelope is acknowledged at once, before any
//! work. Only a refused app token ends the loop, and with it the program, so the cause shows
//! in systemd.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, interval_at, sleep, timeout};
use tokio_tungstenite::Connector;
use tokio_tungstenite::tungstenite::Message as Frame;

use crate::bot::mention::Mention;
use crate::bot::{Chat, Upload};
use crate::supervise::AbortOnDrop;

const API: &str = "https://slack.com/api/";

/// Slack's error codes that mean the token itself is refused: retrying can't help.
const TOKEN_REFUSED: &[&str] = &[
    "invalid_auth",
    "not_authed",
    "account_inactive",
    "token_revoked",
    "token_expired",
    "not_allowed_token_type",
];

/// Limits and waits. `Default` holds the service's; tests shorten them.
#[derive(Clone, Debug)]
pub struct Timings {
    /// One Web API call, all of it.
    pub call_limit: Duration,
    /// Getting a Socket Mode URL, and connecting to it.
    pub connect_limit: Duration,
    /// This long with no frame at all means the connection is dead.
    pub silence_limit: Duration,
    pub ping_every: Duration,
    /// Wait between failed connection attempts, doubling from the first to the second.
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// Slack's routine renewals come hours apart (minutes with `debug_reconnects`). One
    /// sooner than this after `hello` counts as a failed attempt.
    pub renew_min: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Timings {
            call_limit: Duration::from_secs(30),
            connect_limit: Duration::from_secs(15),
            silence_limit: Duration::from_secs(120),
            ping_every: Duration::from_secs(30),
            retry_min: Duration::from_secs(1),
            retry_max: Duration::from_secs(60),
            renew_min: Duration::from_secs(30),
        }
    }
}

/// Why a Slack call failed.
#[derive(Debug, PartialEq)]
pub enum SlackError {
    /// Slack answered `ok: false`, with this error code.
    Refused(String),
    /// No answer: the network, a timeout, or something that isn't a Slack answer.
    Failed(String),
}

impl SlackError {
    fn token_refused(&self) -> bool {
        matches!(self, SlackError::Refused(code) if TOKEN_REFUSED.contains(&code.as_str()))
    }
}

impl std::fmt::Display for SlackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SlackError::Refused(code) => write!(f, "Slack refused it: {code}"),
            SlackError::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for SlackError {}

/// The Slack client: a cheap handle. It has no `Debug`, so its tokens can't end up in a log.
#[derive(Clone)]
pub struct Slack {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    api: String,
    bot_token: String,
    app_token: String,
    tls: Arc<rustls::ClientConfig>,
    timings: Timings,
    /// Ask Slack to renew the connection every 6 minutes, to test reconnecting.
    debug_reconnects: bool,
}

enum Body<'a> {
    Json(Value),
    Form(Vec<(&'a str, String)>),
}

/// The TLS setup for everything Slack: ring, and the Mozilla roots built into the binary,
/// so nothing depends on the Pi's CA files.
// rustls 0.23.48 deprecated ring's provider for lacking post-quantum key exchange, to steer
// users to aws-lc-rs. ring stays for now: it cross-compiles for the Pi with no more than
// clang, and the camera project uses it too. Revisit if rustls drops it (docs/design.md, D5).
#[allow(deprecated)]
fn tls_config() -> anyhow::Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Ok(rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth())
}

impl Slack {
    pub fn new(
        bot_token: String,
        app_token: String,
        debug_reconnects: bool,
    ) -> anyhow::Result<Slack> {
        Slack::build(
            API.into(),
            bot_token,
            app_token,
            Timings::default(),
            debug_reconnects,
        )
    }

    fn build(
        api: String,
        bot_token: String,
        app_token: String,
        timings: Timings,
        debug_reconnects: bool,
    ) -> anyhow::Result<Slack> {
        let tls = Arc::new(tls_config()?);
        let http = reqwest::Client::builder()
            .use_preconfigured_tls((*tls).clone())
            .timeout(timings.call_limit)
            .connect_timeout(timings.connect_limit)
            .build()?;
        Ok(Slack {
            inner: Arc::new(Inner {
                http,
                api,
                bot_token,
                app_token,
                tls,
                timings,
                debug_reconnects,
            }),
        })
    }

    /// Calls a Web API method. A rate limit (429) is waited out once.
    async fn call(&self, method: &str, token: &str, body: Body<'_>) -> Result<Value, SlackError> {
        let url = format!("{}{method}", self.inner.api);
        for attempt in 0..2 {
            let request = self.inner.http.post(&url).bearer_auth(token);
            let request = match &body {
                Body::Json(value) => request.json(value),
                Body::Form(fields) => request.form(fields),
            };
            let response = request
                .send()
                .await
                .map_err(|e| SlackError::Failed(format!("{method}: {}", e.without_url())))?;
            let status = response.status();
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS && attempt == 0 {
                let wait = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(1)
                    .min(60);
                log::warn!("Slack is rate-limiting {method}; trying again in {wait}s");
                sleep(Duration::from_secs(wait)).await;
                continue;
            }
            let answer: Value = response.json().await.map_err(|_| {
                SlackError::Failed(format!("{method}: HTTP {status}, not a Slack answer"))
            })?;
            if answer["ok"] == true {
                return Ok(answer);
            }
            let code = answer["error"].as_str().unwrap_or("unknown_error");
            return Err(SlackError::Refused(code.to_owned()));
        }
        Err(SlackError::Failed(format!("{method}: still rate-limited")))
    }

    /// Checks the bot token with `auth.test`, as slack-bolt did when it started.
    pub async fn check_bot_token(&self) -> Result<(), SlackError> {
        self.call("auth.test", &self.inner.bot_token, Body::Form(vec![]))
            .await
            .map(|_| ())
    }

    /// Checks the app token by asking for a Socket Mode URL, without connecting to it.
    pub async fn check_app_token(&self) -> Result<(), SlackError> {
        self.connections_open().await.map(|_| ())
    }

    /// Whether this error means Slack refused the token itself.
    pub fn refuses_token(error: &SlackError) -> bool {
        error.token_refused()
    }

    async fn connections_open(&self) -> Result<String, SlackError> {
        let answer = self
            .call(
                "apps.connections.open",
                &self.inner.app_token,
                Body::Form(vec![]),
            )
            .await?;
        let url = answer["url"]
            .as_str()
            .ok_or_else(|| SlackError::Failed("apps.connections.open gave no URL".into()))?;
        Ok(if self.inner.debug_reconnects {
            format!("{url}&debug_reconnects=true")
        } else {
            url.to_owned()
        })
    }
}

impl Chat for Slack {
    async fn post(
        &self,
        channel: &str,
        text: &str,
        thread_ts: Option<&str>,
    ) -> Result<String, SlackError> {
        let mut body = json!({"channel": channel, "text": text});
        if let Some(ts) = thread_ts {
            body["thread_ts"] = ts.into();
        }
        let answer = self
            .call("chat.postMessage", &self.inner.bot_token, Body::Json(body))
            .await?;
        Ok(answer["channel"].as_str().unwrap_or(channel).to_owned())
    }

    /// Slack's three steps: get an upload URL, send the bytes there, then share the file in
    /// the channel with its comment.
    async fn upload(&self, upload: Upload) -> Result<(), SlackError> {
        let token = &self.inner.bot_token;
        let fields = vec![
            ("filename", upload.filename.clone()),
            ("length", upload.jpeg.len().to_string()),
        ];
        let ticket = self
            .call("files.getUploadURLExternal", token, Body::Form(fields))
            .await?;
        let (Some(url), Some(file_id)) =
            (ticket["upload_url"].as_str(), ticket["file_id"].as_str())
        else {
            return Err(SlackError::Failed(
                "files.getUploadURLExternal gave no upload URL".into(),
            ));
        };
        let sent = self
            .inner
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(upload.jpeg)
            .send()
            .await
            .map_err(|e| SlackError::Failed(format!("uploading the file: {}", e.without_url())))?;
        if !sent.status().is_success() {
            return Err(SlackError::Failed(format!(
                "uploading the file: HTTP {}",
                sent.status()
            )));
        }
        let mut fields = vec![
            (
                "files",
                json!([{"id": file_id, "title": upload.title}]).to_string(),
            ),
            ("channel_id", upload.channel_id),
        ];
        if let Some(comment) = upload.comment {
            fields.push(("initial_comment", comment));
        }
        if let Some(ts) = upload.thread_ts {
            fields.push(("thread_ts", ts));
        }
        self.call("files.completeUploadExternal", token, Body::Form(fields))
            .await?;
        Ok(())
    }
}

/// How a Socket Mode session ended.
enum Ended {
    /// Slack asked for a new connection; reconnect at once.
    Renew,
    /// It was connected, and then lost the connection for this reason.
    Lost(String),
    /// It never connected, for this reason.
    NotConnected(String),
    /// Slack refused the app token.
    Refused(SlackError),
}

/// The last few event IDs, so an event Slack sends twice is answered once.
struct Recent(VecDeque<String>);

impl Recent {
    const KEEP: usize = 100;

    fn first_time(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        if self.0.iter().any(|seen| seen == id) {
            return false;
        }
        self.0.push_back(id.to_owned());
        if self.0.len() > Recent::KEEP {
            self.0.pop_front();
        }
        true
    }
}

/// Listens for mentions forever, handing each to `mentions`. Returns only when Slack
/// refuses the app token.
pub async fn listen(slack: Slack, mentions: mpsc::Sender<Mention>) -> SlackError {
    let timings = slack.inner.timings.clone();
    let seen = Arc::new(Mutex::new(Recent(VecDeque::new())));
    let mut delay = timings.retry_min;
    let mut failures: u32 = 0;
    let mut renewed = false;
    loop {
        // A session runs as a task of its own, so a panic in it ends only the session.
        let mut session = AbortOnDrop::new(tokio::spawn(session(
            slack.clone(),
            mentions.clone(),
            Arc::clone(&seen),
            failures,
            renewed,
        )));
        let ended = session
            .join()
            .await
            .unwrap_or_else(|e| Ended::NotConnected(format!("the Slack task crashed: {e}")));
        renewed = false;
        let wait = match ended {
            Ended::Refused(e) => return e,
            Ended::Renew => {
                renewed = true;
                delay = timings.retry_min;
                failures = 0;
                continue;
            }
            Ended::Lost(why) => {
                log::warn!("Lost the Slack connection: {why}; reconnecting");
                delay = timings.retry_min;
                failures = 0;
                delay
            }
            Ended::NotConnected(why) => {
                failures += 1;
                if failures == 1 {
                    log::warn!("Can't connect to Slack, will keep retrying: {why}");
                }
                let wait = delay;
                delay = (delay * 2).min(timings.retry_max);
                wait
            }
        };
        sleep(wait).await;
    }
}

async fn session(
    slack: Slack,
    mentions: mpsc::Sender<Mention>,
    seen: Arc<Mutex<Recent>>,
    failures: u32,
    renewed: bool,
) -> Ended {
    let timings = &slack.inner.timings;
    let url = match timeout(timings.connect_limit, slack.connections_open()).await {
        Err(_) => return Ended::NotConnected("apps.connections.open timed out".into()),
        Ok(Err(e)) if e.token_refused() => return Ended::Refused(e),
        Ok(Err(e)) => return Ended::NotConnected(e.to_string()),
        Ok(Ok(url)) => url,
    };
    let connector = Connector::Rustls(Arc::clone(&slack.inner.tls));
    let connect =
        tokio_tungstenite::connect_async_tls_with_config(&url, None, false, Some(connector));
    let mut socket = match timeout(timings.connect_limit, connect).await {
        Err(_) => return Ended::NotConnected("connecting to Socket Mode timed out".into()),
        Ok(Err(e)) => return Ended::NotConnected(e.to_string()),
        Ok(Ok((socket, _))) => socket,
    };

    let mut ping = interval_at(Instant::now() + timings.ping_every, timings.ping_every);
    let mut last_frame = Instant::now();
    let mut hello_at = None;
    loop {
        let silence_left = timings.silence_limit.saturating_sub(last_frame.elapsed());
        let frame = tokio::select! {
            _ = ping.tick() => {
                match timeout(timings.call_limit, socket.send(Frame::Ping(Default::default()))).await {
                    Ok(Ok(())) => continue,
                    _ => return Ended::Lost("sending a ping failed".into()),
                }
            }
            frame = timeout(silence_left, socket.next()) => frame,
        };
        let frame = match frame {
            Err(_) => {
                return Ended::Lost(format!("no frame for {}s", timings.silence_limit.as_secs()));
            }
            Ok(None) => return Ended::Lost("Slack closed the connection".into()),
            Ok(Some(Err(e))) => return Ended::Lost(e.to_string()),
            Ok(Some(Ok(frame))) => frame,
        };
        last_frame = Instant::now();
        let text = match frame {
            Frame::Text(text) => text,
            Frame::Close(_) => return Ended::Lost("Slack closed the connection".into()),
            _ => continue,
        };
        let Ok(envelope) = serde_json::from_str::<Value>(&text) else {
            log::debug!("Slack sent a frame that isn't JSON");
            continue;
        };
        // Acknowledge first: Slack wants it within 3 s, and the answer can take a minute.
        if let Some(id) = envelope["envelope_id"].as_str() {
            let ack = Frame::text(json!({"envelope_id": id}).to_string());
            if !matches!(
                timeout(timings.call_limit, socket.send(ack)).await,
                Ok(Ok(()))
            ) {
                return Ended::Lost("acknowledging an envelope failed".into());
            }
        }
        if envelope["type"] == "hello" {
            hello_at = Some(Instant::now());
        }
        match envelope["type"].as_str() {
            Some("hello") if failures > 0 => {
                log::info!("Connected to Slack, after {failures} failed attempt(s)");
            }
            Some("hello") if renewed => log::info!("Connected to Slack again, as it asked"),
            Some("hello") => log::info!("Connected to Slack"),
            Some("disconnect") => {
                let reason = envelope["reason"].as_str().unwrap_or("no reason given");
                log::debug!("Slack asks for a new connection ({reason})");
                let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
                // One at once means Slack won't keep a connection, as when Socket Mode is
                // switched off for the app (`link_disabled`): back off, as after a failure.
                if hello_at.is_none_or(|at: Instant| at.elapsed() < timings.renew_min) {
                    return Ended::NotConnected(format!(
                        "Slack ended the connection at once ({reason})"
                    ));
                }
                return Ended::Renew;
            }
            Some("events_api") => {
                let Some((event_id, mention)) = mention_in(&envelope["payload"]) else {
                    continue;
                };
                let first = seen
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .first_time(&event_id);
                if first && mentions.try_send(mention).is_err() {
                    log::warn!("Too many mentions at once; one was dropped");
                }
            }
            _ => {}
        }
    }
}

/// The mention in an Events API payload, with its event ID.
fn mention_in(payload: &Value) -> Option<(String, Mention)> {
    let event = &payload["event"];
    if event["type"] != "app_mention" {
        return None;
    }
    let text = |key: &str| event[key].as_str().map(str::to_owned);
    Some((
        payload["event_id"].as_str().unwrap_or("").to_owned(),
        Mention {
            channel: text("channel")?,
            ts: text("ts")?,
            thread_ts: text("thread_ts"),
            text: text("text").unwrap_or_default(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::test_support::eventually;

    /// One request the fake Web API received.
    #[derive(Clone, Debug)]
    struct Request {
        path: String,
        authorization: String,
        body: Vec<u8>,
    }

    impl Request {
        fn form(&self) -> HashMap<String, String> {
            let decode = |s: &str| {
                let s = s.replace('+', " ");
                let mut out = Vec::new();
                let bytes = s.as_bytes();
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'%' && i + 2 < bytes.len() {
                        out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                        i += 3;
                    } else {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
                String::from_utf8(out).unwrap()
            };
            String::from_utf8(self.body.clone())
                .unwrap()
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|pair| {
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    (decode(k), decode(v))
                })
                .collect()
        }

        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap()
        }
    }

    type Answer = (u16, Vec<(&'static str, String)>, String);
    type Handler = Arc<dyn Fn(&Request, usize) -> Answer + Send + Sync>;

    /// A Web API on loopback that answers each request with `handler(request, n)`, n being
    /// how many requests came to that path before. It speaks just enough HTTP/1.1.
    async fn fake_api(handler: Handler) -> (String, Arc<Mutex<Vec<Request>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::<Request>::new()));
        let seen = Arc::clone(&log);
        tokio::spawn(async move {
            loop {
                let (mut tcp, _) = listener.accept().await.unwrap();
                let handler = Arc::clone(&handler);
                let seen = Arc::clone(&seen);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let n = tcp.read(&mut buf).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
                    let header = |name: &str| {
                        head.lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
                            })
                            .unwrap_or_default()
                    };
                    let length: usize = header("content-length").parse().unwrap_or(0);
                    while raw.len() < head_end + length {
                        let n = tcp.read(&mut buf).await.unwrap();
                        raw.extend_from_slice(&buf[..n]);
                    }
                    let path = head.split(' ').nth(1).unwrap().to_owned();
                    let request = Request {
                        authorization: header("authorization"),
                        body: raw[head_end..head_end + length].to_vec(),
                        path: path.clone(),
                    };
                    let n = {
                        let mut seen = seen.lock().unwrap();
                        let n = seen.iter().filter(|r| r.path == path).count();
                        seen.push(request.clone());
                        n
                    };
                    let (status, headers, body) = handler(&request, n);
                    let mut response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (k, v) in headers {
                        response.push_str(&format!("{k}: {v}\r\n"));
                    }
                    response.push_str("\r\n");
                    response.push_str(&body);
                    let _ = tcp.write_all(response.as_bytes()).await;
                    let _ = tcp.shutdown().await;
                });
            }
        });
        (base, log)
    }

    fn ok(body: Value) -> Answer {
        (200, vec![], body.to_string())
    }

    fn quick() -> Timings {
        Timings {
            call_limit: Duration::from_secs(5),
            connect_limit: Duration::from_secs(2),
            silence_limit: Duration::from_millis(400),
            ping_every: Duration::from_millis(100),
            retry_min: Duration::from_millis(20),
            retry_max: Duration::from_millis(100),
            renew_min: Duration::from_millis(200),
        }
    }

    fn client(api: &str) -> Slack {
        client_with(api, quick())
    }

    fn client_with(api: &str, timings: Timings) -> Slack {
        Slack::build(
            format!("{api}api/"),
            "xoxb-test".into(),
            "xapp-test".into(),
            timings,
            false,
        )
        .unwrap()
    }

    /// How the fake Socket Mode server treats its n-th connection.
    #[derive(Clone, Copy)]
    enum Socket {
        /// hello, a mention, the same mention again (as Slack's retry), then stays.
        Mentions,
        /// hello, then asks for a new connection 300 ms later, as a routine renewal.
        Disconnect,
        /// hello, then asks for a new connection at once.
        DisconnectAtOnce,
        /// hello, then never reads or sends again: no pongs either.
        Mute,
    }

    struct FakeSocket {
        url: String,
        connections: Arc<AtomicUsize>,
        acks: Arc<Mutex<Vec<String>>>,
    }

    async fn fake_socket(plan: fn(usize) -> Socket) -> FakeSocket {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/link", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let acks = Arc::new(Mutex::new(Vec::new()));
        let (count, acked) = (Arc::clone(&connections), Arc::clone(&acks));
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let n = count.fetch_add(1, Ordering::SeqCst);
                let acked = Arc::clone(&acked);
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                    let hello = json!({"type": "hello", "num_connections": 1}).to_string();
                    ws.send(Frame::text(hello)).await.unwrap();
                    match plan(n) {
                        Socket::Mute => std::future::pending::<()>().await,
                        Socket::Disconnect | Socket::DisconnectAtOnce => {
                            if let Socket::Disconnect = plan(n) {
                                // Reading answers the bot's pings meanwhile.
                                let _ = timeout(Duration::from_millis(300), async {
                                    while ws.next().await.is_some() {}
                                })
                                .await;
                            }
                            let bye = json!({"type": "disconnect", "reason": "refresh_requested"});
                            let _ = ws.send(Frame::text(bye.to_string())).await;
                            // Stay lively, so only honouring the request ends this connection.
                            let mut keepalive = tokio::time::interval(Duration::from_millis(50));
                            loop {
                                tokio::select! {
                                    frame = ws.next() => if frame.is_none() { break },
                                    _ = keepalive.tick() => {
                                        if ws.send(Frame::Ping(Default::default())).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        Socket::Mentions => {
                            for envelope_id in ["env-1", "env-2"] {
                                let envelope = json!({
                                    "envelope_id": envelope_id,
                                    "type": "events_api",
                                    "accepts_response_payload": false,
                                    "payload": {
                                        "type": "event_callback",
                                        "event_id": "Ev0000000001",
                                        "event": {
                                            "type": "app_mention",
                                            "channel": "C0000000002",
                                            "ts": "1797186100.000100",
                                            "text": "<@U0000BOT> status",
                                        },
                                    },
                                });
                                ws.send(Frame::text(envelope.to_string())).await.unwrap();
                            }
                            while let Some(Ok(frame)) = ws.next().await {
                                if let Frame::Text(text) = frame {
                                    let ack: Value = serde_json::from_str(&text).unwrap();
                                    acked
                                        .lock()
                                        .unwrap()
                                        .push(ack["envelope_id"].as_str().unwrap().to_owned());
                                }
                            }
                        }
                    }
                });
            }
        });
        FakeSocket {
            url,
            connections,
            acks,
        }
    }

    fn socket_api(url: String) -> Handler {
        Arc::new(move |request, _| {
            assert_eq!(request.path, "/api/apps.connections.open");
            assert_eq!(request.authorization, "Bearer xapp-test", "the app token");
            ok(json!({"ok": true, "url": url}))
        })
    }

    #[tokio::test]
    async fn acknowledges_and_hands_on_each_mention_once() {
        let socket = fake_socket(|_| Socket::Mentions).await;
        let (api, _) = fake_api(socket_api(socket.url.clone())).await;
        let (tx, mut rx) = mpsc::channel(8);
        tokio::spawn(listen(client(&api), tx));
        let mention = timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            mention,
            Mention {
                channel: "C0000000002".into(),
                ts: "1797186100.000100".into(),
                thread_ts: None,
                text: "<@U0000BOT> status".into(),
            }
        );
        eventually("both envelopes acknowledged", || {
            socket.acks.lock().unwrap().len() == 2
        })
        .await;
        assert_eq!(*socket.acks.lock().unwrap(), ["env-1", "env-2"]);
        assert!(
            timeout(Duration::from_millis(300), rx.recv())
                .await
                .is_err(),
            "Slack's retry of the same event isn't answered twice"
        );
    }

    #[tokio::test]
    async fn reconnects_when_asked_and_when_slack_goes_quiet() {
        // 0: asks for a new connection; 1: goes mute (no pongs); 2: works.
        let socket = fake_socket(|n| match n {
            0 => Socket::Disconnect,
            1 => Socket::Mute,
            _ => Socket::Mentions,
        })
        .await;
        let (api, requests) = fake_api(socket_api(socket.url.clone())).await;
        let (tx, mut rx) = mpsc::channel(8);
        tokio::spawn(listen(client(&api), tx));
        timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(socket.connections.load(Ordering::SeqCst), 3);
        assert_eq!(
            requests.lock().unwrap().len(),
            3,
            "a new URL for each connection"
        );
    }

    #[tokio::test]
    async fn a_routine_renewal_reconnects_at_once() {
        let socket = fake_socket(|n| match n {
            0 => Socket::Disconnect,
            _ => Socket::Mentions,
        })
        .await;
        let (api, _) = fake_api(socket_api(socket.url.clone())).await;
        let (tx, mut rx) = mpsc::channel(8);
        // A failed attempt would wait 3 s before the next.
        let timings = Timings {
            retry_min: Duration::from_secs(3),
            ..quick()
        };
        let _listening = AbortOnDrop::new(tokio::spawn(listen(client_with(&api, timings), tx)));
        let mention = timeout(Duration::from_millis(1500), rx.recv()).await;
        assert!(
            mention.is_ok(),
            "a mention over the second connection, at once"
        );
        assert_eq!(socket.connections.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn backs_off_when_slack_ends_every_connection_at_once() {
        let socket = fake_socket(|_| Socket::DisconnectAtOnce).await;
        let (api, _) = fake_api(socket_api(socket.url.clone())).await;
        let (tx, _rx) = mpsc::channel(8);
        let _listening = AbortOnDrop::new(tokio::spawn(listen(client(&api), tx)));
        // Waits of 20, 40, 80, then 100 ms: about 8 connections in 700 ms, not hundreds.
        tokio::time::sleep(Duration::from_millis(700)).await;
        let connections = socket.connections.load(Ordering::SeqCst);
        assert!((4..=12).contains(&connections), "{connections} connections");
    }

    #[tokio::test]
    async fn keeps_trying_while_slack_is_down() {
        let socket = fake_socket(|_| Socket::Mentions).await;
        let url = socket.url.clone();
        let (api, _) = fake_api(Arc::new(move |_, n| {
            if n < 3 {
                (503, vec![], "<html>down</html>".into())
            } else {
                ok(json!({"ok": true, "url": url}))
            }
        }))
        .await;
        let (tx, mut rx) = mpsc::channel(8);
        tokio::spawn(listen(client(&api), tx));
        timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn stops_when_slack_refuses_the_token() {
        let (api, _) = fake_api(Arc::new(|_, _| {
            ok(json!({"ok": false, "error": "invalid_auth"}))
        }))
        .await;
        let (tx, _rx) = mpsc::channel(8);
        let refused = timeout(Duration::from_secs(5), listen(client(&api), tx))
            .await
            .unwrap();
        assert_eq!(refused, SlackError::Refused("invalid_auth".into()));
    }

    #[tokio::test]
    async fn posts_with_the_bot_token_and_waits_out_a_rate_limit() {
        let (api, requests) = fake_api(Arc::new(|_, n| {
            if n == 0 {
                (429, vec![("Retry-After", "0".into())], "{}".into())
            } else {
                ok(json!({"ok": true, "channel": "C0000000001", "ts": "1.2"}))
            }
        }))
        .await;
        let channel = client(&api)
            .post("#bots", "hello", Some("1797186100.000100"))
            .await
            .unwrap();
        assert_eq!(channel, "C0000000001");
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].path, "/api/chat.postMessage");
        assert_eq!(requests[1].authorization, "Bearer xoxb-test");
        assert_eq!(
            requests[1].json(),
            json!({"channel": "#bots", "text": "hello", "thread_ts": "1797186100.000100"})
        );
    }

    #[tokio::test]
    async fn a_refusal_comes_back_with_slacks_code() {
        let (api, _) = fake_api(Arc::new(|_, _| {
            ok(json!({"ok": false, "error": "not_in_channel"}))
        }))
        .await;
        let refused = client(&api)
            .post("C0000000001", "hi", None)
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), "Slack refused it: not_in_channel");
    }

    #[tokio::test]
    async fn uploads_in_three_steps() {
        let base = Arc::new(Mutex::new(String::new()));
        let upload_base = Arc::clone(&base);
        let (api, requests) = fake_api(Arc::new(move |request, _| match request.path.as_str() {
            "/api/files.getUploadURLExternal" => ok(json!({
                "ok": true,
                "upload_url": format!("{}upload/F0000000001", upload_base.lock().unwrap()),
                "file_id": "F0000000001",
            })),
            "/upload/F0000000001" => (200, vec![], "OK - 4".into()),
            "/api/files.completeUploadExternal" => ok(json!({"ok": true, "files": []})),
            other => panic!("unexpected {other}"),
        }))
        .await;
        *base.lock().unwrap() = api.clone();
        let upload = Upload {
            channel_id: "C0000000002".into(),
            thread_ts: Some("1797186100.000100".into()),
            jpeg: b"jpeg".to_vec(),
            filename: "192_0_2_11.jpg".into(),
            title: "resin-left (Saturn 4 Ultra @ 192.0.2.11)".into(),
            comment: Some("*resin-left*\n*Status:* Idle".into()),
        };
        client(&api).upload(upload).await.unwrap();
        let requests = requests.lock().unwrap();
        let paths: Vec<&str> = requests.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/api/files.getUploadURLExternal",
                "/upload/F0000000001",
                "/api/files.completeUploadExternal"
            ]
        );
        let ticket = requests[0].form();
        assert_eq!(
            (ticket["filename"].as_str(), ticket["length"].as_str()),
            ("192_0_2_11.jpg", "4")
        );
        assert_eq!(requests[1].body, b"jpeg");
        let done = requests[2].form();
        assert_eq!(
            serde_json::from_str::<Value>(&done["files"]).unwrap(),
            json!([{"id": "F0000000001", "title": "resin-left (Saturn 4 Ultra @ 192.0.2.11)"}])
        );
        assert_eq!(done["channel_id"], "C0000000002");
        assert_eq!(done["thread_ts"], "1797186100.000100");
        assert_eq!(done["initial_comment"], "*resin-left*\n*Status:* Idle");
    }
}
