use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;

const RETRY: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const READ_TIMEOUT: Duration = Duration::from_millis(100);
const KEEP_ALIVE: Duration = Duration::from_secs(1);
const MAX_FRAME: usize = 1 << 20;
const QUEST_STALE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowKind {
    DeoVr,
    HereSphere,
    Whirligig,
    Quest,
}

impl FollowKind {
    pub fn from_str(s: &str) -> Option<FollowKind> {
        match s {
            "deovr" => Some(FollowKind::DeoVr),
            "heresphere" => Some(FollowKind::HereSphere),
            "whirligig" => Some(FollowKind::Whirligig),
            "quest" => Some(FollowKind::Quest),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            FollowKind::DeoVr => "deovr",
            FollowKind::HereSphere => "heresphere",
            FollowKind::Whirligig => "whirligig",
            FollowKind::Quest => "quest",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            FollowKind::DeoVr | FollowKind::HereSphere | FollowKind::Quest => 23554,
            FollowKind::Whirligig => 2000,
        }
    }

    fn stale_after(self) -> Option<Duration> {
        (self == FollowKind::Quest).then_some(QUEST_STALE)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowStatus {
    Connecting,
    Connected,
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FollowEvent {
    Path(Option<String>),
    Playing(bool),
    Time(f64),
    Duration(f64),
    Speed(f64),
    Status(FollowStatus),
}

#[derive(Clone, Debug)]
pub struct FollowState {
    pub kind: FollowKind,
    pub address: String,
    pub status: FollowStatus,
    pub path: Option<String>,
    pub file_id: u32,
    pub playing: bool,
    pub time_ms: f64,
    pub duration_ms: f64,
    pub rate: f64,
}

pub type FollowSink = Arc<dyn Fn(FollowEvent) + Send + Sync>;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeoFrame {
    pub path: Option<String>,
    pub resource: Option<String>,
    pub player_state: Option<i32>,
    pub duration: Option<f64>,
    pub current_time: Option<f64>,
    pub playback_speed: Option<f64>,
}

impl DeoFrame {
    pub fn identity(&self) -> Option<String> {
        let named = |s: &Option<String>| s.clone().filter(|s| !s.is_empty());
        named(&self.resource).or_else(|| named(&self.path))
    }

    pub fn playing(&self) -> bool {
        self.player_state == Some(0)
    }
}

#[derive(Default)]
struct Frames {
    buf: Vec<u8>,
}

impl Frames {
    fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn next(&mut self) -> Result<Option<Vec<u8>>, String> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let len = i32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
        if len < 0 || len as usize > MAX_FRAME {
            return Err(format!("frame length {len} out of range"));
        }
        let len = len as usize;
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        let payload = self.buf[4..4 + len].to_vec();
        self.buf.drain(..4 + len);
        Ok(Some(payload))
    }
}

fn whirligig_ms(seconds: &str) -> Option<f64> {
    let ms = seconds.trim().replace(',', ".").parse::<f64>().ok()? * 1000.0;
    (ms.is_finite() && ms >= 0.0).then_some(ms)
}

fn whirligig_line(line: &str) -> Vec<FollowEvent> {
    let line = line.trim_end_matches(['\r', '\n']);
    if let Some(rest) = line.strip_prefix("duration") {
        return match rest.trim_start().strip_prefix('=').and_then(whirligig_ms) {
            Some(ms) => vec![FollowEvent::Duration(ms)],
            None => Vec::new(),
        };
    }
    match line.as_bytes().first() {
        Some(b'C') => {
            let path = line[1..].trim();
            let path = path
                .strip_prefix('"')
                .and_then(|p| p.strip_suffix('"'))
                .unwrap_or(path);
            vec![FollowEvent::Path(
                (!path.is_empty()).then(|| path.to_string()),
            )]
        }
        Some(b'S') => vec![FollowEvent::Playing(false)],
        Some(b'P') => match whirligig_ms(&line[1..]) {
            Some(ms) => vec![FollowEvent::Time(ms), FollowEvent::Playing(true)],
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

struct Inner {
    state: Mutex<FollowState>,
    file_change: Mutex<()>,
    stop: AtomicBool,
    sink: FollowSink,
}

impl Inner {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn emit(&self, e: FollowEvent) {
        let _change = matches!(e, FollowEvent::Path(_)).then(|| self.file_change.lock().unwrap());
        {
            let mut s = self.state.lock().unwrap();
            match &e {
                FollowEvent::Path(p) => {
                    s.path = p.clone();
                    s.file_id = s.file_id.wrapping_add(1);
                    s.time_ms = 0.0;
                    s.duration_ms = 0.0;
                }
                FollowEvent::Playing(p) => s.playing = *p,
                FollowEvent::Time(t) => s.time_ms = *t,
                FollowEvent::Duration(d) => s.duration_ms = *d,
                FollowEvent::Speed(r) => s.rate = *r,
                FollowEvent::Status(st) => s.status = st.clone(),
            }
        }
        (self.sink)(e);
    }

    fn apply(&self, e: FollowEvent) {
        let changed = {
            let s = self.state.lock().unwrap();
            match &e {
                FollowEvent::Path(p) => *p != s.path,
                FollowEvent::Playing(p) => *p != s.playing,
                FollowEvent::Duration(d) => *d != s.duration_ms,
                FollowEvent::Speed(r) => *r != s.rate,
                FollowEvent::Status(st) => *st != s.status,
                FollowEvent::Time(_) => true,
            }
        };
        if changed {
            self.emit(e);
        }
    }

    fn on_deo_frame(&self, f: &DeoFrame) {
        self.apply(FollowEvent::Path(f.identity()));
        if let Some(d) = f.duration {
            self.apply(FollowEvent::Duration(d * 1000.0));
        }
        if let Some(s) = f.playback_speed.filter(|s| *s > 0.0) {
            self.apply(FollowEvent::Speed(s));
        }
        if let Some(t) = f.current_time {
            self.apply(FollowEvent::Time(t * 1000.0));
        }
        self.apply(FollowEvent::Playing(f.playing()));
    }
}

pub struct Follow {
    inner: Arc<Inner>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub(crate) struct FollowScan(Arc<Inner>, u32);

impl FollowScan {
    pub fn install<T>(&self, install: impl FnOnce() -> T) -> Option<T> {
        let _change = self.0.file_change.lock().unwrap();
        if self.0.stopping() || self.0.state.lock().unwrap().file_id != self.1 { return None; }
        Some(install())
    }
}

impl Follow {
    pub fn start(kind: FollowKind, host: &str, port: u16, sink: FollowSink) -> Follow {
        let address = format!("{host}:{port}");
        let inner = Arc::new(Inner {
            file_change: Mutex::new(()),
            state: Mutex::new(FollowState {
                kind,
                address: address.clone(),
                status: FollowStatus::Connecting,
                path: None,
                file_id: 0,
                playing: false,
                time_ms: 0.0,
                duration_ms: 0.0,
                rate: 1.0,
            }),
            stop: AtomicBool::new(false),
            sink,
        });
        let spawned = {
            let inner = inner.clone();
            thread::Builder::new()
                .name("bp-follow".into())
                .spawn(move || run(&inner, kind, &address))
        };
        let thread = match spawned {
            Ok(t) => Some(t),
            Err(e) => {
                inner.apply(FollowEvent::Status(FollowStatus::Error(e.to_string())));
                None
            }
        };
        Follow { inner, thread }
    }

    pub fn state(&self) -> FollowState {
        self.inner.state.lock().unwrap().clone()
    }

    pub(crate) fn scan(&self, file_id: Option<u32>) -> FollowScan {
        FollowScan(self.inner.clone(), file_id.unwrap_or_else(|| self.inner.state.lock().unwrap().file_id))
    }

    pub fn stop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(inner: &Arc<Inner>, kind: FollowKind, address: &str) {
    while !inner.stopping() {
        inner.apply(FollowEvent::Status(FollowStatus::Connecting));
        let result = match connect(address) {
            Ok(stream) => {
                inner.apply(FollowEvent::Status(FollowStatus::Connected));
                match kind {
                    FollowKind::Whirligig => read_whirligig(inner, stream),
                    FollowKind::DeoVr | FollowKind::HereSphere | FollowKind::Quest => {
                        read_deo(inner, stream, kind.stale_after())
                    }
                }
            }
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            inner.apply(FollowEvent::Status(FollowStatus::Error(e)));
        }
        if inner.stopping() {
            break;
        }
        inner.apply(FollowEvent::Playing(false));
        sleep_until_stop(inner, RETRY);
    }
}

fn connect(address: &str) -> Result<TcpStream, String> {
    let addr = address
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or_else(|| format!("cannot resolve {address}"))?;
    let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(READ_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

fn read_deo(
    inner: &Arc<Inner>,
    mut stream: TcpStream,
    stale_after: Option<Duration>,
) -> Result<(), String> {
    let mut frames = Frames::default();
    let mut buf = [0u8; 8192];
    stream.write_all(&[0u8; 4]).map_err(|e| e.to_string())?;
    let mut last_ping = Instant::now();
    let mut last_frame = Instant::now();
    while !inner.stopping() {
        if stale_after.is_some_and(|after| last_frame.elapsed() >= after) {
            inner.apply(FollowEvent::Playing(false));
        }
        if last_ping.elapsed() >= KEEP_ALIVE {
            stream.write_all(&[0u8; 4]).map_err(|e| e.to_string())?;
            last_ping = Instant::now();
        }
        match stream.read(&mut buf) {
            Ok(0) => return Err("connection closed".into()),
            Ok(n) => {
                frames.push(&buf[..n]);
                while let Some(payload) = frames.next()? {
                    last_frame = Instant::now();
                    if payload.is_empty() {
                        inner.apply(FollowEvent::Path(None));
                        inner.apply(FollowEvent::Playing(false));
                        continue;
                    }
                    match serde_json::from_slice::<DeoFrame>(&payload) {
                        Ok(f) => inner.on_deo_frame(&f),
                        Err(e) => return Err(format!("bad frame: {e}")),
                    }
                }
            }
            Err(e) if timed_out(&e) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn read_whirligig(inner: &Arc<Inner>, mut stream: TcpStream) -> Result<(), String> {
    let mut pending: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    while !inner.stopping() {
        match stream.read(&mut buf) {
            Ok(0) => return Err("connection closed".into()),
            Ok(n) => {
                pending.extend_from_slice(&buf[..n]);
                while let Some(i) = pending.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = pending.drain(..=i).collect();
                    for e in whirligig_line(&String::from_utf8_lossy(&line)) {
                        inner.apply(e);
                    }
                }
                if pending.len() > MAX_FRAME {
                    return Err("line too long".into());
                }
            }
            Err(e) if timed_out(&e) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn timed_out(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
    )
}

fn sleep_until_stop(inner: &Arc<Inner>, total: Duration) {
    let until = Instant::now() + total;
    while !inner.stopping() && Instant::now() < until {
        thread::sleep(READ_TIMEOUT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn frame(json: &str) -> Vec<u8> {
        let mut out = (json.len() as i32).to_le_bytes().to_vec();
        out.extend_from_slice(json.as_bytes());
        out
    }

    #[test]
    fn splits_length_prefixed_frames() {
        let mut f = Frames::default();
        assert_eq!(f.next().unwrap(), None);

        let mut bytes = frame(r#"{"path":"a.mp4"}"#);
        bytes.extend_from_slice(&[0u8; 4]);
        f.push(&bytes);
        let first = f.next().unwrap().expect("first frame");
        assert_eq!(
            serde_json::from_slice::<DeoFrame>(&first)
                .unwrap()
                .identity()
                .as_deref(),
            Some("a.mp4")
        );
        assert_eq!(f.next().unwrap(), Some(Vec::new()));
        assert_eq!(f.next().unwrap(), None);

        let bytes = frame(r#"{"currentTime":1.5}"#);
        f.push(&bytes[..6]);
        assert_eq!(f.next().unwrap(), None);
        f.push(&bytes[6..]);
        let payload = f.next().unwrap().expect("split frame");
        assert_eq!(
            serde_json::from_slice::<DeoFrame>(&payload)
                .unwrap()
                .current_time,
            Some(1.5)
        );

        f.push(&(-1i32).to_le_bytes());
        assert!(f.next().is_err());
    }

    #[test]
    fn heresphere_prefers_resource_over_path() {
        let f: DeoFrame =
            serde_json::from_str(r#"{"path":"/dl/1","resource":"/v/a.mp4","playerState":1}"#)
                .unwrap();
        assert_eq!(f.identity().as_deref(), Some("/v/a.mp4"));
        assert_eq!(f.path.as_deref(), Some("/dl/1"));
        assert!(!f.playing());

        let f: DeoFrame =
            serde_json::from_str(r#"{"path":"http://pc:8420/media/7","resource":""}"#).unwrap();
        assert_eq!(f.identity().as_deref(), Some("http://pc:8420/media/7"));
        let f: DeoFrame = serde_json::from_str(r#"{"path":"","resource":""}"#).unwrap();
        assert_eq!(f.identity(), None);
    }

    #[test]
    fn whirligig_reports_quoted_paths() {
        assert_eq!(
            whirligig_line("C \"D:\\Media\\Test Clip.mp4\"\r\n"),
            vec![FollowEvent::Path(Some(r"D:\Media\Test Clip.mp4".into()))]
        );
        assert_eq!(whirligig_line("C \"\"\n"), vec![FollowEvent::Path(None)]);
    }

    #[test]
    fn whirligig_accepts_decimal_comma_seconds() {
        assert_eq!(
            whirligig_line("P 12,5\r\n"),
            vec![FollowEvent::Time(12_500.0), FollowEvent::Playing(true)]
        );
        assert_eq!(
            whirligig_line("duration = 90,5\r\n"),
            vec![FollowEvent::Duration(90_500.0)]
        );
    }

    #[test]
    fn parses_whirligig_lines() {
        assert_eq!(
            whirligig_line("C /movies/a.mp4\r\n"),
            vec![FollowEvent::Path(Some("/movies/a.mp4".into()))]
        );
        assert_eq!(whirligig_line("C\n"), vec![FollowEvent::Path(None)]);
        assert_eq!(whirligig_line("S\n"), vec![FollowEvent::Playing(false)]);
        assert_eq!(
            whirligig_line("P 12.5\n"),
            vec![FollowEvent::Time(12_500.0), FollowEvent::Playing(true)]
        );
        assert_eq!(
            whirligig_line("duration=90.5\n"),
            vec![FollowEvent::Duration(90_500.0)]
        );
        assert!(whirligig_line("P nonsense\n").is_empty());
        assert!(whirligig_line("P NaN\n").is_empty());
        assert!(whirligig_line("duration=-1\n").is_empty());
        assert!(whirligig_line("something else\n").is_empty());
    }

    #[test]
    fn follows_a_mock_deovr_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(&frame(r#"{"path":"/v/a.mp4","playerState":0,"duration":120,"currentTime":30,"playbackSpeed":1.0}"#)).unwrap();
            thread::sleep(Duration::from_millis(50));
            s.write_all(&frame(r#"{"path":"/v/a.mp4","playerState":1,"duration":120,"currentTime":31.5,"playbackSpeed":1.0}"#)).unwrap();
            thread::sleep(Duration::from_millis(500));
        });

        let events: Arc<Mutex<Vec<FollowEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: FollowSink = {
            let events = events.clone();
            Arc::new(move |e| events.lock().unwrap().push(e))
        };
        let mut follow = Follow::start(FollowKind::DeoVr, "127.0.0.1", port, sink);

        let until = Instant::now() + Duration::from_secs(5);
        while follow.state().time_ms != 31_500.0 && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        let state = follow.state();
        follow.stop();
        server.join().unwrap();

        assert_eq!(state.status, FollowStatus::Connected);
        assert_eq!(state.address, format!("127.0.0.1:{port}"));
        assert_eq!(state.path.as_deref(), Some("/v/a.mp4"));
        assert_eq!(state.duration_ms, 120_000.0);
        assert_eq!(state.time_ms, 31_500.0);
        assert!(!state.playing, "the second frame paused it");

        let events = events.lock().unwrap().clone();
        assert_eq!(events[0], FollowEvent::Status(FollowStatus::Connected));
        assert!(events.contains(&FollowEvent::Path(Some("/v/a.mp4".into()))));
        assert!(events.contains(&FollowEvent::Duration(120_000.0)));
        assert!(events.contains(&FollowEvent::Time(30_000.0)));
        assert!(events.contains(&FollowEvent::Playing(true)));
        assert!(events.contains(&FollowEvent::Playing(false)));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, FollowEvent::Path(_)))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, FollowEvent::Duration(_)))
                .count(),
            1
        );
    }

    #[test]
    fn quest_kind_speaks_the_heresphere_protocol_with_a_watchdog() {
        assert_eq!(FollowKind::from_str("quest"), Some(FollowKind::Quest));
        assert_eq!(FollowKind::Quest.as_str(), "quest");
        assert_eq!(FollowKind::Quest.default_port(), 23554);
        assert_eq!(FollowKind::Quest.stale_after(), Some(QUEST_STALE));
        assert_eq!(FollowKind::HereSphere.stale_after(), None);
    }

    #[test]
    fn a_silent_quest_pauses_once_and_resumes_on_the_next_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let playing = r#"{"path":"http://pc:8420/media/7","playerState":0,"duration":60,"currentTime":5,"playbackSpeed":1.0}"#;
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.write_all(&frame(playing)).unwrap();
            thread::sleep(QUEST_STALE + Duration::from_millis(700));
            s.write_all(&frame(playing)).unwrap();
            thread::sleep(Duration::from_millis(400));
        });

        let events: Arc<Mutex<Vec<FollowEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: FollowSink = {
            let events = events.clone();
            Arc::new(move |e| events.lock().unwrap().push(e))
        };
        let mut follow = Follow::start(FollowKind::Quest, "127.0.0.1", port, sink);
        let playing_events = || {
            events
                .lock()
                .unwrap()
                .iter()
                .filter_map(|e| match e {
                    FollowEvent::Playing(p) => Some(*p),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let until = Instant::now() + Duration::from_secs(5);
        while playing_events().len() < 3 && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        let state = follow.state();
        follow.stop();
        server.join().unwrap();

        assert_eq!(playing_events(), vec![true, false, true]);
        assert!(state.playing);
        let statuses: Vec<FollowEvent> = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, FollowEvent::Status(_)))
            .cloned()
            .collect();
        assert_eq!(statuses, vec![FollowEvent::Status(FollowStatus::Connected)]);
    }
}
