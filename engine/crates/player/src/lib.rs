mod audio;
mod enhance;
pub mod frame_log;
mod frames;
mod gl_context;
mod matte;
mod mpv;
pub mod portals;
mod render;
mod startup;
mod stats;
mod vr;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub use audio::{AudioDevice, AudioEvent, AudioOut};
pub use enhance::{DlssOptions, DlssRate, EnhanceCapabilities, EnhanceOptions, EnhanceState, GuideQuality, ModelPreset, NrPreset, NrStyle, OffReason, SwitchedOff, Upscaler};
pub use frames::{Acquired, External, FrameSlot, FrameTap};
pub use matte::{Matte, MatteSource, VrCensor};
pub use render::Half;
pub use stats::{Percentiles, RenderSnapshot};
pub use vr::{VrKind, VrLayout, VrStatus, VrView};

use enhance::Enhance;
use frames::{Frames, Slots};
use mpv::{Event, Mpv, Property};
use render::{Msg, RenderConfig};
use stats::RenderStats;
pub use startup::Startup;

#[derive(Clone, Debug, PartialEq)]
pub enum PlayerEvent {
    FileLoaded,
    EndFile { error: Option<String> },
    Seek,
    PlaybackRestart,
    TimePos(f64),
    Duration(f64),
    Pause(bool),
    PlaybackEnded(bool),
    Idle(bool),
    Speed(f64),
    VideoSize(u32, u32),
    VideoFps(f64),
}

pub type EventSink = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct AudioOverride {
    pub path: String,
    pub audio: Option<String>,
}

#[derive(Default)]
struct OverrideState {
    wanted: Option<AudioOverride>,
    loaded: Option<String>,
    applied: Option<Option<String>>,
}

impl OverrideState {
    fn apply(&mut self, mpv: &Mpv) -> Result<(), String> {
        let Some(wanted) = self.wanted.as_ref() else { return Ok(()) };
        if self.applied.is_some() || self.loaded.as_deref() != Some(wanted.path.as_str()) {
            return Ok(());
        }
        let added = match &wanted.audio {
            Some(audio) => mpv.command(&["audio-add", audio, "select"]).map(|()| mpv.get_string("aid")),
            None => Ok(None),
        };
        let silent = || mpv.set_property("aid", "no");
        match added {
            Ok(Some(id)) => {
                self.applied = Some(Some(id));
                Ok(())
            }
            Ok(None) => {
                self.applied = Some(None);
                silent()
            }
            Err(e) => {
                self.applied = Some(None);
                silent().and(Err(e))
            }
        }
    }

    fn change(&mut self, mpv: &Mpv, wanted: Option<AudioOverride>) -> Result<(), String> {
        let same = wanted.as_ref().is_some_and(|w| self.loaded.as_deref() == Some(w.path.as_str()));
        let none = wanted.is_none();
        self.wanted = wanted;
        if same {
            let old = self.applied.take();
            let applied = self.apply(mpv);
            if let Some(Some(id)) = old {
                let _ = mpv.command(&["audio-remove", &id]);
            }
            return applied;
        }
        if !none {
            return Ok(());
        }
        let Some(added) = self.applied.take() else { return Ok(()) };
        if let Some(id) = added {
            let _ = mpv.command(&["audio-remove", &id]);
        }
        mpv.set_property("aid", "auto")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VrKey {
    pub mode: KeyMode,
    pub key: u32,
    pub feather: Feather,
    pub feather_px: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyMode {
    Colour,
    Ai,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feather {
    Edges,
    Distance,
}

impl VrKey {
    pub fn parse(mode: &str, key: u32, feather: &str, feather_px: f64) -> Result<VrKey, String> {
        let mode = match mode {
            "colour" => KeyMode::Colour,
            "ai" => KeyMode::Ai,
            m => return Err(format!("unknown passthrough mode {m:?}")),
        };
        let feather = match feather {
            "edges" => Feather::Edges,
            "distance" => Feather::Distance,
            f => return Err(format!("unknown feather {f:?}")),
        };
        if key > 0xff_ffff {
            return Err(format!("key colour {key:#x} is not packed RGB"));
        }
        if !feather_px.is_finite() {
            return Err("feather is not a number".into());
        }
        Ok(VrKey { mode, key, feather, feather_px: feather_px.clamp(0.0, 32.0) as f32 })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VrPassthrough {
    pub video: Option<VrKey>,
    pub room: bool,
    pub idle: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VrPick {
    Pick { hand: usize, u: f32, v: f32 },
    Cancel { hand: usize },
}

pub(crate) struct Keying {
    pub passthrough: VrPassthrough,
    pub pick: Option<Option<usize>>,
    pub picks: Vec<VrPick>,
}

pub(crate) static KEYING: Mutex<Keying> = Mutex::new(Keying { passthrough: VrPassthrough { video: None, room: false, idle: false }, pick: None, picks: Vec::new() });

pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub color_matrix: String,
    pub fps: f64,
}

pub fn probe_video(path: &str) -> Result<VideoInfo, String> {
    let mpv = Mpv::create()?;
    for (key, value) in [("vo", "null"), ("aid", "no"), ("sid", "no"), ("pause", "yes"), ("idle", "yes")] {
        mpv.set_option(key, value)?;
    }
    mpv.initialize()?;
    mpv.command(&["loadfile", path])?;
    let started = std::time::Instant::now();
    loop {
        match mpv.wait_event(0.1) {
            Event::FileLoaded | Event::PlaybackRestart => {
                let width = mpv.get_double("video-dec-params/w").unwrap_or(0.0) as u32;
                let height = mpv.get_double("video-dec-params/h").unwrap_or(0.0) as u32;
                if width == 0 || height == 0 { continue; }
                return Ok(VideoInfo {
                    width,
                    height,
                    color_matrix: mpv.get_string("video-dec-params/colormatrix").unwrap_or_else(|| "auto".into()),
                    fps: mpv.get_double("container-fps").filter(|f| f.is_finite() && *f > 0.0).unwrap_or(0.0),
                });
            }
            Event::EndFile { error } => return Err(error.unwrap_or_else(|| "the file has no video".into())),
            _ => {}
        }
        if started.elapsed() > Duration::from_secs(60) { return Err("the file did not open".into()); }
    }
}

pub struct PlayerOptions {
    pub hwdec: Option<String>,
    pub verbose: bool,
    pub bgra: bool,
    pub async_readback: bool,
    pub stamp_frames: bool,
    pub hold_frames: bool,
    pub mpv_options: Vec<(String, String)>,
}

impl Default for PlayerOptions {
    fn default() -> PlayerOptions {
        PlayerOptions { hwdec: None, verbose: false, bgra: !cfg!(windows), async_readback: true, stamp_frames: false, hold_frames: false, mpv_options: Vec::new() }
    }
}

pub struct Player {
    mpv: Arc<Mpv>,
    ytdl: String,
    frames: Arc<Frames>,
    acquired_serial: AtomicU64,
    stats: Arc<RenderStats>,
    log: Arc<Mutex<Vec<String>>>,
    tx: Option<Sender<Msg>>,
    render: Option<JoinHandle<()>>,
    startup: Arc<Startup>,
    events: Option<JoinHandle<()>>,
    stop_events: Arc<AtomicBool>,
    bgra: bool,
    enhance: Arc<Mutex<Enhance>>,
    has_video: Arc<AtomicBool>,
    vr: Arc<Mutex<Option<VrStatus>>>,
    audio: Arc<Mutex<OverrideState>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SharedSlots {
    pub set: u32,
    pub handles: Vec<usize>,
    pub adapter: Option<String>,
}

pub struct VrReply {
    answer: Result<Receiver<Result<(), String>>, String>,
    timeout: Duration,
}

impl VrReply {
    pub fn wait(&self) -> Result<(), String> {
        let done = match &self.answer {
            Ok(answer) => match answer.recv_timeout(self.timeout) {
                Ok(done) => done,
                Err(RecvTimeoutError::Timeout) => Err("timeout: SteamVR did not answer in time".into()),
                Err(RecvTimeoutError::Disconnected) => Err("render thread gone".into()),
            },
            Err(e) => Err(e.clone()),
        };
        done.map_err(bp_vr::coded)
    }
}

#[derive(Clone)]
pub struct MediaLoader {
    mpv: Arc<Mpv>,
    ytdl: String,
    vr: Arc<Mutex<Option<VrStatus>>>,
    audio: Arc<Mutex<OverrideState>>,
    startup: Arc<Startup>,
}

impl MediaLoader {
    pub fn startup(&self) -> &Startup {
        &self.startup
    }

    pub fn load(&self, path: &str, start_seconds: Option<f64>, remote: Option<&str>) -> Result<(), String> {
        self.load_range(path, start_seconds, remote, None)
    }

    pub fn load_range(&self, path: &str, start_seconds: Option<f64>, remote: Option<&str>, end_seconds: Option<f64>) -> Result<(), String> {
        self.startup.wait()?;
        self.mpv.set_property("http-header-fields", remote.unwrap_or(""))?;
        let _ = self.mpv.set_property("ytdl", if remote.is_some() { "no" } else { &self.ytdl });
        load_file_range(&self.mpv, path, start_seconds, end_seconds, in_headset(&self.vr), &self.audio)
    }

    pub fn hwdec_current(&self) -> String {
        self.mpv.get_string("hwdec-current").unwrap_or_default()
    }
}

fn load_file_range(mpv: &Mpv, path: &str, start_seconds: Option<f64>, end_seconds: Option<f64>, headset: bool, audio: &Mutex<OverrideState>) -> Result<(), String> {
    {
        let mut audio = audio.lock().unwrap();
        audio.loaded = None;
        audio.applied = None;
    }
    let options = portals::loadfile_options(start_seconds, end_seconds, portals::take_keyframe_start(headset));
    portals::loading(headset);
    if options.is_empty() { return mpv.command(&["loadfile", path]); }
    let options = options.join(",");
    if unsafe { mpv::mpv_client_api_version() } < (2 << 16 | 3) {
        mpv.command(&["loadfile", path, "replace", &options])
    } else {
        mpv.command(&["loadfile", path, "replace", "-1", &options])
    }
}

fn in_headset(vr: &Mutex<Option<VrStatus>>) -> bool {
    vr.lock().unwrap().as_ref().is_some_and(|s| s.active)
}

fn default_hwdec() -> &'static str {
    if cfg!(target_os = "macos") {
        "videotoolbox"
    } else if cfg!(target_os = "windows") {
        "d3d11va"
    } else {
        "auto-safe"
    }
}

impl Player {
    pub fn new(width: u32, height: u32, opts: PlayerOptions, sink: Option<EventSink>) -> Result<Player, String> {
        frames::frame_len(width, height)?;
        let mpv = Mpv::create()?;
        mpv.set_option("vo", "libmpv")?;
        mpv.set_option("hwdec", opts.hwdec.as_deref().unwrap_or(default_hwdec()))?;
        mpv.set_option("idle", "yes")?;
        mpv.set_option("keep-open", "yes")?;
        mpv.set_option("pause", "yes")?;
        mpv.set_option("reset-on-next-file", "aid")?;
        #[cfg(windows)]
        mpv.set_option("vd-lavc-check-hw-profile", "no")?;
        #[cfg(target_os = "linux")]
        for scaler in ["scale", "cscale", "dscale"] {
            mpv.set_option(scaler, enhance::DEFAULT_SCALE)?;
        }
        for (k, v) in &opts.mpv_options {
            mpv.set_option(k, v)?;
        }
        mpv.request_log(if opts.verbose { "v" } else { "warn" })?;
        mpv.initialize()?;
        let ytdl = mpv.get_string("ytdl").unwrap_or_else(|| "no".into());
        mpv.observe("time-pos", mpv::MPV_FORMAT_DOUBLE)?;
        mpv.observe("duration", mpv::MPV_FORMAT_DOUBLE)?;
        mpv.observe("pause", mpv::MPV_FORMAT_FLAG)?;
        mpv.observe("eof-reached", mpv::MPV_FORMAT_FLAG)?;
        mpv.observe("core-idle", mpv::MPV_FORMAT_FLAG)?;
        mpv.observe("speed", mpv::MPV_FORMAT_DOUBLE)?;
        mpv.observe("video-params/w", mpv::MPV_FORMAT_DOUBLE)?;
        mpv.observe("video-params/h", mpv::MPV_FORMAT_DOUBLE)?;
        mpv.observe("container-fps", mpv::MPV_FORMAT_DOUBLE)?;
        let mpv = Arc::new(mpv);

        let log = Arc::new(Mutex::new(Vec::new()));
        let stop_events = Arc::new(AtomicBool::new(false));
        let enhance = Arc::new(Mutex::new(Enhance::new(enhance_capabilities(), (width, height))));
        let has_video = Arc::new(AtomicBool::new(false));
        let picture_back: Arc<Mutex<Option<Sender<Msg>>>> = Arc::new(Mutex::new(None));
        let vr: Arc<Mutex<Option<VrStatus>>> = Arc::new(Mutex::new(None));
        let audio: Arc<Mutex<OverrideState>> = Arc::new(Mutex::new(OverrideState::default()));
        let events = {
            let mpv = mpv.clone();
            let audio = audio.clone();
            let log = log.clone();
            let stop = stop_events.clone();
            let enhance = enhance.clone();
            let has_video = has_video.clone();
            let picture_back = picture_back.clone();
            let vr = vr.clone();
            thread::Builder::new()
                .name("bp-mpv-events".into())
                .spawn(move || {
                    let emit = |e: PlayerEvent| {
                        if let Some(s) = &sink {
                            s(e);
                        }
                    };
                    let mut size = (0u32, 0u32);
                    let mut in_vr = false;
                    let mut behind = Behind::default();
                    let framedrop = mpv.get_string("framedrop").unwrap_or_default();
                    let (mut idle, mut speed) = (true, 1.0);
                    let mut late = 0.0;
                    let mut moving = false;
                    while !stop.load(Ordering::Relaxed) {
                        let now_in_vr = vr.lock().unwrap().as_ref().is_some_and(|s| s.active);
                        if now_in_vr != in_vr {
                            in_vr = now_in_vr;
                            if let Err(e) = enhance.lock().unwrap().set_vr(&mpv, in_vr) {
                                push_log(&log, format!("enhance in the headset: {e}"));
                            }
                        }
                        match mpv.wait_event(0.25) {
                            Event::Shutdown => break,
                            Event::EndFile { error } => {
                                if let Some(e) = &error {
                                    push_log(&log, format!("end-file error: {e}"));
                                }
                                emit(PlayerEvent::EndFile { error });
                            }
                            Event::FileLoaded => {
                                moving = moving_picture(&mpv);
                                *mpv.jump.lock().unwrap() = mpv::Jump { at: Some(std::time::Instant::now()), over: false };
                                portals::restarted(in_headset(&vr));
                                if std::mem::take(&mut behind).tripped {
                                    let _ = mpv.set_property("framedrop", &framedrop);
                                }
                                {
                                    let mut audio = audio.lock().unwrap();
                                    audio.loaded = mpv.get_string("path");
                                    if let Err(e) = audio.apply(&mpv) {
                                        push_log(&log, format!("audio override: {e}"));
                                    }
                                }
                                emit(PlayerEvent::FileLoaded)
                            }
                            Event::Seek => {
                                *mpv.jump.lock().unwrap() = mpv::Jump { at: Some(std::time::Instant::now()), over: false };
                                behind.reset();
                                emit(PlayerEvent::Seek)
                            }
                            Event::PlaybackRestart => {
                                mpv.jump.lock().unwrap().over = true;
                                behind.reset();
                                emit(PlayerEvent::PlaybackRestart)
                            }
                            Event::Property { name, value } => match (name.as_str(), value) {
                                ("time-pos", Some(Property::Double(t))) => {
                                    mpv.observed_time.store(t.to_bits(), Ordering::Relaxed);
                                    if !idle && framedrop != "no" && behind.tick(std::time::Instant::now(), t, speed) {
                                        push_log(&log, "decoding is slower than real time: frame dropping off for this file".into());
                                        let _ = mpv.set_property("framedrop", "no");
                                    }
                                    let held = if moving { f64::from_bits(mpv.picture_lag.load(Ordering::Relaxed)) } else { 0.0 };
                                    let now_late = picture_lag(late, held, speed);
                                    if now_late != late {
                                        late = now_late;
                                        if let Err(e) = mpv.set_property("audio-delay", &format!("{late:.4}")) {
                                            push_log(&log, format!("audio delay for a late picture: {e}"));
                                        }
                                    }
                                    emit(PlayerEvent::TimePos(if idle { t } else { (t - late).max(0.0) }));
                                }
                                ("duration", Some(Property::Double(d))) => emit(PlayerEvent::Duration(d)),
                                ("pause", Some(Property::Flag(p))) => emit(PlayerEvent::Pause(p)),
                                ("eof-reached", Some(Property::Flag(p))) => emit(PlayerEvent::PlaybackEnded(p)),
                                ("core-idle", Some(Property::Flag(i))) => {
                                    idle = i;
                                    behind.reset();
                                    if idle && late > 0.0 {
                                        emit(PlayerEvent::TimePos(f64::from_bits(mpv.observed_time.load(Ordering::Relaxed))));
                                    }
                                    emit(PlayerEvent::Idle(i))
                                }
                                ("speed", Some(Property::Double(s))) => {
                                    speed = s;
                                    behind.reset();
                                    emit(PlayerEvent::Speed(s))
                                }
                                ("container-fps", value) => emit(PlayerEvent::VideoFps(match value {
                                    Some(Property::Double(fps)) => fps,
                                    _ => 0.0,
                                })),
                                (name @ ("video-params/w" | "video-params/h"), v) => {
                                    let this = dimension(v);
                                    let other = if name == "video-params/w" { "video-params/h" } else { "video-params/w" };
                                    let other = mpv.get_double(other).map_or(0, |d| if d > 0.0 { d as u32 } else { 0 });
                                    let next = if name == "video-params/w" { (this, other) } else { (other, this) };
                                    let next = if next.0 > 0 && next.1 > 0 { next } else { (0, 0) };
                                    if next != size {
                                        size = next;
                                        mpv.observed_size.store((size.0 as u64) << 32 | size.1 as u64, Ordering::Relaxed);
                                        has_video.store(size.0 > 0, Ordering::Relaxed);
                                        if size.0 == 0 {
                                            mpv.picture_ready.store(false, Ordering::Relaxed);
                                        }
                                        if size.0 > 0 {
                                            if let Some(tx) = picture_back.lock().unwrap().as_ref() {
                                                let _ = tx.send(Msg::PictureBack);
                                            }
                                        }
                                        emit(PlayerEvent::VideoSize(size.0, size.1));
                                        if let Err(e) = enhance.lock().unwrap().set_source(&mpv, size) {
                                            push_log(&log, format!("enhance: {e}"));
                                        }
                                    }
                                }
                                _ => {}
                            },
                            Event::Log(line) => push_log(&log, line),
                            _ => {}
                        }
                    }
                })
                .map_err(|e| e.to_string())?
        };

        let frames = Arc::new(Frames::new(width, height, opts.hold_frames));
        let stats = Arc::new(RenderStats::new());
        let cfg = RenderConfig { bgra: opts.bgra, async_readback: opts.async_readback, stamp: opts.stamp_frames };
        #[cfg(windows)]
        let (dlss, frame_gen) = {
            let enhance = enhance.lock().unwrap();
            (enhance.dlss(), enhance.frame_gen())
        };
        let started = {
            #[cfg(target_os = "linux")]
            let enhance = enhance.clone();
            let log = log.clone();
            move |context: String| {
                push_log(&log, format!("render context: {context}"));
                #[cfg(target_os = "linux")]
                enhance.lock().unwrap().set_gpu(context);
            }
        };
        let (tx, render, startup) = match render::spawn(
            mpv.clone(),
            frames.clone(),
            stats.clone(),
            cfg,
            has_video.clone(),
            vr.clone(),
            started,
            #[cfg(target_os = "macos")]
            enhance.lock().unwrap().apple(),
            #[cfg(windows)]
            dlss,
            #[cfg(windows)]
            frame_gen,
        ) {
            Ok(r) => r,
            Err(e) => {
                stop_events.store(true, Ordering::Relaxed);
                let _ = events.join();
                return Err(e);
            }
        };
        *picture_back.lock().unwrap() = Some(tx.clone());

        Ok(Player {
            mpv,
            ytdl,
            frames,
            acquired_serial: AtomicU64::new(0),
            stats,
            log,
            tx: Some(tx),
            render: Some(render),
            startup,
            events: Some(events),
            stop_events,
            bgra: opts.bgra,
            enhance,
            has_video,
            vr,
            audio,
        })
    }

    pub fn load(&self, path: &str, start_seconds: Option<f64>) -> Result<(), String> {
        self.startup.wait()?;
        load_file_range(&self.mpv, path, start_seconds, None, in_headset(&self.vr), &self.audio)
    }

    pub fn media_loader(&self) -> MediaLoader {
        MediaLoader { mpv: self.mpv.clone(), ytdl: self.ytdl.clone(), vr: self.vr.clone(), audio: self.audio.clone(), startup: self.startup.clone() }
    }

    pub fn startup(&self) -> &Arc<Startup> {
        &self.startup
    }

    pub fn set_audio_override(&self, wanted: Option<AudioOverride>) {
        let mut audio = self.audio.lock().unwrap();
        if audio.wanted == wanted {
            return;
        }
        if let Err(e) = audio.change(&self.mpv, wanted) {
            push_log(&self.log, format!("audio override: {e}"));
        }
    }

    pub fn drop_audio_override(&self) {
        let mut audio = self.audio.lock().unwrap();
        audio.wanted = None;
        audio.applied = None;
    }

    pub fn has_video(&self) -> bool {
        self.has_video.load(Ordering::Relaxed)
    }

    pub fn play(&self) -> Result<(), String> {
        self.mpv.set_property("pause", "no")
    }

    pub fn pause(&self) -> Result<(), String> {
        self.mpv.set_property("pause", "yes")
    }

    pub fn clear_playback_end(&self) -> Result<(), String> {
        self.mpv.set_property("end", "none")
    }

    pub fn seek(&self, seconds: f64) -> Result<(), String> {
        self.mpv.command(&["seek", &seconds.to_string(), "absolute"])
    }

    pub fn seek_exact(&self, seconds: f64) -> Result<(), String> {
        self.mpv.command(&["seek", &seconds.to_string(), "absolute+exact"])
    }

    pub fn frame_step(&self, forward: bool) -> Result<(), String> {
        self.mpv.command(&[if forward { "frame-step" } else { "frame-back-step" }])
    }

    pub fn stop(&self) -> Result<(), String> {
        self.mpv.command(&["stop"])
    }

    pub fn set_rate(&self, rate: f64) -> Result<(), String> {
        self.mpv.set_property("speed", &rate.clamp(0.1, 4.0).to_string())
    }

    pub fn rate(&self) -> f64 {
        self.mpv.get_double("speed").unwrap_or(1.0)
    }

    pub fn set_volume(&self, volume: f64) -> Result<(), String> {
        self.mpv.set_property("volume", &format!("{:.4}", audio::mpv_volume(volume)))
    }

    pub fn volume(&self) -> f64 {
        self.mpv.get_double("volume").map_or(1.0, |v| (v / 100.0).powi(3))
    }

    pub fn set_muted(&self, muted: bool) -> Result<(), String> {
        self.mpv.set_property("mute", if muted { "yes" } else { "no" })
    }

    pub fn muted(&self) -> bool {
        self.mpv.get_flag("mute").unwrap_or(false)
    }

    pub fn time_pos(&self) -> f64 {
        self.mpv.get_double("time-pos").unwrap_or(0.0)
    }

    pub fn duration(&self) -> f64 {
        self.mpv.get_double("duration").unwrap_or(0.0)
    }

    pub fn paused(&self) -> bool {
        self.mpv.get_flag("pause").unwrap_or(true)
    }

    pub fn video_fps(&self) -> f64 {
        self.mpv.get_double("container-fps").unwrap_or(0.0)
    }

    pub fn set_hwdec(&self, value: &str) -> Result<(), String> {
        self.mpv.set_property("hwdec", value)
    }

    pub fn hwdec_current(&self) -> String {
        self.mpv.get_string("hwdec-current").unwrap_or_default()
    }

    pub fn video_size(&self) -> (u32, u32) {
        let w = self.mpv.get_double("video-params/w").unwrap_or(0.0) as u32;
        let h = self.mpv.get_double("video-params/h").unwrap_or(0.0) as u32;
        (w, h)
    }

    pub fn set_presenting(&self, on: bool) -> Result<(), String> {
        let tx = self.tx.as_ref().ok_or("player closed")?;
        tx.send(Msg::Presenting(on)).map_err(|_| "render thread gone".to_string())
    }

    pub fn resize(&self, width: u32, height: u32, external: Option<External>) -> Result<(), String> {
        self.resize_half(width, height, external, None)
    }

    pub fn resize_half(&self, width: u32, height: u32, external: Option<External>, half: Option<Half>) -> Result<(), String> {
        frames::validate_size(width, height, external)?;
        let slots = Slots::Memory(external);
        if !self.startup.resize(half, || self.frames.reset(width, height, slots))? {
            self.replace_slots(width, height, slots, half)?;
        }
        self.resized(width, height, half)
    }

    pub fn resize_shared(&self, width: u32, height: u32, half: Option<Half>) -> Result<SharedSlots, String> {
        frames::validate_size(width, height, None)?;
        if !self.startup.ready_to_resize() {
            return Err("the player is still starting".into());
        }
        let slots = self.replace_slots(width, height, Slots::Shared, half)?;
        let set = self.frames.set();
        self.resized(width, height, half)?;
        Ok(SharedSlots { set, ..slots })
    }

    pub fn release_frame(&self, set: u32, index: usize) {
        self.frames.release(set, index);
    }

    fn replace_slots(&self, width: u32, height: u32, slots: Slots, half: Option<Half>) -> Result<SharedSlots, String> {
        let tx = self.tx.as_ref().ok_or("player closed")?;
        let done = Arc::new(render::ResizeReply::default());
        tx.send(Msg::Resize(width, height, slots, half, done.clone())).map_err(|_| "render thread gone".to_string())?;
        done.wait(Duration::from_secs(2))
    }

    fn resized(&self, width: u32, height: u32, half: Option<Half>) -> Result<(), String> {
        let (drawn, _) = Half::layout(half, width, height);
        if let Err(e) = self.enhance.lock().unwrap().set_output(&self.mpv, drawn) {
            push_log(&self.log, format!("enhance after resize: {e}"));
        }
        #[cfg(any(target_os = "macos", windows))]
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Redraw);
        }
        Ok(())
    }

    pub fn vr_start(&self) -> VrReply {
        self.vr_request(Msg::VrStart, Duration::from_secs(20))
    }

    pub fn vr_stop(&self) -> VrReply {
        self.vr_request(Msg::VrStop, Duration::from_secs(25))
    }

    fn vr_request(&self, msg: fn(Sender<Result<(), String>>) -> Msg, timeout: Duration) -> VrReply {
        let (reply, answer) = std::sync::mpsc::channel();
        let answer = match &self.tx {
            Some(tx) => tx.send(msg(reply)).map(|_| answer).map_err(|_| "render thread gone".to_string()),
            None => Err("player closed".into()),
        };
        VrReply { answer, timeout }
    }

    pub fn vr_view(&self, view: VrView) -> Result<(), String> {
        let tx = self.tx.as_ref().ok_or("player closed")?;
        tx.send(Msg::VrView(view)).map_err(|_| "render thread gone".to_string())
    }

    pub fn vr_recentre(&self, keep_recline: bool) -> Result<(), String> {
        let tx = self.tx.as_ref().ok_or("player closed")?;
        {
            let mut asked = vr::ASKED.lock().unwrap();
            asked.turn = 0.0;
            asked.recentred = true;
        }
        tx.send(Msg::VrRecentre { keep_recline }).map_err(|_| "render thread gone".to_string())
    }

    pub fn vr_turn(&self, degrees: f32) -> Result<(), String> {
        if !degrees.is_finite() {
            return Err("turn is not a number".into());
        }
        vr::ASKED.lock().unwrap().turn += degrees;
        Ok(())
    }

    pub fn vr_screen(&self, degrees: f32) -> Result<(), String> {
        if !degrees.is_finite() {
            return Err("screen size is not a number".into());
        }
        vr::ASKED.lock().unwrap().screen = degrees.clamp(10.0, 180.0);
        Ok(())
    }

    pub fn vr_passthrough(&self, passthrough: VrPassthrough) {
        KEYING.lock().unwrap().passthrough = passthrough;
    }

    pub fn vr_matte(&self, source: Option<Arc<dyn MatteSource>>) {
        matte::install(source, &self.mpv);
    }

    pub fn vr_censor(&self, look: Option<VrCensor>, source: Option<Arc<dyn MatteSource>>) {
        matte::install_censor(look, source, &self.mpv);
    }

    pub fn vr_pick(&self, hand: Option<usize>) {
        KEYING.lock().unwrap().pick = Some(hand);
    }

    pub fn vr_legend(&self, hand: Option<usize>) {
        vr::ASKED.lock().unwrap().legend = hand;
    }

    pub fn vr_hands(&self, models: [bool; 2], rays: [bool; 2]) {
        let mut asked = vr::ASKED.lock().unwrap();
        (asked.models, asked.rays) = (models, rays);
    }

    pub fn vr_picks(&self) -> Vec<VrPick> {
        let picks = std::mem::take(&mut KEYING.lock().unwrap().picks);
        if self.vr.lock().unwrap().is_some() { picks } else { Vec::new() }
    }

    pub fn vr_status(&self) -> Option<VrStatus> {
        self.vr.lock().unwrap().clone()
    }

    pub fn vr_buzz(&self, hand: usize, buzz: bp_vr::Buzz) {
        portals::buzzed(hand, buzz);
        if let Some(s) = self.vr.lock().unwrap().as_mut() {
            s.buzzes.push((hand, buzz));
            let over = s.buzzes.len().saturating_sub(4);
            s.buzzes.drain(..over);
        }
    }

    pub fn vr_shortcuts(&self) -> Vec<bp_vr::Shortcut> {
        self.vr.lock().unwrap().as_mut().map(|s| std::mem::take(&mut s.shortcuts)).unwrap_or_default()
    }

    pub fn enhance_capabilities(&self) -> EnhanceCapabilities {
        self.enhance.lock().unwrap().capabilities()
    }

    pub fn set_enhance(&self, options: EnhanceOptions) -> Result<(), String> {
        self.enhance.lock().unwrap().set_options(&self.mpv, options)?;
        #[cfg(any(target_os = "macos", windows))]
        if let Some(tx) = &self.tx {
            tx.send(Msg::Redraw).map_err(|_| "render thread gone".to_string())?;
        }
        Ok(())
    }

    pub fn enhance_options(&self) -> EnhanceOptions {
        self.enhance.lock().unwrap().options()
    }

    pub fn enhance_state(&self) -> EnhanceState {
        self.enhance.lock().unwrap().state()
    }

    pub fn size(&self) -> (u32, u32) {
        self.frames.size()
    }

    pub fn bgra(&self) -> bool {
        self.bgra
    }

    pub fn acquire(&self) -> Option<usize> {
        if self.mpv.picture_lag.load(Ordering::Relaxed) != 0 {
            if let Some(tx) = &self.tx {
                let _ = tx.send(Msg::Wanted(std::time::Instant::now()));
            }
        }
        let a = self.frames.acquire()?;
        self.stats.acquired(a.waited);
        self.acquired_serial.store(a.serial, Ordering::Relaxed);
        Some(a.index)
    }

    pub fn frame_serial(&self) -> u64 {
        self.acquired_serial.load(Ordering::Relaxed)
    }

    pub fn set_frame_tap(&self, tap: Option<FrameTap>) {
        self.frames.set_tap(tap);
    }

    pub fn redraw(&self) -> impl Fn() + Send + Sync + use<> {
        let tx = self.tx.clone();
        move || {
            if let Some(tx) = &tx {
                let _ = tx.send(Msg::Redraw);
            }
        }
    }

    pub fn acquire_wait(&self, timeout: Duration) -> Option<Acquired> {
        let a = self.frames.acquire_wait(timeout)?;
        self.stats.acquired(a.waited);
        Some(a)
    }

    pub fn slot(&self, index: usize) -> Arc<FrameSlot> {
        self.frames.slot(index)
    }

    pub fn stats(&self) -> RenderSnapshot {
        self.stats.snapshot()
    }

    pub fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    pub fn close(&mut self) {
        self.startup.close();
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Stop);
        }
        if let Some(h) = self.render.take() {
            if self.startup.over() {
                let _ = h.join();
            }
        }
        self.tx = None;
        let _ = self.mpv.command(&["quit"]);
        self.stop_events.store(true, Ordering::Relaxed);
        if let Some(h) = self.events.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.close();
    }
}

fn moving_picture(mpv: &Mpv) -> bool {
    mpv.get_flag("current-tracks/video/image") == Some(false)
}

fn picture_lag(applied: f64, late: f64, speed: f64) -> f64 {
    let lag = late * speed;
    if lag > 0.0 && (lag - applied).abs() < 0.002 { applied } else { lag }
}

#[cfg(windows)]
fn enhance_capabilities() -> EnhanceCapabilities {
    windows::capabilities()
}

#[cfg(target_os = "macos")]
fn enhance_capabilities() -> EnhanceCapabilities {
    macos::capabilities()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn enhance_capabilities() -> EnhanceCapabilities {
    EnhanceCapabilities::none("Windows with an NVIDIA RTX card")
}

#[derive(Default)]
struct Behind {
    start: Option<(std::time::Instant, f64)>,
    tripped: bool,
}

impl Behind {
    const WINDOW: Duration = Duration::from_secs(2);
    const RATIO: f64 = 0.85;

    fn reset(&mut self) {
        self.start = None;
    }

    fn tick(&mut self, now: std::time::Instant, pos: f64, speed: f64) -> bool {
        if self.tripped {
            return false;
        }
        let (t0, p0) = *self.start.get_or_insert((now, pos));
        let wall = now.duration_since(t0);
        if wall < Self::WINDOW {
            return false;
        }
        self.start = Some((now, pos));
        self.tripped = pos - p0 < Self::RATIO * speed * wall.as_secs_f64();
        self.tripped
    }
}

fn dimension(v: Option<Property>) -> u32 {
    match v {
        Some(Property::Double(d)) if d > 0.0 => d as u32,
        _ => 0,
    }
}

fn push_log(log: &Mutex<Vec<String>>, line: String) {
    let mut l = log.lock().unwrap();
    if l.len() < 500 {
        l.push(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_dropping_stops_only_after_a_window_behind_real_time() {
        let t = std::time::Instant::now();
        let at = |s: f64| t + Duration::from_secs_f64(s);
        let mut b = Behind::default();
        assert!(!b.tick(at(0.0), 10.0, 1.0));
        assert!(!b.tick(at(1.0), 10.9, 1.0));
        assert!(!b.tick(at(2.0), 11.9, 1.0));
        assert!(!b.tick(at(4.0), 15.9, 2.0));
        let mut b = Behind::default();
        assert!(!b.tick(at(0.0), 10.0, 1.0));
        assert!(b.tick(at(2.0), 11.4, 1.0));
        assert!(!b.tick(at(4.0), 12.8, 1.0));
        let mut b = Behind::default();
        b.tick(at(0.0), 10.0, 1.0);
        b.reset();
        assert!(!b.tick(at(1.5), 50.0, 1.0));
        assert!(!b.tick(at(3.5), 52.0, 1.0));
    }

    #[test]
    fn keys_parse_the_apps_passthrough_names() {
        let k = VrKey::parse("colour", 0x00b140, "distance", 40.0).unwrap();
        assert_eq!(k, VrKey { mode: KeyMode::Colour, key: 0x00b140, feather: Feather::Distance, feather_px: 32.0 });
        assert_eq!(VrKey::parse("ai", 0, "edges", 2.0).unwrap().mode, KeyMode::Ai);
        assert!(VrKey::parse("chroma", 0, "edges", 2.0).is_err());
        assert!(VrKey::parse("colour", 0, "soft", 2.0).is_err());
        assert!(VrKey::parse("colour", 0x100_0000, "edges", 2.0).is_err());
        assert!(VrKey::parse("colour", 0, "edges", f64::NAN).is_err());
    }

    #[test]
    fn the_picture_lag_is_one_frame_of_media_time_and_ignores_jitter() {
        assert_eq!(picture_lag(0.0, 0.0, 1.0), 0.0);
        assert_eq!(picture_lag(0.0, 1.0 / 24.0, 1.0), 1.0 / 24.0);
        assert_eq!(picture_lag(0.0, 1.0 / 48.0, 2.0), 1.0 / 24.0);
        assert_eq!(picture_lag(1.0 / 24.0, 1.0 / 24.0 + 0.0008, 1.0), 1.0 / 24.0, "the measured interval moves a little");
        assert_eq!(picture_lag(1.0 / 24.0, 1.0 / 30.0, 1.0), 1.0 / 30.0, "another file");
        assert_eq!(picture_lag(1.0 / 24.0, 0.0, 1.0), 0.0, "generation stopped");
    }

    fn media(name: &str) -> (std::path::PathBuf, [String; 3]) {
        let dir = std::env::temp_dir().join(format!("bp-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut y4m = b"YUV4MPEG2 W16 H16 F25:1 Ip A1:1 C420jpeg\n".to_vec();
        for _ in 0..100 {
            y4m.extend_from_slice(b"FRAME\n");
            y4m.extend_from_slice(&[128; 16 * 16 * 3 / 2]);
        }
        let mut wav = b"RIFF\xa4\xfa\x00\x00WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x80\xfa\0\0".to_vec();
        wav.resize(44 + 4 * 16000, 0);
        let bmp = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x01\0\0\0\x01\0\0\0\x01\0\x18\0\0\0\0\0\x04\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\xff\xff\xff\0";
        for (file, bytes) in [("video.y4m", &y4m[..]), ("sound.wav", &wav), ("covered.wav", &wav), ("covered.bmp", bmp)] {
            std::fs::write(dir.join(file), bytes).unwrap();
        }
        let files = ["video.y4m", "sound.wav", "covered.wav"].map(|file| dir.join(file).to_string_lossy().into_owned());
        (dir, files)
    }

    #[test]
    fn only_a_video_counts_as_a_moving_picture() {
        let mpv = Mpv::create().unwrap();
        for (key, value) in [("vo", "null"), ("ao", "null"), ("idle", "yes"), ("cover-art-auto", "exact")] {
            mpv.set_option(key, value).unwrap();
        }
        mpv.initialize().unwrap();
        let (dir, [video, sound, covered]) = media("moving");
        for (file, vid, moving) in [(&video, "1", true), (&sound, "no", false), (&covered, "1", false), (&video, "1", true)] {
            mpv.command(&["loadfile", file]).unwrap();
            let by = std::time::Instant::now() + Duration::from_secs(10);
            while !matches!(mpv.wait_event(0.1), Event::FileLoaded) {
                assert!(std::time::Instant::now() < by, "{file} did not load");
            }
            assert_eq!(mpv.get_string("vid").as_deref(), Some(vid), "{file}");
            assert_eq!(moving_picture(&mpv), moving, "{file}");
        }
        drop(mpv);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sound_is_delayed_for_a_late_picture_only_with_a_video() {
        let (dir, [video, sound, _]) = media("sound");
        for (file, delay) in [(video, 0.5), (sound, 0.0)] {
            let (tx, positions) = std::sync::mpsc::channel();
            let options = PlayerOptions { hwdec: Some("no".into()), mpv_options: vec![("ao".into(), "null".into())], ..PlayerOptions::default() };
            let player = Player::new(2, 2, options, Some(Arc::new(move |e| {
                if let PlayerEvent::TimePos(t) = e { let _ = tx.send(t); }
            }))).unwrap();
            player.load(&file, None).unwrap();
            player.mpv.picture_lag.store(0.5f64.to_bits(), Ordering::Relaxed);
            player.play().unwrap();
            while positions.recv_timeout(Duration::from_secs(10)).expect("it plays") < 0.2 {}
            assert_eq!(player.mpv.get_double("audio-delay"), Some(delay), "{file}");
            assert_ne!(player.mpv.picture_lag.load(Ordering::Relaxed), 0);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_seek_is_noticed_and_so_is_playing_on_after_it() {
        let (tx, noticed) = std::sync::mpsc::channel();
        let jump = Arc::new(std::sync::OnceLock::<Arc<Mutex<mpv::Jump>>>::new());
        let read = jump.clone();
        let options = PlayerOptions { hwdec: Some("no".into()), mpv_options: vec![("ao".into(), "null".into())], ..PlayerOptions::default() };
        let player = Player::new(2, 2, options, Some(Arc::new(move |e| {
            if let (PlayerEvent::FileLoaded | PlayerEvent::Seek, Some(jump)) = (e, read.get()) { let _ = tx.send(*jump.lock().unwrap()); }
        }))).unwrap();
        let _ = jump.set(player.mpv.jump.clone());
        let (dir, [video, ..]) = media("seek");
        let next = |last: Option<std::time::Instant>| {
            let new = noticed.recv_timeout(Duration::from_secs(10)).expect("it is heard of");
            assert!(new.at > last && !new.over, "a new one, not played on from yet");
            let by = std::time::Instant::now() + Duration::from_secs(10);
            while !player.mpv.jump.lock().unwrap().over {
                assert!(std::time::Instant::now() < by, "it plays on");
                thread::sleep(Duration::from_millis(1));
            }
            new.at
        };
        player.load(&video, None).unwrap();
        let opened = next(None);
        player.seek_exact(2.0).unwrap();
        next(opened);
        drop(player);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_player_closed_while_starting_stops_cleanly() {
        for cycle in 0..50u64 {
            let mut slots = vec![[7u8; 16]; 3];
            let external = std::array::from_fn(|i| (slots[i].as_mut_ptr() as usize, 16));
            let mut player = Player::new(2, 2, PlayerOptions::default(), None).unwrap();
            player.resize(2, 2, Some(external)).unwrap();
            let loader = player.media_loader();
            if cycle % 2 == 1 {
                thread::sleep(Duration::from_millis(cycle * 15));
            }
            let closing = std::time::Instant::now();
            player.close();
            assert!(closing.elapsed() < Duration::from_secs(5), "cycle {cycle} took {:?}", closing.elapsed());
            assert_eq!(Arc::strong_count(&player.frames), 1, "cycle {cycle}: the render thread is still there");
            assert_eq!(slots, [[7u8; 16]; 3]);
            if cycle % 2 == 0 {
                assert!(loader.load("memory://closed", None, None).is_err());
            }
        }
    }

    #[test]
    fn page_load_restores_extractor_after_direct_stream() {
        for configured in ["yes", "no"] {
            let player = Player::new(2, 2, PlayerOptions {
                mpv_options: vec![("ytdl".into(), configured.into())],
                ..PlayerOptions::default()
            }, None).unwrap();
            player.media_loader().load("memory://direct", None, Some("")).unwrap();
            assert_eq!(player.mpv.get_string("ytdl").as_deref(), Some("no"));
            player.media_loader().load("memory://page", None, None).unwrap();
            assert_eq!(player.mpv.get_string("ytdl").as_deref(), Some(configured));
        }
    }
}
