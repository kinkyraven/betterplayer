mod beat;
mod censor;
mod clock;
mod detect;
mod estim_audio;
mod follow;
mod generate;
mod hero;
mod lookahead;
mod matte;
mod motion;
mod params;
mod pass;
mod range;
mod script_mixer;
mod sensation;
mod track;
mod zones;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bp_axes::{AxisSettings, Fallback, Frame, ScriptTable, StrokeEnd, StrokePark};
use bp_devices::{
    AxisClamp, Interval, IntifaceServer, IntifaceStatus, Media, OpenShockTrigger, Output, OutputSnapshot,
    Keyframe, OutputStats, Pace, PercentilesUs, Point, Profile, TickContext, Transport, Vibration, deadline,
    percentiles,
};
use bp_player::{Player, PlayerEvent, PlayerOptions};
use bp_script::{Axis, Container, Kind, Script, heatmap};

use beat::Beat;
use clock::Clock;
use detect::Detect;
use estim_audio::EstimAudio;
use follow::{Follow, FollowEvent, FollowSink};
use hero::HeroState;
use lookahead::Lookahead;
pub use lookahead::FedFrame;
use motion::{Cadence, MotionFeed, box_run};
use script_mixer::{ScriptMixer, multi_axis_output};
pub use script_mixer::OutputScriptMode;
use track::{Timeline, Track};

pub use beat::{BeatOptions, BeatSnapshot, BeatStatus, MusicStatus};
pub use bp_beat::{
    ENVELOPE_HOP_MS as BEAT_ENVELOPE_HOP_MS, GRID_HOP_MS as BEAT_GRID_HOP_MS,
    ONSET_HOP_MS as BEAT_ONSET_HOP_MS, Style as BeatStyle, analyse as beat_analyse,
    grid50 as beat_grid50, generate as beat_generate, GenerateOptions as BeatGenerateOptions, BeatTrack,
};
pub use bp_detect::{Kind as DetectKind, ModelSpec, Rect as DetectRect, Variant as ModelVariant};
pub use bp_hero::{
    BUCKET_NAMES as HERO_BUCKET_NAMES, BUCKETS as HERO_BUCKETS, Direction as HeroDirection,
    Hero as RawHero, Note as HeroNote, Options as HeroOptions, Rect as HeroRect,
};
pub use bp_model::{MODELS as AI_MODELS, ModelKind, ModelSpec as AiModelSpec, TOO_SLOW_MS};
pub use censor::{CensorModels, CensorRun, CensorStatus};
pub use matte::{EyeLayout, Maker as MatteMaker, MatteMakeStatus, MatteSetup, MatteState, MatteStatus};
pub use detect::{DetectSnapshot, DetectStatus, Found, Verdict};
pub use generate::{GenerateProgress, GenerateStatus, Generation};
pub use hero::{ColourRule, Flourish, HeroSnapshot, MusicOptions as HeroMusicOptions, MusicRule as HeroMusicRule};
pub use zones::{Override as EffectOverride, Zone, ZoneMatch, ZoneTrigger};
use zones::ZoneState;
pub use range::{
    MODEL_TAIL_MS, RangeAnalyser, RangeOptions, RangeProgress, RangeResult, RangeStatus, Thumb,
};

pub use bp_axes::{Provider, SmartLimit};
pub use bp_devices::{RampConfig, RampProgress};
pub use bp_player::{AudioDevice, External, Matte, RenderSnapshot, VrCensor};
pub use estim_audio::{EstimAudioOptions, EstimAudioSource, EstimAudioStatus};
pub use bp_script::{Bookmark, Chapter, Interpolation};
use bp_tracking::CutDetector;
pub use bp_tracking::{
    Component, Motion, Phase, Region, Sample, TrackOptions, Tracker as RawTracker,
};
pub use follow::{FollowKind, FollowState, FollowStatus};
pub use params::{DetectionSource, Hold, HoldState};

pub struct EngineOptions {
    pub hz: u32,
    pub spin_us: u32,
    pub player: PlayerOptions,
}

impl Default for EngineOptions {
    fn default() -> EngineOptions {
        EngineOptions {
            hz: 100,
            spin_us: 500,
            player: PlayerOptions::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ScriptInfo {
    pub axis: Axis,
    pub variant: Option<String>,
    pub selected: bool,
    pub source: PathBuf,
    pub container: Container,
    pub actions: usize,
    pub duration_ms: f64,
    pub average_speed: f64,
    pub max_speed: f64,
    pub heatmap: Vec<f64>,
    pub gaps: Vec<(f64, f64)>,
    pub chapters: Vec<Chapter>,
    pub bookmarks: Vec<Bookmark>,
}

#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub path: PathBuf,
    pub scripts: Vec<ScriptInfo>,
}

#[derive(Clone, Debug)]
pub struct PoolEntry {
    pub axis: Axis,
    pub variant: Option<String>,
    pub script: Arc<Script>,
    pub multi_axis: Option<Arc<Script>>,
    info: ScriptInfo,
}

#[derive(Clone, Debug)]
pub struct DeviceInput {
    pub output: u32,
    pub name: String,
}

pub const FLAG_SCRIPT: u8 = 1;
pub const FLAG_DERIVED: u8 = 2;
pub const FLAG_LIVE: u8 = 4;
pub const FLAG_TRACKED: u8 = 8;

#[derive(Clone, Debug)]
pub struct EngineState {
    pub time_ms: f64,
    pub seek_generation: u32,
    pub playback_ended: bool,
    pub duration_ms: f64,
    pub paused: bool,
    pub rate: f64,
    pub loaded: bool,
    pub following: bool,
    pub video_width: u32,
    pub video_height: u32,
    pub axis_values: Frame,
    pub axis_flags: [u8; Axis::COUNT],
    pub error: Option<String>,
    pub flags_version: u64,
    pub outputs: Vec<OutputSnapshot>,
}

#[derive(Clone, Debug)]
pub struct TickStats {
    pub hz: u32,
    pub realtime: bool,
    pub late: PercentilesUs,
    pub work: PercentilesUs,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum ParamSource {
    #[default]
    Restim,
    Fixed(f64),
    Sweep(Provider),
    Audio,
    Detection(DetectionSource),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EstimOptions {
    pub contrast: f64,
    pub volume_floor: f64,
    pub volume_max: f64,
    pub volume_boost: bp_devices::ramp::VolumeBoost,
    pub params: bool,
}

impl Default for EstimOptions {
    fn default() -> EstimOptions {
        EstimOptions {
            contrast: 0.0,
            volume_floor: bp_devices::ramp::DEFAULT_VOLUME_FLOOR,
            volume_max: 1.0,
            volume_boost: bp_devices::ramp::VolumeBoost::default(),
            params: false,
        }
    }
}

impl ParamSource {
    fn is_live(&self) -> bool {
        matches!(self, ParamSource::Audio | ParamSource::Detection(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackSource {
    Video,
    Beat,
    Hero,
    AiMotion,
    AiMusic,
    Faptap,
    Off,
}

impl TrackSource {
    fn on_frames(self) -> bool {
        matches!(self, TrackSource::Video | TrackSource::AiMotion)
    }

    fn generated(self) -> bool {
        matches!(
            self,
            TrackSource::Beat | TrackSource::Hero | TrackSource::AiMusic
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackAxis {
    pub source: TrackSource,
    pub intensity: f64,
    pub min: f64,
    pub max: f64,
    pub smoothing_ms: f64,
    pub invert: bool,
}

impl TrackAxis {
    pub const OFF: TrackAxis = TrackAxis {
        source: TrackSource::Off,
        intensity: 1.0,
        min: 0.0,
        max: 1.0,
        smoothing_ms: bp_tracking::SMOOTHING_MS,
        invert: false,
    };

    fn video(intensity: f64, min: f64, max: f64, smoothing_ms: f64) -> TrackAxis {
        TrackAxis {
            source: TrackSource::Video,
            intensity,
            min,
            max,
            smoothing_ms,
            invert: false,
        }
    }

    pub fn map(&self, v: f64) -> f64 {
        let v = if self.invert { 1.0 - v } else { v };
        self.limit(v.clamp(0.0, 1.0))
    }

    pub fn energy(&self) -> f64 {
        self.intensity.max(bp_model::decoder::ENERGY_MIN)
    }

    pub fn limit(&self, v: f64) -> f64 {
        self.min + v.clamp(0.0, 1.0) * (self.max - self.min)
    }
}

pub type TrackAxes = [TrackAxis; Axis::COUNT];

pub fn track_component(axis: Axis) -> Option<Component> {
    Some(match axis {
        Axis::L0 => Component::Stroke,
        Axis::L2 => Component::Sway,
        Axis::L1 => Component::Surge,
        Axis::R1 => Component::Roll,
        Axis::R2 => Component::Pitch,
        Axis::R0 => Component::Twist,
        _ => return None,
    })
}

pub fn default_track_axes() -> TrackAxes {
    let mut axes = [TrackAxis::OFF; Axis::COUNT];
    axes[Axis::L0.index()] = TrackAxis::video(1.0, 0.0, 1.0, bp_tracking::SMOOTHING_MS);
    for (axis, intensity) in [
        (Axis::L2, 0.6),
        (Axis::L1, 0.4),
        (Axis::R1, 0.6),
        (Axis::R2, 0.4),
    ] {
        axes[axis.index()] =
            TrackAxis::video(intensity, 0.25, 0.75, bp_tracking::SMOOTHING_SIDE_MS);
    }
    axes
}

fn smoothing(axes: &TrackAxes) -> [f64; Component::COUNT] {
    let mut out = [bp_tracking::SMOOTHING_MS; Component::COUNT];
    for axis in Axis::ALL {
        if let Some(c) = track_component(axis) {
            let a = axes[axis.index()];
            out[c.index()] = a.smoothing_ms.max(0.0) / a.energy();
        }
    }
    out
}

fn energies(axes: &TrackAxes) -> [f64; Component::COUNT] {
    let mut out = [1.0; Component::COUNT];
    for axis in Axis::ALL {
        if let Some(c) = track_component(axis) {
            out[c.index()] = axes[axis.index()].energy();
        }
    }
    out
}

pub type DetectorModel = (Arc<ModelSpec>, Option<PathBuf>);

pub type AiModel = (&'static AiModelSpec, PathBuf, PathBuf, Option<PathBuf>);

#[derive(Clone, Debug, PartialEq)]
pub enum ModelStatus {
    None,
    Loading,
    Ready,
    Error(String),
}

#[derive(Clone, Debug)]
pub struct ModelSnapshot {
    pub kind: ModelKind,
    pub status: ModelStatus,
    pub id: Option<&'static str>,
    pub version: Option<String>,
    pub provider: Option<&'static str>,
    pub fallback: Option<String>,
    pub warmup_ms: f64,
    pub run_ms: f64,
    pub too_slow: bool,
}

struct ModelSlot {
    status: ModelStatus,
    spec: Option<&'static AiModelSpec>,
    loaded: Option<Arc<bp_model::Loaded>>,
    cache_dir: Option<PathBuf>,
    run_ms: f64,
    too_slow: bool,
    generation: u64,
}

impl ModelSlot {
    fn empty() -> ModelSlot {
        ModelSlot {
            status: ModelStatus::None,
            spec: None,
            loaded: None,
            cache_dir: None,
            run_ms: 0.0,
            too_slow: false,
            generation: 0,
        }
    }
}

fn slot_index(kind: ModelKind) -> usize {
    match kind {
        ModelKind::Motion => 0,
        _ => 1,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RegionSource {
    Auto,
    Centre,
    Pick(Region),
}

#[derive(Clone, Copy, Debug)]
pub struct DetectOptions {
    pub interval_ms: f64,
    pub padding: f64,
}

impl Default for DetectOptions {
    fn default() -> DetectOptions {
        DetectOptions {
            interval_ms: 700.0,
            padding: 0.4,
        }
    }
}

struct RegionState {
    source: RegionSource,
    target: Option<DetectKind>,
    auto: AutoRegion,
}

const AUTO_HOLD_MS: f64 = 3000.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct AutoRegion {
    pub region: Option<Region>,
    pub target: Option<bp_detect::Target>,
    seen_ms: f64,
}

impl AutoRegion {
    pub fn floor(&self, now_ms: f64) -> Option<bp_detect::Target> {
        self.target.filter(|_| now_ms - self.seen_ms < AUTO_HOLD_MS)
    }
}

const MIN_AUTO_REGION: f64 = 0.3;

#[derive(Default)]
struct DetectClock {
    last_at: Option<Instant>,
    cuts_seen: u64,
}

#[derive(Clone, Debug)]
pub struct TrackState {
    pub active: bool,
    pub state: Phase,
    pub region: Option<Region>,
    pub auto: bool,
    pub detect: DetectSnapshot,
    pub model: ModelSnapshot,
    pub position: f64,
    pub motion: Motion,
    pub ahead_ms: Option<f64>,
    pub fps: f64,
    pub frames: u64,
    pub cuts: u64,
    pub jumps: u64,
    pub drops: u64,
}

#[derive(Default)]
struct TickSamples {
    late_us: VecDeque<u32>,
    work_us: VecDeque<u32>,
    realtime: bool,
    since_write: u32,
}

const SAMPLE_WINDOW: usize = 2000;
const RELAX_AFTER_TICKS: u32 = 50;

fn push_sample(q: &mut VecDeque<u32>, v: u32) {
    if q.len() == SAMPLE_WINDOW {
        q.pop_front();
    }
    q.push_back(v);
}

struct Mixed {
    at: Instant,
    parked_position: [bool; 2],
    frame: Frame,
    driven: [bool; Axis::COUNT],
    multi_frame: Frame,
    multi_driven: [bool; Axis::COUNT],
}

struct History {
    frames: VecDeque<Mixed>,
    parked_position: [bool; 2],
    valid_from: Instant,
    expected_ms: f64,
    lead: f64,
}

const JUMP_MS: f64 = 100.0;
const DELAY_MAX_MS: f64 = 5000.0;

#[derive(Clone, Copy)]
struct Keyed {
    stroke_next: Option<Keyframe>,
    points: [Option<Point>; Axis::COUNT],
}

fn frame_back(history: &VecDeque<Mixed>, now: Instant, delay: Duration) -> Option<&Mixed> {
    history
        .iter()
        .rev()
        .find(|m| now.duration_since(m.at) >= delay)
        .or_else(|| history.front())
}

struct Published {
    values: Frame,
    flags: [u8; Axis::COUNT],
    version: u64,
}

struct Shared {
    clock: Mutex<Clock>,
    seek_generation: AtomicU32,
    playback_ended: AtomicBool,
    browser_tracking: AtomicBool,
    browser_clock: Mutex<Clock>,
    mixer: Mutex<ScriptMixer>,
    outputs: Mutex<Vec<Output>>,
    output_script_modes: Mutex<Vec<(u32, OutputScriptMode)>>,
    history: Mutex<History>,
    scripts: Mutex<Vec<(Axis, Arc<Script>)>>,
    multi_scripts: Mutex<Vec<(Axis, Arc<Script>)>>,
    generated: Mutex<Vec<(Axis, Arc<Script>)>>,
    pool: Mutex<Vec<PoolEntry>>,
    prepared: Mutex<Option<(String, Vec<PoolEntry>)>>,
    variants: Mutex<Vec<(Axis, String)>>,
    published: Mutex<Published>,
    video_size: (AtomicU32, AtomicU32),
    param_sources: Mutex<[ParamSource; Axis::COUNT]>,
    live_params: AtomicBool,
    params_enabled: AtomicBool,
    stop_on_pause: AtomicBool,
    sensation: Mutex<sensation::Sensation>,
    pain: Mutex<bp_devices::pain::Runtime>,
    estim_volume: Mutex<bp_devices::ramp::VolumeSettings>,
    detect_wanted: AtomicBool,
    boxes_wanted: AtomicBool,
    cuts_wanted: AtomicBool,
    scene_cuts: AtomicU64,
    cut_watch: Mutex<Option<(CutDetector, f64)>>,
    param_hold: Mutex<[HoldState; Axis::COUNT]>,
    timeline: Mutex<Timeline>,
    model_timeline: Mutex<Timeline>,
    models: Mutex<[ModelSlot; 2]>,
    motion_wanted: AtomicBool,
    pace: Mutex<f64>,
    box_run: Mutex<Option<bp_model::BoxRun>>,
    hwdec: Mutex<Option<String>>,
    hwdec_setting: Mutex<Option<String>>,
    track_options: Mutex<TrackOptions>,
    lookahead: Mutex<Option<Lookahead>>,
    lookahead_allowed: AtomicBool,
    media_path: Mutex<Option<String>>,
    follow_file: Mutex<Option<String>>,
    follow_fed: AtomicBool,
    load_error: Mutex<Option<String>>,
    load_turn: AtomicU64,
    detector_model: Mutex<Option<DetectorModel>>,
    track_axes: Mutex<TrackAxes>,
    track: Mutex<Option<Track>>,
    detect: Mutex<Option<Detect>>,
    detect_options: Mutex<DetectOptions>,
    detect_clock: Mutex<DetectClock>,
    region: Mutex<RegionState>,
    beat: Arc<Mutex<Beat>>,
    beat_live_installed: AtomicBool,
    hero: Mutex<HeroState>,
    zones: Mutex<ZoneState>,
    zones_detect: AtomicBool,
    generate: Arc<generate::State>,
    draft: Mutex<Vec<(Axis, Arc<Script>)>>,
    range: Arc<range::State>,
    analyser: Mutex<Option<range::Analyser>>,
    intiface: Mutex<Option<IntifaceServer>>,
    remote_driving: AtomicBool,
    tick: Mutex<TickSamples>,
    loaded: AtomicBool,
    following: AtomicBool,
    stop: AtomicBool,
}

pub struct Engine {
    pub player: Player,
    shared: Arc<Shared>,
    tick: Option<JoinHandle<()>>,
    follow: Mutex<Option<Follow>>,
    censor: Mutex<Option<censor::Censor>>,
    matte: Mutex<Option<matte::MatteTrack>>,
    matte_make: Mutex<Option<matte::MatteMake>>,
    censor_track: Mutex<Option<matte::MatteTrack>>,
    estim_audio: EstimAudio,
    hz: u32,
    next_output: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EstimAudioPlan {
    pub media: String,
    pub estim: String,
    pub music: Option<String>,
    pub swap_channels: bool,
}

const HEATMAP_BUCKETS: usize = 240;
const GAP_MIN_MS: f64 = 1000.0;
const CUT_WATCH_GAP_MS: f64 = 1000.0;

impl Engine {
    pub fn new(width: u32, height: u32, opts: EngineOptions) -> Result<Engine, String> {
        let shared = Arc::new(Shared {
            clock: Mutex::new(Clock::new()),
            seek_generation: AtomicU32::new(0),
            playback_ended: AtomicBool::new(false),
            browser_tracking: AtomicBool::new(false),
            browser_clock: Mutex::new(Clock::new()),
            mixer: Mutex::new(ScriptMixer::new()),
            outputs: Mutex::new(Vec::new()),
            output_script_modes: Mutex::new(Vec::new()),
            history: Mutex::new(History { frames: VecDeque::new(), parked_position: [false; 2], valid_from: Instant::now(), expected_ms: 0.0, lead: 0.0 }),
            scripts: Mutex::new(Vec::new()),
            multi_scripts: Mutex::new(Vec::new()),
            generated: Mutex::new(Vec::new()),
            pool: Mutex::new(Vec::new()),
            prepared: Mutex::new(None),
            variants: Mutex::new(Vec::new()),
            published: Mutex::new(Published {
                values: std::array::from_fn(|i| Axis::ALL[i].default_value()),
                flags: [0; Axis::COUNT],
                version: 0,
            }),
            video_size: (AtomicU32::new(0), AtomicU32::new(0)),
            param_sources: Mutex::new(std::array::from_fn(|_| ParamSource::Restim)),
            live_params: AtomicBool::new(false),
            params_enabled: AtomicBool::new(EstimOptions::default().params),
            stop_on_pause: AtomicBool::new(true),
            sensation: Mutex::new(sensation::Sensation::default()),
            pain: Mutex::new(bp_devices::pain::Runtime::default()),
            estim_volume: Mutex::new(bp_devices::ramp::VolumeSettings::default()),
            detect_wanted: AtomicBool::new(false),
            boxes_wanted: AtomicBool::new(false),
            cuts_wanted: AtomicBool::new(false),
            scene_cuts: AtomicU64::new(0),
            cut_watch: Mutex::new(None),
            param_hold: Mutex::new([HoldState::default(); Axis::COUNT]),
            timeline: Mutex::new(Timeline::new()),
            model_timeline: Mutex::new(Timeline::new()),
            models: Mutex::new([ModelSlot::empty(), ModelSlot::empty()]),
            motion_wanted: AtomicBool::new(false),
            pace: Mutex::new(0.5),
            box_run: Mutex::new(None),
            hwdec: Mutex::new(None),
            hwdec_setting: Mutex::new(None),
            track_options: Mutex::new(TrackOptions::default()),
            lookahead: Mutex::new(None),
            lookahead_allowed: AtomicBool::new(false),
            media_path: Mutex::new(None),
            follow_file: Mutex::new(None),
            follow_fed: AtomicBool::new(false),
            load_error: Mutex::new(None),
            load_turn: AtomicU64::new(0),
            detector_model: Mutex::new(None),
            track_axes: Mutex::new(default_track_axes()),
            track: Mutex::new(None),
            detect: Mutex::new(None),
            detect_options: Mutex::new(DetectOptions::default()),
            detect_clock: Mutex::new(DetectClock::default()),
            region: Mutex::new(RegionState {
                source: RegionSource::Centre,
                target: None,
                auto: AutoRegion::default(),
            }),
            beat: Arc::new(Mutex::new(Beat::new())),
            beat_live_installed: AtomicBool::new(false),
            hero: Mutex::new(HeroState::new()),
            zones: Mutex::new(ZoneState::new()),
            zones_detect: AtomicBool::new(false),
            generate: Arc::new(generate::State::new()),
            draft: Mutex::new(Vec::new()),
            range: Arc::new(range::State::new()),
            analyser: Mutex::new(None),
            intiface: Mutex::new(None),
            remote_driving: AtomicBool::new(false),
            tick: Mutex::new(TickSamples::default()),
            loaded: AtomicBool::new(false),
            following: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });

        let sink: bp_player::EventSink = {
            let shared = shared.clone();
            Arc::new(move |e: PlayerEvent| shared.on_player_event(e))
        };
        let player = Player::new(width, height, opts.player, Some(sink))?;

        let estim_audio = {
            let shared = shared.clone();
            EstimAudio::start(Box::new(move |media: &str| {
                let on_media = shared.following.load(Ordering::Relaxed) || shared.media_path.lock().unwrap().as_deref() == Some(media);
                let (ms, running, speed) = {
                    let clock = shared.clock.lock().unwrap();
                    (clock.peek(), clock.running(), clock.speed())
                };
                (ms, running && on_media, speed, shared.sensation.lock().unwrap().level(Instant::now()))
            }))?
        };

        let tick = {
            let shared = shared.clone();
            let (hz, spin) = (opts.hz, opts.spin_us);
            thread::Builder::new()
                .name("bp-tick".into())
                .spawn(move || {
                    deadline::run(hz, spin, &shared.stop, |t| shared.tick(t));
                })
                .map_err(|e| e.to_string())?
        };

        Ok(Engine {
            player,
            shared,
            tick: Some(tick),
            follow: Mutex::new(None),
            censor: Mutex::new(None),
            matte: Mutex::new(None),
            matte_make: Mutex::new(None),
            censor_track: Mutex::new(None),
            estim_audio,
            hz: opts.hz,
            next_output: 1,
        })
    }

    pub fn set_estim_audio_output(&self, options: EstimAudioOptions) {
        self.estim_audio.set_options(options);
    }

    pub fn estim_audio_output(&self) -> EstimAudioOptions {
        self.estim_audio.options()
    }

    pub fn set_estim_audio(&self, plan: Option<EstimAudioPlan>) {
        let own_track = plan.as_ref().filter(|p| p.estim == p.media);
        let swapped = own_track.map(|p| bp_player::AudioOverride { path: p.media.clone(), audio: p.music.clone() });
        self.estim_audio.set_source(plan.map(|p| EstimAudioSource { media: p.media, path: p.estim, swap_channels: p.swap_channels }));
        self.player.set_audio_override(swapped);
    }

    pub fn clear_estim_audio(&self) {
        self.estim_audio.set_source(None);
        self.player.drop_audio_override();
    }

    pub fn estim_audio_devices(&self) -> Result<Vec<AudioDevice>, String> {
        self.estim_audio.devices()
    }

    pub fn estim_audio_status(&self) -> EstimAudioStatus {
        self.estim_audio.status()
    }

    pub fn load(
        &self,
        path: &str,
        start_seconds: Option<f64>,
        variants: &[(Axis, String)],
    ) -> Result<MediaInfo, String> {
        let loader = self.next_load();
        let pool = loader.pool_for(path, None, &[]);
        loader.load(path, start_seconds, pool, variants, None, None)?.ok_or_else(|| "a later load replaced this one".into())
    }

    pub fn load_media(&self, path: &str, start_seconds: Option<f64>) -> Result<(), String> {
        self.loader().load_media(path, start_seconds, None)
    }

    fn sync_lookahead(&self) {
        self.shared.sync_lookahead(|| self.player.hwdec_current());
    }

    pub fn load_scripts(&self, path: &str, variants: &[(Axis, String)]) -> MediaInfo {
        let path = Path::new(path);
        self.loader().apply(path, scan_pool(path), variants)
    }

    pub fn loader(&self) -> ScriptLoader {
        ScriptLoader {
            shared: self.shared.clone(),
            media: self.player.media_loader(),
            follow_scan: None,
            turn: None,
        }
    }

    pub fn next_load(&self) -> ScriptLoader {
        ScriptLoader { turn: Some(self.shared.load_turn.fetch_add(1, Ordering::Relaxed) + 1), ..self.loader() }
    }

    pub fn script_loader(&self, file_id: Option<u32>) -> ScriptLoader {
        let mut loader = self.loader();
        loader.follow_scan = self.follow.lock().unwrap().as_ref().map(|f| f.scan(file_id));
        loader
    }

    pub fn select_variant(&self, axis: Axis, variant: Option<String>) -> Vec<ScriptInfo> {
        {
            let mut v = self.shared.variants.lock().unwrap();
            v.retain(|(a, _)| *a != axis);
            if let Some(name) = variant {
                v.push((axis, name));
            }
        }
        self.shared.apply_selection()
    }

    pub fn unload(&self) -> Result<(), String> {
        self.shared.load_turn.fetch_add(1, Ordering::Relaxed);
        self.clear_estim_audio();
        self.player.stop()?;
        self.shared.set_media_path(None);
        *self.shared.follow_file.lock().unwrap() = None;
        *self.shared.lookahead.lock().unwrap() = None;
        if let Ok(mut a) = self.shared.analyser.try_lock() {
            *a = None;
        }
        self.shared.clear_scripts();
        if !self.shared.following.load(Ordering::Relaxed) {
            let mut clock = self.shared.clock.lock().unwrap();
            clock.report(0.0);
            clock.duration_ms = 0.0;
            clock.snap();
        }
        Ok(())
    }

    pub fn follow(&self, kind: FollowKind, host: &str, port: Option<u16>) -> Result<(), String> {
        let mut slot = self.follow.lock().unwrap();
        if let Some(mut old) = slot.take() {
            old.stop();
        }
        self.clear_estim_audio();
        self.player.pause()?;
        self.shared.following.store(true, Ordering::Relaxed);
        self.shared.release_stroke();
        *self.shared.clock.lock().unwrap() = Clock::new();
        self.shared.mixer.lock().unwrap().resync();
        let sink: FollowSink = {
            let shared = self.shared.clone();
            Arc::new(move |e: FollowEvent| shared.on_follow_event(e))
        };
        *slot = Some(Follow::start(
            kind,
            host,
            port.unwrap_or(kind.default_port()),
            sink,
        ));
        Ok(())
    }

    pub fn follow_file(&self, path: Option<&str>, fed: bool) {
        let was_fed = self.shared.follow_fed.swap(fed, Ordering::Relaxed);
        {
            let mut file = self.shared.follow_file.lock().unwrap();
            if file.as_deref() == path {
                if was_fed != fed {
                    drop(file);
                    self.sync_lookahead();
                }
                return;
            }
            *file = path.map(str::to_owned);
        }
        self.note_hwdec();
        self.sync_lookahead();
    }

    pub fn unfollow(&self) {
        if let Some(mut f) = self.follow.lock().unwrap().take() {
            f.stop();
        }
        self.clear_estim_audio();
        *self.shared.follow_file.lock().unwrap() = None;
        if !self.shared.following.swap(false, Ordering::Relaxed) {
            return;
        }
        let (time_ms, duration_ms, paused, rate) = (
            self.player.time_pos() * 1000.0,
            self.player.duration() * 1000.0,
            self.player.paused(),
            self.player.rate(),
        );
        {
            let mut clock = self.shared.clock.lock().unwrap();
            clock.set_speed(rate);
            clock.report(time_ms);
            clock.duration_ms = duration_ms;
            clock.set_paused(paused);
            clock.set_idle(paused);
            clock.snap();
        }
        self.shared.mixer.lock().unwrap().resync();
        self.note_hwdec();
        self.sync_lookahead();
    }

    pub fn lookahead_frame(&self, frame: FedFrame) {
        if let Some(l) = self.shared.lookahead.lock().unwrap().as_ref() {
            l.feed(frame);
        }
    }

    pub fn follow_state(&self) -> Option<FollowState> {
        self.follow.lock().unwrap().as_ref().map(Follow::state)
    }

    pub fn play(&self, user_initiated: bool) -> Result<(), String> {
        let mut sensation = self.shared.sensation.lock().unwrap();
        if sensation.is_halted() && !user_initiated { return Ok(()); }
        self.player.play()?;
        self.shared.release_stroke();
        if user_initiated { sensation.resume_from_halt(Instant::now()); }
        Ok(())
    }

    pub fn pause(&self) -> Result<(), String> {
        self.player.pause()
    }

    pub fn clear_playback_end(&self) -> Result<(), String> {
        self.player.clear_playback_end()
    }

    pub fn seek(&self, seconds: f64) -> Result<(), String> {
        self.player.seek(seconds.max(0.0))
    }

    pub fn seek_exact(&self, seconds: f64) -> Result<(), String> {
        self.player.seek_exact(seconds.max(0.0))
    }

    pub fn frame_step(&self, forward: bool) -> Result<(), String> {
        self.player.frame_step(forward)
    }

    pub fn set_rate(&self, rate: f64) -> Result<(), String> {
        self.player.set_rate(rate)
    }

    pub fn global_offset_ms(&self) -> f64 {
        self.shared.mixer.lock().unwrap().global_offset_ms
    }

    pub fn set_global_offset_ms(&self, ms: f64) {
        let mut m = self.shared.mixer.lock().unwrap();
        m.set_global_offset(ms);
        m.resync();
    }

    pub fn axis_settings(&self, axis: Axis) -> AxisSettings {
        self.shared.mixer.lock().unwrap().settings(axis).clone()
    }

    pub fn set_axis(&self, axis: Axis, settings: AxisSettings) {
        self.shared
            .mixer
            .lock()
            .unwrap()
            .set_settings(axis, settings);
    }

    pub fn set_live(&self, axis: Axis, value: Option<f64>) {
        self.shared.mixer.lock().unwrap().set_live(axis, value);
    }

    pub fn park_stroke(&self, top: bool) -> bool {
        if self.shared.following.load(Ordering::Relaxed)
            || self.shared.browser_tracking.load(Ordering::Relaxed)
            || self.shared.remote_driving.load(Ordering::Relaxed)
        {
            return false;
        }
        let sensation = self.shared.sensation.lock().unwrap();
        if sensation.level(Instant::now()) < 1.0 { return false; }
        let mut mixer = self.shared.mixer.lock().unwrap();
        if !mixer.settings(Axis::L0).enabled || mixer.is_live(Axis::L0) { return false; }
        let now = Instant::now();
        let mut outputs = self.shared.outputs.lock().unwrap();
        let Some(ready) = outputs.iter_mut().filter_map(|o| o.target_stroke(now)).min() else { return false; };
        let endpoint = if top { StrokeEnd::Top } else { StrokeEnd::Bottom };
        mixer.set_stroke_park(Some(StrokePark { endpoint, ready }));
        true
    }

    pub fn track_start(&self, options: TrackOptions, axes: TrackAxes, lookahead: bool) {
        self.track_stop();
        self.shared.browser_tracking.store(!lookahead, Ordering::Relaxed);
        if !lookahead { self.shared.release_stroke(); }
        self.shared.lookahead_allowed.store(lookahead, Ordering::Relaxed);
        self.shared.beat_live_installed.store(false, Ordering::Relaxed);
        *self.shared.browser_clock.lock().unwrap() = Clock::new();
        self.note_hwdec();
        *self.shared.track_axes.lock().unwrap() = axes;
        self.shared.update_motion_wanted(&axes);
        let options = TrackOptions {
            smoothing_ms: smoothing(&axes),
            ..options
        };
        *self.shared.track_options.lock().unwrap() = options;
        {
            let mut tl = self.shared.timeline.lock().unwrap();
            tl.clear();
            tl.active = true;
            self.shared.model_timeline.lock().unwrap().clear();
        }
        self.sync_lookahead();
        let shared = self.shared.clone();
        let for_frames = self.shared.clone();
        let for_model = self.shared.clone();
        let mut feed: Option<MotionFeed> = None;
        *self.shared.track.lock().unwrap() = Some(Track::start(
            options,
            move |s| {
                shared
                    .timeline
                    .lock()
                    .unwrap()
                    .push_sample(Instant::now(), s.motion);
            },
            move |rgb, w, h, time_ms, cuts| {
                for_frames.offer_to_detector(rgb, w, h, cuts);
                for_frames.hero_frame(rgb, w, h, time_ms);
                for_frames.zone_frame(rgb, w, h, time_ms);
            },
            move |tracker, sample, gray, w, h, time_ms| {
                let shared = &for_model;
                let Some(loaded) = shared.motion_loaded().filter(|_| shared.motion_wanted()) else {
                    feed = None;
                    return;
                };
                if feed.as_ref().is_none_or(|f| !f.same(&loaded)) {
                    feed = Some(MotionFeed::new(loaded, tracker.options(), Cadence::LIVE));
                }
                let f = feed.as_mut().unwrap();
                f.set_options(tracker.options());
                let pace = shared.pace();
                let energy = energies(&shared.track_axes.lock().unwrap());
                let detection = *shared.box_run.lock().unwrap();
                match f.push(
                    gray,
                    w,
                    h,
                    time_ms,
                    tracker,
                    sample,
                    detection.as_ref(),
                    wall_ms(),
                    pace,
                ) {
                    Ok(heads) if !heads.is_empty() => {
                        let now = Instant::now();
                        let n = heads.len();
                        let interval =
                            Duration::from_secs_f64((f.interval_ms() / 1000.0).clamp(0.001, 0.2));
                        let mut tl = shared.model_timeline.lock().unwrap();
                        for (k, h) in heads.iter().enumerate() {
                            let at = now
                                .checked_sub(interval * (n - 1 - k) as u32)
                                .unwrap_or(now);
                            let motion = f.live(h, pace, &energy);
                            tl.push_sample(at, motion);
                        }
                        drop(tl);
                        shared.note_model_run(f.run_ms);
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("bp-core: motion: {e}"),
                }
            },
        ));
        self.shared.mixer.lock().unwrap().resync();
        self.apply_region_source();
        self.shared.apply_selection();
        self.shared.ensure_music();
    }

    fn note_hwdec(&self) {
        *self.shared.hwdec.lock().unwrap() = self.shared.decoder(|| self.player.hwdec_current());
    }

    pub fn set_hwdec(&self, value: &str) -> Result<(), String> {
        self.player.set_hwdec(value)?;
        *self.shared.hwdec_setting.lock().unwrap() = Some(value.to_owned());
        Ok(())
    }

    pub fn set_model(&self, kind: ModelKind, model: Option<AiModel>) {
        if kind == ModelKind::Detector {
            return;
        }
        self.note_hwdec();
        let generation = {
            let mut slots = self.shared.models.lock().unwrap();
            let slot = &mut slots[slot_index(kind)];
            slot.generation += 1;
            slot.loaded = None;
            slot.run_ms = 0.0;
            slot.spec = model.as_ref().map(|m| m.0);
            slot.cache_dir = model.as_ref().and_then(|m| m.3.clone());
            slot.status = if model.is_some() {
                ModelStatus::Loading
            } else {
                ModelStatus::None
            };
            slot.generation
        };
        let Some((_, weights, metadata, cache_dir)) = model else {
            self.shared.after_model(kind);
            return;
        };
        let shared = self.shared.clone();
        std::thread::Builder::new()
            .name("bp-model-load".into())
            .spawn(move || {
                let coreml = cache_dir.as_ref().map(|d| d.join("coreml-cache"));
                let result = bp_model::Loaded::load(&weights, &metadata, coreml.as_deref());
                {
                    let mut slots = shared.models.lock().unwrap();
                    let slot = &mut slots[slot_index(kind)];
                    if slot.generation != generation {
                        return;
                    }
                    match result {
                        Ok(loaded) => {
                            slot.too_slow = kind == ModelKind::Motion
                                && loaded.session.lock().unwrap().too_slow();
                            slot.loaded = Some(Arc::new(loaded));
                            slot.status = ModelStatus::Ready;
                        }
                        Err(e) => slot.status = ModelStatus::Error(e),
                    }
                }
                shared.after_model(kind);
            })
            .ok();
    }

    pub fn model_state(&self, kind: ModelKind) -> ModelSnapshot {
        self.shared.model_snapshot(kind)
    }

    pub fn set_pace(&self, pace: f64) {
        *self.shared.pace.lock().unwrap() = pace.clamp(0.0, 1.0);
        self.note_hwdec();
        self.shared.ensure_music();
    }

    pub fn pace(&self) -> f64 {
        self.shared.pace()
    }

    pub fn beat_load(&self, path: PathBuf) {
        self.note_hwdec();
        self.shared.beat.lock().unwrap().fps = self.player.video_fps();
        let shared = self.shared.clone();
        Beat::load(&self.shared.beat, path, move || {
            shared.apply_selection();
            shared.ensure_music();
        });
    }

    pub fn beat_clear(&self) {
        self.shared.beat_live_installed.store(false, Ordering::Relaxed);
        self.shared.beat.lock().unwrap().clear();
        self.shared.apply_selection();
    }

    pub fn beat_window_begin(&self, reset: bool) -> u32 {
        let token = {
            let mut beat = self.shared.beat.lock().unwrap();
            beat.fps = self.player.video_fps();
            beat.window_begin(reset)
        };
        if reset {
            self.shared.beat_live_installed.store(false, Ordering::Relaxed);
            self.shared.apply_selection();
        }
        token
    }

    pub fn beat_set_window(&self, track: BeatTrack, start_ms: f64, token: u32, continuous: bool) -> bool {
        if !self.shared.beat.lock().unwrap().set_window(track, start_ms, token, continuous) { return false; }
        if continuous { self.shared.refresh_beat_scripts(); } else { self.shared.apply_selection(); }
        true
    }

    pub fn beat_window_error(&self, token: u32, error: String) {
        self.shared.beat.lock().unwrap().window_error(token, error);
    }

    pub fn beat_live_start(&self) {
        self.shared.beat_live_installed.store(false, Ordering::Relaxed);
        self.shared.beat.lock().unwrap().live_start();
        self.shared.apply_selection();
    }

    pub fn beat_live_push(&self, samples: &[f32]) {
        let shared = self.shared.clone();
        Beat::live_push(&self.shared.beat, samples, move || shared.refresh_beat_scripts());
    }

    pub fn set_beat_options(&self, options: BeatOptions) {
        self.shared.beat.lock().unwrap().options = BeatOptions {
            style: BeatStyle::Strokes,
            ..options
        };
        self.shared.apply_selection();
    }

    pub fn beat_state(&self) -> BeatSnapshot {
        self.shared.beat.lock().unwrap().snapshot()
    }

    pub fn set_hero_options(&self, zone: Option<HeroRect>, direction: HeroDirection) {
        self.shared
            .hero
            .lock()
            .unwrap()
            .set_options(zone, direction);
        self.shared.apply_selection();
    }

    pub fn set_hero_music(&self, options: HeroMusicOptions) {
        self.shared.hero.lock().unwrap().music = options;
    }

    pub fn effect_speed(&self) -> f64 {
        if !self.shared.timeline.lock().unwrap().active || self.shared.following.load(Ordering::Relaxed) {
            return 1.0;
        }
        let mut clock = self.shared.clock.lock().unwrap();
        if !clock.running() {
            return 1.0;
        }
        let time = clock.now();
        drop(clock);
        let music = self.shared.track_axes.lock().unwrap().iter().any(|a| a.source == TrackSource::AiMusic);
        let hit = music.then(|| self.shared.hero.lock().unwrap().music_at(time)).flatten().map(|(s, r)| (s, r.playback_speed));
        let zone = self.shared.zones.lock().unwrap().active_at(time).map(|(s, _, o)| (s, o.playback_speed));
        match (hit, zone) {
            (Some(h), Some(z)) => if z.0 >= h.0 { z.1 } else { h.1 },
            (h, z) => h.or(z).map_or(1.0, |e| e.1),
        }
    }

    pub fn set_zones(&self, enabled: bool, zones: Vec<Zone>) {
        let mut z = self.shared.zones.lock().unwrap();
        z.set(enabled, zones);
        self.shared.zones_detect.store(z.wants_detector(), Ordering::Relaxed);
    }

    pub fn zone_state(&self) -> Vec<ZoneMatch> {
        let time = self.shared.clock.lock().unwrap().now();
        self.shared.zones.lock().unwrap().snapshot(time)
    }

    pub fn set_hero_colour(&self, axis: Option<Axis>, bucket: usize, rule: ColourRule) {
        if bucket < HERO_BUCKETS {
            self.shared
                .hero
                .lock()
                .unwrap()
                .set_colour(axis, bucket, rule);
            self.shared.apply_selection();
        }
    }

    pub fn clear_hero_axis_colours(&self, axis: Axis) {
        self.shared.hero.lock().unwrap().clear_axis_colours(axis);
        self.shared.apply_selection();
    }

    pub fn hero_state(&self) -> HeroSnapshot {
        self.shared.hero.lock().unwrap().snapshot()
    }

    pub fn set_detector(&self, model: Option<DetectorModel>) {
        *self.shared.detector_model.lock().unwrap() = model.clone();
        let mut detect = self.shared.detect.lock().unwrap();
        if detect.is_none() {
            let shared = self.shared.clone();
            *detect = Some(Detect::start(move |v| shared.on_detected(v)));
        }
        detect.as_ref().unwrap().load(model);
        *self.shared.detect_clock.lock().unwrap() = DetectClock::default();
    }

    pub fn detect_state(&self) -> DetectSnapshot {
        match self.shared.detect.lock().unwrap().as_ref() {
            Some(d) => d.snapshot(),
            None => DetectSnapshot::empty(),
        }
    }

    pub fn wants_frames(&self) -> bool {
        self.shared.detect_wanted.load(Ordering::Relaxed)
            || self.shared.boxes_wanted.load(Ordering::Relaxed)
    }

    pub fn set_censor(&self, setup: Option<(CensorModels, Vec<DetectKind>)>) {
        let mut current = self.censor.lock().unwrap();
        match (setup, current.as_mut()) {
            (None, _) => {
                self.player.set_frame_tap(None);
                *current = None;
            }
            (Some((models, kinds)), Some(c)) => {
                c.set_models(models);
                c.set_kinds(kinds);
            }
            (Some((models, kinds)), None) => {
                let c = censor::Censor::start(models, kinds, self.player.redraw());
                self.player.set_frame_tap(Some(c.tap(self.player.bgra())));
                *current = Some(c);
            }
        }
    }

    pub fn censor_run(&self, mask_version: u64) -> Option<CensorRun> {
        self.censor.lock().unwrap().as_ref().map(|c| c.run(mask_version))
    }

    pub fn matte_start(&self, setup: MatteSetup) {
        let mut slot = self.matte.lock().unwrap();
        if slot.as_ref().is_some_and(|m| m.setup == setup) {
            return;
        }
        *slot = None;
        let hwdec = Some(self.player.hwdec_current()).filter(|h| !h.is_empty());
        let track = matte::MatteTrack::start(self.shared.clone(), setup, hwdec);
        self.player.vr_matte(Some(track.source()));
        *slot = Some(track);
    }

    pub fn censor_track(&self, setup: Option<MatteSetup>, look: Option<VrCensor>) {
        let mut slot = self.censor_track.lock().unwrap();
        let setup = setup.filter(|_| look.is_some());
        if slot.as_ref().map(|m| &m.setup) != setup.as_ref() {
            *slot = None;
            let hwdec = Some(self.player.hwdec_current()).filter(|h| !h.is_empty());
            *slot = setup.map(|s| matte::MatteTrack::start(self.shared.clone(), s, hwdec));
        }
        self.player.vr_censor(look, slot.as_ref().map(|t| t.source()));
    }

    pub fn censor_track_status(&self) -> Option<MatteStatus> {
        self.censor_track.lock().unwrap().as_ref().map(|m| m.status())
    }

    pub fn matte_stop(&self) {
        self.player.vr_matte(None);
        *self.matte.lock().unwrap() = None;
    }

    pub fn matte_status(&self) -> Option<MatteStatus> {
        self.matte.lock().unwrap().as_ref().map(|m| m.status())
    }

    pub fn matte_grid(&self) -> Option<(u64, Arc<Matte>)> {
        self.matte.lock().unwrap().as_ref()?.grid()
    }

    pub fn matte_make(&self, setup: MatteSetup) {
        let mut slot = self.matte_make.lock().unwrap();
        if slot.as_ref().is_some_and(|m| m.setup == setup && m.going()) {
            return;
        }
        *slot = None;
        let hwdec = Some(self.player.hwdec_current()).filter(|h| !h.is_empty());
        *slot = Some(matte::MatteMake::start(setup, hwdec));
    }

    pub fn matte_make_stop(&self) {
        *self.matte_make.lock().unwrap() = None;
    }

    pub fn matte_make_status(&self) -> Option<MatteMakeStatus> {
        self.matte_make.lock().unwrap().as_ref().map(|m| m.status())
    }

    pub fn frame_serial(&self) -> u64 {
        self.player.frame_serial()
    }

    pub fn set_boxes_wanted(&self, wanted: bool) {
        self.shared.boxes_wanted.store(wanted, Ordering::Relaxed);
    }

    pub fn detect_boxes(&self, kinds: &[DetectKind]) -> (u64, Vec<Found>) {
        match self.shared.detect.lock().unwrap().as_ref() {
            Some(d) => {
                let s = d.snapshot();
                (s.runs, s.boxes_of(kinds))
            }
            None => (0, Vec::new()),
        }
    }

    pub fn wants_cuts(&self) -> bool {
        self.shared.cuts_wanted.load(Ordering::Relaxed)
    }

    pub fn param_hold(&self, axis: Axis) -> Option<(f64, f64)> {
        self.shared.param_hold.lock().unwrap()[axis.index()].held
    }

    pub fn set_detect_options(&self, options: DetectOptions) {
        *self.shared.detect_options.lock().unwrap() = options;
    }

    pub fn set_track_region_source(&self, source: RegionSource) {
        self.shared.region.lock().unwrap().source = source;
        self.apply_region_source();
    }

    pub fn track_region_source(&self) -> RegionSource {
        self.shared.region.lock().unwrap().source
    }

    pub fn set_detect_target(&self, target: Option<DetectKind>) {
        {
            let mut r = self.shared.region.lock().unwrap();
            if r.target == target {
                return;
            }
            r.target = target;
            r.auto = AutoRegion::default();
        }
        *self.shared.detect_clock.lock().unwrap() = DetectClock::default();
        self.apply_region_source();
    }

    fn apply_region_source(&self) {
        let region = {
            let r = self.shared.region.lock().unwrap();
            match r.source {
                RegionSource::Auto => r.auto.region,
                RegionSource::Centre => None,
                RegionSource::Pick(p) => Some(p),
            }
        };
        if let Some(t) = self.shared.track.lock().unwrap().as_ref() {
            t.tracker.lock().unwrap().set_region(region);
        }
    }

    pub fn track_stop(&self) {
        self.shared.browser_tracking.store(false, Ordering::Relaxed);
        self.shared.lookahead_allowed.store(false, Ordering::Relaxed);
        {
            let mut hero = self.shared.hero.lock().unwrap();
            hero.music = HeroMusicOptions::default();
            hero.reset_hits();
        }
        if let Some(t) = self
            .shared
            .track
            .lock()
            .unwrap()
            .as_mut()
            .filter(|t| t.active)
        {
            t.stop();
        }
        self.sync_lookahead();
        self.shared.model_timeline.lock().unwrap().clear();
        let mut tl = self.shared.timeline.lock().unwrap();
        if !tl.active {
            return;
        }
        tl.active = false;
        tl.clear();
        drop(tl);
        let mut mixer = self.shared.mixer.lock().unwrap();
        for axis in Axis::ALL
            .into_iter()
            .filter(|a| track_component(*a).is_some())
        {
            mixer.set_external(axis, None);
        }
        drop(mixer);
        self.shared.apply_selection();
    }

    pub fn set_track_axes(&self, axes: TrackAxes) {
        let changed = {
            let mut current = self.shared.track_axes.lock().unwrap();
            let generated = |s: TrackSource| s.generated();
            let beat_changed = Axis::ALL.iter().any(|a| {
                generated(current[a.index()].source) != generated(axes[a.index()].source)
                    || (generated(axes[a.index()].source) && current[a.index()] != axes[a.index()])
            });
            *current = axes;
            beat_changed
        };
        self.shared.update_motion_wanted(&axes);
        let options = {
            let mut o = self.shared.track_options.lock().unwrap();
            o.smoothing_ms = smoothing(&axes);
            *o
        };
        if let Some(t) = self.shared.track.lock().unwrap().as_ref() {
            t.tracker.lock().unwrap().set_options(options);
        }
        if changed {
            self.shared.apply_selection();
        }
        self.note_hwdec();
        self.sync_lookahead();
        self.shared.ensure_music();
    }

    pub fn track_axes(&self) -> TrackAxes {
        *self.shared.track_axes.lock().unwrap()
    }

    pub fn track_playback(&self, media_ms: f64, playing: bool, rate: f64) {
        if !self.shared.browser_tracking.load(Ordering::Relaxed) {
            return;
        }
        let mut clock = self.shared.browser_clock.lock().unwrap();
        clock.set_paused(!playing);
        clock.set_idle(!playing);
        clock.set_speed(rate);
        clock.report(media_ms);
    }

    pub fn track_frame(&self, bytes: &[u8], channels: u32, width: u32, height: u32, time_ms: f64) {
        if self.shared.browser_tracking.load(Ordering::Relaxed) {
            self.shared.browser_clock.lock().unwrap().report(time_ms);
        }
        if let Some(t) = self
            .shared
            .track
            .lock()
            .unwrap()
            .as_ref()
            .filter(|t| t.active)
        {
            t.mailbox.put(
                bytes,
                channels as usize,
                width as usize,
                height as usize,
                time_ms,
            );
            return;
        }
        if channels == 3 && self.wants_frames() {
            let cuts = self.shared.detect_clock.lock().unwrap().cuts_seen;
            self.shared
                .offer_to_detector(bytes, width as usize, height as usize, cuts);
            self.shared
                .watch_cuts(bytes, width as usize, height as usize, time_ms);
        }
    }

    pub fn set_track_region(&self, region: Option<Region>) {
        self.set_track_region_source(match region {
            Some(r) => RegionSource::Pick(r),
            None => RegionSource::Centre,
        });
    }

    pub fn set_track_options(&self, options: TrackOptions) {
        let smoothing_ms = smoothing(&self.shared.track_axes.lock().unwrap());
        let options = TrackOptions {
            smoothing_ms,
            ..options
        };
        let flourishes_changed = {
            let mut current = self.shared.track_options.lock().unwrap();
            let changed = current.flourishes != options.flourishes;
            *current = options;
            changed
        };
        if let Some(t) = self.shared.track.lock().unwrap().as_ref() {
            t.tracker.lock().unwrap().set_options(options);
        }
        if flourishes_changed {
            self.shared.apply_selection();
        }
    }

    pub fn track_state(&self) -> TrackState {
        let (active, fps) = {
            let tl = self.shared.timeline.lock().unwrap();
            (tl.active, tl.fps())
        };
        let ahead_ms = {
            let pos = self.shared.clock.lock().unwrap().peek();
            self.shared
                .lookahead
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|l| l.ahead_of(pos))
        };
        let auto = self.shared.region.lock().unwrap().source == RegionSource::Auto;
        let detect = self.detect_state();
        let model = self.shared.model_snapshot(ModelKind::Motion);
        let track = self.shared.track.lock().unwrap();
        let Some(t) = track.as_ref() else {
            return TrackState {
                active: false,
                state: Phase::Idle,
                region: None,
                auto,
                detect,
                model,
                position: 0.5,
                motion: [0.5; Component::COUNT],
                ahead_ms,
                fps: 0.0,
                frames: 0,
                cuts: 0,
                jumps: 0,
                drops: 0,
            };
        };
        let tracker = t.tracker.lock().unwrap();
        TrackState {
            active,
            state: tracker.phase(),
            region: tracker.region(),
            auto,
            detect,
            model,
            position: tracker.position(),
            motion: tracker.motion(),
            ahead_ms,
            fps,
            frames: tracker.frames(),
            cuts: tracker.cuts(),
            jumps: tracker.jumps(),
            drops: tracker.drops(),
        }
    }

    pub fn generate(&self) -> Result<Generation, String> {
        let path = self
            .shared
            .media_path
            .lock()
            .unwrap()
            .clone()
            .filter(|p| is_local(p))
            .ok_or("only a local file can be run through")?;
        if self.shared.generate.busy() {
            return Err("a run is already on".into());
        }
        let axes = self.shared.track_axes.lock().unwrap();
        if !Axis::ALL.iter().any(|a| {
            !matches!(
                axes[a.index()].source,
                TrackSource::Off | TrackSource::Faptap
            ) && (!axes[a.index()].source.on_frames() || track_component(*a).is_some())
        }) {
            return Err("no axis is on the tracking table".into());
        }
        drop(axes);
        self.note_hwdec();
        let hwdec = Some(self.player.hwdec_current()).filter(|h| !h.is_empty());
        Ok(Generation::new(
            self.shared.clone(),
            self.shared.generate.clone(),
            path,
            hwdec,
        ))
    }

    pub fn generate_progress(&self) -> GenerateProgress {
        self.shared.generate.progress.lock().unwrap().clone()
    }

    pub fn generate_cancel(&self) {
        self.shared.generate.cancel.store(true, Ordering::Relaxed);
    }

    pub fn set_generated(&self, scripts: Vec<(Axis, Script)>) {
        *self.shared.generated.lock().unwrap() = scripts
            .into_iter()
            .map(|(axis, script)| (axis, Arc::new(script)))
            .collect();
        let media = self.shared.hosted_media();
        let hosted = self.shared.hosted_scripts();
        for o in self.shared.outputs.lock().unwrap().iter_mut() {
            o.set_scripts(&hosted, &media);
        }
    }

    pub fn set_draft(&self, axis: Axis, script: Option<Script>) {
        let script = script.map(Arc::new);
        {
            let mut d = self.shared.draft.lock().unwrap();
            d.retain(|(a, _)| *a != axis);
            if let Some(s) = &script {
                d.push((axis, s.clone()));
            }
        }
        let file = self
            .shared
            .scripts
            .lock()
            .unwrap()
            .iter()
            .find(|(a, _)| *a == axis)
            .map(|(_, s)| s.clone());
        let multi_file = self.shared.multi_scripts.lock().unwrap().iter()
            .find(|(a, _)| *a == axis).map(|(_, s)| s.clone()).or_else(|| file.clone());
        self.shared
            .mixer
            .lock()
            .unwrap()
            .set_script_pair_live(axis, script.clone().or(file), script.or(multi_file));
    }

    pub fn clear_draft(&self) {
        self.shared.draft.lock().unwrap().clear();
        let scripts = self.shared.scripts.lock().unwrap().clone();
        self.shared.set_scripts(scripts);
    }

    pub fn push_draft_hosted(&self) {
        let scripts = self.shared.scripts.lock().unwrap().clone();
        let with_draft = overlay(&scripts, &self.shared.draft.lock().unwrap());
        let hosted = overlay(&with_draft, &self.shared.generated.lock().unwrap());
        let media = self.shared.hosted_media();
        for o in self.shared.outputs.lock().unwrap().iter_mut() {
            o.set_scripts(&hosted, &media);
        }
    }

    pub fn range_analyser(&self) -> Result<RangeAnalyser, String> {
        let local = self
            .shared
            .media_path
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(is_local);
        if !local {
            return Err("only a local file can be analysed".into());
        }
        if self.shared.range.busy() {
            return Err("a range analysis is already on".into());
        }
        self.shared.range.cancel.store(false, Ordering::Relaxed);
        self.shared.range.progress.lock().unwrap().status = RangeStatus::Running;
        let hwdec = Some(self.player.hwdec_current()).filter(|h| !h.is_empty());
        Ok(RangeAnalyser::new(self.shared.clone(), hwdec))
    }

    pub fn range_progress(&self) -> RangeProgress {
        self.shared.range.progress.lock().unwrap().clone()
    }

    pub fn range_cancel(&self) {
        self.shared.range.cancel.store(true, Ordering::Relaxed);
    }

    pub fn range_close(&self) {
        if let Ok(mut a) = self.shared.analyser.try_lock() {
            *a = None;
        }
    }

    pub fn track_trace(&self) -> Vec<Sample> {
        match self.shared.track.lock().unwrap().as_ref() {
            Some(t) => t.tracker.lock().unwrap().trace().to_vec(),
            None => Vec::new(),
        }
    }

    pub fn track_samples(&self, since_ms: f64) -> Vec<Sample> {
        let l0 = self.shared.track_axes.lock().unwrap()[Axis::L0.index()];
        match self.shared.track.lock().unwrap().as_ref() {
            Some(t) => t
                .tracker
                .lock()
                .unwrap()
                .samples_since(since_ms)
                .iter()
                .map(|s| Sample {
                    pos: l0.map(s.pos),
                    ..*s
                })
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn connect(&mut self, transport: Transport, profile: Profile) -> u32 {
        let id = self.next_output;
        self.next_output += 1;
        let mut output = Output::new(id, transport, profile);
        let media = self.shared.hosted_media();
        output.set_scripts(&self.shared.hosted_scripts(), &media);
        self.shared.outputs.lock().unwrap().push(output);
        self.shared.update_expand();
        self.shared.mixer.lock().unwrap().resync();
        id
    }

    pub fn disconnect(&self, id: u32) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        let Some(i) = outputs.iter().position(|o| o.id == id) else {
            return false;
        };
        outputs.remove(i).disconnect();
        drop(outputs);
        self.shared.output_script_modes.lock().unwrap().retain(|(output, _)| *output != id);
        self.shared.update_expand();
        true
    }

    pub fn set_output_profile(&self, id: u32, profile: Profile) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        let Some(o) = outputs.iter_mut().find(|o| o.id == id) else {
            return false;
        };
        o.set_profile(profile);
        drop(outputs);
        self.shared.update_expand();
        true
    }

    pub fn set_output_script_mode(&self, id: u32, mode: OutputScriptMode) -> bool {
        if !self.shared.outputs.lock().unwrap().iter().any(|o| o.id == id) {
            return false;
        }
        let mut modes = self.shared.output_script_modes.lock().unwrap();
        modes.retain(|(output, _)| *output != id);
        if mode != OutputScriptMode::Auto {
            modes.push((id, mode));
        }
        true
    }

    pub fn take_inputs(&self) -> Vec<DeviceInput> {
        let mut out = Vec::new();
        for o in self.shared.outputs.lock().unwrap().iter_mut() {
            out.extend(
                o.take_inputs()
                    .into_iter()
                    .map(|name| DeviceInput { output: o.id, name }),
            );
        }
        out
    }

    pub fn device_slider(&self) -> Option<f64> {
        self.shared
            .outputs
            .lock()
            .unwrap()
            .iter()
            .find_map(|o| o.slider())
    }

    pub fn stop_sensation(&self, seconds: f64) -> bool {
        self.shared.update_sensation(|s, now| s.stop(seconds, now))
    }

    pub fn start_sensation(&self) {
        self.shared.update_sensation(sensation::Sensation::start);
    }

    pub fn reset_sensation(&self) {
        self.shared.update_sensation(|s, _| s.reset());
    }

    pub fn resume_sensation(&self) {
        self.shared.update_sensation(sensation::Sensation::resume_from_halt);
    }

    pub fn hold_sensation(&self, held: bool) {
        self.shared.update_sensation(|s, now| s.hold(held, now));
    }

    pub fn halt_sensation(&self) {
        self.shared.update_sensation(|s, _| s.halt());
        self.shared.pain.lock().unwrap().stop();
        let _ = self.player.pause();
    }

    pub fn apply_pain(&self, profile: bp_devices::pain::Profile, intensity: f64, seconds: f64, testing: bool) -> bool {
        if !self.shared.outputs.lock().unwrap().iter().any(|o| o.profile == Profile::Restim && o.connected()) { return false; }
        self.shared.pain.lock().unwrap().start(profile, intensity, seconds, testing, Instant::now())
    }

    pub fn stop_pain(&self) { self.shared.pain.lock().unwrap().stop(); }

    pub fn pain_state(&self) -> Option<bp_devices::pain::State> { self.shared.pain.lock().unwrap().state(Instant::now()) }

    pub fn set_output_session_scale(&self, id: u32, scale: f64) -> bool {
        if !scale.is_finite() || !(0.0..=1.0).contains(&scale) { return false; }
        let mut outputs = self.shared.outputs.lock().unwrap();
        let Some(output) = outputs.iter_mut().find(|o| o.id == id) else { return false; };
        if matches!(output.transport, bp_devices::Transport::Howl { .. }) && scale != 0.0 && scale != 1.0 { return false; }
        output.session_scale = scale;
        true
    }

    pub fn set_output_clamp(&self, id: u32, axis: Axis, clamp: AxisClamp) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        match outputs.iter_mut().find(|o| o.id == id) {
            Some(o) => {
                o.clamps[axis.index()] = clamp;
                true
            }
            None => false,
        }
    }

    pub fn set_output_vibration(&self, id: u32, vibration: Option<Vibration>) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .is_some_and(|o| o.set_vibration(vibration))
    }

    pub fn set_output_interval(&self, id: u32, interval: Interval) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .is_some_and(|o| o.set_interval(interval))
    }

    pub fn set_output_delay(&self, id: u32, ms: f64) -> bool {
        if !ms.is_finite() {
            return false;
        }
        let ms = ms.clamp(-DELAY_MAX_MS, DELAY_MAX_MS);
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .is_some_and(|o| o.set_delay(ms))
    }

    pub fn set_output_feature_axis(&self, id: u32, feature: u32, axis: Option<Axis>) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .is_some_and(|o| o.set_feature_axis(feature, axis))
    }

    pub fn set_output_feature_level(&self, id: u32, feature: u32, level: Option<bp_devices::LevelMap>) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .is_some_and(|o| o.set_feature_level(feature, level))
    }

    pub fn set_stop_on_pause(&self, on: bool) {
        self.shared.stop_on_pause.store(on, Ordering::Relaxed);
    }

    pub fn stop_on_pause(&self) -> bool {
        self.shared.stop_on_pause.load(Ordering::Relaxed)
    }

    pub fn set_coyote_strength(&self, id: u32, a: u8, b: u8) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .is_some_and(|o| o.set_strength(a, b))
    }

    pub fn set_openshock_trigger(&self, id: u32, trigger: OpenShockTrigger) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .is_some_and(|o| o.set_openshock_trigger(trigger))
    }

    pub fn output_clamps(&self, id: u32) -> Option<[AxisClamp; Axis::COUNT]> {
        self.shared
            .outputs
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.id == id)
            .map(|o| o.clamps)
    }

    pub fn set_output_ramp(&self, id: u32, config: RampConfig) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .map(|o| o.ramp.set_config(config))
            .is_some()
    }

    pub fn restart_output_ramp(&self, id: u32) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .map(|o| o.ramp.restart())
            .is_some()
    }

    pub fn test_output(&self, id: u32) -> bool {
        let mut outputs = self.shared.outputs.lock().unwrap();
        outputs
            .iter_mut()
            .find(|o| o.id == id)
            .is_some_and(Output::test)
    }

    pub fn output_ramp(&self, id: u32) -> Option<RampConfig> {
        self.shared
            .outputs
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.id == id)
            .map(|o| o.ramp.config())
    }

    pub fn start_intiface(&self, port: u16) -> Result<(), String> {
        let mut slot = self.shared.intiface.lock().unwrap();
        if slot.as_ref().is_some_and(|s| s.port() == port) {
            return Ok(());
        }
        *slot = None;
        *slot = Some(IntifaceServer::start(port)?);
        Ok(())
    }

    pub fn stop_intiface(&self) {
        *self.shared.intiface.lock().unwrap() = None;
    }

    pub fn intiface_status(&self) -> Option<IntifaceStatus> {
        self.shared
            .intiface
            .lock()
            .unwrap()
            .as_ref()
            .map(IntifaceServer::status)
    }

    pub fn set_param_source(&self, axis: Axis, source: ParamSource) -> bool {
        if axis.kind() != Kind::EstimParam {
            return false;
        }
        self.shared.param_sources.lock().unwrap()[axis.index()] = source;
        self.shared.param_hold.lock().unwrap()[axis.index()] = HoldState::default();
        self.shared.apply_param_sources();
        true
    }

    pub fn param_source(&self, axis: Axis) -> ParamSource {
        self.shared.param_sources.lock().unwrap()[axis.index()].clone()
    }

    pub fn set_estim(&self, options: EstimOptions) {
        *self.shared.estim_volume.lock().unwrap() = bp_devices::ramp::VolumeSettings {
            min: options.volume_floor,
            max: options.volume_max,
            boost: options.volume_boost,
        }.validated();
        self.shared
            .mixer
            .lock()
            .unwrap()
            .set_electrode_contrast(options.contrast);
        self.shared
            .params_enabled
            .store(options.params, Ordering::Relaxed);
        self.shared.apply_param_sources();
    }

    pub fn estim(&self) -> EstimOptions {
        let volume = *self.shared.estim_volume.lock().unwrap();
        EstimOptions {
            contrast: self.shared.mixer.lock().unwrap().electrode_contrast(),
            volume_floor: volume.min,
            volume_max: volume.max,
            volume_boost: volume.boost,
            params: self.shared.params_enabled.load(Ordering::Relaxed),
        }
    }

    pub fn state(&self) -> EngineState {
        let (time_ms, duration_ms, paused, rate, seek_generation, playback_ended) = {
            let clock = self.shared.clock.lock().unwrap();
            (
                clock.peek(),
                clock.duration_ms,
                clock.paused(),
                clock.speed(),
                self.shared.seek_generation.load(Ordering::Relaxed),
                self.shared.playback_ended.load(Ordering::Relaxed),
            )
        };
        let (axis_values, axis_flags, flags_version) = {
            let p = self.shared.published.lock().unwrap();
            (p.values, p.flags, p.version)
        };
        let outputs = self
            .shared
            .outputs
            .lock()
            .unwrap()
            .iter()
            .map(Output::snapshot)
            .collect();
        let (video_width, video_height) = self.video_size();
        EngineState {
            time_ms,
            seek_generation,
            playback_ended,
            duration_ms,
            paused,
            rate,
            loaded: self.shared.loaded.load(Ordering::Relaxed),
            following: self.shared.following.load(Ordering::Relaxed),
            video_width,
            video_height,
            axis_values,
            axis_flags,
            flags_version,
            outputs,
            error: self.shared.load_error.lock().unwrap().clone(),
        }
    }

    pub fn video_size(&self) -> (u32, u32) {
        (
            self.shared.video_size.0.load(Ordering::Relaxed),
            self.shared.video_size.1.load(Ordering::Relaxed),
        )
    }

    pub fn set_presenting(&self, on: bool) -> Result<(), String> {
        self.player.set_presenting(on)
    }

    pub fn tick_stats(&self) -> TickStats {
        let t = self.shared.tick.lock().unwrap();
        TickStats {
            hz: self.hz,
            realtime: t.realtime,
            late: percentiles(&t.late_us),
            work: percentiles(&t.work_us),
        }
    }

    pub fn output_stats(&self, id: u32) -> Option<OutputStats> {
        self.shared
            .outputs
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.id == id)
            .map(Output::stats)
    }

    pub fn close(&mut self) {
        if let Some(mut f) = self.follow.lock().unwrap().take() {
            f.stop();
        }
        if let Some(mut t) = self.shared.track.lock().unwrap().take() {
            t.stop();
        }
        self.matte_stop();
        self.matte_make_stop();
        self.censor_track(None, None);
        self.estim_audio.close();
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.tick.take() {
            let _ = t.join();
        }
        for o in self.shared.outputs.lock().unwrap().drain(..) {
            o.disconnect();
        }
        self.shared.output_script_modes.lock().unwrap().clear();
        self.player.close();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Clone)]
pub struct ScriptLoader {
    shared: Arc<Shared>,
    media: bp_player::MediaLoader,
    follow_scan: Option<follow::FollowScan>,
    turn: Option<u64>,
}

impl ScriptLoader {
    pub fn wait_started(&self) -> Result<(), String> {
        self.media.startup().wait()
    }

    pub fn prepare(&self, path: &str, scripts_path: Option<&str>, folders: &[String]) {
        let pool = scan_pool_with_folders(Path::new(scripts_path.unwrap_or(path)), folders);
        let key = format!("{path:?}:{scripts_path:?}:{folders:?}");
        *self.shared.prepared.lock().unwrap() = Some((key, pool));
    }

    pub fn pool_for(&self, path: &str, scripts_path: Option<&str>, folders: &[String]) -> Vec<PoolEntry> {
        let key = format!("{path:?}:{scripts_path:?}:{folders:?}");
        let mut prepared = self.shared.prepared.lock().unwrap();
        match prepared.take() {
            Some((p, pool)) if p == key => pool,
            other => {
                *prepared = other;
                drop(prepared);
                scan_pool_with_folders(Path::new(scripts_path.unwrap_or(path)), folders)
            }
        }
    }

    pub fn load(
        &self,
        path: &str,
        start_seconds: Option<f64>,
        pool: Vec<PoolEntry>,
        variants: &[(Axis, String)],
        remote: Option<&str>,
        end_seconds: Option<f64>,
    ) -> Result<Option<MediaInfo>, String> {
        if self.turn.is_some_and(|turn| turn != self.shared.load_turn.load(Ordering::Relaxed)) {
            return Ok(None);
        }
        self.load_media_range(path, start_seconds, remote, end_seconds)?;
        Ok(Some(self.apply(Path::new(path), pool, variants)))
    }

    pub fn load_media(
        &self,
        path: &str,
        start_seconds: Option<f64>,
        remote: Option<&str>,
    ) -> Result<(), String> {
        self.load_media_range(path, start_seconds, remote, None)
    }

    fn load_media_range(&self, path: &str, start_seconds: Option<f64>, remote: Option<&str>, end_seconds: Option<f64>) -> Result<(), String> {
        *self.shared.load_error.lock().unwrap() = None;
        self.media.load_range(path, start_seconds, remote, end_seconds)?;
        self.shared.set_media_path(Some(path.to_string()));
        self.shared.sync_lookahead(|| self.media.hwdec_current());
        self.shared
            .preset_clock(start_seconds.unwrap_or(0.0) * 1000.0);
        Ok(())
    }

    pub fn apply_current(&self, path: &Path, pool: Vec<PoolEntry>, variants: &[(Axis, String)]) -> Option<MediaInfo> {
        let install = || self.apply(path, pool, variants);
        match &self.follow_scan {
            Some(scan) => scan.install(install),
            None => Some(install()),
        }
    }

    pub fn apply(
        &self,
        path: &Path,
        pool: Vec<PoolEntry>,
        variants: &[(Axis, String)],
    ) -> MediaInfo {
        *self.shared.pool.lock().unwrap() = pool;
        *self.shared.variants.lock().unwrap() = variants.to_vec();
        self.shared.generated.lock().unwrap().clear();
        self.shared.draft.lock().unwrap().clear();
        *self.shared.param_hold.lock().unwrap() = [HoldState::default(); Axis::COUNT];
        *self.shared.cut_watch.lock().unwrap() = None;
        self.shared.loaded.store(true, Ordering::Relaxed);
        MediaInfo {
            path: path.to_path_buf(),
            scripts: self.shared.apply_selection(),
        }
    }
}

impl Shared {
    fn update_sensation<T>(&self, update: impl FnOnce(&mut sensation::Sensation, Instant) -> T) -> T {
        let mut sensation = self.sensation.lock().unwrap();
        let now = Instant::now();
        let result = update(&mut sensation, now);
        if sensation.level(now) == 0.0 { self.release_stroke(); }
        result
    }

    fn release_stroke(&self) {
        self.mixer.lock().unwrap().set_stroke_park(None);
    }

    fn set_media_path(&self, path: Option<String>) {
        self.release_stroke();
        *self.media_path.lock().unwrap() = path;
        self.beat.lock().unwrap().clear();
        self.beat_live_installed.store(false, Ordering::Relaxed);
    }

    fn pace(&self) -> f64 {
        *self.pace.lock().unwrap()
    }

    fn motion_wanted(&self) -> bool {
        self.motion_wanted.load(Ordering::Relaxed)
    }

    fn update_motion_wanted(&self, axes: &TrackAxes) {
        let wanted = Axis::ALL.iter().any(|a| {
            axes[a.index()].source == TrackSource::AiMotion && track_component(*a).is_some()
        });
        self.motion_wanted.store(wanted, Ordering::Relaxed);
    }

    fn motion_loaded(&self) -> Option<Arc<bp_model::Loaded>> {
        let slots = self.models.lock().unwrap();
        let slot = &slots[slot_index(ModelKind::Motion)];
        if slot.too_slow {
            return None;
        }
        slot.loaded.clone()
    }

    fn music_loaded(&self) -> Option<(Arc<bp_model::Loaded>, Option<PathBuf>)> {
        let slots = self.models.lock().unwrap();
        let slot = &slots[slot_index(ModelKind::Music)];
        slot.loaded.clone().map(|l| (l, slot.cache_dir.clone()))
    }

    fn note_model_run(&self, run_ms: f64) {
        self.models.lock().unwrap()[slot_index(ModelKind::Motion)].run_ms = run_ms;
    }

    fn model_snapshot(&self, kind: ModelKind) -> ModelSnapshot {
        let slots = self.models.lock().unwrap();
        let slot = &slots[slot_index(kind)];
        let session = slot.loaded.as_ref().map(|l| l.session.lock().unwrap());
        ModelSnapshot {
            kind,
            status: slot.status.clone(),
            id: slot.spec.map(|s| s.id),
            version: slot.loaded.as_ref().map(|l| l.meta.version.clone()),
            provider: session.as_ref().map(|s| s.provider),
            fallback: session.as_ref().and_then(|s| s.fallback.clone()),
            warmup_ms: session.as_ref().map_or(0.0, |s| s.warmup_ms),
            run_ms: slot.run_ms,
            too_slow: slot.too_slow,
        }
    }

    fn after_model(self: &Arc<Self>, kind: ModelKind) {
        if kind == ModelKind::Music {
            if self.music_loaded().is_none() {
                self.beat.lock().unwrap().clear_music();
            }
            self.apply_selection();
            self.ensure_music();
        }
    }

    fn ensure_music(self: &Arc<Self>) {
        let axes = *self.track_axes.lock().unwrap();
        if !axes.iter().any(|a| a.source == TrackSource::AiMusic) {
            return;
        }
        let Some((loaded, cache_dir)) = self.music_loaded() else {
            return;
        };
        let Some(path) = self
            .media_path
            .lock()
            .unwrap()
            .clone()
            .filter(|p| is_local(p))
        else {
            return;
        };
        let hwdec = self.hwdec.lock().unwrap().clone();
        let shared = self.clone();
        Beat::music_start(
            &self.beat,
            self.clone(),
            path,
            hwdec,
            loaded,
            self.pace(),
            cache_dir,
            move || {
                shared.apply_selection();
            },
        );
    }

    fn preset_clock(&self, start_ms: f64) {
        if self.following.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut clock = self.clock.lock().unwrap();
            clock.set_idle(true);
            clock.report(start_ms);
            clock.snap();
        }
        self.mixer.lock().unwrap().resync();
    }

    fn decoded_file(&self) -> Option<String> {
        let media = self.media_path.lock().unwrap();
        let followed = self.follow_file.lock().unwrap();
        decoded_file(self.following.load(Ordering::Relaxed), media.as_deref(), followed.as_deref())
            .map(str::to_owned)
    }

    fn decoder(&self, current: impl FnOnce() -> String) -> Option<String> {
        if self.following.load(Ordering::Relaxed) {
            return self.hwdec_setting.lock().unwrap().clone();
        }
        Some(current()).filter(|h| !h.is_empty())
    }

    fn sync_lookahead(self: &Arc<Self>, hwdec: impl FnOnce() -> String) {
        let file = self.decoded_file();
        let fed = self.following.load(Ordering::Relaxed) && self.follow_fed.load(Ordering::Relaxed);
        let path = match fed {
            true => file,
            false => lookahead_path(
                self.lookahead_allowed.load(Ordering::Relaxed),
                &self.track_axes.lock().unwrap(),
                file.as_deref(),
            )
            .map(str::to_owned),
        };
        let mut slot = self.lookahead.lock().unwrap();
        if slot.as_ref().map(|l| (l.path.as_str(), l.is_fed())) == path.as_deref().map(|p| (p, fed)) {
            return;
        }
        *slot = path.map(|p| match fed {
            true => Lookahead::fed(self.clone(), p),
            false => Lookahead::start(self.clone(), p, self.decoder(hwdec)),
        });
    }

    fn update_expand(&self) {
        let any = self.has_restim();
        let loaded = {
            let mixer = self.mixer.lock().unwrap();
            (mixer.expand_stroke() != any).then(|| mixer.loaded().to_vec())
        };
        if let Some(loaded) = loaded {
            let table = ScriptTable::build(loaded, any);
            self.mixer.lock().unwrap().install_single(table);
        }
        self.apply_param_sources();
    }

    fn has_restim(&self) -> bool {
        self.outputs
            .lock()
            .unwrap()
            .iter()
            .any(|o| o.profile == Profile::Restim)
    }

    fn apply_param_sources(&self) {
        let restim = self.has_restim() && self.params_enabled.load(Ordering::Relaxed);
        let sources = self.param_sources.lock().unwrap();
        let live = restim && sources.iter().any(ParamSource::is_live);
        let detect = restim
            && sources
                .iter()
                .any(|s| matches!(s, ParamSource::Detection(_)));
        let cuts = restim
            && sources.iter().any(
                |s| matches!(s, ParamSource::Detection(d) if d.hold.is_some_and(|h| h.on_cut)),
            );
        let mut mixer = self.mixer.lock().unwrap();
        for axis in Axis::ALL
            .into_iter()
            .filter(|a| a.kind() == Kind::EstimParam)
        {
            let fallback = match &sources[axis.index()] {
                _ if !restim => Fallback::None,
                ParamSource::Restim | ParamSource::Audio | ParamSource::Detection(_) => {
                    Fallback::None
                }
                ParamSource::Fixed(v) => Fallback::Value(*v),
                ParamSource::Sweep(p) => Fallback::Provider(p.clone()),
            };
            mixer.set_fallback(axis, fallback);
        }
        drop(mixer);
        self.live_params.store(live, Ordering::Relaxed);
        self.detect_wanted.store(detect, Ordering::Relaxed);
        self.cuts_wanted.store(cuts, Ordering::Relaxed);
        if !cuts {
            *self.cut_watch.lock().unwrap() = None;
        }
    }

    fn watch_cuts(&self, rgb: &[u8], w: usize, h: usize, time_ms: f64) {
        if !self.cuts_wanted.load(Ordering::Relaxed) {
            return;
        }
        let mut gray = Vec::new();
        track::to_gray(rgb, w, h, &mut gray);
        let mut watch = self.cut_watch.lock().unwrap();
        let (detector, last_ms) = watch.get_or_insert_with(|| (CutDetector::new(), time_ms));
        if (time_ms - *last_ms).abs() > CUT_WATCH_GAP_MS {
            detector.reset();
        }
        *last_ms = time_ms;
        if detector.push(&gray, w, h) {
            self.scene_cuts.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn live_param_values(&self, media_ms: f64) -> Vec<(Axis, Option<f64>)> {
        let sources = self.param_sources.lock().unwrap().clone();
        if !sources.iter().any(ParamSource::is_live) {
            return Vec::new();
        }
        let loudness = sources
            .iter()
            .any(|s| *s == ParamSource::Audio && !self.browser_tracking.load(Ordering::Relaxed))
            .then(|| self.beat.lock().unwrap().loudness_at(media_ms))
            .flatten();
        let coverage = sources
            .iter()
            .any(|s| matches!(s, ParamSource::Detection(_)))
            .then(|| {
                self.detect
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(|d| d.coverage())
            })
            .flatten();
        let cuts = self.scene_cuts.load(Ordering::Relaxed);
        Axis::ALL
            .into_iter()
            .filter(|a| a.kind() == Kind::EstimParam)
            .filter_map(|axis| match sources[axis.index()] {
                ParamSource::Audio => Some((axis, loudness)),
                ParamSource::Detection(d) => Some((
                    axis,
                    coverage.map(|c| {
                        let raw = d.coverage(&c);
                        let shaped = d.shape(raw);
                        match d.hold {
                            Some(hold) => self.param_hold.lock().unwrap()[axis.index()]
                                .step(&hold, raw, shaped, cuts, media_ms),
                            None => shaped,
                        }
                    }),
                )),
                _ => None,
            })
            .collect()
    }

    fn on_player_event(&self, e: PlayerEvent) {
        if let PlayerEvent::VideoFps(fps) = e {
            let changed = {
                let mut beat = self.beat.lock().unwrap();
                let changed = beat.live.is_none() && beat.fps != fps;
                if changed { beat.fps = fps; }
                changed && beat.track.is_some()
            };
            if changed { self.refresh_beat_timing(); }
            return;
        }
        if let PlayerEvent::VideoSize(w, h) = e {
            self.video_size.0.store(w, Ordering::Relaxed);
            self.video_size.1.store(h, Ordering::Relaxed);
            return;
        }
        if self.following.load(Ordering::Relaxed) {
            return;
        }
        let speed_changed = matches!(e, PlayerEvent::Speed(_));
        let mut clock = self.clock.lock().unwrap();
        match e {
            PlayerEvent::TimePos(t) => clock.report(t * 1000.0),
            PlayerEvent::Duration(d) => clock.duration_ms = d * 1000.0,
            PlayerEvent::Pause(p) => {
                clock.set_paused(p);
                let mut mixer = self.mixer.lock().unwrap();
                if !p { mixer.set_stroke_park(None); }
                mixer.resync();
            }
            PlayerEvent::PlaybackEnded(ended) => self.playback_ended.store(ended, Ordering::Relaxed),
            PlayerEvent::Idle(i) => clock.set_idle(i),
            PlayerEvent::Speed(s) => clock.set_speed(s),
            PlayerEvent::Seek | PlayerEvent::FileLoaded => {
                self.playback_ended.store(false, Ordering::Relaxed);
                self.hero.lock().unwrap().reset_hits();
                self.zones.lock().unwrap().reset();
                clock.snap();
                self.mixer.lock().unwrap().resync();
            }
            PlayerEvent::PlaybackRestart => {
                clock.snap();
                self.seek_generation.fetch_add(1, Ordering::Relaxed);
            },
            PlayerEvent::EndFile { error: Some(e) } => *self.load_error.lock().unwrap() = Some(e),
            PlayerEvent::EndFile { .. } | PlayerEvent::VideoSize(..) | PlayerEvent::VideoFps(_) => {}
        }
        drop(clock);
        if speed_changed { self.refresh_beat_timing(); }
    }

    fn on_follow_event(&self, e: FollowEvent) {
        match e {
            FollowEvent::Time(ms) => self.clock.lock().unwrap().report(ms),
            FollowEvent::Duration(ms) => self.clock.lock().unwrap().duration_ms = ms,
            FollowEvent::Speed(s) => {
                self.clock.lock().unwrap().set_speed(s);
                self.refresh_beat_timing();
            }
            FollowEvent::Playing(playing) => {
                let mut clock = self.clock.lock().unwrap();
                clock.set_paused(!playing);
                clock.set_idle(!playing);
                drop(clock);
                self.mixer.lock().unwrap().resync();
            }
            FollowEvent::Path(_) => {
                self.clear_scripts();
                self.clock.lock().unwrap().change_file();
            }
            FollowEvent::Status(_) => {}
        }
    }

    fn apply_selection(&self) -> Vec<ScriptInfo> {
        let pool = self.pool.lock().unwrap();
        let variants = self.variants.lock().unwrap().clone();
        let default = default_selection(&pool);
        let chosen: Vec<usize> = Axis::ALL
            .iter()
            .filter_map(|&axis| {
                let wanted = variants
                    .iter()
                    .find(|(a, _)| *a == axis)
                    .map(|(_, v)| v.as_str());
                let named = wanted.and_then(|name| {
                    pool.iter()
                        .position(|e| e.axis == axis && e.variant.as_deref() == Some(name))
                });
                named.or_else(|| default.iter().copied().find(|&i| pool[i].axis == axis))
            })
            .collect();
        let infos = describe(&pool, &chosen);
        let browser = self.browser_tracking.load(Ordering::Relaxed);
        let mut loaded: Vec<(Axis, Arc<Script>)> = chosen
            .iter()
            .filter(|_| !browser)
            .map(|&i| (pool[i].axis, pool[i].script.clone()))
            .collect();
        let mut multi: Vec<(Axis, Arc<Script>)> = chosen.iter().filter(|_| !browser)
            .filter_map(|&i| pool[i].multi_axis.as_ref().map(|s| (pool[i].axis, s.clone())))
            .collect();
        drop(pool);
        if self.timeline.lock().unwrap().active {
            let axes = *self.track_axes.lock().unwrap();
            let flourishes = self.track_options.lock().unwrap().flourishes;
            let playback_rate = if browser { self.browser_clock.lock().unwrap().speed() } else { self.clock.lock().unwrap().speed() };
            let beat = self.beat.lock().unwrap();
            for axis in Axis::ALL {
                let a = axes[axis.index()];
                let alternate =
                    matches!(axis, Axis::R0 | Axis::R1 | Axis::R2 | Axis::L1 | Axis::L2);
                let limited = |mut script: Script| {
                    for action in &mut script.actions {
                        action.pos = a.limit(action.pos);
                    }
                    script
                };
                let script = match a.source {
                    TrackSource::Beat => beat.playback_script(axis, a, flourishes, playback_rate),
                    TrackSource::Hero => Some(limited(
                        self.hero
                            .lock()
                            .unwrap()
                            .script(axis, 1.0, a.invert, alternate),
                    )),
                    TrackSource::AiMusic => beat
                        .music_script(axis)
                        .map(|mut script| {
                            for action in &mut script.actions {
                                action.pos = a.map(action.pos);
                            }
                            script
                        })
                        .or_else(|| beat.playback_script(axis, a, flourishes, playback_rate)),
                    _ => None,
                };
                if let Some(script) = script {
                    if matches!(a.source, TrackSource::Beat | TrackSource::AiMusic) {
                        self.beat_live_installed.store(true, Ordering::Relaxed);
                    }
                    loaded.retain(|(ax, _)| *ax != axis);
                    multi.retain(|(ax, _)| *ax != axis);
                    loaded.push((axis, Arc::new(script)));
                }
            }
        }
        *self.multi_scripts.lock().unwrap() = multi;
        self.set_scripts(loaded);
        infos
    }

    fn refresh_beat_timing(&self) {
        let active = self.timeline.lock().unwrap().active;
        let uses_beats = self.track_axes.lock().unwrap().iter()
            .any(|a| matches!(a.source, TrackSource::Beat | TrackSource::AiMusic));
        if active && uses_beats { self.apply_selection(); }
    }

    fn refresh_beat_scripts(&self) {
        if !self.timeline.lock().unwrap().active {
            return;
        }
        if !self.beat_live_installed.load(Ordering::Relaxed) {
            self.apply_selection();
            return;
        }
        let axes = *self.track_axes.lock().unwrap();
        let flourishes = self.track_options.lock().unwrap().flourishes;
        let (now, playback_rate) = {
            let clock = if self.browser_tracking.load(Ordering::Relaxed) { &self.browser_clock } else { &self.clock };
            let clock = clock.lock().unwrap();
            (clock.peek(), clock.speed())
        };
        let lead = self.outputs.lock().unwrap().iter().filter(|o| o.connected()).map(|o| -o.delay_ms).fold(0.0_f64, f64::max);
        let scripts: Vec<(Axis, Script)> = {
            let beat = self.beat.lock().unwrap();
            Axis::ALL
                .iter()
                .filter_map(|&axis| {
                    let a = axes[axis.index()];
                    if a.source != TrackSource::Beat && !(a.source == TrackSource::AiMusic && beat.music_script(axis).is_none()) {
                        return None;
                    }
                    let script = beat.playback_script(axis, a, flourishes, playback_rate)?;
                    Some((axis, script))
                })
                .collect()
        };
        let mut mixer = self.mixer.lock().unwrap();
        for (axis, script) in scripts {
            if script.actions.is_empty() {
                mixer.set_script_live(axis, Some(Arc::new(script)));
                continue;
            }
            let committed = now + lead * playback_rate - mixer.global_offset_ms - mixer.settings(axis).offset_ms;
            let script = mixer.loaded().iter().find(|(a, _)| *a == axis).map_or_else(
                || script.clone(),
                |(_, previous)| bp_beat::continue_script(previous, script.clone(), committed, bp_beat::MAX_SPEED / playback_rate.max(0.01)),
            );
            mixer.set_script_live(axis, Some(Arc::new(script)));
        }
    }

    fn hero_frame(&self, rgb: &[u8], w: usize, h: usize, time_ms: f64) {
        let axes = *self.track_axes.lock().unwrap();
        let mut hero = self.hero.lock().unwrap();
        if !axes.iter().any(|a| a.source == TrackSource::Hero || (a.source == TrackSource::AiMusic && hero.music.enabled)) {
            return;
        }
        if !hero.push(rgb, w, h, time_ms) {
            return;
        }
        let mut mixer = self.mixer.lock().unwrap();
        for axis in Axis::ALL {
            let a = axes[axis.index()];
            if a.source != TrackSource::Hero {
                continue;
            }
            let alternate = matches!(axis, Axis::R0 | Axis::R1 | Axis::R2 | Axis::L1 | Axis::L2);
            mixer.set_script_live(
                axis,
                Some(Arc::new(hero.script(axis, 1.0, a.invert, alternate))),
            );
        }
    }

    fn zone_frame(&self, rgb: &[u8], w: usize, h: usize, time_ms: f64) {
        let mut zones = self.zones.lock().unwrap();
        if !zones.enabled {
            return;
        }
        if zones.wants_frames() {
            zones.push_colour(rgb, w, h, time_ms);
        }
        if zones.wants_detector() {
            let boxes = match self.detect.lock().unwrap().as_ref() {
                Some(d) => d.snapshot().boxes,
                None => Vec::new(),
            };
            zones.push_boxes(&boxes, time_ms);
        }
    }

    fn hosted_media(&self) -> Media {
        if self.browser_tracking.load(Ordering::Relaxed) {
            return Media::default();
        }
        let Some(path) = self.media_path.lock().unwrap().clone() else {
            return Media::default();
        };
        if !is_local(&path) {
            return Media {
                title: path,
                hwl: None,
            };
        }
        let p = Path::new(&path);
        let title = p
            .file_stem()
            .map_or_else(|| path.clone(), |s| s.to_string_lossy().into_owned());
        let hwl = p.with_extension("hwl");
        Media {
            title,
            hwl: hwl.is_file().then_some(hwl),
        }
    }

    fn hosted_scripts(&self) -> Vec<(Axis, Arc<Script>)> {
        if self.browser_tracking.load(Ordering::Relaxed) {
            return self.scripts.lock().unwrap().clone();
        }
        overlay(
            &self.scripts.lock().unwrap(),
            &self.generated.lock().unwrap(),
        )
    }

    fn clear_scripts(&self) {
        self.loaded.store(false, Ordering::Relaxed);
        self.pool.lock().unwrap().clear();
        self.multi_scripts.lock().unwrap().clear();
        self.generated.lock().unwrap().clear();
        self.draft.lock().unwrap().clear();
        self.set_scripts(Vec::new());
        let mut history = self.history.lock().unwrap();
        history.frames.clear();
        history.valid_from = Instant::now();
    }

    fn set_scripts(&self, scripts: Vec<(Axis, Arc<Script>)>) {
        let media = self.hosted_media();
        let browser = self.browser_tracking.load(Ordering::Relaxed);
        let hosted = if browser {
            scripts.clone()
        } else {
            overlay(&scripts, &self.generated.lock().unwrap())
        };
        let expand = {
            let mut outputs = self.outputs.lock().unwrap();
            for o in outputs.iter_mut() {
                o.set_scripts(&hosted, &media);
            }
            outputs.iter().any(|o| o.profile == Profile::Restim)
        };
        let for_mixer = if browser {
            scripts.clone()
        } else {
            overlay(&scripts, &self.draft.lock().unwrap())
        };
        let multi = self.multi_scripts.lock().unwrap().clone();
        let for_multi = if browser { scripts.clone() } else {
            overlay(&overlay(&scripts, &multi), &self.draft.lock().unwrap())
        };
        let multi_table = ScriptTable::build(for_multi, false);
        let table = ScriptTable::build(for_mixer, expand);
        {
            let mut mixer = self.mixer.lock().unwrap();
            mixer.install(table, multi_table);
            mixer.resync();
        }
        *self.scripts.lock().unwrap() = scripts;
    }

    fn offer_to_detector(&self, rgb: &[u8], w: usize, h: usize, cuts: u64) {
        let now = wall_ms();
        let (source, target, floor) = {
            let r = self.region.lock().unwrap();
            (r.source, r.target, r.auto.floor(now))
        };
        let boxes = self.boxes_wanted.load(Ordering::Relaxed);
        if source != RegionSource::Auto && !self.detect_wanted.load(Ordering::Relaxed) && !boxes && !self.zones_detect.load(Ordering::Relaxed) {
            return;
        }
        let detect = self.detect.lock().unwrap();
        let Some(d) = detect.as_ref().filter(|d| d.ready()) else {
            return;
        };
        let interval = self.detect_options.lock().unwrap().interval_ms;
        let mut clock = self.detect_clock.lock().unwrap();
        let after_cut = cuts != clock.cuts_seen;
        if after_cut {
            self.scene_cuts.fetch_add(1, Ordering::Relaxed);
        }
        clock.cuts_seen = cuts;
        let due = clock
            .last_at
            .is_none_or(|t| t.elapsed().as_secs_f64() * 1000.0 >= interval);
        if after_cut || due || boxes {
            clock.last_at = Some(Instant::now());
            d.put(
                rgb,
                w,
                h,
                after_cut,
                target,
                if after_cut { None } else { floor },
                now,
            );
        }
    }

    fn on_detected(&self, v: Verdict) {
        *self.box_run.lock().unwrap() = Some(box_run(&v));
        let Verdict {
            found,
            after_cut,
            time_ms,
            ..
        } = v;
        let padding = self.detect_options.lock().unwrap().padding;
        let mut region = self.region.lock().unwrap();
        let next = next_auto_region(region.auto, found, after_cut, time_ms, padding);
        let moved = next.region != region.auto.region;
        region.auto = next;
        if !moved || region.source != RegionSource::Auto {
            return;
        }
        drop(region);
        if let Some(t) = self.track.lock().unwrap().as_ref() {
            t.tracker.lock().unwrap().set_region(next.region);
        }
    }

    fn tick(&self, t: deadline::Tick) -> Pace {
        let (media_ms, playing, rate) = {
            let clock = if self.browser_tracking.load(Ordering::Relaxed) {
                &self.browser_clock
            } else {
                &self.clock
            };
            let mut clock = clock.lock().unwrap();
            let now = clock.now();
            (now, clock.running(), clock.speed())
        };
        let video_ms = media_ms;
        let (mut delays, wants_points): (Vec<f64>, bool) = if playing {
            let outputs = self.outputs.lock().unwrap();
            (outputs.iter().filter(|o| o.connected()).map(|o| o.delay_ms).collect(), outputs.iter().any(|o| o.wants_points()))
        } else {
            (Vec::new(), false)
        };
        delays.sort_by(f64::total_cmp);
        delays.dedup();
        let (earliest, latest) = delays.iter().fold((0.0_f64, 0.0_f64), |(lo, hi), d| (lo.min(*d), hi.max(*d)));
        let lead = -earliest;
        let media_ms = video_ms + lead * rate;
        let tracking = self.timeline.lock().unwrap().active;
        let stroke_row = tracking.then(|| self.track_axes.lock().unwrap()[Axis::L0.index()]);
        let stroke_source = stroke_row.map(|r| r.source);
        let mut from_live = [false; Axis::COUNT];
        let tracked: Option<[Option<f64>; Axis::COUNT]> = tracking.then(|| {
            let axes = *self.track_axes.lock().unwrap();
            let offsets: [f64; Axis::COUNT] = {
                let mixer = self.mixer.lock().unwrap();
                std::array::from_fn(|i| {
                    mixer.global_offset_ms + mixer.settings(Axis::ALL[i]).offset_ms
                })
            };
            let model = self.motion_wanted() && self.motion_loaded().is_some();
            let lookahead = self.lookahead.lock().unwrap();
            let tl = self.timeline.lock().unwrap();
            let model_tl = self.model_timeline.lock().unwrap();
            let now = Instant::now();
            std::array::from_fn(|i| {
                let a = axes[i];
                let c = track_component(Axis::ALL[i]).filter(|_| a.source.on_frames())?;
                if a.source == TrackSource::AiMotion && model {
                    let ahead = lookahead
                        .as_ref()
                        .and_then(|l| l.model_value_at(media_ms - offsets[i]));
                    let live = ahead.is_none();
                    if let Some(m) = ahead.or_else(|| model_tl.value_at(now, offsets[i])) {
                        from_live[i] = live;
                        return m[c.index()].is_finite().then(|| a.map(m[c.index()]));
                    }
                }
                let ahead = lookahead
                    .as_ref()
                    .and_then(|l| l.value_at(media_ms - offsets[i]));
                let live = ahead.is_none();
                let motion = ahead.or_else(|| tl.value_at(now, offsets[i]))?;
                from_live[i] = live;
                Some(a.map(motion[c.index()]))
            })
        });
        let music_axes = *self.track_axes.lock().unwrap();
        let (offsets, derived, scripted) = {
            let mixer = self.mixer.lock().unwrap();
            (std::array::from_fn::<_, { Axis::COUNT }, _>(|i| mixer.global_offset_ms + mixer.settings(Axis::ALL[i]).offset_ms),
             std::array::from_fn::<_, { Axis::COUNT }, _>(|i| mixer.is_derived(Axis::ALL[i])),
             std::array::from_fn::<_, { Axis::COUNT }, _>(|i| mixer.has_script(Axis::ALL[i])))
        };
        let (effects, estim_max, estim_max_relative, vibe_max) = {
            let hero = self.hero.lock().unwrap();
            let zones = self.zones.lock().unwrap();
            let live = tracking && playing;
            let music_on = live && music_axes.iter().any(|a| a.source == TrackSource::AiMusic);
            let effects = std::array::from_fn::<_, { Axis::COUNT }, _>(|i| {
                let axis = Axis::ALL[i];
                let row = music_axes[i];
                let inherited = matches!(axis, Axis::EA | Axis::EB) && derived[i];
                let stroke = inherited || axis == Axis::L0;
                let time = media_ms - offsets[i];
                let hit = if music_on && (row.source == TrackSource::AiMusic || (inherited && music_axes[Axis::L0.index()].source == TrackSource::AiMusic)) {
                    hero.music_at(time).map(|(start_ms, rule)| bp_axes::ScriptEffect {
                        start_ms, end_ms: start_ms + rule.duration_ms,
                        tempo: rule.tempo, intensity: rule.intensity,
                        stroke_speed: if stroke { rule.stroke_speed } else { None },
                        min: if inherited { 0.0 } else { row.min },
                        max: if inherited { 1.0 } else { row.max },
                    })
                } else { None };
                let zone = if live && (scripted[i] || inherited) {
                    zones.active_at(time).map(|(start_ms, end_ms, o)| {
                        let generated = !inherited && matches!(row.source, TrackSource::Beat | TrackSource::AiMusic | TrackSource::Hero);
                        bp_axes::ScriptEffect {
                            start_ms, end_ms,
                            tempo: o.tempo, intensity: o.intensity,
                            stroke_speed: if stroke { o.stroke_speed } else { None },
                            min: if generated { row.min } else { 0.0 },
                            max: if generated { row.max } else { 1.0 },
                        }
                    })
                } else { None };
                match (hit, zone) {
                    (Some(h), Some(z)) => Some(if z.start_ms >= h.start_ms { z } else { h }),
                    (h, z) => h.or(z),
                }
            });
            let hit = music_on.then(|| hero.music_at(media_ms)).flatten().map(|(s, r)| (s, r.estim_max, r.estim_max_relative, r.vibe_max));
            let zone = live.then(|| zones.active_at(media_ms)).flatten().map(|(s, _, o)| (s, o.estim_max, o.estim_max_relative, o.vibe_max));
            let winner = match (hit, zone) {
                (Some(h), Some(z)) => Some(if z.0 >= h.0 { z } else { h }),
                (h, z) => h.or(z),
            };
            (effects, winner.and_then(|w| w.1), winner.and_then(|w| w.2), winner.and_then(|w| w.3))
        };
        let live_params = if self.live_params.load(Ordering::Relaxed) {
            self.live_param_values(media_ms)
        } else {
            Vec::new()
        };
        let (frame, driven, multi_frame, multi_driven, flags, keyframes, stroke_parked) = {
            let mut mixer = self.mixer.lock().unwrap();
            for axis in Axis::ALL {
                mixer.set_script_effect(axis, effects[axis.index()]);
            }
            mixer.set_max_override(Axis::V0, vibe_max);
            for (axis, value) in live_params {
                mixer.set_fallback(axis, value.map_or(Fallback::None, Fallback::Value));
            }
            let remote_owned =
                matches!(stroke_source, Some(TrackSource::Faptap | TrackSource::Off));
            if let Some(values) = tracked {
                for axis in Axis::ALL
                    .into_iter()
                    .filter(|a| track_component(*a).is_some() && !(remote_owned && *a == Axis::L0))
                {
                    mixer.set_source(axis, values[axis.index()]);
                }
            }
            let remote = self
                .intiface
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|s| s.stroke_at(Instant::now()));
            let was_remote = self
                .remote_driving
                .swap(remote.is_some(), Ordering::Relaxed);
            if remote_owned || (stroke_source.is_none() && (remote.is_some() || was_remote)) {
                if remote.is_some() { mixer.set_stroke_park(None); }
                let value = match stroke_row {
                    Some(r) if r.source == TrackSource::Faptap => remote.map(|v| r.map(v)),
                    _ => remote,
                };
                mixer.set_source(Axis::L0, value);
                from_live[Axis::L0.index()] = true;
            }
            if let Some(park) = mixer.stroke_park() {
                let outputs = self.outputs.lock().unwrap();
                let ready = outputs.iter().filter_map(|o| o.stroke_ready(t.fired)).min();
                match ready {
                    None => mixer.forget_stroke_park(),
                    Some(ready) if ready != park.ready => mixer.set_stroke_park(Some(StrokePark { ready, ..park })),
                    _ => {}
                }
            }
            let (frame, multi_frame) = mixer.tick(media_ms, t.dt_ms);
            let flags: [u8; Axis::COUNT] = std::array::from_fn(|i| {
                let a = Axis::ALL[i];
                (mixer.has_script(a) as u8 * FLAG_SCRIPT)
                    | (mixer.is_derived(a) as u8 * FLAG_DERIVED)
                    | (mixer.is_live(a) as u8 * FLAG_LIVE)
                    | (mixer.has_external(a) as u8 * FLAG_TRACKED)
            });
            for i in (0..Axis::COUNT)
                .filter(|i| flags[*i] & FLAG_TRACKED != 0 && track_component(Axis::ALL[*i]).is_none())
            {
                from_live[i] = from_live[Axis::L0.index()];
            }
            let keyframes: Vec<(f64, [Keyed; 2])> = delays
                .iter()
                .filter(|_| rate > 0.0)
                .map(|d| {
                    let at = video_ms - d * rate;
                    let keys = [false, true].map(|multi| {
                        let mixer = mixer.for_output(multi);
                        let stroke_next = mixer.next_keyframe(Axis::L0, at).map(|k| Keyframe {
                            at_ms: k.at,
                            pos: k.pos,
                            in_ms: ((k.at - at) / rate).max(0.0),
                        });
                        let points = std::array::from_fn(|i| {
                            (wants_points && !mixer.ramping(Axis::ALL[i]))
                                .then(|| mixer.next_keyframe(Axis::ALL[i], at))
                                .flatten()
                                .map(|k| Point { at_ms: k.at, value: k.pos })
                        });
                        Keyed { stroke_next, points }
                    });
                    (*d, keys)
                })
                .collect();
            (frame, *mixer.driven(), multi_frame, *mixer.for_output(true).driven(), flags, keyframes, mixer.stroke_park().is_some())
        };
        let driven = if self.params_enabled.load(Ordering::Relaxed) {
            driven
        } else {
            let mut d = driven;
            for a in Axis::ALL
                .into_iter()
                .filter(|a| a.kind() == Kind::EstimParam)
            {
                d[a.index()] = false;
            }
            d
        };
        let estim_volume = estim_with_override(*self.estim_volume.lock().unwrap(), estim_max, estim_max_relative);
        let ctx = TickContext {
            stroke_parked,
            manual_axes: std::array::from_fn(|i| flags[i] & (FLAG_LIVE | FLAG_TRACKED) != 0),
            media_ms: video_ms,
            stroke_next: None,
            points: [None; Axis::COUNT],
            playing: playing && !stroke_parked,
            estim_manual: [Axis::EA, Axis::EB, Axis::EV, Axis::E1, Axis::E2, Axis::E3, Axis::E4]
                .into_iter().any(|a| flags[a.index()] & FLAG_LIVE != 0 && driven[a.index()]),
            stop_on_pause: self.stop_on_pause.load(Ordering::Relaxed),
            estim_volume,
            rate,
            interval_ms: ((t.dt_ms + 0.75).floor() as u32).clamp(1, 100),
        };
        let sensation_scale = self.sensation.lock().unwrap().scale(t.fired);
        let pain_frame = self.pain.lock().unwrap().sample(t.fired);
        let script_modes = self.output_script_modes.lock().unwrap().clone();
        let (connected, wrote, shown) = {
            let mut outputs = self.outputs.lock().unwrap();
            let (mut connected, mut wrote) = (false, false);
            let mut h = self.history.lock().unwrap();
            if t.fired < h.valid_from { return Pace::Precise; }
            if stroke_parked || (video_ms - h.expected_ms).abs() > JUMP_MS || h.lead != lead {
                h.frames.clear();
            }
            h.expected_ms = video_ms + if playing { t.dt_ms * rate } else { 0.0 };
            h.lead = lead;
            if stroke_parked {
                h.parked_position = [true; 2];
            } else {
                for (held, active) in h.parked_position.iter_mut().zip([&driven, &multi_driven]) {
                    if active[Axis::L0.index()] { *held = false; }
                }
                let parked_position = h.parked_position;
                h.frames.push_back(Mixed { at: t.fired, parked_position, frame, driven, multi_frame, multi_driven });
            }
            let keep = Duration::from_secs_f64((latest - earliest) / 1000.0 + 0.05);
            while h.frames.front().is_some_and(|m| t.fired.duration_since(m.at) > keep) {
                h.frames.pop_front();
            }
            let back = |delay: f64| {
                (delay > 0.0)
                    .then(|| frame_back(&h.frames, t.fired, Duration::from_secs_f64(delay / 1000.0)))
                    .flatten()
            };
            let live_axis = |i: usize| flags[i] & FLAG_LIVE != 0 || (flags[i] & FLAG_TRACKED != 0 && from_live[i]);
            for o in outputs.iter_mut() {
                o.sensation_scale = sensation_scale;
                o.pain_frame = pain_frame;
                o.poll();
                connected |= o.connected();
                let mode = script_modes.iter().find(|(id, _)| *id == o.id).map_or(OutputScriptMode::Auto, |(_, mode)| *mode);
                let multi = multi_axis_output(&o.transport, o.profile, &o.clamps, mode);
                let (output_frame, output_driven) = if multi { (multi_frame, multi_driven) } else { (frame, driven) };
                let keyed = keyframes.iter().find(|(d, _)| *d == o.delay_ms).map(|(_, k)| k[usize::from(multi)]);
                let delayed = back(o.delay_ms - earliest);
                let positions = delayed.filter(|_| !live_axis(Axis::L0.index())).map_or(h.parked_position, |m| m.parked_position);
                let ctx = TickContext {
                    stroke_parked: positions[usize::from(multi)],
                    stroke_next: keyed.and_then(|k| k.stroke_next),
                    points: keyed.map_or(ctx.points, |k| k.points),
                    ..ctx
                };
                wrote |= match delayed {
                    Some(m) => {
                        let (mut f, mut d) = if multi { (m.multi_frame, m.multi_driven) } else { (m.frame, m.driven) };
                        for i in (0..Axis::COUNT).filter(|&i| live_axis(i)) {
                            f[i] = output_frame[i];
                            d[i] = output_driven[i];
                        }
                        o.send(&f, &d, &ctx)
                    }
                    None => o.send(&output_frame, &output_driven, &ctx),
                };
            }
            let shown = back(lead).map_or(frame, |m| m.frame);
            (connected, wrote, shown)
        };
        {
            let mut p = self.published.lock().unwrap();
            p.values = shown;
            if p.flags != flags {
                p.flags = flags;
                p.version += 1;
            }
        }
        let mut s = self.tick.lock().unwrap();
        s.realtime = t.realtime;
        if t.pace == Pace::Precise {
            push_sample(&mut s.late_us, t.late_us);
        }
        push_sample(&mut s.work_us, t.fired.elapsed().as_micros() as u32);
        s.since_write = if wrote {
            0
        } else {
            s.since_write.saturating_add(1)
        };
        if connected && (playing || tracked.is_some() || s.since_write < RELAX_AFTER_TICKS) {
            Pace::Precise
        } else {
            Pace::Relaxed
        }
    }
}

fn wall_ms() -> f64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

fn next_auto_region(
    prev: AutoRegion,
    found: Option<Found>,
    after_cut: bool,
    now_ms: f64,
    padding: f64,
) -> AutoRegion {
    match found {
        Some(f) => {
            let r = f.rect.padded(padding);
            let target = bp_detect::Target::of(f.class);
            let next = Some(grow_region(Region {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            }));
            let region = if similar_region(prev.region, next) {
                prev.region
            } else {
                next
            };
            AutoRegion {
                region,
                target,
                seen_ms: now_ms,
            }
        }
        None if after_cut => AutoRegion::default(),
        None => prev,
    }
}

fn overlay(
    scripts: &[(Axis, Arc<Script>)],
    over: &[(Axis, Arc<Script>)],
) -> Vec<(Axis, Arc<Script>)> {
    let mut out: Vec<(Axis, Arc<Script>)> = scripts
        .iter()
        .filter(|(axis, _)| !over.iter().any(|(g, _)| g == axis))
        .cloned()
        .collect();
    out.extend(over.iter().cloned());
    out
}

fn is_local(path: &str) -> bool {
    !path.contains("://") || path.starts_with("file://")
}

fn decoded_file<'a>(
    following: bool,
    media: Option<&'a str>,
    followed: Option<&'a str>,
) -> Option<&'a str> {
    if following { followed } else { media }.filter(|p| is_local(p))
}

fn lookahead_path<'a>(
    allowed: bool,
    axes: &TrackAxes,
    file: Option<&'a str>,
) -> Option<&'a str> {
    let reads_frames = Axis::ALL
        .iter()
        .any(|a| axes[a.index()].source.on_frames() && track_component(*a).is_some());
    file.filter(|_| allowed && reads_frames)
}

fn grow_region(r: Region) -> Region {
    let w = r.w.max(MIN_AUTO_REGION).min(1.0);
    let h = r.h.max(MIN_AUTO_REGION).min(1.0);
    let x = (r.x + r.w / 2.0 - w / 2.0).clamp(0.0, 1.0 - w);
    let y = (r.y + r.h / 2.0 - h / 2.0).clamp(0.0, 1.0 - h);
    Region { x, y, w, h }
}

fn similar_region(a: Option<Region>, b: Option<Region>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let size = a.w.max(a.h).max(1e-3);
            let dc = ((a.x + a.w / 2.0) - (b.x + b.w / 2.0))
                .abs()
                .max(((a.y + a.h / 2.0) - (b.y + b.h / 2.0)).abs());
            let ds = (a.w - b.w).abs().max((a.h - b.h).abs());
            dc < 0.15 * size && ds < 0.25 * size
        }
        _ => false,
    }
}

pub fn scan_pool(media: &Path) -> Vec<PoolEntry> {
    scan_pool_with_folders(media, &[])
}

pub fn scan_pool_with_folders(media: &Path, folders: &[String]) -> Vec<PoolEntry> {
    bp_script::find_scripts_with_folders(media, folders)
        .into_iter()
        .map(|s| {
            let mut info = script_info(s.axis, &s.source, s.container, &s.script);
            info.variant = s.variant.clone();
            PoolEntry {
                axis: s.axis,
                variant: s.variant,
                script: Arc::new(s.script),
                multi_axis: s.multi_axis.map(Arc::new),
                info,
            }
        })
        .collect()
}

pub fn scan_scripts(path: &Path) -> Vec<ScriptInfo> {
    scan_scripts_with_folders(path, &[])
}

pub fn scan_scripts_with_folders(path: &Path, folders: &[String]) -> Vec<ScriptInfo> {
    let pool = scan_pool_with_folders(path, folders);
    describe(&pool, &default_selection(&pool))
}

fn default_selection(pool: &[PoolEntry]) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for (i, e) in pool.iter().enumerate() {
        if !out.iter().any(|&j| pool[j].axis == e.axis) {
            out.push(i);
        }
    }
    out
}

fn describe(pool: &[PoolEntry], chosen: &[usize]) -> Vec<ScriptInfo> {
    pool.iter()
        .enumerate()
        .map(|(i, e)| ScriptInfo {
            selected: chosen.contains(&i),
            ..e.info.clone()
        })
        .collect()
}

fn script_info(axis: Axis, source: &Path, container: Container, script: &Script) -> ScriptInfo {
    let stats = heatmap::speed_stats(script);
    let duration_ms = script.duration_ms();
    ScriptInfo {
        axis,
        variant: None,
        selected: true,
        source: source.to_path_buf(),
        container,
        actions: script.actions.len(),
        duration_ms,
        average_speed: stats.average,
        max_speed: stats.max,
        heatmap: heatmap::heatmap(script, duration_ms, HEATMAP_BUCKETS).buckets,
        gaps: heatmap::stills(script, GAP_MIN_MS),
        chapters: script.chapters.clone(),
        bookmarks: script.bookmarks.clone(),
    }
}

fn estim_with_override(mut volume: bp_devices::ramp::VolumeSettings, absolute: Option<f64>, relative: Option<f64>) -> bp_devices::ramp::VolumeSettings {
    if let Some(max) = relative.map(|factor| (volume.max * factor).clamp(0.0, 1.0)).or(absolute) {
        volume.max = max;
        volume.min = volume.min.min(max);
        volume.boost.enabled = false;
    }
    volume
}

#[cfg(test)]
mod tests {
    #[test]
    fn relative_estim_uses_normal_max_and_restores_without_compounding() {
        use bp_devices::ramp::{VolumeSettings, VolumeBoost};
        let normal = VolumeSettings { min: 0.45, max: 0.5, boost: VolumeBoost { enabled: true, ..Default::default() } };
        for _ in 0..3 {
            let active = super::estim_with_override(normal, None, Some(0.8));
            assert_eq!(active.max, 0.4);
            assert_eq!(active.min, 0.4);
            assert!(!active.boost.enabled);
        }
        assert_eq!(super::estim_with_override(normal, None, None), normal);
        assert_eq!(super::estim_with_override(normal, Some(0.7), None).max, 0.7);
        assert_eq!(super::estim_with_override(normal, None, Some(0.0)).max, 0.0);
        let higher = VolumeSettings { max: 0.8, ..normal };
        assert_eq!(super::estim_with_override(higher, None, Some(2.0)).max, 1.0);
    }

    use super::*;
    use std::fs;

    #[test]
    fn the_last_file_asked_for_during_the_start_is_the_one_that_plays() {
        let engine = Engine::new(2, 2, EngineOptions::default()).unwrap();
        let load = |loader: &ScriptLoader, path: &str| loader.load(path, None, Vec::new(), &[], None, None).unwrap().map(|m| m.path);
        let playing = || engine.shared.media_path.lock().unwrap().clone();
        let (a, b) = (engine.next_load(), engine.next_load());
        thread::scope(|s| {
            for loader in [&a, &b] {
                s.spawn(|| loader.wait_started().unwrap());
            }
        });
        assert_eq!(load(&b, "memory://b"), Some("memory://b".into()));
        assert_eq!(load(&a, "memory://a"), None, "a superseded load took over");
        assert_eq!(playing().as_deref(), Some("memory://b"));

        let c = engine.next_load();
        engine.unload().unwrap();
        assert_eq!(load(&c, "memory://c"), None, "the file opened after it was closed");
        assert_eq!(playing(), None);
    }

    #[test]
    fn frame_back_picks_the_newest_frame_old_enough() {
        let start = Instant::now();
        let mixed = |ms: u64| Mixed { at: start + Duration::from_millis(ms), parked_position: [false; 2], frame: [ms as f64; Axis::COUNT], driven: [false; Axis::COUNT], multi_frame: [ms as f64; Axis::COUNT], multi_driven: [false; Axis::COUNT] };
        let history: VecDeque<Mixed> = (0..=5).map(|i| mixed(i * 10)).collect();
        let now = start + Duration::from_millis(50);
        let at = |delay| frame_back(&history, now, Duration::from_millis(delay)).map(|m| m.frame[0]);
        assert_eq!(at(0), Some(50.0));
        assert_eq!(at(25), Some(20.0));
        assert_eq!(at(30), Some(20.0));
        assert_eq!(at(500), Some(0.0));
        assert_eq!(frame_back(&VecDeque::new(), now, Duration::ZERO).map(|m| m.frame[0]), None);
    }

    #[test]
    fn generated_scripts_replace_the_files_on_their_axes_only() {
        let script = |pos: f64| {
            Arc::new(Script {
                actions: vec![
                    bp_script::Action { at: 0.0, pos },
                    bp_script::Action {
                        at: 1000.0,
                        pos: 1.0 - pos,
                    },
                ],
                ..Script::default()
            })
        };
        let file = vec![(Axis::L0, script(0.0)), (Axis::R0, script(0.5))];
        let generated = vec![(Axis::L0, script(1.0)), (Axis::R1, script(0.25))];
        let hosted = overlay(&file, &generated);
        let pos = |axis: Axis| {
            hosted
                .iter()
                .find(|(a, _)| *a == axis)
                .map(|(_, s)| s.actions[0].pos)
        };
        assert_eq!(pos(Axis::L0), Some(1.0));
        assert_eq!(pos(Axis::R0), Some(0.5));
        assert_eq!(pos(Axis::R1), Some(0.25));
        assert_eq!(hosted.len(), 3);
        assert_eq!(overlay(&file, &[]), file);
    }

    #[test]
    fn auto_region_holds_its_target_for_three_seconds() {
        let hit = |class, x| {
            Some(Found {
                rect: bp_detect::Rect {
                    x,
                    y: 0.4,
                    w: 0.2,
                    h: 0.2,
                },
                class,
                confidence: 0.9,
            })
        };
        let held = next_auto_region(
            AutoRegion::default(),
            hit("FEMALE_GENITALIA_EXPOSED", 0.1),
            false,
            1000.0,
            0.0,
        );
        assert_eq!(held.target, Some(bp_detect::Target::Genitals));
        let missed = next_auto_region(held, None, false, 3500.0, 0.0);
        assert_eq!(missed, held);
        assert_eq!(missed.floor(3999.0), Some(bp_detect::Target::Genitals));
        assert_eq!(missed.floor(4000.0), None, "anything may take over now");
        assert_eq!(
            next_auto_region(held, None, true, 1500.0, 0.0),
            AutoRegion::default()
        );
        let fallen = next_auto_region(missed, hit("BUTTOCKS_EXPOSED", 0.6), false, 4200.0, 0.0);
        assert_eq!(fallen.target, Some(bp_detect::Target::Buttocks));
        assert_eq!(fallen.floor(4300.0), Some(bp_detect::Target::Buttocks));
        let back = next_auto_region(
            fallen,
            hit("FEMALE_GENITALIA_EXPOSED", 0.1),
            false,
            4900.0,
            0.0,
        );
        assert_eq!(back.target, Some(bp_detect::Target::Genitals));
        assert_eq!(back.region, held.region);
    }

    #[test]
    fn track_axis_map_flips_then_limits_and_intensity_is_energy_not_depth() {
        let a = TrackAxis {
            source: TrackSource::Video,
            intensity: 0.5,
            min: 0.2,
            max: 0.8,
            smoothing_ms: 100.0,
            invert: false,
        };
        assert_eq!(a.map(0.5), 0.5);
        assert!(
            (a.map(1.0) - 0.8).abs() < 1e-9,
            "full range reaches the limit"
        );
        let flipped = TrackAxis { invert: true, ..a };
        assert!((flipped.map(1.0) - 0.2).abs() < 1e-9);
        let lively = TrackAxis {
            intensity: 2.0,
            ..a
        };
        assert_eq!(lively.map(0.9), a.map(0.9));
        let mut axes = default_track_axes();
        axes[Axis::L0.index()] = lively;
        assert_eq!(smoothing(&axes)[Component::Stroke.index()], 50.0);
        axes[Axis::L0.index()] = a;
        assert_eq!(smoothing(&axes)[Component::Stroke.index()], 200.0);
        axes[Axis::L0.index()] = TrackAxis {
            intensity: 0.0,
            ..a
        };
        assert!(smoothing(&axes)[Component::Stroke.index()].is_finite());
        assert_eq!(
            energies(&axes)[Component::Stroke.index()],
            bp_model::decoder::ENERGY_MIN
        );
    }

    #[test]
    fn scan_marks_one_selected_per_axis() {
        let d = std::env::temp_dir().join(format!("bp-core-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let one = r#"{"actions":[{"at":0,"pos":0},{"at":1000,"pos":100}]}"#;
        fs::write(d.join("v.funscript"), one).unwrap();
        fs::write(d.join("v.mouth.funscript"), one).unwrap();
        let infos = scan_scripts(&d.join("v.mp4"));
        let seen: Vec<(Axis, Option<&str>, bool)> = infos
            .iter()
            .map(|i| (i.axis, i.variant.as_deref(), i.selected))
            .collect();
        assert_eq!(
            seen,
            vec![(Axis::L0, None, true), (Axis::L0, Some("mouth"), false)]
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn v2_pool_and_library_keep_one_stroke_identity_and_root_metadata() {
        let d = std::env::temp_dir().join(format!("bp-core-v2-scan-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("v.funscript"), r#"{
            "version":"2.0", "inverted":true,
            "actions":[{"at":0,"pos":20},{"at":1000,"pos":80}],
            "metadata":{"creator":"synthetic", "chapters":[{"name":"Start","startTime":"0","endTime":"1"}], "bookmarks":[{"name":"Middle","time":"0.5"}]},
            "channels":{"stroke":{"actions":[{"at":0,"pos":10},{"at":2000,"pos":90}]},"roll":{"actions":[{"at":0,"pos":50}]}}
        }"#).unwrap();
        let pool = scan_pool(&d.join("v.mp4"));
        assert_eq!(pool.len(), 2);
        let stroke = pool.iter().find(|e| e.axis == Axis::L0).unwrap();
        assert_eq!(stroke.variant, None);
        assert_eq!(stroke.script.actions[0].pos, 0.8);
        assert_eq!(stroke.multi_axis.as_ref().unwrap().actions[0].pos, 0.1);
        assert_eq!(stroke.script.metadata["creator"], "synthetic");
        let infos = describe(&pool, &default_selection(&pool));
        assert_eq!(infos.iter().filter(|s| s.axis == Axis::L0 && s.selected).count(), 1);
        assert_eq!(infos[0].chapters[0].name, "Start");
        assert_eq!(infos[0].bookmarks[0].at_ms, 500.0);
        assert_eq!(infos[0].duration_ms, 1000.0);
        fs::remove_dir_all(d).unwrap();
    }

    const LOCAL: Option<&str> = Some("C:/videos/v.mp4");

    fn table(rows: &[(Axis, TrackSource)]) -> TrackAxes {
        let mut axes = [TrackAxis::OFF; Axis::COUNT];
        for (axis, source) in rows {
            axes[axis.index()].source = *source;
        }
        axes
    }

    #[test]
    fn a_beat_only_start_runs_no_lookahead() {
        let beat = table(&[(Axis::L0, TrackSource::Beat), (Axis::R0, TrackSource::Beat)]);
        assert_eq!(lookahead_path(true, &beat, LOCAL), None);
        let generated = table(&[(Axis::L0, TrackSource::AiMusic), (Axis::R1, TrackSource::Hero)]);
        assert_eq!(lookahead_path(true, &generated, LOCAL), None);
    }

    #[test]
    fn switching_an_axis_to_a_frame_source_starts_the_lookahead() {
        let mut axes = table(&[(Axis::L0, TrackSource::Beat)]);
        for source in [TrackSource::Video, TrackSource::AiMotion] {
            axes[Axis::R1.index()].source = source;
            assert_eq!(lookahead_path(true, &axes, LOCAL), LOCAL, "{source:?}");
        }
        assert_eq!(lookahead_path(true, &axes, decoded_file(false, Some("https://example.com/v"), None)), None);
        assert_eq!(lookahead_path(false, &axes, LOCAL), None);
        axes[Axis::R1.index()].source = TrackSource::Beat;
        assert_eq!(lookahead_path(true, &axes, LOCAL), None);
    }

    #[test]
    fn following_decodes_the_headsets_file_not_the_players() {
        let followed = Some("C:/videos/headset.mp4");
        let axes = table(&[(Axis::L0, TrackSource::AiMotion)]);
        let file = |following, followed| decoded_file(following, LOCAL, followed);
        assert_eq!(lookahead_path(true, &axes, file(true, followed)), followed);
        assert_eq!(lookahead_path(true, &axes, file(true, None)), None);
        assert_eq!(lookahead_path(true, &axes, file(true, Some("http://pc:8080/media/7"))), None);
        assert_eq!(lookahead_path(true, &axes, file(false, followed)), LOCAL);
    }
}
