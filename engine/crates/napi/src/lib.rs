use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use napi::bindgen_prelude::*;
use napi_derive::napi;

mod speech;

fn err(e: String) -> Error {
    Error::from_reason(e)
}

#[napi(object)]
pub struct Percentiles {
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

impl From<bp_player::Percentiles> for Percentiles {
    fn from(p: bp_player::Percentiles) -> Percentiles {
        Percentiles {
            mean: p.mean as f64,
            p50: p.p50 as f64,
            p95: p.p95 as f64,
            max: p.max as f64,
        }
    }
}

#[napi(object)]
pub struct RenderStats {
    pub frames: f64,
    pub dropped: f64,
    pub skipped: f64,
    pub render_errors: f64,
    pub gl_errors: f64,
    pub last_gl_error: u32,
    pub render_ms: Percentiles,
    pub readback_ms: Percentiles,
    pub interval_ms: Percentiles,
    pub present_ms: Percentiles,
}

#[napi(object)]
pub struct EngineOptions {
    pub hz: Option<u32>,
    pub spin_us: Option<u32>,
    pub hwdec: Option<String>,
    pub verbose: Option<bool>,
    pub bgra: Option<bool>,
    pub async_readback: Option<bool>,
    pub mpv_options: Option<HashMap<String, String>>,
}

#[napi(object)]
pub struct EnhanceCapabilities {
    pub vsr: bool,
    pub apple_vsr: bool,
    pub frame_gen: bool,
    pub dlss: bool,
    pub vsr_reason: Option<String>,
    pub apple_vsr_reason: Option<String>,
    pub frame_gen_reason: Option<String>,
    pub dlss_reason: Option<String>,
    pub gpu: Option<String>,
}

#[napi(object)]
pub struct DlssOptions {
    pub nr_preset: String,
    pub nr_style: String,
    pub intensity: f64,
    pub local_tone: f64,
    pub local_structure: f64,
    pub skin_structure: f64,
    pub auto_mask: bool,
    pub model_preset: String,
    pub factor: f64,
    pub input_height: u32,
    pub rate: String,
    pub guide: String,
    pub buffer_seconds: f64,
}

#[napi(object)]
pub struct EnhanceOptions {
    pub upscaler: String,
    pub target_fps: Option<f64>,
    pub dlss: Option<DlssOptions>,
}

#[napi(object)]
pub struct SwitchedOff {
    pub id: u32,
    #[napi(ts_type = "'dlss' | 'frameGen'")]
    pub feature: String,
    #[napi(ts_type = "'slow' | 'failed' | 'restart'")]
    pub cause: String,
    pub detail: String,
}

#[napi(object)]
pub struct EnhanceState {
    pub upscaler: String,
    pub upscaling: bool,
    pub factor: f64,
    pub source_width: u32,
    pub source_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub frame_gen: bool,
    pub target_fps: f64,
    pub reason: Option<String>,
    pub switched_off: Option<SwitchedOff>,
}

fn parse_dlss(d: DlssOptions) -> std::result::Result<bp_player::DlssOptions, String> {
    let options = bp_player::DlssOptions {
        nr_preset: bp_player::NrPreset::parse(&d.nr_preset)
            .ok_or_else(|| format!("unknown NR preset {}", d.nr_preset))?,
        nr_style: bp_player::NrStyle::parse(&d.nr_style)
            .ok_or_else(|| format!("unknown NR style {}", d.nr_style))?,
        intensity: d.intensity as f32,
        local_tone: d.local_tone as f32,
        local_structure: d.local_structure as f32,
        skin_structure: d.skin_structure as f32,
        auto_mask: d.auto_mask,
        model_preset: bp_player::ModelPreset::parse(&d.model_preset)
            .ok_or_else(|| format!("unknown model preset {}", d.model_preset))?,
        factor: d.factor,
        input_height: d.input_height,
        rate: bp_player::DlssRate::parse(&d.rate)
            .ok_or_else(|| format!("unknown rate {}", d.rate))?,
        guide: bp_player::GuideQuality::parse(&d.guide)
            .ok_or_else(|| format!("unknown guide quality {}", d.guide))?,
        buffer_seconds: d.buffer_seconds,
    };
    options.validate()?;
    Ok(options)
}

#[napi(object)]
pub struct Chapter {
    pub name: String,
    pub start_ms: f64,
    pub end_ms: f64,
}

#[napi(object)]
pub struct Bookmark {
    pub name: String,
    pub at_ms: f64,
}

#[napi(object)]
pub struct Span {
    pub start_ms: f64,
    pub end_ms: f64,
}

#[napi(object)]
pub struct ScriptInfo {
    pub axis: String,
    pub variant: Option<String>,
    pub selected: bool,
    pub source: String,
    pub container: String,
    pub actions: u32,
    pub duration_ms: f64,
    pub average_speed: f64,
    pub max_speed: f64,
    pub heatmap: Vec<f64>,
    pub gaps: Vec<Span>,
    pub chapters: Vec<Chapter>,
    pub bookmarks: Vec<Bookmark>,
}

#[napi(object)]
pub struct MediaInfo {
    pub path: String,
    pub scripts: Vec<ScriptInfo>,
}

#[napi(object)]
pub struct AxisSettings {
    pub enabled: bool,
    pub offset_ms: f64,
    pub min: f64,
    pub max: f64,
    pub amplitude: f64,
    pub invert: bool,
    pub interpolation: String,
    pub link: Option<String>,
    pub provider: String,
    pub provider_speed: f64,
    pub provider_period_ms: f64,
    pub provider_blend: f64,
    pub fill_gaps_over_ms: f64,
    pub auto_home_delay_ms: f64,
    pub auto_home_duration_ms: f64,
    pub speed_limit: f64,
    pub smart_limit_input: Option<String>,
    pub extend_range: Option<bool>,
}

fn axis(id: &str) -> Result<bp_script::Axis> {
    bp_script::Axis::from_id(id).ok_or_else(|| err(format!("unknown axis {id}")))
}

impl AxisSettings {
    fn to_core(&self) -> Result<bp_axes::AxisSettings> {
        Ok(bp_axes::AxisSettings {
            enabled: self.enabled,
            offset_ms: self.offset_ms,
            min: self.min.clamp(0.0, 1.0),
            max: self.max.clamp(0.0, 1.0),
            amplitude: self.amplitude.max(0.0),
            invert: self.invert,
            interpolation: bp_axes::interpolation_from(&self.interpolation),
            link: self.link.as_deref().map(axis).transpose()?,
            provider: match self.provider.as_str() {
                "random" => bp_core::Provider::Random {
                    speed: self.provider_speed,
                },
                "sine" => bp_core::Provider::Sine {
                    period_ms: self.provider_period_ms,
                },
                _ => bp_core::Provider::None,
            },
            provider_blend: self.provider_blend.clamp(0.0, 1.0),
            fill_gaps_over_ms: self.fill_gaps_over_ms,
            auto_home_delay_ms: self.auto_home_delay_ms,
            auto_home_duration_ms: self.auto_home_duration_ms,
            speed_limit: self.speed_limit.max(0.0),
            smart_limit: self
                .smart_limit_input
                .as_deref()
                .map(axis)
                .transpose()?
                .map(bp_core::SmartLimit::default_for),
            extend_range: self.extend_range.unwrap_or(false),
        })
    }

    fn from_core(s: &bp_axes::AxisSettings) -> AxisSettings {
        let (provider, provider_speed, provider_period_ms) = match s.provider {
            bp_core::Provider::None => ("none", 1.0, 2000.0),
            bp_core::Provider::Random { speed } => ("random", speed, 2000.0),
            bp_core::Provider::Sine { period_ms } => ("sine", 1.0, period_ms),
        };
        AxisSettings {
            enabled: s.enabled,
            offset_ms: s.offset_ms,
            min: s.min,
            max: s.max,
            amplitude: s.amplitude,
            invert: s.invert,
            interpolation: s.interpolation.as_str().to_string(),
            link: s.link.map(|a| a.id().to_string()),
            provider: provider.to_string(),
            provider_speed,
            provider_period_ms,
            provider_blend: s.provider_blend,
            fill_gaps_over_ms: s.fill_gaps_over_ms,
            auto_home_delay_ms: s.auto_home_delay_ms,
            auto_home_duration_ms: s.auto_home_duration_ms,
            speed_limit: s.speed_limit,
            smart_limit_input: s.smart_limit.as_ref().map(|l| l.input.id().to_string()),
            extend_range: Some(s.extend_range),
        }
    }
}

#[napi(object)]
pub struct DeviceInput {
    pub output: u32,
    pub name: String,
}

#[napi(object)]
pub struct OutputState {
    pub sent_values: HashMap<String, f64>,
    pub id: u32,
    pub kind: String,
    pub address: String,
    pub profile: String,
    pub status: String,
    pub error: Option<String>,
    pub device: Option<String>,
    pub tcode: Option<String>,
    pub ramp: Option<RampProgress>,
    pub howl: Option<HowlStatus>,
    pub ossm: Option<OssmStatus>,
    pub features: Vec<OutputFeature>,
    pub battery: Option<u8>,
}

#[napi(object)]
pub struct HowlStatus {
    pub playing: bool,
    pub position: f64,
    pub title: String,
    pub power_a: u8,
    pub power_b: u8,
    pub mute: bool,
}

#[napi(object)]
pub struct OssmStatus {
    pub state: String,
    pub speed: u8,
    pub position_mm: f64,
}

#[napi(object)]
pub struct VibrationConfig {
    pub source: String,
    pub depth: f64,
    pub hz: f64,
}

#[napi(object)]
pub struct OutputFeature {
    pub index: u32,
    pub kind: String,
    pub description: String,
    pub axis: Option<String>,
    pub speed: bool,
    pub level: bool,
    pub input: Option<f64>,
}

#[napi(object)]
pub struct FeatureLevel {
    pub from: f64,
    pub to: f64,
    pub floor: f64,
    pub cap: f64,
}

#[napi(object)]
pub struct ToyDevice {
    pub index: u32,
    pub name: String,
    pub address: String,
    pub features: Vec<ToyFeature>,
    pub battery: Option<u8>,
    pub bound: bool,
}

#[napi(object)]
pub struct ToyFeature {
    pub index: u32,
    pub kind: String,
    pub description: String,
}

#[napi(object)]
pub struct ToyScanState {
    pub devices: Vec<ToyDevice>,
    pub error: Option<String>,
}

#[napi(object)]
pub struct IntifaceState {
    pub port: u16,
    pub clients: u32,
    pub client: Option<String>,
}

#[napi(object)]
pub struct OutputStats {
    pub lines_sent: f64,
    pub write_us: PercentilesUs,
    pub received: Vec<String>,
}

#[napi(object)]
pub struct EngineTickStats {
    pub hz: u32,
    pub realtime: bool,
    pub late_us: PercentilesUs,
    pub work_us: PercentilesUs,
}

#[napi(object)]
pub struct RampConfig {
    pub enabled: bool,
    pub start: f64,
    pub max: f64,
    pub duration_ms: f64,
}

#[napi(object)]
pub struct EstimVolumeBoost {
    pub enabled: bool,
    pub axis: String,
    pub amount: f64,
}

#[napi(object)]
pub struct EstimOptions {
    pub contrast: f64,
    pub volume_floor: Option<f64>,
    pub volume_max: Option<f64>,
    pub volume_boost: Option<EstimVolumeBoost>,
    pub params: bool,
}

#[napi(object)]
pub struct EstimAudioOutput {
    pub device: Option<String>,
    pub delay_ms: f64,
    pub volume: f64,
}

#[napi(object)]
pub struct EstimAudioSource {
    pub media: String,
    pub estim: String,
    pub music: Option<String>,
    pub swap_channels: bool,
}

#[napi(object)]
pub struct EstimAudioDevice {
    pub name: String,
    pub description: String,
}

#[napi(object)]
pub struct EstimAudioState {
    pub status: String,
    pub error: Option<String>,
}

#[napi(object)]
pub struct PainChannel {
    pub shape: String,
    pub intensity: f64,
    pub rise_ms: f64,
    pub hold_ms: f64,
    pub fall_ms: f64,
    pub gap_ms: f64,
}
#[napi(object)]
pub struct PainProfile {
    pub name: String,
    pub volume_min: f64,
    pub volume_max: f64,
    pub channels: Vec<PainChannel>,
}
impl PainProfile {
    fn into_profile(self) -> Result<bp_devices::pain::Profile> {
        let channels = self.channels.into_iter().map(|c| {
            let shape = match c.shape.as_str() {
                "saw" => bp_devices::pain::Shape::Saw,
                "sine" => bp_devices::pain::Shape::Sine,
                "square" => bp_devices::pain::Shape::Square,
                _ => return Err(Error::from_reason("Unknown pain waveform")),
            };
            Ok(bp_devices::pain::Channel { shape, intensity: c.intensity, rise_ms: c.rise_ms, hold_ms: c.hold_ms, fall_ms: c.fall_ms, gap_ms: c.gap_ms })
        }).collect::<Result<Vec<_>>>()?.try_into().map_err(|_| Error::from_reason("Pain profiles require four channels"))?;
        Ok(bp_devices::pain::Profile { name: self.name, volume_min: self.volume_min, volume_max: self.volume_max, channels })
    }
}
#[napi(object)]
pub struct PainState {
    pub name: String,
    pub intensity: f64,
    pub remaining_ms: f64,
    pub testing: bool,
}

#[napi(object)]
pub struct RampProgress {
    pub value: f64,
    pub elapsed_ms: f64,
    pub duration_ms: f64,
    pub start: f64,
    pub max: f64,
}

#[napi(object)]
pub struct ParamSource {
    pub source: String,
    pub value: Option<f64>,
    pub provider: Option<String>,
    pub provider_speed: Option<f64>,
    pub provider_period_ms: Option<f64>,
    pub kinds: Option<Vec<String>>,
    pub bias: Option<f64>,
    pub hold_on_cut: Option<bool>,
    pub hold_coverage_over: Option<f64>,
    pub jump: Option<f64>,
}

#[napi(object)]
pub struct ParamHold {
    pub value: f64,
    pub since_ms: f64,
}

#[napi]
pub fn detection_kinds() -> Vec<String> {
    bp_core::DetectKind::ALL
        .iter()
        .map(|k| k.id().to_string())
        .collect()
}

impl ParamSource {
    fn to_core(&self) -> Result<bp_core::ParamSource> {
        Ok(match self.source.as_str() {
            "restim" => bp_core::ParamSource::Restim,
            "fixed" => bp_core::ParamSource::Fixed(self.value.unwrap_or(0.5).clamp(0.0, 1.0)),
            "sweep" => bp_core::ParamSource::Sweep(match self.provider.as_deref() {
                Some("random") => bp_core::Provider::Random {
                    speed: self.provider_speed.unwrap_or(1.0).max(0.01),
                },
                None | Some("sine") => bp_core::Provider::Sine {
                    period_ms: self.provider_period_ms.unwrap_or(2000.0).max(1.0),
                },
                Some(p) => return Err(err(format!("unknown provider {p}"))),
            }),
            "audio" => bp_core::ParamSource::Audio,
            "detection" => {
                let mut mask = 0u16;
                for id in self.kinds.iter().flatten() {
                    let kind = bp_core::DetectKind::from_id(id)
                        .ok_or_else(|| err(format!("unknown detection kind {id}")))?;
                    mask |= 1 << kind.index();
                }
                let on_cut = self.hold_on_cut.unwrap_or(false);
                let coverage_over = self.hold_coverage_over.map(|v| v.clamp(0.0, 1.0));
                let hold = (on_cut || coverage_over.is_some()).then(|| bp_core::Hold {
                    on_cut,
                    coverage_over,
                    jump: self.jump.unwrap_or(1.0).clamp(0.0, 1.0),
                });
                bp_core::ParamSource::Detection(bp_core::DetectionSource {
                    kinds: mask,
                    bias: self.bias.unwrap_or(0.0).clamp(-1.0, 1.0),
                    hold,
                })
            }
            s => return Err(err(format!("unknown parameter source {s}"))),
        })
    }

    fn from_core(s: bp_core::ParamSource) -> ParamSource {
        let none = ParamSource {
            source: "restim".into(),
            value: None,
            provider: None,
            provider_speed: None,
            provider_period_ms: None,
            kinds: None,
            bias: None,
            hold_on_cut: None,
            hold_coverage_over: None,
            jump: None,
        };
        match s {
            bp_core::ParamSource::Restim => none,
            bp_core::ParamSource::Audio => ParamSource {
                source: "audio".into(),
                ..none
            },
            bp_core::ParamSource::Detection(d) => ParamSource {
                source: "detection".into(),
                kinds: Some(
                    bp_core::DetectKind::ALL
                        .iter()
                        .filter(|k| d.kinds & (1 << k.index()) != 0)
                        .map(|k| k.id().to_string())
                        .collect(),
                ),
                bias: Some(d.bias),
                hold_on_cut: d.hold.map(|h| h.on_cut),
                hold_coverage_over: d.hold.and_then(|h| h.coverage_over),
                jump: d.hold.map(|h| h.jump),
                ..none
            },
            bp_core::ParamSource::Fixed(v) => ParamSource {
                source: "fixed".into(),
                value: Some(v),
                ..none
            },
            bp_core::ParamSource::Sweep(bp_core::Provider::Random { speed }) => ParamSource {
                source: "sweep".into(),
                provider: Some("random".into()),
                provider_speed: Some(speed),
                ..none
            },
            bp_core::ParamSource::Sweep(bp_core::Provider::Sine { period_ms }) => ParamSource {
                source: "sweep".into(),
                provider: Some("sine".into()),
                provider_period_ms: Some(period_ms),
                ..none
            },
            bp_core::ParamSource::Sweep(bp_core::Provider::None) => none,
        }
    }
}

pub const AXIS_FLAG_SCRIPT: u8 = bp_core::FLAG_SCRIPT;
pub const AXIS_FLAG_DERIVED: u8 = bp_core::FLAG_DERIVED;
pub const AXIS_FLAG_LIVE: u8 = bp_core::FLAG_LIVE;
pub const AXIS_FLAG_TRACKED: u8 = bp_core::FLAG_TRACKED;

#[napi(object)]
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
    pub axis_values: Float64Array,
    pub axis_flags: Uint8Array,
    pub flags_version: f64,
    pub outputs: Vec<OutputState>,
    pub error: Option<String>,
}

#[napi(object)]
pub struct FollowState {
    pub kind: String,
    pub address: String,
    pub status: String,
    pub error: Option<String>,
    pub path: Option<String>,
    pub file_id: u32,
    pub playing: bool,
    pub time_ms: f64,
    pub duration_ms: f64,
    pub rate: f64,
}

#[napi(object)]
pub struct TrackOptions {
    pub sensitivity: Option<f64>,
    pub pace: Option<f64>,
    pub cut_threshold: Option<f64>,
    pub ease_ms: Option<f64>,
    pub flourishes: Option<bool>,
    pub clamp_jumps: Option<bool>,
}

impl TrackOptions {
    fn to_core(&self) -> bp_core::TrackOptions {
        let d = bp_core::TrackOptions::default();
        bp_core::TrackOptions {
            sensitivity: self.sensitivity.unwrap_or(d.sensitivity),
            cut_threshold: self
                .cut_threshold
                .unwrap_or(d.cut_threshold)
                .clamp(1.0, 255.0),
            ease_ms: self.ease_ms.unwrap_or(d.ease_ms).max(0.0),
            smoothing_ms: d.smoothing_ms,
            flourishes: self.flourishes.unwrap_or(d.flourishes),
            clamp_jumps: self.clamp_jumps.unwrap_or(d.clamp_jumps),
        }
    }
}

impl Default for TrackOptions {
    fn default() -> TrackOptions {
        TrackOptions {
            sensitivity: None,
            pace: None,
            cut_threshold: None,
            ease_ms: None,
            flourishes: None,
            clamp_jumps: None,
        }
    }
}

#[napi(object)]
pub struct TrackAxis {
    pub axis: String,
    pub source: String,
    pub intensity: f64,
    pub min: f64,
    pub max: f64,
    pub smoothing_ms: f64,
    pub invert: bool,
}

fn track_axes(rows: Vec<TrackAxis>, mut table: bp_core::TrackAxes) -> Result<bp_core::TrackAxes> {
    for r in rows {
        let source = match r.source.as_str() {
            "video" => bp_core::TrackSource::Video,
            "beat" => bp_core::TrackSource::Beat,
            "hero" => bp_core::TrackSource::Hero,
            "ai-motion" => bp_core::TrackSource::AiMotion,
            "ai-music" => bp_core::TrackSource::AiMusic,
            "faptap" => bp_core::TrackSource::Faptap,
            _ => bp_core::TrackSource::Off,
        };
        let min = r.min.clamp(0.0, 1.0);
        let max = r.max.clamp(min, 1.0);
        table[axis(&r.axis)?.index()] = bp_core::TrackAxis {
            source,
            intensity: r.intensity.clamp(0.0, 2.0),
            min,
            max,
            smoothing_ms: r.smoothing_ms.max(0.0),
            invert: r.invert,
        };
    }
    Ok(table)
}

#[napi(object)]
pub struct TrackRegion {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[napi(object)]
pub struct TrackSample {
    pub time_ms: f64,
    pub pos: f64,
    pub motion: Vec<f64>,
}

#[napi(object)]
pub struct GenerateState {
    pub status: String,
    pub error: Option<String>,
    pub time_ms: f64,
    pub duration_ms: f64,
    pub fps: f64,
    pub frames: f64,
    pub hits: f64,
    pub provider: Option<String>,
    pub model_ms: f64,
}

#[napi(object)]
pub struct GeneratedScript {
    pub axis: String,
    pub suffix: String,
    pub actions: f64,
    pub duration_ms: f64,
    pub json: String,
}

#[napi(object)]
pub struct GeneratedInput {
    pub axis: String,
    pub json: String,
}

#[napi(object)]
pub struct FoundBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub class: String,
    pub confidence: f64,
}

#[napi(object)]
pub struct DetectBoxes {
    pub runs: f64,
    pub boxes: Vec<FoundBox>,
}

#[napi(object)]
pub struct DetectorState {
    pub status: String,
    pub error: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub found: Option<FoundBox>,
    pub run_ms: f64,
    pub runs: f64,
    pub coverage: Vec<f64>,
}

#[napi(object)]
pub struct ModelFile {
    pub file: String,
    pub url: String,
    pub sha256: String,
}

#[napi(object)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub version: String,
    pub files: Vec<ModelFile>,
    pub bundled: bool,
    pub size_mb: u32,
    pub licence: String,
    pub licence_url: String,
    pub source_url: String,
    pub consent: bool,
}

#[napi(object)]
pub struct ModelState {
    pub status: String,
    pub error: Option<String>,
    pub model: Option<String>,
    pub version: Option<String>,
    pub provider: Option<String>,
    pub fallback: Option<String>,
    pub warmup_ms: f64,
    pub run_ms: f64,
    pub too_slow: bool,
}

#[napi(object)]
pub struct ModelVariant {
    pub width: u32,
    pub height: u32,
    pub path: String,
}

#[napi(object)]
pub struct DetectorFiles {
    pub id: String,
    pub classes: Vec<String>,
    pub files: Vec<ModelVariant>,
}

#[napi(object)]
pub struct CensorSetup {
    pub detector: DetectorFiles,
    pub skin: Option<Vec<ModelVariant>>,
    pub cache_dir: Option<String>,
}

#[napi(object)]
pub struct CensorState {
    pub status: String,
    pub error: Option<String>,
    pub serial: f64,
    pub runs: f64,
    pub run_ms: f64,
    pub boxes: Vec<f64>,
    pub mask_version: f64,
    pub mask: Option<Buffer>,
    pub mask_width: u32,
    pub mask_height: u32,
}

fn variants(files: Vec<ModelVariant>) -> Vec<bp_core::ModelVariant> {
    files.into_iter().map(|f| bp_core::ModelVariant { width: f.width, height: f.height, path: f.path.into() }).collect()
}

#[napi(object)]
pub struct MatteSetup {
    pub path: String,
    pub alpha: String,
    pub dir: String,
    pub layout: String,
}

#[napi(object)]
pub struct MatteMakeSetup {
    pub path: String,
    pub dir: String,
    pub files: Vec<ModelVariant>,
    pub cache_dir: Option<String>,
    pub layout: String,
}

#[napi(object)]
pub struct MatteMakeStatus {
    pub status: String,
    pub error: Option<String>,
    pub seconds: u32,
    pub total: u32,
}

#[napi(object)]
pub struct MatteGrid {
    pub index: f64,
    pub w: u32,
    pub h: u32,
    pub cover: Buffer,
}

#[napi(object)]
pub struct CensorTrackSetup {
    pub path: String,
    pub dir: String,
    pub models: CensorSetup,
    pub kinds: Vec<String>,
    pub key: String,
    pub layout: String,
}

#[napi(object)]
pub struct CensorLook {
    pub style: String,
    pub strength: f64,
}

#[napi(object)]
pub struct MatteStatus {
    pub status: String,
    pub error: Option<String>,
    pub ahead: f64,
    pub seconds: u32,
}

fn detector_spec(d: DetectorFiles) -> std::sync::Arc<bp_core::ModelSpec> {
    std::sync::Arc::new(bp_core::ModelSpec::new(&d.id, &d.classes, variants(d.files)))
}

fn layout_of(layout: &str) -> Result<bp_core::EyeLayout> {
    match layout {
        "mono" => Ok(bp_core::EyeLayout::Mono),
        "sbs" => Ok(bp_core::EyeLayout::Sbs),
        "ou" => Ok(bp_core::EyeLayout::Ou),
        l => Err(Error::from_reason(format!("unknown layout {l:?}"))),
    }
}

fn matte_state(state: bp_core::MatteState) -> (String, Option<String>) {
    let (status, error) = match state {
        bp_core::MatteState::Loading => ("loading", None),
        bp_core::MatteState::Running => ("running", None),
        bp_core::MatteState::Done => ("done", None),
        bp_core::MatteState::Error(e) => ("error", Some(e)),
    };
    (status.into(), error)
}

fn matte_status(s: bp_core::MatteStatus) -> MatteStatus {
    let (status, error) = matte_state(s.state);
    MatteStatus { status, error, ahead: s.ahead_s, seconds: s.seconds as u32 }
}

fn kinds_of(ids: &[String]) -> Result<Vec<bp_core::DetectKind>> {
    ids.iter().map(|id| bp_core::DetectKind::from_id(id).ok_or_else(|| err(format!("unknown detection kind {id}")))).collect()
}

#[napi(object)]
pub struct TrackState {
    pub active: bool,
    pub state: String,
    pub region: Option<TrackRegion>,
    pub auto: bool,
    pub detector: DetectorState,
    pub model: ModelState,
    pub position: f64,
    pub motion: Vec<f64>,
    pub ahead_ms: Option<f64>,
    pub fps: f64,
    pub frames: f64,
    pub cuts: f64,
    pub jumps: f64,
    pub drops: f64,
}

#[napi(object)]
pub struct Transport {
    pub kind: String,
    pub path: Option<String>,
    pub baud: Option<u32>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub url: Option<String>,
    pub profile: Option<String>,
    pub name: Option<String>,
    pub strength_a: Option<u8>,
    pub strength_b: Option<u8>,
    pub key: Option<String>,
    pub app_key: Option<String>,
    pub hosting: Option<String>,
    pub address: Option<String>,
    pub token: Option<String>,
    pub shocker: Option<String>,
    pub username: Option<String>,
    pub user_id: Option<u32>,
    pub client_id: Option<u32>,
    pub trigger: Option<OpenShockTrigger>,
}

#[napi(object)]
pub struct OpenShockTrigger {
    pub axis: String,
    pub line: f64,
    pub above: bool,
    pub control: String,
    pub intensity: u8,
}

impl OpenShockTrigger {
    fn to_core(&self) -> Result<bp_devices::OpenShockTrigger> {
        Ok(bp_devices::OpenShockTrigger {
            axis: axis(&self.axis)?,
            line: self.line.clamp(0.0, 1.0),
            above: self.above,
            control: bp_devices::OpenShockControl::from_str(&self.control)
                .ok_or_else(|| err(format!("unknown openshock control {}", self.control)))?,
            intensity: self.intensity.min(100),
        })
    }
}

fn profile(s: &str) -> Result<bp_devices::Profile> {
    bp_devices::Profile::from_str(s).ok_or_else(|| err(format!("unknown profile {s}")))
}

impl Transport {
    fn to_core(&self) -> Result<bp_devices::Transport> {
        let need = |v: &Option<String>, what: &str| {
            v.clone()
                .ok_or_else(|| err(format!("{} transport needs {what}", self.kind)))
        };
        Ok(match self.kind.as_str() {
            "serial" => bp_devices::Transport::Serial {
                path: need(&self.path, "path")?,
                baud: self.baud.unwrap_or(115_200),
            },
            "udp" => bp_devices::Transport::Udp {
                host: need(&self.host, "host")?,
                port: self.port.unwrap_or(8000),
            },
            "tcp" => bp_devices::Transport::Tcp {
                host: need(&self.host, "host")?,
                port: self.port.unwrap_or(8080),
            },
            "websocket" => bp_devices::Transport::WebSocket {
                url: need(&self.url, "url")?,
            },
            "buttplug" => bp_devices::Transport::Buttplug {
                url: self
                    .url
                    .clone()
                    .unwrap_or_else(|| "ws://127.0.0.1:12345".into()),
            },
            "ble" => bp_devices::Transport::Ble {
                name: need(&self.name, "name")?,
            },
            "ossm" => bp_devices::Transport::Ossm {
                name: self.name.clone().unwrap_or_default(),
            },
            "coyote" => bp_devices::Transport::Coyote {
                name: self.name.clone().unwrap_or_default(),
                strength_a: self.strength_a.unwrap_or(0),
                strength_b: self.strength_b.unwrap_or(0),
            },
            "handy" => bp_devices::Transport::Handy {
                key: need(&self.key, "key")?,
                app_key: self.app_key.clone().filter(|k| !k.is_empty()),
                hosting: match self.hosting.as_deref() {
                    Some("lan") => bp_devices::HandyHosting::Lan,
                    None | Some("cloud") => bp_devices::HandyHosting::Cloud,
                    Some(h) => return Err(err(format!("unknown handy hosting {h}"))),
                },
            },
            "howl" => bp_devices::Transport::Howl {
                host: need(&self.host, "host")?,
                key: need(&self.key, "key")?,
            },
            "toy" => bp_devices::Transport::Toy {
                name: self.name.clone().unwrap_or_default(),
                address: self.address.clone().unwrap_or_default(),
            },
            "pishock" => bp_devices::Transport::PiShock {
                username: need(&self.username, "username")?,
                key: need(&self.token, "token")?,
                user: self.user_id.filter(|v| *v > 0).ok_or_else(|| err("PiShock needs userId".into()))?,
                client: self.client_id.filter(|v| *v > 0).ok_or_else(|| err("PiShock needs clientId".into()))?,
                shocker: need(&self.shocker, "shocker")?.parse::<u32>().ok().filter(|v| *v > 0).ok_or_else(|| err("PiShock needs shocker".into()))?,
                trigger: self.trigger.as_ref().map(OpenShockTrigger::to_core).transpose()?.unwrap_or_default(),
            },
            "openshock" => bp_devices::Transport::OpenShock {
                url: self
                    .url
                    .clone()
                    .filter(|u| !u.trim().is_empty())
                    .unwrap_or_else(|| bp_devices::OPENSHOCK_API.into()),
                token: need(&self.token, "token")?,
                shocker: need(&self.shocker, "shocker")?,
                trigger: self
                    .trigger
                    .as_ref()
                    .map(OpenShockTrigger::to_core)
                    .transpose()?
                    .unwrap_or_default(),
            },
            k => return Err(err(format!("unknown transport {k}"))),
        })
    }
}

#[napi(object)]
pub struct AxisClamp {
    pub enabled: bool,
    pub min: f64,
    pub max: f64,
}

#[napi]
pub struct Engine {
    inner: bp_core::Engine,
    pishock_enabled: bool,
    pishock_outputs: Vec<u32>,
    buffers: Vec<Uint8Array>,
}

#[napi(object)]
pub struct SharedFrames {
    pub set: u32,
    pub handles: Vec<Buffer>,
    pub adapter: Option<String>,
}

fn parse_half(half: Option<String>) -> Result<Option<bp_player::Half>> {
    use bp_player::Half;
    Ok(match half.as_deref() {
        None => None,
        Some("left") => Some(Half::Left),
        Some("right") => Some(Half::Right),
        Some("top") => Some(Half::Top),
        Some("bottom") => Some(Half::Bottom),
        Some(other) => return Err(err(format!("unknown half {other:?}"))),
    })
}

fn external(width: u32, height: u32, buffers: &[Uint8Array]) -> Result<bp_core::External> {
    let len = width as usize * height as usize * 4;
    if buffers.len() != 3 {
        return Err(err(format!(
            "expected 3 frame buffers, got {}",
            buffers.len()
        )));
    }
    let mut out = [(0usize, 0usize); 3];
    for (i, b) in buffers.iter().enumerate() {
        if b.len() != len {
            return Err(err(format!(
                "frame buffer {i} is {} bytes, expected {len}",
                b.len()
            )));
        }
        out[i] = (b.as_ptr() as usize, len);
    }
    Ok(out)
}

#[napi]
impl Engine {
    #[napi(constructor)]
    pub fn new(
        width: u32,
        height: u32,
        buffers: Vec<Uint8Array>,
        options: Option<EngineOptions>,
    ) -> Result<Engine> {
        let ext = external(width, height, &buffers)?;
        let o = options.unwrap_or(EngineOptions {
            hz: None,
            spin_us: None,
            hwdec: None,
            verbose: None,
            bgra: None,
            async_readback: None,
            mpv_options: None,
        });
        let d = bp_core::EngineOptions::default();
        let dp = bp_player::PlayerOptions::default();
        let inner = bp_core::Engine::new(
            width,
            height,
            bp_core::EngineOptions {
                hz: o.hz.unwrap_or(d.hz),
                spin_us: o.spin_us.unwrap_or(d.spin_us),
                player: bp_player::PlayerOptions {
                    hwdec: o.hwdec,
                    verbose: o.verbose.unwrap_or(dp.verbose),
                    bgra: o.bgra.unwrap_or(dp.bgra),
                    async_readback: o.async_readback.unwrap_or(dp.async_readback),
                    stamp_frames: dp.stamp_frames,
                    hold_frames: dp.hold_frames,
                    mpv_options: o
                        .mpv_options
                        .map(|m| m.into_iter().collect())
                        .unwrap_or_default(),
                },
            },
        )
        .map_err(err)?;
        inner.player.resize(width, height, Some(ext)).map_err(err)?;
        Ok(Engine { inner, buffers, pishock_enabled: false, pishock_outputs: Vec::new() })
    }

    #[napi(ts_return_type = "Promise<boolean>")]
    pub fn started(&self) -> AsyncTask<Started> {
        AsyncTask::new(Started { startup: self.inner.player.startup().clone() })
    }

    #[napi(ts_return_type = "Promise<MediaInfo>")]
    pub fn load(
        &self,
        path: String,
        start_seconds: Option<f64>,
        variants: Option<HashMap<String, String>>,
        scripts_path: Option<String>,
        headers: Option<String>,
        signal: Option<AbortSignal>,
        script_folders: Option<Vec<String>>,
        end_seconds: Option<f64>,
    ) -> Result<AsyncTask<LoadScripts>> {
        let variants = variant_pairs(variants)?;
        self.inner.clear_estim_audio();
        Ok(AsyncTask::with_optional_signal(
            LoadScripts {
                loader: self.inner.next_load(),
                path,
                start_seconds: Some(start_seconds),
                end_seconds,
                variants,
                scripts_path,
                script_folders: script_folders.unwrap_or_default(),
                headers,
                cancelled: load_cancellation(signal.as_ref()),
            },
            signal,
        ))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn prepare(&self, path: String, scripts_path: Option<String>, script_folders: Option<Vec<String>>) -> AsyncTask<Prepare> {
        AsyncTask::new(Prepare {
            loader: self.inner.loader(),
            path,
            scripts_path,
            script_folders: script_folders.unwrap_or_default(),
        })
    }

    #[napi]
    pub fn select_variant(
        &self,
        axis_id: String,
        variant: Option<String>,
    ) -> Result<Vec<ScriptInfo>> {
        Ok(self
            .inner
            .select_variant(axis(&axis_id)?, variant)
            .into_iter()
            .map(script_info_js)
            .collect())
    }

    #[napi]
    pub fn unload(&self) -> Result<()> {
        self.inner.unload().map_err(err)
    }

    #[napi(ts_return_type = "Promise<MediaInfo>")]
    pub fn load_scripts(
        &self,
        path: String,
        variants: Option<HashMap<String, String>>,
        script_folders: Option<Vec<String>>,
        #[napi(ts_arg_type = "AbortSignal")] signal: Option<Object<'_>>,
        file_id: Option<u32>,
    ) -> Result<AsyncTask<LoadScripts>> {
        let aborted = match &signal {
            Some(signal) => signal.get::<bool>("aborted")?.unwrap_or(false),
            None => false,
        };
        let signal = signal.map(|s| AbortSignal::from_unknown(s.to_unknown())).transpose()?;
        let cancelled = load_cancellation(signal.as_ref());
        if aborted { cancelled.store(true, Ordering::Relaxed); }
        Ok(AsyncTask::with_optional_signal(
            LoadScripts {
                loader: self.inner.script_loader(file_id),
                path,
                start_seconds: None,
                end_seconds: None,
                variants: variant_pairs(variants)?,
                scripts_path: None,
                script_folders: script_folders.unwrap_or_default(),
                headers: None,
                cancelled,
            },
            signal,
        ))
    }

    #[napi]
    pub fn follow(&self, kind: String, host: String, port: Option<u16>) -> Result<()> {
        let kind = bp_core::FollowKind::from_str(&kind)
            .ok_or_else(|| err(format!("unknown follow kind {kind}")))?;
        self.inner.follow(kind, &host, port).map_err(err)
    }

    #[napi]
    pub fn follow_file(&self, path: Option<String>, fed: Option<bool>) {
        self.inner.follow_file(path.as_deref(), fed.unwrap_or(false))
    }

    #[napi]
    pub fn lookahead_frame(&self, run: u32, bytes: Uint8Array, width: u32, height: u32, time_ms: f64) {
        if bytes.len() < width as usize * height as usize * 4 {
            return;
        }
        self.inner.lookahead_frame(bp_core::FedFrame {
            run,
            bytes: bytes.to_vec(),
            width,
            height,
            time_ms,
        })
    }

    #[napi]
    pub fn unfollow(&self) {
        self.inner.unfollow()
    }

    #[napi]
    pub fn wants_frames(&self) -> bool {
        self.inner.wants_frames()
    }

    #[napi]
    pub fn set_detect_boxes(&self, wanted: bool) {
        self.inner.set_boxes_wanted(wanted)
    }

    #[napi]
    pub fn detect_boxes(&self, kinds: Vec<String>) -> DetectBoxes {
        let kinds: Vec<bp_core::DetectKind> = kinds
            .iter()
            .filter_map(|k| bp_core::DetectKind::from_id(k))
            .collect();
        let (runs, boxes) = self.inner.detect_boxes(&kinds);
        DetectBoxes {
            runs: runs as f64,
            boxes: boxes.into_iter().map(found_js).collect(),
        }
    }

    #[napi]
    pub fn follow_state(&self) -> Option<FollowState> {
        self.inner.follow_state().map(|s| {
            let (status, error) = match s.status {
                bp_core::FollowStatus::Connecting => ("connecting", None),
                bp_core::FollowStatus::Connected => ("connected", None),
                bp_core::FollowStatus::Error(e) => ("error", Some(e)),
            };
            FollowState {
                kind: s.kind.as_str().to_string(),
                address: s.address,
                status: status.to_string(),
                error,
                path: s.path,
                file_id: s.file_id,
                playing: s.playing,
                time_ms: s.time_ms,
                duration_ms: s.duration_ms,
                rate: s.rate,
            }
        })
    }

    #[napi]
    pub fn play(&self, user_initiated: Option<bool>) -> Result<()> {
        self.inner.play(user_initiated.unwrap_or(false)).map_err(err)
    }

    #[napi]
    pub fn pause(&self) -> Result<()> {
        self.inner.pause().map_err(err)
    }

    #[napi]
    pub fn seek(&self, seconds: f64) -> Result<()> {
        self.inner.seek(seconds).map_err(err)
    }

    #[napi]
    pub fn set_rate(&self, rate: f64) -> Result<()> {
        self.inner.set_rate(rate).map_err(err)
    }

    #[napi]
    pub fn set_volume(&self, volume: f64) -> Result<()> {
        self.inner.player.set_volume(volume).map_err(err)
    }

    #[napi]
    pub fn volume(&self) -> f64 {
        self.inner.player.volume()
    }

    #[napi]
    pub fn set_muted(&self, muted: bool) -> Result<()> {
        self.inner.player.set_muted(muted).map_err(err)
    }

    #[napi]
    pub fn muted(&self) -> bool {
        self.inner.player.muted()
    }

    #[napi]
    pub fn seek_exact(&self, seconds: f64) -> Result<()> {
        self.inner.seek_exact(seconds).map_err(err)
    }

    #[napi]
    pub fn frame_step(&self, forward: bool) -> Result<()> {
        self.inner.frame_step(forward).map_err(err)
    }

    #[napi]
    pub fn set_draft(
        &self,
        axis_id: String,
        at: Option<Float64Array>,
        pos: Option<Float64Array>,
    ) -> Result<()> {
        let script = match (at, pos) {
            (Some(at), Some(pos)) => Some(script_from_arrays(&at, &pos)?),
            _ => None,
        };
        self.inner.set_draft(axis(&axis_id)?, script);
        Ok(())
    }

    #[napi]
    pub fn clear_draft(&self) {
        self.inner.clear_draft()
    }

    #[napi]
    pub fn push_draft_hosted(&self) {
        self.inner.push_draft_hosted()
    }

    #[napi(ts_return_type = "Promise<RangeAnalysis>")]
    pub fn analyse_range(&self, options: AnalyseOptions) -> Result<AsyncTask<AnalyseRange>> {
        let analyser = self.inner.range_analyser().map_err(err)?;
        Ok(AsyncTask::new(AnalyseRange {
            analyser: Some(analyser),
            options: bp_core::RangeOptions {
                start_ms: options.start_ms,
                end_ms: options.end_ms,
                region: options.region.map(region_core),
                model: options.model.unwrap_or(false),
                hero: options.hero.unwrap_or(false),
                thumbs_every_ms: options.thumbs_every_ms,
                thumb_width: options.thumb_width.unwrap_or(96),
            },
        }))
    }

    #[napi]
    pub fn analyse_state(&self) -> RangeState {
        let p = self.inner.range_progress();
        let error = match &p.status {
            bp_core::RangeStatus::Error(e) => Some(e.clone()),
            _ => None,
        };
        RangeState {
            status: p.status.as_str().to_string(),
            error,
            start_ms: p.start_ms,
            end_ms: p.end_ms,
            time_ms: p.time_ms,
        }
    }

    #[napi]
    pub fn device_slider(&self) -> Option<f64> {
        self.inner.device_slider()
    }

    #[napi]
    pub fn analyse_cancel(&self) {
        self.inner.range_cancel()
    }

    #[napi]
    pub fn analyse_close(&self) {
        self.inner.range_close()
    }

    #[napi]
    pub fn global_offset_ms(&self) -> f64 {
        self.inner.global_offset_ms()
    }

    #[napi]
    pub fn set_global_offset_ms(&self, ms: f64) {
        self.inner.set_global_offset_ms(ms)
    }

    #[napi]
    pub fn axis_settings(&self, axis_id: String) -> Result<AxisSettings> {
        Ok(AxisSettings::from_core(
            &self.inner.axis_settings(axis(&axis_id)?),
        ))
    }

    #[napi]
    pub fn set_axis(&self, axis_id: String, settings: AxisSettings) -> Result<()> {
        self.inner.set_axis(axis(&axis_id)?, settings.to_core()?);
        Ok(())
    }

    #[napi]
    pub fn set_live(&self, axis_id: String, value: Option<f64>) -> Result<()> {
        self.inner.set_live(axis(&axis_id)?, value);
        Ok(())
    }

    #[napi]
    pub fn park_stroke(&self, top: bool) -> bool {
        self.inner.park_stroke(top)
    }

    #[napi]
    pub fn track_start(
        &self,
        options: Option<TrackOptions>,
        axes: Option<Vec<TrackAxis>>,
        lookahead: Option<bool>,
    ) -> Result<()> {
        let o = options.unwrap_or_default();
        let table = track_axes(axes.unwrap_or_default(), bp_core::default_track_axes())?;
        if let Some(pace) = o.pace {
            self.inner.set_pace(pace);
        }
        self.inner
            .track_start(o.to_core(), table, lookahead.unwrap_or(false));
        Ok(())
    }

    #[napi]
    pub fn set_track_axes(&self, axes: Vec<TrackAxis>) -> Result<()> {
        let table = track_axes(axes, self.inner.track_axes())?;
        self.inner.set_track_axes(table);
        Ok(())
    }

    #[napi]
    pub fn track_stop(&self) {
        self.inner.track_stop()
    }

    #[napi]
    pub fn track_playback(&self, media_ms: f64, playing: bool, rate: f64) {
        self.inner.track_playback(media_ms, playing, rate);
    }

    #[napi]
    pub fn track_frame(
        &self,
        bytes: Uint8Array,
        width: u32,
        height: u32,
        time_ms: f64,
        channels: Option<u32>,
    ) -> Result<()> {
        let channels = channels.unwrap_or(1);
        if channels != 1 && channels != 3 {
            return Err(err(format!("channels must be 1 or 3, not {channels}")));
        }
        let need = width as usize * height as usize * channels as usize;
        if bytes.len() < need {
            return Err(err(format!(
                "frame is {} bytes, expected {need}",
                bytes.len()
            )));
        }
        self.inner
            .track_frame(&bytes, channels, width, height, time_ms);
        Ok(())
    }

    #[napi]
    pub fn set_track_region(&self, region: Option<TrackRegion>) {
        self.inner.set_track_region(region.map(region_core))
    }

    #[napi]
    pub fn set_track_region_source(
        &self,
        source: String,
        region: Option<TrackRegion>,
        target: Option<String>,
    ) -> Result<()> {
        let target = match target {
            Some(id) => Some(
                bp_core::DetectKind::from_id(&id)
                    .ok_or_else(|| err(format!("unknown detection kind {id}")))?,
            ),
            None => None,
        };
        self.inner.set_detect_target(target);
        let source = match (source.as_str(), region) {
            ("auto", _) => bp_core::RegionSource::Auto,
            ("centre", _) => bp_core::RegionSource::Centre,
            ("pick", Some(r)) => bp_core::RegionSource::Pick(region_core(r)),
            ("pick", None) => return Err(err("pick needs a region".into())),
            (other, _) => return Err(err(format!("unknown region source {other}"))),
        };
        self.inner.set_track_region_source(source);
        Ok(())
    }

    #[napi]
    pub fn set_detector(&self, model: Option<DetectorFiles>, cache_dir: Option<String>) {
        self.inner.set_detector(model.map(|m| (detector_spec(m), cache_dir.map(std::path::PathBuf::from))));
    }

    #[napi]
    pub fn set_censor(&self, setup: Option<CensorSetup>, kinds: Vec<String>) -> Result<()> {
        let kinds = kinds_of(&kinds)?;
        self.inner.set_censor(setup.map(|s| {
            let models = bp_core::CensorModels { detector: detector_spec(s.detector), skin: s.skin.map(variants), cache_dir: s.cache_dir.map(std::path::PathBuf::from) };
            (models, kinds)
        }));
        Ok(())
    }

    #[napi]
    pub fn censor_run(&self, mask_version: f64) -> Option<CensorState> {
        let r = self.inner.censor_run(mask_version as u64)?;
        let (status, error) = match r.status {
            bp_core::CensorStatus::Loading => ("loading", None),
            bp_core::CensorStatus::Ready => ("ready", None),
            bp_core::CensorStatus::Error(e) => ("error", Some(e)),
        };
        let (mask_width, mask_height) = r.mask.as_ref().map_or((0, 0), |m| (m.width as u32, m.height as u32));
        Some(CensorState {
            status: status.into(),
            error,
            serial: r.serial as f64,
            runs: r.runs as f64,
            run_ms: r.run_ms,
            boxes: r.boxes.iter().flat_map(|b| [b.x, b.y, b.w, b.h]).collect(),
            mask_version: r.mask_version as f64,
            mask: r.mask.map(|m| m.data.clone().into()),
            mask_width,
            mask_height,
        })
    }

    #[napi]
    pub fn matte_start(&self, setup: MatteSetup) -> Result<()> {
        self.inner.matte_start(bp_core::MatteSetup {
            path: setup.path,
            dir: setup.dir.into(),
            maker: bp_core::MatteMaker::Alpha { alpha: setup.alpha },
            cache_dir: None,
            layout: layout_of(&setup.layout)?,
        });
        Ok(())
    }

    #[napi]
    pub fn matte_stop(&self) {
        self.inner.matte_stop()
    }

    #[napi]
    pub fn matte_status(&self) -> Option<MatteStatus> {
        self.inner.matte_status().map(matte_status)
    }

    #[napi]
    pub fn matte_grid(&self) -> Option<MatteGrid> {
        let (index, m) = self.inner.matte_grid()?;
        Some(MatteGrid { index: index as f64, w: m.w, h: m.h, cover: m.cover.clone().into() })
    }

    #[napi]
    pub fn matte_make(&self, setup: MatteMakeSetup) -> Result<()> {
        self.inner.matte_make(bp_core::MatteSetup {
            path: setup.path,
            dir: setup.dir.into(),
            maker: bp_core::MatteMaker::Passthrough { skin: variants(setup.files) },
            cache_dir: setup.cache_dir.map(std::path::PathBuf::from),
            layout: layout_of(&setup.layout)?,
        });
        Ok(())
    }

    #[napi]
    pub fn matte_make_stop(&self) {
        self.inner.matte_make_stop()
    }

    #[napi]
    pub fn matte_make_status(&self) -> Option<MatteMakeStatus> {
        let s = self.inner.matte_make_status()?;
        let (status, error) = matte_state(s.state);
        Some(MatteMakeStatus { status, error, seconds: s.seconds as u32, total: s.total })
    }

    #[napi]
    pub fn censor_track(&self, setup: Option<CensorTrackSetup>, look: Option<CensorLook>) -> Result<()> {
        let track = match setup {
            Some(s) => {
                let maker = bp_core::MatteMaker::Censor { detector: detector_spec(s.models.detector), skin: s.models.skin.map(variants), kinds: kinds_of(&s.kinds)?, key: s.key };
                Some(bp_core::MatteSetup { path: s.path, dir: s.dir.into(), maker, cache_dir: s.models.cache_dir.map(std::path::PathBuf::from), layout: layout_of(&s.layout)? })
            }
            None => None,
        };
        let look = look.map(|l| bp_core::VrCensor { blur: l.style == "blur", strength: l.strength.clamp(0.0, 1.0) as f32 });
        self.inner.censor_track(track, look);
        Ok(())
    }

    #[napi]
    pub fn censor_track_status(&self) -> Option<MatteStatus> {
        self.inner.censor_track_status().map(matte_status)
    }

    #[napi]
    pub fn beat_load(&self, path: String) {
        self.inner.beat_load(std::path::PathBuf::from(path))
    }

    #[napi]
    pub fn beat_clear(&self) {
        self.inner.beat_clear()
    }

    #[napi]
    pub fn beat_window_begin(&self, reset: bool) -> u32 {
        self.inner.beat_window_begin(reset)
    }

    #[napi]
    pub fn beat_set_window(&self, track: BeatTrackInfo, start_ms: f64, token: u32, continuous: bool) -> bool {
        self.inner.beat_set_window(bp_core::BeatTrack {
            bpm: track.bpm,
            beats: track.beats,
            loudness: track.loudness,
            onset: track.onset.into_iter().map(|v| v as f32).collect(),
            envelope: track.envelope.into_iter().map(|v| v as f32).collect(),
            duration_ms: track.duration_ms,
        }, start_ms, token, continuous)
    }

    #[napi]
    pub fn beat_window_error(&self, token: u32, error: String) {
        self.inner.beat_window_error(token, error)
    }

    #[napi]
    pub fn beat_live_start(&self) {
        self.inner.beat_live_start()
    }

    #[napi]
    pub fn beat_live_push(&self, samples: Float32Array) {
        self.inner.beat_live_push(&samples)
    }

    #[napi]
    pub fn set_beat_options(&self, options: BeatOptions) -> Result<()> {
        let defaults = bp_core::BeatOptions::default();
        let style = bp_core::BeatStyle::from_str(&options.style).unwrap_or(bp_core::BeatStyle::Strokes);
        self.inner.set_beat_options(bp_core::BeatOptions {
            style,
            volume_depth: options.volume_depth,
            bounce: options.bounce.unwrap_or(true),
            bounce_depth: options.bounce_depth.unwrap_or(defaults.bounce_depth),
            bounce_speed: options.bounce_speed.unwrap_or(defaults.bounce_speed),
            tempo_factor: if options.tempo_factor.is_finite() { options.tempo_factor.clamp(0.25, 4.0) } else { 1.0 },
        });
        Ok(())
    }

    #[napi]
    pub fn beat_state(&self) -> BeatState {
        let b = self.inner.beat_state();
        let (status, error) = match b.status {
            bp_core::BeatStatus::None => ("none", None),
            bp_core::BeatStatus::Analysing => ("analysing", None),
            bp_core::BeatStatus::Ready => ("ready", None),
            bp_core::BeatStatus::Error(e) => ("error", Some(e)),
        };
        let (music_error, percent) = match &b.music {
            bp_core::MusicStatus::Error(e) => (Some(e.clone()), 0.0),
            bp_core::MusicStatus::Watching { percent } => (None, *percent),
            bp_core::MusicStatus::Ready => (None, 100.0),
            _ => (None, 0.0),
        };
        let (full_status, full_error) = match b.full_status {
            bp_core::BeatStatus::None => ("none", None),
            bp_core::BeatStatus::Analysing => ("analysing", None),
            bp_core::BeatStatus::Ready => ("ready", None),
            bp_core::BeatStatus::Error(e) => ("error", Some(e)),
        };
        BeatState {
            status: status.to_string(),
            error,
            full_status: full_status.to_string(),
            full_error,
            bpm: b.bpm,
            beats: b.beats as f64,
            style: b.options.style.as_str().to_string(),
            volume_depth: b.options.volume_depth,
            tempo_factor: b.options.tempo_factor,
            model: MusicState {
                status: b.music.as_str().to_string(),
                percent,
                error: music_error,
            },
        }
    }

    #[napi]
    pub fn set_hero_options(&self, zone: Option<TrackRegion>, direction: String) -> Result<()> {
        let direction = bp_core::HeroDirection::from_str(&direction)
            .ok_or_else(|| err(format!("unknown direction {direction}")))?;
        self.inner.set_hero_options(
            zone.map(|z| bp_core::HeroRect {
                x: z.x,
                y: z.y,
                w: z.w,
                h: z.h,
            }),
            direction,
        );
        Ok(())
    }

    #[napi]
    pub fn set_hero_colour(
        &self,
        axis: Option<String>,
        bucket: u32,
        rule: HeroColourRule,
    ) -> Result<()> {
        let axis = axis.as_deref().map(self::axis).transpose()?;
        let flourish = bp_core::Flourish::from_str(&rule.flourish)
            .ok_or_else(|| err(format!("unknown flourish {}", rule.flourish)))?;
        self.inner.set_hero_colour(
            axis,
            bucket as usize,
            bp_core::ColourRule {
                intensity: rule.intensity.clamp(0.0, 2.0),
                flourish,
                smooth: rule.smooth.clamp(0.0, 1.0),
                ignore: rule.ignore,
            },
        );
        Ok(())
    }

    #[napi]
    pub fn set_hero_music(&self, enabled: bool, rules: Vec<HeroMusicRule>) -> Result<()> {
        let mut options = bp_core::HeroMusicOptions { enabled, ..Default::default() };
        for r in rules {
            let valid = |v: f64, lo: f64, hi: f64| v.is_finite() && v >= lo && v <= hi;
            if r.bucket as usize >= bp_core::HERO_BUCKETS
                || !valid(r.duration_ms, 100.0, 30000.0) || !valid(r.tempo, 0.25, 4.0)
                || !valid(r.intensity, 0.0, 2.0) || !valid(r.playback_speed, 0.25, 2.0)
                || r.estim_max.is_some_and(|v| !valid(v, 0.0, 1.0))
                || r.estim_max_relative.is_some_and(|v| !valid(v, 0.0, 2.0) || r.estim_max.is_some())
                || r.colour.is_some_and(|v| v > 0xffffff)
                || r.tolerance.is_some_and(|v| !valid(v, 0.0, 1.0))
                || r.vibe_max.is_some_and(|v| !valid(v, 0.0, 1.0))
                || r.stroke_speed.is_some_and(|v| !valid(v, 0.1, 20.0)) {
                return Err(err("invalid Hero music rule".to_string()));
            }
            options.rules[r.bucket as usize] = Some(bp_core::HeroMusicRule {
                duration_ms: r.duration_ms, tempo: r.tempo, intensity: r.intensity,
                playback_speed: r.playback_speed, estim_max: r.estim_max, stroke_speed: r.stroke_speed,
                vibe_max: r.vibe_max,
                estim_max_relative: r.estim_max_relative,
                colour: r.colour, tolerance: r.tolerance.unwrap_or(0.15),
            });
        }
        self.inner.set_hero_music(options);
        Ok(())
    }

    #[napi]
    pub fn effect_speed(&self) -> f64 {
        self.inner.effect_speed()
    }

    #[napi]
    pub fn set_zones(&self, enabled: bool, zones: Vec<ZoneRule>) -> Result<()> {
        let valid = |v: f64, lo: f64, hi: f64| v.is_finite() && v >= lo && v <= hi;
        let mut out = Vec::with_capacity(zones.len());
        for z in zones {
            let trigger = match z.trigger.as_str() {
                "colour" => {
                    let mut buckets = [false; bp_core::HERO_BUCKETS];
                    for b in &z.buckets {
                        let b = *b as usize;
                        if b >= bp_core::HERO_BUCKETS {
                            return Err(err("invalid zone colour".to_string()));
                        }
                        buckets[b] = true;
                    }
                    let mut matches = Vec::new();
                    for m in z.colour_matches.as_deref().unwrap_or_default() {
                        let b = m.bucket as usize;
                        if b >= bp_core::HERO_BUCKETS || !z.buckets.contains(&m.bucket) || m.colour > 0xffffff || !valid(m.tolerance, 0.0, 1.0) {
                            return Err(err("invalid zone colour match".to_string()));
                        }
                        buckets[b] = false;
                        matches.push((m.colour, m.tolerance));
                    }
                    if matches.is_empty() { bp_core::ZoneTrigger::Colour(buckets) }
                    else { bp_core::ZoneTrigger::CustomColour { buckets, matches } }
                }
                "part" => bp_core::ZoneTrigger::Part(
                    z.part.as_deref().and_then(bp_core::DetectKind::from_id).ok_or_else(|| err("invalid zone part".to_string()))?,
                ),
                other => return Err(err(format!("unknown zone trigger {other}"))),
            };
            let r = z.region;
            if !valid(r.x, 0.0, 1.0) || !valid(r.y, 0.0, 1.0) || !valid(r.w, 0.0, 1.0) || !valid(r.h, 0.0, 1.0) || r.w <= 0.0 || r.h <= 0.0
                || !valid(z.cover, 0.0, 1.0) || !valid(z.hold_ms, 0.0, 60000.0)
                || !valid(z.tempo, 0.25, 4.0) || !valid(z.intensity, 0.0, 2.0) || !valid(z.playback_speed, 0.25, 2.0)
                || z.stroke_speed.is_some_and(|v| !valid(v, 0.1, 20.0))
                || z.estim_max.is_some_and(|v| !valid(v, 0.0, 1.0))
                || z.estim_max_relative.is_some_and(|v| !valid(v, 0.0, 2.0) || z.estim_max.is_some())
                || z.vibe_max.is_some_and(|v| !valid(v, 0.0, 1.0)) {
                return Err(err("invalid zone".to_string()));
            }
            out.push(bp_core::Zone {
                id: z.id,
                rect: bp_core::DetectRect { x: r.x, y: r.y, w: r.w, h: r.h },
                trigger,
                cover: z.cover,
                hold_ms: z.hold_ms,
                effect: bp_core::EffectOverride {
                    tempo: z.tempo,
                    intensity: z.intensity,
                    playback_speed: z.playback_speed,
                    stroke_speed: z.stroke_speed,
                    estim_max: z.estim_max,
                    estim_max_relative: z.estim_max_relative,
                    vibe_max: z.vibe_max,
                },
            });
        }
        self.inner.set_zones(enabled, out);
        Ok(())
    }

    #[napi]
    pub fn zone_state(&self) -> Vec<ZoneMatch> {
        self.inner
            .zone_state()
            .into_iter()
            .map(|m| ZoneMatch { id: m.id, share: m.share, active: m.active, leading: m.leading })
            .collect()
    }

    #[napi]
    pub fn clear_hero_axis_colours(&self, axis: String) -> Result<()> {
        self.inner.clear_hero_axis_colours(self::axis(&axis)?);
        Ok(())
    }

    #[napi]
    pub fn hero_state(&self) -> HeroState {
        let h = self.inner.hero_state();
        HeroState {
            zone: h.zone.map(|z| TrackRegion {
                x: z.x,
                y: z.y,
                w: z.w,
                h: z.h,
            }),
            direction: h.direction.as_str().to_string(),
            found: h.found.map(|d| d.as_str().to_string()),
            notes: h
                .notes
                .iter()
                .map(|n| HeroNote {
                    pos: n.pos,
                    size: n.size,
                    rgb: n.rgb.iter().map(|&c| c as u32).collect(),
                })
                .collect(),
            colours: (0..bp_core::HERO_BUCKETS)
                .map(|b| HeroColour {
                    bucket: b as u32,
                    name: bp_core::HERO_BUCKET_NAMES[b].to_string(),
                    intensity: h.colours[b].intensity,
                    flourish: h.colours[b].flourish.as_str().to_string(),
                    smooth: h.colours[b].smooth,
                    ignore: h.colours[b].ignore,
                    seen: h.seen[b],
                })
                .collect(),
            next_hit_ms: h.next_hit_ms,
            hits: h.hits as f64,
        }
    }

    #[napi]
    pub fn set_detect_options(&self, interval_ms: f64, padding: f64) {
        self.inner.set_detect_options(bp_core::DetectOptions {
            interval_ms: interval_ms.max(100.0),
            padding: padding.clamp(0.0, 2.0),
        })
    }

    #[napi]
    pub fn set_track_options(&self, options: TrackOptions) {
        if let Some(pace) = options.pace {
            self.inner.set_pace(pace);
        }
        self.inner.set_track_options(options.to_core())
    }

    #[napi]
    pub fn set_model(
        &self,
        kind: String,
        model: Option<String>,
        path: Option<String>,
        metadata: Option<String>,
        cache_dir: Option<String>,
    ) -> Result<()> {
        let kind = bp_core::ModelKind::from_id(&kind)
            .ok_or_else(|| err(format!("unknown model kind {kind}")))?;
        if kind == bp_core::ModelKind::Detector {
            if model.is_some() {
                return Err(err("a detector loads through setDetector".to_string()));
            }
            self.set_detector(None, None);
            return Ok(());
        }
        let load = match (model, path, metadata) {
            (Some(id), Some(path), Some(metadata)) => {
                let spec = bp_core::AI_MODELS
                    .iter()
                    .find(|m| m.id == id && m.kind == kind)
                    .ok_or_else(|| err(format!("unknown {} model {id}", kind.id())))?;
                Some((
                    spec,
                    std::path::PathBuf::from(path),
                    std::path::PathBuf::from(metadata),
                    cache_dir.map(std::path::PathBuf::from),
                ))
            }
            _ => None,
        };
        self.inner.set_model(kind, load);
        Ok(())
    }

    #[napi]
    pub fn model_state(&self, kind: String) -> Result<ModelState> {
        let kind = bp_core::ModelKind::from_id(&kind)
            .ok_or_else(|| err(format!("unknown model kind {kind}")))?;
        Ok(model_state_js(self.inner.model_state(kind)))
    }

    #[napi]
    pub fn track_state(&self) -> TrackState {
        let s = self.inner.track_state();
        TrackState {
            active: s.active,
            state: s.state.as_str().to_string(),
            region: s.region.map(region_js),
            auto: s.auto,
            detector: detector_js(s.detect),
            model: model_state_js(s.model),
            position: s.position,
            motion: s.motion.to_vec(),
            ahead_ms: s.ahead_ms,
            fps: s.fps,
            frames: s.frames as f64,
            cuts: s.cuts as f64,
            jumps: s.jumps as f64,
            drops: s.drops as f64,
        }
    }

    #[napi]
    pub fn track_trace(&self) -> Vec<TrackSample> {
        self.inner
            .track_trace()
            .into_iter()
            .map(track_sample_js)
            .collect()
    }

    #[napi]
    pub fn track_samples(&self, since_ms: f64) -> Vec<TrackSample> {
        self.inner
            .track_samples(since_ms)
            .into_iter()
            .map(track_sample_js)
            .collect()
    }

    #[napi(ts_return_type = "Promise<GeneratedScript[]>")]
    pub fn generate(&self) -> Result<AsyncTask<Generate>> {
        let generation = self.inner.generate().map_err(err)?;
        Ok(AsyncTask::new(Generate {
            generation: Some(generation),
        }))
    }

    #[napi]
    pub fn generate_state(&self) -> GenerateState {
        let p = self.inner.generate_progress();
        let error = match &p.status {
            bp_core::GenerateStatus::Error(e) => Some(e.clone()),
            _ => None,
        };
        GenerateState {
            status: p.status.as_str().to_string(),
            error,
            time_ms: p.time_ms,
            duration_ms: p.duration_ms,
            fps: p.fps,
            frames: p.frames as f64,
            hits: p.hits as f64,
            provider: p.provider.map(str::to_string),
            model_ms: p.model_ms,
        }
    }

    #[napi]
    pub fn generate_cancel(&self) {
        self.inner.generate_cancel()
    }

    #[napi]
    pub fn set_generated(&self, scripts: Vec<GeneratedInput>) -> Result<()> {
        let parsed = scripts
            .into_iter()
            .map(|s| {
                Ok((
                    axis(&s.axis)?,
                    bp_script::Script::parse(&s.json).map_err(err)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        self.inner.set_generated(parsed);
        Ok(())
    }

    #[napi]
    pub fn connect(&mut self, transport: Transport) -> Result<u32> {
        if transport.kind == "pishock" && !self.pishock_enabled { return Err(err("Supporter only".into())); }
        let p = transport
            .profile
            .as_deref()
            .map(profile)
            .transpose()?
            .unwrap_or_default();
        let id = self.inner.connect(transport.to_core()?, p);
        if transport.kind == "pishock" { self.pishock_outputs.push(id); }
        Ok(id)
    }

    #[napi]
    pub fn set_pishock_enabled(&mut self, enabled: bool) {
        self.pishock_enabled = enabled;
        if !enabled {
            for id in self.pishock_outputs.drain(..) { self.inner.disconnect(id); }
        }
    }

    #[napi]
    pub fn set_output_profile(&self, id: u32, profile_name: String) -> Result<bool> {
        Ok(self.inner.set_output_profile(id, profile(&profile_name)?))
    }

    #[napi(ts_args_type = "id: number, mode: 'auto' | 'single-axis' | 'multi-axis'")]
    pub fn set_output_script_mode(&self, id: u32, mode: String) -> Result<bool> {
        let mode = match mode.as_str() {
            "auto" => bp_core::OutputScriptMode::Auto,
            "single-axis" => bp_core::OutputScriptMode::SingleAxis,
            "multi-axis" => bp_core::OutputScriptMode::MultiAxis,
            _ => return Err(err("unknown output script mode".into())),
        };
        Ok(self.inner.set_output_script_mode(id, mode))
    }

    #[napi]
    pub fn take_inputs(&self) -> Vec<DeviceInput> {
        self.inner
            .take_inputs()
            .into_iter()
            .map(|i| DeviceInput {
                output: i.output,
                name: i.name,
            })
            .collect()
    }

    #[napi]
    pub fn disconnect(&mut self, id: u32) -> bool {
        self.pishock_outputs.retain(|kept| *kept != id);
        self.inner.disconnect(id)
    }

    #[napi]
    pub fn set_output_feature_axis(
        &self,
        id: u32,
        feature: u32,
        axis_id: Option<String>,
    ) -> Result<bool> {
        let axis = axis_id.as_deref().map(axis).transpose()?;
        Ok(self.inner.set_output_feature_axis(id, feature, axis))
    }

    #[napi]
    pub fn set_output_feature_level(&self, id: u32, feature: u32, level: Option<FeatureLevel>) -> Result<bool> {
        let level = level
            .map(|l| {
                if ![l.from, l.to, l.floor, l.cap].iter().all(|v| v.is_finite()) {
                    return Err(err("feature level values must be finite".into()));
                }
                Ok::<_, Error>(bp_devices::LevelMap { from: l.from, to: l.to, floor: l.floor, cap: l.cap }.validated())
            })
            .transpose()?;
        Ok(self.inner.set_output_feature_level(id, feature, level))
    }

    #[napi]
    pub fn set_stop_on_pause(&self, on: bool) {
        self.inner.set_stop_on_pause(on);
    }

    #[napi]
    pub fn stop_on_pause(&self) -> bool {
        self.inner.stop_on_pause()
    }

    #[napi]
    pub fn set_output_vibration(&self, id: u32, vibration: Option<VibrationConfig>) -> Result<bool> {
        let vibration = vibration
            .map(|v| {
                if !v.depth.is_finite() || !v.hz.is_finite() {
                    return Err(err("vibration depth and hz must be finite".into()));
                }
                Ok::<_, Error>(bp_devices::Vibration {
                    source: axis(&v.source)?,
                    depth: v.depth.clamp(0.0, 1.0),
                    hz: v.hz.clamp(0.0, 50.0),
                })
            })
            .transpose()?;
        Ok(self.inner.set_output_vibration(id, vibration))
    }

    #[napi]
    pub fn set_output_delay(&self, id: u32, ms: f64) -> Result<bool> {
        if !ms.is_finite() {
            return Err(err("delay must be finite".into()));
        }
        Ok(self.inner.set_output_delay(id, ms.clamp(-5000.0, 5000.0)))
    }

    #[napi(ts_args_type = "id: number, interval: 'points' | number | null")]
    pub fn set_output_interval(&self, id: u32, interval: Option<Either<String, f64>>) -> Result<bool> {
        let interval = match interval {
            None => bp_devices::Interval::Auto,
            Some(Either::A(mode)) if mode == "points" => bp_devices::Interval::Points,
            Some(Either::B(ms)) if ms.is_finite() => {
                bp_devices::Interval::Fixed((ms.round() as u32).clamp(bp_devices::FIXED_MIN_MS, bp_devices::FIXED_MAX_MS))
            }
            _ => return Err(err("unknown output interval".into())),
        };
        Ok(self.inner.set_output_interval(id, interval))
    }

    #[napi]
    pub fn set_coyote_strength(&self, id: u32, a: u8, b: u8) -> bool {
        self.inner.set_coyote_strength(id, a, b)
    }

    #[napi]
    pub fn set_openshock_trigger(&self, id: u32, trigger: OpenShockTrigger) -> Result<bool> {
        Ok(self.inner.set_openshock_trigger(id, trigger.to_core()?))
    }

    #[napi]
    pub fn clear_playback_end(&self) -> Result<()> {
        self.inner.clear_playback_end().map_err(err)
    }

    #[napi]
    pub fn stop_sensation(&self, seconds: f64) -> bool {
        self.inner.stop_sensation(seconds)
    }

    #[napi]
    pub fn start_sensation(&self) {
        self.inner.start_sensation();
    }

    #[napi]
    pub fn reset_sensation(&self) {
        self.inner.reset_sensation();
    }

    #[napi]
    pub fn halt_sensation(&self) { self.inner.halt_sensation(); }

    #[napi]
    pub fn resume_sensation(&self) { self.inner.resume_sensation(); }

    #[napi]
    pub fn hold_sensation(&self, held: bool) { self.inner.hold_sensation(held); }

    #[napi]
    pub fn apply_pain(&self, profile: PainProfile, intensity: f64, seconds: f64) -> Result<bool> {
        Ok(self.inner.apply_pain(profile.into_profile()?, intensity, seconds, false))
    }

    #[napi]
    pub fn test_pain(&self, profile: PainProfile) -> Result<bool> {
        Ok(self.inner.apply_pain(profile.into_profile()?, 0.0, 6.0, true))
    }

    #[napi]
    pub fn stop_pain(&self) { self.inner.stop_pain(); }

    #[napi]
    pub fn pain_state(&self) -> Option<PainState> {
        self.inner.pain_state().map(|p| PainState { name: p.name, intensity: p.intensity, remaining_ms: p.remaining_ms, testing: p.testing })
    }

    #[napi]
    pub fn set_output_session_scale(&self, id: u32, scale: f64) -> bool {
        self.inner.set_output_session_scale(id, scale)
    }

    #[napi]
    pub fn set_output_clamp(&self, id: u32, axis_id: String, clamp: AxisClamp) -> Result<bool> {
        Ok(self.inner.set_output_clamp(
            id,
            axis(&axis_id)?,
            bp_devices::AxisClamp {
                enabled: clamp.enabled,
                min: clamp.min.clamp(0.0, 1.0),
                max: clamp.max.clamp(0.0, 1.0),
            },
        ))
    }

    #[napi]
    pub fn output_clamps(&self, id: u32) -> Option<Vec<AxisClamp>> {
        self.inner.output_clamps(id).map(|c| {
            c.iter()
                .map(|c| AxisClamp {
                    enabled: c.enabled,
                    min: c.min,
                    max: c.max,
                })
                .collect()
        })
    }

    #[napi]
    pub fn set_output_ramp(&self, id: u32, config: RampConfig) -> bool {
        self.inner.set_output_ramp(
            id,
            bp_core::RampConfig {
                enabled: config.enabled,
                start: config.start,
                max: config.max,
                duration_ms: config.duration_ms,
            },
        )
    }

    #[napi]
    pub fn restart_output_ramp(&self, id: u32) -> bool {
        self.inner.restart_output_ramp(id)
    }

    #[napi]
    pub fn test_output(&self, id: u32) -> bool {
        self.inner.test_output(id)
    }

    #[napi]
    pub fn output_ramp(&self, id: u32) -> Option<RampConfig> {
        self.inner.output_ramp(id).map(|c| RampConfig {
            enabled: c.enabled,
            start: c.start,
            max: c.max,
            duration_ms: c.duration_ms,
        })
    }

    #[napi]
    pub fn start_intiface(&self, port: u16) -> Result<()> {
        self.inner.start_intiface(port).map_err(err)
    }

    #[napi]
    pub fn stop_intiface(&self) {
        self.inner.stop_intiface()
    }

    #[napi]
    pub fn intiface_state(&self) -> Option<IntifaceState> {
        self.inner.intiface_status().map(|s| IntifaceState {
            port: s.port,
            clients: s.clients as u32,
            client: s.client,
        })
    }

    #[napi]
    pub fn set_param_source(&self, axis_id: String, source: ParamSource) -> Result<()> {
        let a = axis(&axis_id)?;
        if !self.inner.set_param_source(a, source.to_core()?) {
            return Err(err(format!("{axis_id} is not a restim parameter axis")));
        }
        Ok(())
    }

    #[napi]
    pub fn param_source(&self, axis_id: String) -> Result<ParamSource> {
        Ok(ParamSource::from_core(
            self.inner.param_source(axis(&axis_id)?),
        ))
    }

    #[napi]
    pub fn set_estim(&self, options: EstimOptions) -> Result<()> {
        let boost = match options.volume_boost {
            Some(b) => {
                let source = axis(&b.axis)?;
                if !matches!(source.kind(), bp_script::Kind::Position | bp_script::Kind::Rotation) {
                    return Err(err("volume boost requires a position or rotation axis".into()));
                }
                bp_devices::ramp::VolumeBoost { enabled: b.enabled, axis: source, amount: b.amount }
            }
            None => bp_devices::ramp::VolumeBoost::default(),
        };
        self.inner.set_estim(bp_core::EstimOptions {
            contrast: options.contrast,
            volume_floor: options.volume_floor.unwrap_or(bp_core::EstimOptions::default().volume_floor),
            volume_max: options.volume_max.unwrap_or(1.0),
            volume_boost: boost,
            params: options.params,
        });
        Ok(())
    }

    #[napi]
    pub fn set_estim_audio_output(&self, output: EstimAudioOutput) {
        self.inner.set_estim_audio_output(bp_core::EstimAudioOptions {
            device: output.device.filter(|d| !d.is_empty()),
            delay_ms: if output.delay_ms.is_finite() { output.delay_ms.clamp(-5000.0, 5000.0) } else { 0.0 },
            volume: if output.volume.is_finite() { output.volume.clamp(0.0, 1.0) } else { 0.0 },
        });
    }

    #[napi]
    pub fn set_estim_audio(&self, source: Option<EstimAudioSource>) {
        self.inner.set_estim_audio(source.map(|s| bp_core::EstimAudioPlan { media: s.media, estim: s.estim, music: s.music, swap_channels: s.swap_channels }));
    }

    #[napi]
    pub fn estim_audio_devices(&self) -> Result<Vec<EstimAudioDevice>> {
        Ok(self.inner.estim_audio_devices().map_err(err)?.into_iter().map(|d| EstimAudioDevice { name: d.name, description: d.description }).collect())
    }

    #[napi]
    pub fn estim_audio_state(&self) -> EstimAudioState {
        let status = self.inner.estim_audio_status();
        let error = match &status {
            bp_core::EstimAudioStatus::Error(e) => Some(e.clone()),
            _ => None,
        };
        EstimAudioState { status: status.as_str().to_string(), error }
    }

    #[napi]
    pub fn estim(&self) -> EstimOptions {
        let o = self.inner.estim();
        EstimOptions {
            contrast: o.contrast,
            volume_floor: Some(o.volume_floor),
            volume_max: Some(o.volume_max),
            volume_boost: Some(EstimVolumeBoost { enabled: o.volume_boost.enabled, axis: o.volume_boost.axis.id().into(), amount: o.volume_boost.amount }),
            params: o.params,
        }
    }

    #[napi]
    pub fn param_hold(&self, axis_id: String) -> Result<Option<ParamHold>> {
        Ok(self
            .inner
            .param_hold(axis(&axis_id)?)
            .map(|(value, since_ms)| ParamHold { value, since_ms }))
    }

    #[napi]
    pub fn wants_cuts(&self) -> bool {
        self.inner.wants_cuts()
    }

    #[napi]
    pub fn state(&self) -> EngineState {
        let s = self.inner.state();
        EngineState {
            time_ms: s.time_ms,
            seek_generation: s.seek_generation,
            playback_ended: s.playback_ended,
            duration_ms: s.duration_ms,
            paused: s.paused,
            rate: s.rate,
            loaded: s.loaded,
            following: s.following,
            video_width: s.video_width,
            video_height: s.video_height,
            axis_values: Float64Array::new(s.axis_values.to_vec()),
            axis_flags: Uint8Array::new(s.axis_flags.to_vec()),
            flags_version: s.flags_version as f64,
            error: s.error,
            outputs: s
                .outputs
                .into_iter()
                .map(|o| {
                    let (status, error) = match o.status {
                        bp_devices::Status::Connecting => ("connecting", None),
                        bp_devices::Status::Connected => ("connected", None),
                        bp_devices::Status::Error(e) => ("error", Some(e)),
                    };
                    OutputState {
                        sent_values: bp_script::Axis::ALL.into_iter().filter_map(|a| o.sent[a.index()].map(|v| (a.id().to_string(), v as f64 / 9999.0))).collect(),
                        id: o.id,
                        kind: o.kind.to_string(),
                        address: o.address,
                        profile: o.profile.as_str().to_string(),
                        status: status.to_string(),
                        error,
                        device: o.device,
                        tcode: o.tcode,
                        ramp: o.ramp.map(|r| RampProgress {
                            value: r.value,
                            elapsed_ms: r.elapsed_ms,
                            duration_ms: r.duration_ms,
                            start: r.start,
                            max: r.max,
                        }),
                        howl: o.howl.map(|h| HowlStatus {
                            playing: h.playing,
                            position: h.position,
                            title: h.title,
                            power_a: h.power_a,
                            power_b: h.power_b,
                            mute: h.mute,
                        }),
                        ossm: o.ossm.map(|s| OssmStatus {
                            state: s.state,
                            speed: s.speed,
                            position_mm: s.position_mm,
                        }),
                        features: o
                            .features
                            .into_iter()
                            .map(|f| OutputFeature {
                                index: f.index,
                                kind: f.kind.to_string(),
                                description: f.description,
                                axis: f.axis.map(|a| a.id().to_string()),
                                speed: f.speed,
                                level: f.level,
                                input: f.input,
                            })
                            .collect(),
                        battery: o.battery,
                    }
                })
                .collect(),
        }
    }

    #[napi]
    pub fn output_stats(&self, id: u32) -> Option<OutputStats> {
        self.inner.output_stats(id).map(|s| OutputStats {
            lines_sent: s.lines_sent as f64,
            write_us: s.write.into(),
            received: s.received,
        })
    }

    #[napi]
    pub fn tick_stats(&self) -> EngineTickStats {
        let t = self.inner.tick_stats();
        EngineTickStats {
            hz: t.hz,
            realtime: t.realtime,
            late_us: t.late.into(),
            work_us: t.work.into(),
        }
    }

    #[napi]
    pub fn set_presenting(&self, on: bool) -> Result<()> {
        self.inner.set_presenting(on).map_err(err)
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn vr_start(&self) -> AsyncTask<VrWait> {
        AsyncTask::new(VrWait { reply: self.inner.player.vr_start(), stop: false })
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn vr_stop(&self) -> AsyncTask<VrWait> {
        AsyncTask::new(VrWait { reply: self.inner.player.vr_stop(), stop: true })
    }

    #[napi]
    pub fn vr_view(&self, view: VrView) -> Result<()> {
        let v = bp_player::VrView::parse(&view.kind, &view.layout, view.fov, view.arc, view.swap_eyes).map_err(vr_err)?.with_ipd(view.ipd);
        self.inner.player.vr_view(v).map_err(vr_err)
    }

    #[napi]
    pub fn vr_recentre(&self, keep_recline: Option<bool>) -> Result<()> {
        self.inner.player.vr_recentre(keep_recline.unwrap_or(false)).map_err(vr_err)
    }

    #[napi]
    pub fn vr_turn(&self, degrees: f64) -> Result<()> {
        self.inner.player.vr_turn(degrees as f32).map_err(vr_err)
    }

    #[napi]
    pub fn vr_screen(&self, degrees: f64) -> Result<()> {
        self.inner.player.vr_screen(degrees as f32).map_err(vr_err)
    }

    #[napi]
    pub fn vr_passthrough(&self, passthrough: VrPassthrough) -> Result<()> {
        let video = passthrough.video.map(|k| bp_player::VrKey::parse(&k.mode, k.key, &k.feather, k.feather_px)).transpose().map_err(vr_err)?;
        self.inner.player.vr_passthrough(bp_player::VrPassthrough { video, room: passthrough.room, idle: passthrough.idle });
        Ok(())
    }

    #[napi]
    pub fn vr_pick(&self, hand: Option<String>) -> Result<()> {
        let hand = hand.map(|h| hand_index(&h)).transpose()?;
        self.inner.player.vr_pick(hand);
        Ok(())
    }

    #[napi]
    pub fn vr_legend(&self, hand: Option<String>) -> Result<()> {
        let hand = hand.map(|h| hand_index(&h)).transpose()?;
        self.inner.player.vr_legend(hand);
        Ok(())
    }

    #[napi]
    pub fn vr_hands(&self, models: Vec<String>, rays: Vec<String>) -> Result<()> {
        let set = |hands: &[String]| -> Result<[bool; 2]> {
            let mut on = [false; 2];
            for h in hands {
                on[hand_index(h)?] = true;
            }
            Ok(on)
        };
        self.inner.player.vr_hands(set(&models)?, set(&rays)?);
        Ok(())
    }

    #[napi]
    pub fn vr_picks(&self) -> Vec<VrPick> {
        let side = |hand: usize| if hand == 0 { "left" } else { "right" }.to_string();
        self.inner
            .player
            .vr_picks()
            .into_iter()
            .map(|p| match p {
                bp_player::VrPick::Pick { hand, u, v } => VrPick { kind: "pick".into(), hand: side(hand), u: u as f64, v: v as f64 },
                bp_player::VrPick::Cancel { hand } => VrPick { kind: "cancel".into(), hand: side(hand), u: 0.0, v: 0.0 },
            })
            .collect()
    }

    #[napi]
    pub fn vr_shortcuts(&self) -> Vec<String> {
        self.inner.player.vr_shortcuts().into_iter().map(|s| s.name().into()).collect()
    }

    #[napi]
    pub fn vr_buzz(&self, hand: String, buzz: String) -> Result<()> {
        let hand = hand_index(&hand)?;
        let buzz = bp_vr::Buzz::from_name(&buzz).ok_or_else(|| Error::from_reason(format!("unknown buzz {buzz:?}")))?;
        self.inner.player.vr_buzz(hand, buzz);
        Ok(())
    }

    #[napi]
    pub fn vr_aim(&self) -> VrAim {
        let status = self.inner.player.vr_status();
        let [left, right] = status.as_ref().map(|s| s.aim).unwrap_or_default();
        let stick = status.and_then(|s| s.stick).map(|v| v.map(f64::from).to_vec());
        VrAim { left: left.map(VrRay::from), right: right.map(VrRay::from), stick }
    }

    #[napi]
    pub fn vr_state(&self) -> Option<VrState> {
        self.inner.player.vr_status().map(|s| VrState {
            active: s.active,
            error: s.error,
            quit: s.quit,
            hmd_name: s.hmd_name,
            mounted: s.mounted,
            lost_tracking: s.lost_tracking,
            focused: s.focused,
            presses: s.presses,
            turn: s.turn as f64,
            dragging: s.dragging,
            refresh_hz: s.refresh_hz as f64,
            width: s.width,
            height: s.height,
            fps: s.fps as f64,
            frames: s.frames as f64,
        })
    }

    #[napi]
    pub fn vr_headset(&self) -> Option<VrHeadset> {
        bp_vr::headset().map(|h| VrHeadset { driver: h.driver, system: h.system, model: h.model })
    }

    #[napi]
    pub fn video_fps(&self) -> f64 {
        self.inner.player.video_fps()
    }

    #[napi]
    pub fn hwdec(&self) -> String {
        self.inner.player.hwdec_current()
    }

    #[napi]
    pub fn set_hwdec(&self, value: String) -> Result<()> {
        let v = match value.as_str() {
            "auto" => default_hwdec(),
            other => other,
        };
        self.inner.set_hwdec(v).map_err(err)
    }

    #[napi]
    pub fn enhance_capabilities(&self) -> EnhanceCapabilities {
        let c = self.inner.player.enhance_capabilities();
        EnhanceCapabilities {
            vsr: c.vsr,
            apple_vsr: c.apple_vsr,
            frame_gen: c.frame_gen,
            dlss: c.dlss,
            vsr_reason: c.vsr_reason,
            apple_vsr_reason: c.apple_vsr_reason,
            frame_gen_reason: c.frame_gen_reason,
            dlss_reason: c.dlss_reason,
            gpu: c.gpu,
        }
    }

    #[napi]
    pub fn set_enhance(&self, options: EnhanceOptions) -> Result<()> {
        let upscaler = bp_player::Upscaler::parse(&options.upscaler)
            .ok_or_else(|| err(format!("unknown upscaler {}", options.upscaler)))?;
        let target_fps = options.target_fps.filter(|f| *f > 0.0);
        let dlss = match options.dlss {
            Some(d) => parse_dlss(d).map_err(err)?,
            None => bp_player::DlssOptions::default(),
        };
        self.inner
            .player
            .set_enhance(bp_player::EnhanceOptions {
                upscaler,
                target_fps,
                dlss,
            })
            .map_err(err)
    }

    #[napi]
    pub fn enhance_state(&self) -> EnhanceState {
        let s = self.inner.player.enhance_state();
        EnhanceState {
            switched_off: s.switched_off.map(|off| SwitchedOff {
                id: off.id,
                feature: off.feature.into(),
                cause: off.why.as_str().into(),
                detail: off.detail,
            }),
            upscaler: s.upscaler.as_str().to_string(),
            upscaling: s.upscaling,
            factor: s.factor,
            source_width: s.source.0,
            source_height: s.source.1,
            output_width: s.output.0,
            output_height: s.output.1,
            frame_gen: s.frame_gen,
            target_fps: s.target_fps,
            reason: s.reason,
        }
    }

    #[napi]
    pub fn video_width(&self) -> u32 {
        self.inner.video_size().0
    }

    #[napi]
    pub fn video_height(&self) -> u32 {
        self.inner.video_size().1
    }

    #[napi]
    pub fn bgra(&self) -> bool {
        self.inner.player.bgra()
    }

    #[napi]
    pub fn width(&self) -> u32 {
        self.inner.player.size().0
    }

    #[napi]
    pub fn height(&self) -> u32 {
        self.inner.player.size().1
    }

    #[napi]
    pub fn resize(&mut self, width: u32, height: u32, buffers: Vec<Uint8Array>, half: Option<String>) -> Result<()> {
        let ext = external(width, height, &buffers)?;
        self.inner
            .player
            .resize_half(width, height, Some(ext), parse_half(half)?)
            .map_err(err)?;
        self.buffers = buffers;
        Ok(())
    }

    #[napi]
    pub fn resize_shared(&mut self, width: u32, height: u32, half: Option<String>) -> Result<SharedFrames> {
        let slots = self.inner.player.resize_shared(width, height, parse_half(half)?).map_err(err)?;
        self.buffers = Vec::new();
        Ok(SharedFrames { set: slots.set, handles: slots.handles.iter().map(|h| (*h as u64).to_le_bytes().to_vec().into()).collect(), adapter: slots.adapter })
    }

    #[napi]
    pub fn release_frame(&self, set: u32, index: u32) {
        self.inner.player.release_frame(set, index as usize);
    }

    #[napi]
    pub fn acquire(&self) -> i32 {
        self.inner.player.acquire().map(|i| i as i32).unwrap_or(-1)
    }

    #[napi]
    pub fn frame_serial(&self) -> f64 {
        self.inner.frame_serial() as f64
    }

    #[napi]
    pub fn stats(&self) -> RenderStats {
        let s = self.inner.player.stats();
        RenderStats {
            frames: s.frames as f64,
            dropped: s.dropped as f64,
            skipped: s.skipped as f64,
            render_errors: s.render_errors as f64,
            gl_errors: s.gl_errors as f64,
            last_gl_error: s.last_gl_error,
            render_ms: s.render.into(),
            readback_ms: s.readback.into(),
            interval_ms: s.interval.into(),
            present_ms: s.present.into(),
        }
    }

    #[napi]
    pub fn take_log(&self) -> Vec<String> {
        self.inner.player.take_log()
    }

    #[napi]
    pub fn close(&mut self) {
        self.inner.close()
    }

    #[napi]
    pub fn vr_portals(&self, scene: VrPortalScene) -> Result<()> {
        let s = portal_scene(scene).map_err(err)?;
        self.inner.player.vr_portals(s).map_err(err)
    }

    #[napi]
    pub fn vr_still(&self, slot: u32, rgba: Uint8Array, info: VrStillInfo) -> Result<()> {
        let info = bp_player::portals::StillInfo {
            equirect: match info.kind.as_str() {
                "equirect" => true,
                "poster" => false,
                k => return Err(err(format!("unknown still kind {k:?}"))),
            },
            half_h_deg: info.half_h_deg,
            half_v_deg: info.half_v_deg,
            width: info.width,
            height: info.height,
            key: info.key,
        };
        self.inner.player.vr_still(slot, &rgba, info).map_err(err)
    }

    #[napi]
    pub fn vr_still_drop(&self, slot: u32) -> Result<()> {
        self.inner.player.vr_still_drop(slot).map_err(err)
    }

    #[napi]
    pub fn vr_dive(&self, dive: VrDive) -> Result<()> {
        let d = bp_player::portals::Dive {
            kind: bp_player::portals::DiveKind::parse(&dive.kind).map_err(err)?,
            key: dive.key,
            start_ms: dive.start_ms,
            slide_ms: dive.slide_ms,
            same: dive.same,
            full: dive.full,
            screen_deg: dive.screen_deg,
            aspect: dive.aspect,
        };
        self.inner.player.vr_dive(d).map_err(err)
    }

    #[napi]
    pub fn vr_dive_reverse(&self, at_ms: f64, failed: bool) -> Result<()> {
        self.inner.player.vr_dive_reverse(at_ms, failed).map_err(err)
    }

    #[napi]
    pub fn vr_portal_status(&self) -> VrPortalStatus {
        let s = self.inner.player.vr_portal_status();
        VrPortalStatus { phase: s.phase.into(), key: s.key, elapsed_ms: s.elapsed_ms, live_at_ms: s.live_at_ms, done: s.done, undone: s.undone }
    }

    #[napi]
    pub fn vr_keyframe_start(&self, on: bool) {
        self.inner.player.vr_keyframe_start(on)
    }

    #[napi]
    pub fn vr_dev_eye(&self, offset: Option<Vec<f64>>) -> Result<()> {
        let offset = match offset.as_deref() {
            None => None,
            Some(&[x, y, z]) => Some([x, y, z]),
            Some(_) => return Err(err("an eye offset needs three numbers".into())),
        };
        self.inner.player.vr_dev_eye(offset);
        Ok(())
    }

    #[napi]
    pub fn vr_dev_debug(&self, on: bool) {
        self.inner.player.vr_dev_debug(on)
    }

    #[napi]
    pub fn vr_dev_hold(&self, on: bool) {
        self.inner.player.vr_dev_hold(on)
    }

    #[napi]
    pub fn vr_portal_dump(&self) -> String {
        self.inner.player.vr_portal_dump()
    }

    #[napi]
    pub fn vr_mirror(&self, prefix: String) -> Result<()> {
        self.inner.player.vr_mirror(prefix).map_err(err)
    }

    #[napi]
    pub fn vr_trace(&self, phase: String, key: String, at_ms: Option<f64>) {
        self.inner.player.vr_trace(&phase, &key, at_ms)
    }

    #[napi]
    pub fn vr_frames(&self, since_ms: f64) -> String {
        bp_player::frame_log::json(since_ms)
    }
}

#[napi(object)]
pub struct VrKeyframe {
    pub from: f64,
    pub to: f64,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub ease: String,
}

#[napi(object)]
pub struct VrPortalBand {
    pub band: String,
    pub pose: Vec<f64>,
    pub metres: f64,
    pub curvature: f64,
    pub width: u32,
    pub height: u32,
}

#[napi(object)]
pub struct VrPortalItem {
    pub key: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub corner: f64,
    pub lift_m: f64,
    pub grow: f64,
    pub row: i32,
    pub kind: String,
    pub slot: Option<u32>,
    pub lift: VrKeyframe,
    pub shade: VrKeyframe,
    pub enter: VrKeyframe,
    pub dz: f64,
    pub op: f64,
}

#[napi(object)]
pub struct VrPortalScene {
    pub rev: u32,
    pub seat: Vec<f64>,
    pub bands: Vec<VrPortalBand>,
    pub items: Vec<VrPortalItem>,
    pub scroll: Vec<VrKeyframe>,
    pub shown: VrKeyframe,
    pub fade: VrKeyframe,
    pub dim: f64,
}

#[napi(object)]
pub struct VrStillInfo {
    pub kind: String,
    pub half_h_deg: f64,
    pub half_v_deg: f64,
    pub width: u32,
    pub height: u32,
    pub key: Option<String>,
}

#[napi(object)]
pub struct VrDive {
    pub kind: String,
    pub key: String,
    pub start_ms: f64,
    pub slide_ms: f64,
    pub same: bool,
    pub full: u32,
    pub screen_deg: f64,
    pub aspect: f64,
}

#[napi(object)]
pub struct VrPortalStatus {
    pub phase: String,
    pub key: Option<String>,
    pub elapsed_ms: f64,
    pub live_at_ms: Option<f64>,
    pub done: bool,
    pub undone: bool,
}

fn keyframe(k: VrKeyframe) -> std::result::Result<bp_player::portals::Keyframe, String> {
    Ok(bp_player::portals::Keyframe { from: k.from, to: k.to, start_ms: k.start_ms, duration_ms: k.duration_ms, ease: bp_player::portals::Ease::parse(&k.ease)? })
}

fn portal_scene(s: VrPortalScene) -> std::result::Result<bp_player::portals::PortalScene, String> {
    use bp_player::portals as p;
    let bands = s
        .bands
        .into_iter()
        .map(|b| {
            let band = match b.band.as_str() {
                "rows" => p::Band::Rows,
                "strip" => p::Band::Strip,
                o => return Err(format!("unknown band {o:?}")),
            };
            Ok(p::PortalBand { band, pose: p::pose_of(&b.pose)?, metres: b.metres, curvature: b.curvature, width: b.width, height: b.height })
        })
        .collect::<std::result::Result<_, String>>()?;
    let items = s
        .items
        .into_iter()
        .map(|i| {
            Ok(p::PortalItem {
                key: i.key,
                x: i.x,
                y: i.y,
                size: p::PortalSize { w: i.w, h: i.h, corner: i.corner, lift: i.lift_m, grow: i.grow },
                row: i.row,
                kind: p::ItemKind::parse(&i.kind)?,
                slot: i.slot,
                lift: keyframe(i.lift)?,
                shade: keyframe(i.shade)?,
                enter: keyframe(i.enter)?,
                dz: i.dz,
                op: i.op,
            })
        })
        .collect::<std::result::Result<_, String>>()?;
    Ok(p::PortalScene {
        rev: s.rev,
        seat: p::seat_of(&s.seat)?,
        bands,
        items,
        scroll: s.scroll.into_iter().map(keyframe).collect::<std::result::Result<_, String>>()?,
        shown: keyframe(s.shown)?,
        fade: keyframe(s.fade)?,
        dim: s.dim,
    })
}


#[napi(object)]
pub struct VrAvailability {
    pub installed: bool,
    pub hmd: bool,
}

#[napi]
pub fn vr_available() -> VrAvailability {
    let a = bp_vr::availability();
    VrAvailability { installed: a.installed, hmd: a.hmd }
}

#[napi(object)]
pub struct VrView {
    pub kind: String,
    pub layout: String,
    pub fov: f64,
    pub arc: Option<f64>,
    pub swap_eyes: bool,
    pub ipd: Option<f64>,
}

#[napi(object)]
pub struct VrState {
    pub active: bool,
    pub error: Option<String>,
    pub quit: bool,
    pub hmd_name: String,
    pub mounted: bool,
    pub lost_tracking: bool,
    pub focused: bool,
    pub presses: u32,
    pub turn: f64,
    pub dragging: bool,
    pub refresh_hz: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub frames: f64,
}

#[napi(object)]
pub struct VrHeadset {
    pub driver: String,
    pub system: String,
    pub model: String,
}

#[napi(object)]
pub struct VrOverlayEvent {
    pub overlay: i32,
    pub kind: String,
    pub x: f64,
    pub y: f64,
    pub button: u32,
    pub dx: f64,
    pub dy: f64,
}

#[napi(object)]
pub struct VrKey {
    pub mode: String,
    pub key: u32,
    pub feather: String,
    pub feather_px: f64,
}

#[napi(object)]
pub struct VrPassthrough {
    pub video: Option<VrKey>,
    pub room: bool,
    pub idle: bool,
}

#[napi(object)]
pub struct VrPick {
    pub kind: String,
    pub hand: String,
    pub u: f64,
    pub v: f64,
}

fn vr_err(e: String) -> Error {
    err(bp_vr::coded(e))
}

fn hand_index(hand: &str) -> Result<usize> {
    match hand {
        "left" => Ok(0),
        "right" => Ok(1),
        h => Err(Error::from_reason(format!("unknown hand {h:?}"))),
    }
}

pub struct VrWait {
    reply: bp_player::VrReply,
    stop: bool,
}

impl Task for VrWait {
    type Output = ();
    type JsValue = ();

    fn compute(&mut self) -> Result<Self::Output> {
        match self.reply.wait() {
            Err(e) if !self.stop => Err(err(e)),
            _ => Ok(()),
        }
    }

    fn resolve(&mut self, _env: Env, _: Self::Output) -> Result<Self::JsValue> {
        Ok(())
    }
}

#[napi(object)]
pub struct VrRay {
    pub origin: Vec<f64>,
    pub direction: Vec<f64>,
}

impl From<bp_vr::Ray> for VrRay {
    fn from(r: bp_vr::Ray) -> VrRay {
        VrRay { origin: r.origin.map(f64::from).to_vec(), direction: r.direction.map(f64::from).to_vec() }
    }
}

impl VrRay {
    fn to_ray(&self) -> Result<bp_vr::Ray> {
        let three = |v: &[f64]| -> Result<[f32; 3]> {
            match v {
                [x, y, z] => Ok([*x as f32, *y as f32, *z as f32]),
                _ => Err(Error::from_reason("a ray needs three numbers per vector")),
            }
        };
        Ok(bp_vr::Ray { origin: three(&self.origin)?, direction: three(&self.direction)? })
    }
}

#[napi(object)]
pub struct VrAim {
    pub left: Option<VrRay>,
    pub right: Option<VrRay>,
    pub stick: Option<Vec<f64>>,
}

#[napi(object)]
pub struct VrController {
    pub kind: String,
    pub model: String,
    pub distance: f64,
    pub angle: f64,
    pub eye: Vec<f64>,
    pub ray: VrRay,
    pub head: VrRay,
    pub laser: bool,
}

#[napi(object)]
pub struct VrControllers {
    pub left: Option<VrController>,
    pub right: Option<VrController>,
    pub connected: bool,
}

#[napi]
pub struct VrOverlays {
    inner: bp_vr::Overlays,
}

#[napi]
impl VrOverlays {
    #[napi(constructor)]
    pub fn new() -> Result<VrOverlays> {
        Ok(VrOverlays { inner: bp_vr::Overlays::new().map_err(vr_err)? })
    }

    #[napi]
    pub fn create(&mut self, key: String, name: String, width: u32, height: u32, metres: f64, curvature: f64) -> Result<u32> {
        self.inner.create(&key, &name, width, height, metres as f32, curvature as f32).map_err(vr_err)
    }

    #[napi]
    pub fn resize(&mut self, id: u32, width: u32, height: u32) -> Result<()> {
        self.inner.resize(id, width, height).map_err(vr_err)
    }

    #[napi]
    pub fn paint(&mut self, id: u32, pixels: Uint8Array, x: u32, y: u32, w: u32, h: u32) -> Result<()> {
        self.inner.paint(id, &pixels, x, y, w, h).map_err(vr_err)
    }

    #[napi]
    pub fn place(&mut self, id: u32, distance: f64, drop: f64, pitch_deg: f64) -> Result<()> {
        self.inner.place(id, distance as f32, drop as f32, pitch_deg as f32).map_err(vr_err)
    }

    #[napi]
    pub fn place_facing(&mut self, id: u32, centre: Vec<f64>) -> Result<()> {
        let [x, y, z] = centre[..] else { return Err(Error::from_reason("centre needs three numbers")) };
        self.inner.place_facing(id, [x as f32, y as f32, z as f32]).map_err(vr_err)
    }

    #[napi]
    pub fn hit(&mut self, id: u32, ray: VrRay) -> Result<Option<Vec<f64>>> {
        let hit = self.inner.hit(id, &ray.to_ray()?).map_err(vr_err)?;
        Ok(hit.map(|(x, y)| vec![x as f64, y as f64]))
    }

    #[napi]
    pub fn recentre(&mut self, keep_recline: Option<bool>) -> Result<()> {
        self.inner.recentre(keep_recline.unwrap_or(false)).map_err(vr_err)
    }

    #[napi]
    pub fn show(&mut self, id: u32, interactive: bool) -> Result<()> {
        self.inner.show(id, interactive).map_err(vr_err)
    }

    #[napi]
    pub fn hide(&mut self, id: u32) -> Result<()> {
        self.inner.hide(id).map_err(vr_err)
    }

    #[napi]
    pub fn follow(&mut self, id: u32, on: bool) -> Result<()> {
        self.inner.follow(id, on).map_err(vr_err)
    }

    #[napi]
    pub fn grab_bar(&mut self, id: u32, above: bool, yaw: f64, pitch: f64, reach: Vec<f64>, distance: Option<f64>) -> Result<()> {
        let &[near, far] = reach.as_slice() else { return Err(Error::from_reason("a reach needs 2 numbers")) };
        let moved = bp_vr::Moved { yaw: yaw as f32, pitch: pitch as f32, distance: distance.map(|d| d as f32) };
        self.inner.grab_bar(id, above, moved, [near as f32, far as f32]).map_err(vr_err)
    }

    #[napi]
    pub fn offset(&mut self, id: u32) -> Result<Vec<f64>> {
        let moved = self.inner.offset(id).map_err(vr_err)?;
        Ok([moved.yaw as f64, moved.pitch as f64].into_iter().chain(moved.distance.map(|d| d as f64)).collect())
    }

    #[napi]
    pub fn close_button(&mut self, id: u32, on: bool) -> Result<()> {
        self.inner.close_button(id, on).map_err(vr_err)
    }

    #[napi]
    pub fn grab(&mut self, id: u32) -> Result<bool> {
        self.inner.grab(id).map_err(vr_err)
    }

    #[napi]
    pub fn pointed(&mut self, id: u32, ray: VrRay) -> Result<bool> {
        self.inner.pointed(id, &ray.to_ray()?).map_err(vr_err)
    }

    #[napi]
    pub fn alpha(&mut self, id: u32, alpha: f64) -> Result<()> {
        self.inner.alpha(id, alpha as f32).map_err(vr_err)
    }

    #[napi]
    pub fn attach(&mut self, id: u32, hand: String, offset: Vec<f64>) -> Result<()> {
        let hand = match hand.as_str() {
            "left" => 0,
            "right" => 1,
            h => return Err(Error::from_reason(format!("unknown hand {h:?}"))),
        };
        if offset.len() != 12 {
            return Err(Error::from_reason("an offset needs 12 numbers"));
        }
        let row = |r: usize| [0, 1, 2, 3].map(|c| offset[r * 4 + c] as f32);
        self.inner.attach(id, hand, bp_vr::Pose([row(0), row(1), row(2)])).map_err(vr_err)
    }

    #[napi]
    pub fn controllers(&mut self) -> VrControllers {
        let [left, right] = self.inner.controllers().map(|c| {
            c.map(|c| VrController {
                kind: c.kind.to_string(),
                model: c.model.to_string(),
                distance: c.distance as f64,
                angle: c.angle as f64,
                eye: c.eye.map(f64::from).to_vec(),
                ray: c.ray.into(),
                head: c.head.into(),
                laser: c.laser,
            })
        });
        VrControllers { left, right, connected: self.inner.connected() }
    }

    #[napi]
    pub fn poll(&mut self) -> Vec<VrOverlayEvent> {
        self.inner
            .poll()
            .into_iter()
            .map(|e| VrOverlayEvent {
                overlay: e.overlay,
                kind: e.kind.into(),
                x: e.x as f64,
                y: e.y as f64,
                button: e.button,
                dx: e.dx as f64,
                dy: e.dy as f64,
            })
            .collect()
    }

    #[napi]
    pub fn pose(&mut self, id: u32) -> Result<Vec<f64>> {
        let p = self.inner.pose(id).map_err(vr_err)?;
        Ok(p.0.iter().flatten().map(|&v| v as f64).collect())
    }

    #[napi]
    pub fn seat(&mut self) -> Option<Vec<f64>> {
        self.inner.seat().map(|r| [r.origin[0], r.origin[1], r.origin[2], r.heading, r.pitch, r.roll].map(f64::from).to_vec())
    }

    #[napi]
    pub fn intersect(&mut self, id: u32, ray: VrRay) -> Result<Option<Vec<f64>>> {
        let hit = self.inner.intersect(id, &ray.to_ray()?).map_err(vr_err)?;
        Ok(hit.map(|(x, y)| vec![x as f64, y as f64]))
    }

    #[napi]
    pub fn close(&mut self) {
        self.inner.close()
    }
}

#[napi(ts_return_type = "Promise<VrOverlays>")]
pub fn vr_overlays_open() -> AsyncTask<OpenOverlays> {
    AsyncTask::new(OpenOverlays)
}

pub struct OpenOverlays;

pub struct Opened(bp_vr::Overlays);
unsafe impl Send for Opened {}

impl Task for OpenOverlays {
    type Output = Opened;
    type JsValue = VrOverlays;

    fn compute(&mut self) -> Result<Self::Output> {
        bp_vr::Overlays::new().map(Opened).map_err(vr_err)
    }

    fn resolve(&mut self, _env: Env, opened: Self::Output) -> Result<Self::JsValue> {
        Ok(VrOverlays { inner: opened.0 })
    }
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

fn load_cancellation(signal: Option<&AbortSignal>) -> Arc<AtomicBool> {
    let cancelled = Arc::new(AtomicBool::new(false));
    if let Some(signal) = signal {
        let cancelled = Arc::clone(&cancelled);
        signal.on_abort(move || cancelled.store(true, Ordering::Relaxed));
    }
    cancelled
}

pub struct LoadScripts {
    loader: bp_core::ScriptLoader,
    path: String,
    start_seconds: Option<Option<f64>>,
    end_seconds: Option<f64>,
    variants: Vec<(bp_script::Axis, String)>,
    scripts_path: Option<String>,
    script_folders: Vec<String>,
    headers: Option<String>,
    cancelled: Arc<AtomicBool>,
}

impl Task for LoadScripts {
    type Output = Vec<bp_core::PoolEntry>;
    type JsValue = MediaInfo;

    fn compute(&mut self) -> Result<Self::Output> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(Error::new(Status::Cancelled, "Media load cancelled"));
        }
        let pool = self
            .loader
            .pool_for(&self.path, self.scripts_path.as_deref(), &self.script_folders);
        if self.start_seconds.is_some() {
            self.loader.wait_started().map_err(err)?;
        }
        Ok(pool)
    }

    fn resolve(&mut self, _env: Env, pool: Self::Output) -> Result<Self::JsValue> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(Error::new(Status::Cancelled, "Media load cancelled"));
        }
        let m = match self.start_seconds {
            Some(start) => self
                .loader
                .load(
                    &self.path,
                    start,
                    pool,
                    &self.variants,
                    self.headers.as_deref(),
                    self.end_seconds,
                )
                .map_err(err)?
                .ok_or_else(|| Error::new(Status::Cancelled, "Media load cancelled"))?,
            None => self
                .loader
                .apply_current(std::path::Path::new(&self.path), pool, &self.variants)
                .ok_or_else(|| Error::new(Status::Cancelled, "Headset changed file"))?,
        };
        Ok(MediaInfo {
            path: m.path.to_string_lossy().into_owned(),
            scripts: m.scripts.into_iter().map(script_info_js).collect(),
        })
    }
}

pub struct Started {
    startup: Arc<bp_player::Startup>,
}

impl Task for Started {
    type Output = bool;
    type JsValue = bool;

    fn compute(&mut self) -> Result<Self::Output> {
        match self.startup.wait() {
            Ok(()) => Ok(true),
            Err(_) if self.startup.closed() => Ok(false),
            Err(e) => Err(err(e)),
        }
    }

    fn resolve(&mut self, _env: Env, up: Self::Output) -> Result<Self::JsValue> {
        Ok(up)
    }
}

pub struct Prepare {
    loader: bp_core::ScriptLoader,
    path: String,
    scripts_path: Option<String>,
    script_folders: Vec<String>,
}

impl Task for Prepare {
    type Output = ();
    type JsValue = ();

    fn compute(&mut self) -> Result<Self::Output> {
        self.loader
            .prepare(&self.path, self.scripts_path.as_deref(), &self.script_folders);
        Ok(())
    }

    fn resolve(&mut self, _env: Env, _: Self::Output) -> Result<Self::JsValue> {
        Ok(())
    }
}

pub struct ScanScripts {
    path: String,
    script_folders: Vec<String>,
}

pub struct Generate {
    generation: Option<bp_core::Generation>,
}

impl Task for Generate {
    type Output = Vec<GeneratedScript>;
    type JsValue = Vec<GeneratedScript>;

    fn compute(&mut self) -> Result<Self::Output> {
        let generation = self
            .generation
            .take()
            .ok_or_else(|| err("already run".into()))?;
        let scripts = generation.run().map_err(err)?;
        Ok(scripts
            .into_iter()
            .map(|(axis, script)| GeneratedScript {
                axis: axis.id().to_string(),
                suffix: if axis == bp_script::Axis::L0 {
                    String::new()
                } else {
                    axis.suffixes()[0].to_string()
                },
                actions: script.actions.len() as f64,
                duration_ms: script.actions.last().map_or(0.0, |a| a.at),
                json: script.to_json(),
            })
            .collect())
    }

    fn resolve(&mut self, _env: Env, scripts: Self::Output) -> Result<Self::JsValue> {
        Ok(scripts)
    }
}

impl Task for ScanScripts {
    type Output = Vec<bp_core::ScriptInfo>;
    type JsValue = Vec<ScriptInfo>;

    fn compute(&mut self) -> Result<Self::Output> {
        Ok(bp_core::scan_scripts_with_folders(std::path::Path::new(&self.path), &self.script_folders))
    }

    fn resolve(&mut self, _env: Env, infos: Self::Output) -> Result<Self::JsValue> {
        Ok(infos.into_iter().map(script_info_js).collect())
    }
}

#[napi(ts_return_type = "Promise<Array<ScriptInfo>>")]
pub fn scan_scripts(path: String, script_folders: Option<Vec<String>>) -> AsyncTask<ScanScripts> {
    AsyncTask::new(ScanScripts { path, script_folders: script_folders.unwrap_or_default() })
}

fn variant_pairs(
    variants: Option<HashMap<String, String>>,
) -> Result<Vec<(bp_script::Axis, String)>> {
    variants
        .unwrap_or_default()
        .into_iter()
        .map(|(a, v)| Ok((axis(&a)?, v)))
        .collect()
}

fn region_core(r: TrackRegion) -> bp_core::Region {
    bp_core::Region {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

fn region_js(r: bp_core::Region) -> TrackRegion {
    TrackRegion {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

fn found_js(f: bp_core::Found) -> FoundBox {
    FoundBox {
        x: f.rect.x,
        y: f.rect.y,
        w: f.rect.w,
        h: f.rect.h,
        class: f.class.to_string(),
        confidence: f.confidence as f64,
    }
}

fn detector_js(d: bp_core::DetectSnapshot) -> DetectorState {
    let (status, error) = match d.status {
        bp_core::DetectStatus::None => ("none", None),
        bp_core::DetectStatus::Loading => ("loading", None),
        bp_core::DetectStatus::Ready => ("ready", None),
        bp_core::DetectStatus::Error(e) => ("error", Some(e)),
    };
    DetectorState {
        status: status.to_string(),
        error,
        model: d.model.map(str::to_string),
        provider: d.provider.map(str::to_string),
        found: d.found.map(found_js),
        run_ms: d.run_ms,
        runs: d.runs as f64,
        coverage: d.coverage.to_vec(),
    }
}

fn model_state_js(m: bp_core::ModelSnapshot) -> ModelState {
    let (status, error) = match m.status {
        bp_core::ModelStatus::None => ("none", None),
        bp_core::ModelStatus::Loading => ("loading", None),
        bp_core::ModelStatus::Ready => ("ready", None),
        bp_core::ModelStatus::Error(e) => ("error", Some(e)),
    };
    ModelState {
        status: status.to_string(),
        error,
        model: m.id.map(str::to_string),
        version: m.version,
        provider: m.provider.map(str::to_string),
        fallback: m.fallback,
        warmup_ms: m.warmup_ms,
        run_ms: m.run_ms,
        too_slow: m.too_slow,
    }
}

#[napi]
pub fn models() -> Vec<ModelInfo> {
    bp_core::AI_MODELS.iter().map(|m| ModelInfo {
        id: m.id.to_string(),
        label: m.label.to_string(),
        kind: m.kind.id().to_string(),
        version: m.version.to_string(),
        files: m
            .files
            .iter()
            .map(|f| ModelFile {
                file: f.to_string(),
                url: String::new(),
                sha256: String::new(),
            })
            .collect(),
        bundled: true,
        size_mb: m.size_mb,
        licence: m.licence.to_string(),
        licence_url: m.licence_url.to_string(),
        source_url: m.source_url.to_string(),
        consent: false,
    })
    .collect()
}

#[napi(object)]
pub struct BeatOptions {
    pub style: String,
    pub volume_depth: bool,
    pub bounce: Option<bool>,
    pub bounce_depth: Option<f64>,
    pub bounce_speed: Option<f64>,
    pub tempo_factor: f64,
}

#[napi(object)]
pub struct MusicState {
    pub status: String,
    pub percent: f64,
    pub error: Option<String>,
}

#[napi(object)]
pub struct BeatState {
    pub status: String,
    pub error: Option<String>,
    pub full_status: String,
    pub full_error: Option<String>,
    pub bpm: f64,
    pub beats: f64,
    pub style: String,
    pub volume_depth: bool,
    pub tempo_factor: f64,
    pub model: MusicState,
}

#[napi(object)]
pub struct HeroMusicRule {
    pub colour: Option<u32>,
    pub tolerance: Option<f64>,
    pub bucket: u32,
    pub duration_ms: f64,
    pub tempo: f64,
    pub intensity: f64,
    pub playback_speed: f64,
    pub stroke_speed: Option<f64>,
    pub estim_max: Option<f64>,
    pub estim_max_relative: Option<f64>,
    pub vibe_max: Option<f64>,
}

#[napi(object)]
pub struct ZoneRule {
    pub colour_matches: Option<Vec<ZoneColourMatch>>,
    pub id: String,
    pub region: TrackRegion,
    pub trigger: String,
    pub buckets: Vec<u32>,
    pub part: Option<String>,
    pub cover: f64,
    pub hold_ms: f64,
    pub tempo: f64,
    pub intensity: f64,
    pub playback_speed: f64,
    pub stroke_speed: Option<f64>,
    pub estim_max: Option<f64>,
    pub estim_max_relative: Option<f64>,
    pub vibe_max: Option<f64>,
}

#[napi(object)]
pub struct ZoneColourMatch {
    pub bucket: u32,
    pub colour: u32,
    pub tolerance: f64,
}

#[napi(object)]
pub struct ZoneMatch {
    pub id: String,
    pub share: f64,
    pub active: bool,
    pub leading: bool,
}

#[napi(object)]
pub struct HeroColourRule {
    pub intensity: f64,
    pub flourish: String,
    pub smooth: f64,
    pub ignore: bool,
}

#[napi(object)]
pub struct HeroColour {
    pub bucket: u32,
    pub name: String,
    pub intensity: f64,
    pub flourish: String,
    pub smooth: f64,
    pub ignore: bool,
    pub seen: u32,
}

#[napi(object)]
pub struct HeroNote {
    pub pos: f64,
    pub size: f64,
    pub rgb: Vec<u32>,
}

#[napi(object)]
pub struct HeroState {
    pub zone: Option<TrackRegion>,
    pub direction: String,
    pub found: Option<String>,
    pub notes: Vec<HeroNote>,
    pub colours: Vec<HeroColour>,
    pub next_hit_ms: Option<f64>,
    pub hits: f64,
}

#[napi(object)]
pub struct HeroHit {
    pub id: f64,
    pub at_ms: f64,
    pub bucket: u32,
    pub size: f64,
    pub settled: bool,
}

#[napi(object)]
pub struct HeroPush {
    pub hits: Vec<HeroHit>,
    pub direction: Option<String>,
    pub notes: u32,
}

#[napi]
pub struct HeroWatcher {
    inner: bp_core::RawHero,
}

#[napi]
impl HeroWatcher {
    #[napi(constructor)]
    pub fn new(zone: TrackRegion, direction: String) -> Result<HeroWatcher> {
        let direction = bp_core::HeroDirection::from_str(&direction)
            .ok_or_else(|| err(format!("unknown direction {direction}")))?;
        Ok(HeroWatcher {
            inner: bp_core::RawHero::new(bp_core::HeroOptions {
                zone: bp_core::HeroRect {
                    x: zone.x,
                    y: zone.y,
                    w: zone.w,
                    h: zone.h,
                },
                direction,
            }),
        })
    }

    #[napi]
    pub fn push(&mut self, rgb: Uint8Array, width: u32, height: u32, time_ms: f64) -> HeroPush {
        self.inner
            .push(&rgb, width as usize, height as usize, time_ms);
        HeroPush {
            hits: self
                .inner
                .hits()
                .iter()
                .map(|h| HeroHit {
                    id: h.id as f64,
                    at_ms: h.at_ms,
                    bucket: h.bucket as u32,
                    size: h.size,
                    settled: h.settled,
                })
                .collect(),
            direction: self.inner.direction().map(|d| d.as_str().to_string()),
            notes: self.inner.notes().len() as u32,
        }
    }
}

#[napi(object)]
pub struct BeatTrackInfo {
    pub bpm: f64,
    pub beats: Vec<f64>,
    pub loudness: Vec<f64>,
    pub onset: Vec<f64>,
    pub onset_hop_ms: f64,
    pub envelope: Vec<f64>,
    pub envelope_hop_ms: f64,
    pub duration_ms: f64,
}

#[napi(object)]
pub struct BeatStrokeOptions {
    pub style: Option<String>,
    pub volume_depth: Option<bool>,
    pub tempo_factor: Option<f64>,
    pub flourishes: Option<bool>,
    pub bounce_depth: Option<f64>,
    pub bounce_speed: Option<f64>,
    pub fps: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub invert: Option<bool>,
    pub alternate: Option<bool>,
    pub min_speed: Option<f64>,
    pub max_speed: Option<f64>,
}

#[napi(object)]
pub struct BeatPoint {
    pub at: f64,
    pub pos: f64,
}

#[napi]
pub fn beat_generate(track: BeatTrackInfo, options: BeatStrokeOptions) -> Vec<BeatPoint> {
    let defaults = bp_core::BeatGenerateOptions::default();
    let script = bp_core::beat_generate(&bp_core::BeatTrack {
        beats: track.beats,
        loudness: track.loudness,
        duration_ms: track.duration_ms,
        ..Default::default()
    }, bp_core::BeatGenerateOptions {
        style: options.style.as_deref().and_then(bp_core::BeatStyle::from_str).unwrap_or(defaults.style),
        volume_depth: options.volume_depth.unwrap_or(defaults.volume_depth),
        tempo_factor: options.tempo_factor.unwrap_or(defaults.tempo_factor),
        flourishes: options.flourishes.unwrap_or(defaults.flourishes),
        bounce_depth: options.bounce_depth.unwrap_or(defaults.bounce_depth),
        bounce_speed: options.bounce_speed.unwrap_or(defaults.bounce_speed),
        fps: options.fps.unwrap_or(defaults.fps),
        min: options.min.unwrap_or(0.0) / 100.0,
        max: options.max.unwrap_or(100.0) / 100.0,
        invert: options.invert.unwrap_or(false),
        alternate: options.alternate.unwrap_or(false),
        min_speed: options.min_speed.unwrap_or(defaults.min_speed),
        max_speed: options.max_speed.unwrap_or(defaults.max_speed),
        ..defaults
    });
    script.actions.into_iter().map(|a| BeatPoint { at: a.at, pos: (a.pos * 100.0).round() }).collect()
}

pub struct AnalyseBeats { path: String }

impl Task for AnalyseBeats {
    type Output = BeatTrackInfo;
    type JsValue = BeatTrackInfo;

    fn compute(&mut self) -> Result<Self::Output> { beat_analyse(self.path.clone()) }

    fn resolve(&mut self, _env: Env, result: Self::Output) -> Result<Self::JsValue> { Ok(result) }
}

#[napi(ts_return_type = "Promise<BeatTrackInfo>")]
pub fn beat_analyse_async(path: String) -> AsyncTask<AnalyseBeats> {
    AsyncTask::new(AnalyseBeats { path })
}

#[napi(object)]
pub struct BeatGridInfo {
    pub hop_ms: f64,
    pub onset: Vec<f64>,
    pub beat_sin: Vec<f64>,
    pub beat_cos: Vec<f64>,
    pub loudness: Vec<f64>,
    pub bpm: f64,
    pub beats: Vec<f64>,
    pub duration_ms: f64,
}

#[napi]
pub fn beat_grid50(path: String) -> Result<BeatGridInfo> {
    let bytes = std::fs::read(&path).map_err(|e| err(format!("{path}: {e}")))?;
    let samples: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let t = bp_core::beat_analyse(&samples);
    let g = bp_core::beat_grid50(&t);
    let wide = |v: &[f32]| v.iter().map(|&x| x as f64).collect();
    Ok(BeatGridInfo {
        hop_ms: bp_core::BEAT_GRID_HOP_MS,
        onset: wide(&g.onset),
        beat_sin: wide(&g.beat_sin),
        beat_cos: wide(&g.beat_cos),
        loudness: wide(&g.loudness),
        bpm: t.bpm,
        beats: t.beats,
        duration_ms: t.duration_ms,
    })
}

#[napi]
pub fn beat_analyse(path: String) -> Result<BeatTrackInfo> {
    let bytes = std::fs::read(&path).map_err(|e| err(format!("{path}: {e}")))?;
    let samples: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let t = bp_core::beat_analyse(&samples);
    Ok(BeatTrackInfo {
        bpm: t.bpm,
        beats: t.beats,
        loudness: t.loudness,
        onset: t.onset.iter().map(|&v| v as f64).collect(),
        onset_hop_ms: bp_core::BEAT_ONSET_HOP_MS,
        envelope: t.envelope.iter().map(|&v| v as f64).collect(),
        envelope_hop_ms: bp_core::BEAT_ENVELOPE_HOP_MS,
        duration_ms: t.duration_ms,
    })
}

#[napi]
pub struct Detector {
    inner: bp_detect::Detector,
}

#[napi(object)]
pub struct DetectRun {
    pub found: Option<FoundBox>,
    pub kind: Option<String>,
    pub all: Vec<FoundBox>,
    pub coverage: Vec<f64>,
    pub run_ms: f64,
}

#[napi]
impl Detector {
    #[napi(constructor)]
    pub fn new(model: DetectorFiles, cache_dir: Option<String>) -> Result<Detector> {
        let inner = bp_detect::Detector::load(detector_spec(model), cache_dir.as_deref().map(std::path::Path::new)).map_err(err)?;
        Ok(Detector { inner })
    }

    #[napi]
    pub fn provider(&self) -> String {
        self.inner.provider().to_string()
    }

    #[napi]
    pub fn detect(&mut self, rgb: Uint8Array, width: u32, height: u32) -> Result<DetectRun> {
        let t0 = std::time::Instant::now();
        let dets = self
            .inner
            .detect(&rgb, width as usize, height as usize)
            .map_err(err)?;
        let to_js = |d: &bp_detect::Detection| FoundBox {
            x: d.rect.x,
            y: d.rect.y,
            w: d.rect.w,
            h: d.rect.h,
            class: d.class.to_string(),
            confidence: d.confidence as f64,
        };
        let found = bp_detect::choose(&dets, None, None);
        Ok(DetectRun {
            kind: found.and_then(|d| {
                bp_core::DetectKind::ALL
                    .iter()
                    .find(|k| k.matches(d.class))
                    .map(|k| k.id().to_string())
            }),
            found: found.as_ref().map(to_js),
            all: dets.iter().map(to_js).collect(),
            coverage: bp_detect::coverage(&dets).to_vec(),
            run_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

#[napi]
pub struct WdTagger {
    inner: bp_detect::Tagger,
}

#[napi]
impl WdTagger {
    #[napi(constructor)]
    pub fn new(path: String) -> Result<WdTagger> {
        let inner = bp_detect::Tagger::load(std::path::Path::new(&path)).map_err(err)?;
        Ok(WdTagger { inner })
    }

    #[napi]
    pub fn input_size() -> u32 {
        bp_detect::tagger::INPUT as u32
    }

    #[napi]
    pub fn tag(&mut self, stills: Vec<Uint8Array>) -> Result<Vec<Float32Array>> {
        let views: Vec<&[u8]> = stills.iter().map(|s| s.as_ref()).collect();
        let probs = self.inner.tag(&views).map_err(err)?;
        Ok(probs.into_iter().map(Float32Array::new).collect())
    }
}

fn track_sample_js(s: bp_core::Sample) -> TrackSample {
    TrackSample {
        time_ms: s.time_ms,
        pos: s.pos,
        motion: s.motion.to_vec(),
    }
}

#[napi]
pub struct Tracker {
    inner: bp_core::RawTracker,
}

#[napi]
impl Tracker {
    #[napi(constructor)]
    pub fn new(options: Option<TrackOptions>) -> Tracker {
        Tracker {
            inner: bp_core::RawTracker::new(options.unwrap_or_default().to_core()),
        }
    }

    #[napi]
    pub fn push(
        &mut self,
        gray: Uint8Array,
        width: u32,
        height: u32,
        time_ms: f64,
    ) -> Result<Option<TrackSample>> {
        let need = width as usize * height as usize;
        if gray.len() < need {
            return Err(err(format!(
                "frame is {} bytes, expected {need}",
                gray.len()
            )));
        }
        Ok(self
            .inner
            .push(&gray, width as usize, height as usize, time_ms)
            .map(track_sample_js))
    }

    #[napi]
    pub fn set_region(&mut self, region: Option<TrackRegion>) {
        self.inner.set_region(region.map(|r| bp_core::Region {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        }))
    }

    #[napi]
    pub fn field(&self) -> Float32Array {
        let mut out = Vec::with_capacity(self.inner.field().len() * 6);
        for p in self.inner.field() {
            out.extend_from_slice(&[p.u, p.v, p.dx, p.dy, p.err, p.textured]);
        }
        Float32Array::new(out)
    }

    #[napi]
    pub fn signals(&self) -> Float32Array {
        Float32Array::new(self.inner.signals().iter().map(|&v| v as f32).collect())
    }

    #[napi]
    pub fn set_options(&mut self, options: TrackOptions) {
        self.inner.set_options(options.to_core())
    }

    #[napi]
    pub fn phase(&self) -> String {
        self.inner.phase().as_str().to_string()
    }

    #[napi]
    pub fn cuts(&self) -> f64 {
        self.inner.cuts() as f64
    }

    #[napi]
    pub fn jumps(&self) -> f64 {
        self.inner.jumps() as f64
    }

    #[napi]
    pub fn drops(&self) -> f64 {
        self.inner.drops() as f64
    }
}

fn script_info_js(s: bp_core::ScriptInfo) -> ScriptInfo {
    ScriptInfo {
        axis: s.axis.id().to_string(),
        variant: s.variant,
        selected: s.selected,
        source: s.source.to_string_lossy().into_owned(),
        container: s.container.as_str().to_string(),
        actions: s.actions as u32,
        duration_ms: s.duration_ms,
        average_speed: s.average_speed,
        max_speed: s.max_speed,
        heatmap: s.heatmap,
        gaps: s
            .gaps
            .into_iter()
            .map(|(start_ms, end_ms)| Span { start_ms, end_ms })
            .collect(),
        chapters: s
            .chapters
            .into_iter()
            .map(|c| Chapter {
                name: c.name,
                start_ms: c.start_ms,
                end_ms: c.end_ms,
            })
            .collect(),
        bookmarks: s
            .bookmarks
            .into_iter()
            .map(|b| Bookmark {
                name: b.name,
                at_ms: b.at_ms,
            })
            .collect(),
    }
}

#[napi(object)]
pub struct AxisInfo {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub namespace: String,
    pub default_value: f64,
}

#[napi]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[napi]
pub fn axes() -> Vec<AxisInfo> {
    bp_script::Axis::ALL
        .iter()
        .map(|a| AxisInfo {
            id: a.id().to_string(),
            name: a.name().to_string(),
            kind: format!("{:?}", a.kind()).to_lowercase(),
            namespace: format!("{:?}", a.namespace()).to_lowercase(),
            default_value: a.default_value(),
        })
        .collect()
}

#[napi(object)]
pub struct TickOptions {
    pub hz: Option<u32>,
    pub spin_us: Option<u32>,
}

#[napi(object)]
pub struct PercentilesUs {
    pub mean: f64,
    pub p50: u32,
    pub p95: u32,
    pub p99: u32,
    pub max: u32,
}

impl From<bp_devices::PercentilesUs> for PercentilesUs {
    fn from(p: bp_devices::PercentilesUs) -> PercentilesUs {
        PercentilesUs {
            mean: p.mean as f64,
            p50: p.p50,
            p95: p.p95,
            p99: p.p99,
            max: p.max,
        }
    }
}

#[napi(object)]
pub struct TickStats {
    pub ticks: f64,
    pub skipped: f64,
    pub write_errors: f64,
    pub bytes_written: f64,
    pub bytes_received: f64,
    pub lines_received: f64,
    pub realtime: bool,
    pub late_us: PercentilesUs,
    pub write_us: PercentilesUs,
}

#[napi]
pub struct TickLoop {
    inner: bp_devices::TickLoop,
}

fn tick_opts(o: Option<TickOptions>) -> bp_devices::TickOptions {
    let d = bp_devices::TickOptions::default();
    match o {
        Some(o) => bp_devices::TickOptions {
            hz: o.hz.unwrap_or(d.hz),
            spin_us: o.spin_us.unwrap_or(d.spin_us),
        },
        None => d,
    }
}

#[napi]
impl TickLoop {
    #[napi(factory)]
    pub fn open(path: String, baud: u32, options: Option<TickOptions>) -> Result<TickLoop> {
        Ok(TickLoop {
            inner: bp_devices::TickLoop::open(&path, baud, tick_opts(options)).map_err(err)?,
        })
    }

    #[napi(factory)]
    pub fn loopback(options: Option<TickOptions>) -> Result<TickLoop> {
        Ok(TickLoop {
            inner: bp_devices::TickLoop::loopback(tick_opts(options)).map_err(err)?,
        })
    }

    #[napi]
    pub fn stats(&self) -> TickStats {
        let s = self.inner.snapshot();
        TickStats {
            ticks: s.ticks as f64,
            skipped: s.skipped as f64,
            write_errors: s.write_errors as f64,
            bytes_written: s.bytes_written as f64,
            bytes_received: s.bytes_received as f64,
            lines_received: s.lines_received as f64,
            realtime: s.realtime,
            late_us: s.late.into(),
            write_us: s.write.into(),
        }
    }

    #[napi]
    pub fn stop(&mut self) {
        self.inner.stop()
    }
}

#[napi]
pub fn list_ports() -> Vec<String> {
    bp_devices::list_ports()
}

#[napi(object)]
pub struct ProbedPort {
    pub path: String,
    pub device: Option<String>,
    pub tcode: Option<String>,
    pub error: Option<String>,
}

pub struct ProbeTask {
    paths: Vec<String>,
    wait_ms: u32,
}

#[napi]
impl Task for ProbeTask {
    type Output = Vec<bp_devices::ProbedPort>;
    type JsValue = Vec<ProbedPort>;

    fn compute(&mut self) -> Result<Self::Output> {
        Ok(bp_devices::probe_ports(
            &self.paths,
            std::time::Duration::from_millis(self.wait_ms as u64),
        ))
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output
            .into_iter()
            .map(|p| ProbedPort {
                path: p.path,
                device: p.device,
                tcode: p.tcode,
                error: p.error,
            })
            .collect())
    }
}

#[napi(ts_return_type = "Promise<Array<ProbedPort>>")]
pub fn probe_serial(paths: Vec<String>, wait_ms: Option<u32>) -> AsyncTask<ProbeTask> {
    AsyncTask::new(ProbeTask {
        paths,
        wait_ms: wait_ms.unwrap_or(3000),
    })
}

#[napi(object)]
pub struct BleDevice {
    pub name: String,
    pub address: String,
    pub kind: String,
}

pub struct BleScan {
    seconds: u32,
}

impl Task for BleScan {
    type Output = Vec<bp_devices::BleDevice>;
    type JsValue = Vec<BleDevice>;

    fn compute(&mut self) -> Result<Self::Output> {
        bp_devices::ble_scan(self.seconds).map_err(|e| err(e.to_string()))
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output
            .into_iter()
            .map(|d| BleDevice {
                name: d.name,
                address: d.address,
                kind: d.kind.to_string(),
            })
            .collect())
    }
}

#[napi]
pub fn toy_scan(on: bool) {
    bp_devices::toy_hub().set_wizard_scanning(on)
}

#[napi]
pub fn toy_devices() -> ToyScanState {
    let hub = bp_devices::toy_hub();
    ToyScanState {
        devices: hub
            .devices()
            .into_iter()
            .map(|d| ToyDevice {
                index: d.index,
                name: d.name,
                address: d.address,
                features: d
                    .features
                    .into_iter()
                    .map(|f| ToyFeature {
                        index: f.index,
                        kind: f.kind.as_str().to_string(),
                        description: f.description,
                    })
                    .collect(),
                battery: d.battery,
                bound: d.bound,
            })
            .collect(),
        error: hub.error(),
    }
}

#[napi(ts_return_type = "Promise<BleDevice[]>")]
pub fn ble_scan(seconds: u32) -> AsyncTask<BleScan> {
    AsyncTask::new(BleScan {
        seconds: seconds.clamp(1, 60),
    })
}

#[napi(object)]
pub struct VideoPlayerOptions {
    pub hwdec: Option<String>,
    pub mpv_options: Option<HashMap<String, String>>,
}

#[napi]
pub struct VideoPlayer {
    inner: bp_player::Player,
    buffers: Vec<Uint8Array>,
}

#[napi]
impl VideoPlayer {
    #[napi(constructor)]
    pub fn new(
        width: u32,
        height: u32,
        buffers: Vec<Uint8Array>,
        options: Option<VideoPlayerOptions>,
    ) -> Result<VideoPlayer> {
        let ext = external(width, height, &buffers)?;
        let o = options.unwrap_or(VideoPlayerOptions {
            hwdec: None,
            mpv_options: None,
        });
        let mut mpv_options = vec![("audio".to_string(), "no".to_string())];
        mpv_options.extend(o.mpv_options.into_iter().flatten());
        let inner = bp_player::Player::new(
            width,
            height,
            bp_player::PlayerOptions {
                hwdec: o.hwdec.map(|h| {
                    if h == "auto" {
                        default_hwdec().to_string()
                    } else {
                        h
                    }
                }),
                mpv_options,
                ..bp_player::PlayerOptions::default()
            },
            None,
        )
        .map_err(err)?;
        inner.resize(width, height, Some(ext)).map_err(err)?;
        Ok(VideoPlayer { inner, buffers })
    }

    #[napi]
    pub fn load(&self, path: String, start_seconds: Option<f64>) -> Result<()> {
        self.inner.load(&path, start_seconds).map_err(err)
    }

    #[napi]
    pub fn play(&self) -> Result<()> {
        self.inner.play().map_err(err)
    }

    #[napi]
    pub fn pause(&self) -> Result<()> {
        self.inner.pause().map_err(err)
    }

    #[napi]
    pub fn seek(&self, seconds: f64) -> Result<()> {
        self.inner.seek(seconds).map_err(err)
    }

    #[napi]
    pub fn set_rate(&self, rate: f64) -> Result<()> {
        self.inner.set_rate(rate).map_err(err)
    }

    #[napi]
    pub fn time_pos(&self) -> f64 {
        self.inner.time_pos()
    }

    #[napi]
    pub fn paused(&self) -> bool {
        self.inner.paused()
    }

    #[napi]
    pub fn video_width(&self) -> u32 {
        self.inner.video_size().0
    }

    #[napi]
    pub fn video_height(&self) -> u32 {
        self.inner.video_size().1
    }

    #[napi]
    pub fn set_enhance(&self, options: EnhanceOptions) -> Result<()> {
        let upscaler = bp_player::Upscaler::parse(&options.upscaler)
            .ok_or_else(|| err(format!("unknown upscaler {}", options.upscaler)))?;
        let dlss = match options.dlss {
            Some(d) => parse_dlss(d).map_err(err)?,
            None => bp_player::DlssOptions::default(),
        };
        self.inner
            .set_enhance(bp_player::EnhanceOptions {
                upscaler,
                target_fps: options.target_fps.filter(|f| *f > 0.0),
                dlss,
            })
            .map_err(err)
    }

    #[napi]
    pub fn set_presenting(&self, on: bool) -> Result<()> {
        self.inner.set_presenting(on).map_err(err)
    }

    #[napi]
    pub fn bgra(&self) -> bool {
        self.inner.bgra()
    }

    #[napi]
    pub fn resize(&mut self, width: u32, height: u32, buffers: Vec<Uint8Array>, half: Option<String>) -> Result<()> {
        let ext = external(width, height, &buffers)?;
        self.inner.resize_half(width, height, Some(ext), parse_half(half)?).map_err(err)?;
        self.buffers = buffers;
        Ok(())
    }

    #[napi]
    pub fn acquire(&self) -> i32 {
        self.inner.acquire().map(|i| i as i32).unwrap_or(-1)
    }

    #[napi]
    pub fn take_log(&self) -> Vec<String> {
        self.inner.take_log()
    }

    #[napi]
    pub fn close(&mut self) {
        self.inner.close()
    }
}

#[napi(object)]
pub struct AnalyseOptions {
    pub start_ms: f64,
    pub end_ms: f64,
    pub region: Option<TrackRegion>,
    pub model: Option<bool>,
    pub hero: Option<bool>,
    pub thumbs_every_ms: Option<f64>,
    pub thumb_width: Option<u32>,
}

#[napi(object)]
pub struct RangeState {
    pub status: String,
    pub error: Option<String>,
    pub start_ms: f64,
    pub end_ms: f64,
    pub time_ms: f64,
}

#[napi(object)]
pub struct RangeBox {
    pub time_ms: f64,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[napi(object)]
pub struct AxisKeyframes {
    pub axis: String,
    pub at: Float64Array,
    pub pos: Float64Array,
}

#[napi(object)]
pub struct RangeThumb {
    pub time_ms: f64,
    pub width: u32,
    pub height: u32,
    pub rgb: Uint8Array,
}

#[napi(object)]
pub struct RangeAnalysis {
    pub start_ms: f64,
    pub end_ms: f64,
    pub fps: f64,
    pub times: Float64Array,
    pub motion: Float64Array,
    pub cuts: Vec<f64>,
    pub boxes: Vec<RangeBox>,
    pub model: Vec<AxisKeyframes>,
    pub hero: Vec<AxisKeyframes>,
    pub thumbs: Vec<RangeThumb>,
}

pub struct AnalyseRange {
    analyser: Option<bp_core::RangeAnalyser>,
    options: bp_core::RangeOptions,
}

impl Task for AnalyseRange {
    type Output = RangeAnalysis;
    type JsValue = RangeAnalysis;

    fn compute(&mut self) -> Result<Self::Output> {
        let analyser = self
            .analyser
            .take()
            .ok_or_else(|| err("already run".into()))?;
        let o = self.options.clone();
        let r = analyser.run(o.clone()).map_err(err)?;
        let mut motion = Vec::with_capacity(r.motion.len() * 6);
        for (_, m) in &r.motion {
            motion.extend_from_slice(m);
        }
        Ok(RangeAnalysis {
            start_ms: o.start_ms,
            end_ms: o.end_ms,
            fps: r.fps,
            times: Float64Array::new(r.motion.iter().map(|(t, _)| *t).collect()),
            motion: Float64Array::new(motion),
            cuts: r.cuts,
            boxes: r
                .boxes
                .into_iter()
                .map(|(time_ms, b)| RangeBox {
                    time_ms,
                    x: b.x,
                    y: b.y,
                    w: b.w,
                    h: b.h,
                })
                .collect(),
            model: r
                .model
                .into_iter()
                .map(|(axis, actions)| AxisKeyframes {
                    axis: axis.id().to_string(),
                    at: Float64Array::new(actions.iter().map(|a| a.at).collect()),
                    pos: Float64Array::new(actions.iter().map(|a| a.pos).collect()),
                })
                .collect(),
            hero: r
                .hero
                .into_iter()
                .map(|(axis, actions)| AxisKeyframes {
                    axis: axis.id().to_string(),
                    at: Float64Array::new(actions.iter().map(|a| a.at).collect()),
                    pos: Float64Array::new(actions.iter().map(|a| a.pos).collect()),
                })
                .collect(),
            thumbs: r
                .thumbs
                .into_iter()
                .map(|t| RangeThumb {
                    time_ms: t.time_ms,
                    width: t.width,
                    height: t.height,
                    rgb: Uint8Array::new(t.rgb),
                })
                .collect(),
        })
    }

    fn resolve(&mut self, _env: Env, out: Self::Output) -> Result<Self::JsValue> {
        Ok(out)
    }
}

#[napi(object)]
pub struct EditorActions {
    pub at: Float64Array,
    pub pos: Float64Array,
}

#[napi(object)]
pub struct EditorScript {
    pub axis: String,
    pub variant: Option<String>,
    pub source: String,
    pub container: String,
    pub at: Float64Array,
    pub pos: Float64Array,
    pub multi_axis: Option<EditorActions>,
    pub chapters: Vec<Chapter>,
    pub bookmarks: Vec<Bookmark>,
    pub metadata: String,
}

pub struct ReadScripts {
    path: String,
    script_folders: Vec<String>,
}

impl Task for ReadScripts {
    type Output = Vec<bp_script::LoadedScript>;
    type JsValue = Vec<EditorScript>;

    fn compute(&mut self) -> Result<Self::Output> {
        Ok(bp_script::find_scripts_with_folders(std::path::Path::new(&self.path), &self.script_folders))
    }

    fn resolve(&mut self, _env: Env, scripts: Self::Output) -> Result<Self::JsValue> {
        Ok(scripts
            .into_iter()
            .map(|s| EditorScript {
                axis: s.axis.id().to_string(),
                variant: s.variant,
                source: s.source.to_string_lossy().into_owned(),
                container: s.container.as_str().to_string(),
                at: Float64Array::new(s.script.actions.iter().map(|a| a.at).collect()),
                pos: Float64Array::new(s.script.actions.iter().map(|a| a.pos).collect()),
                multi_axis: s.multi_axis.map(|script| EditorActions {
                    at: Float64Array::new(script.actions.iter().map(|a| a.at).collect()),
                    pos: Float64Array::new(script.actions.iter().map(|a| a.pos).collect()),
                }),
                chapters: s
                    .script
                    .chapters
                    .iter()
                    .map(|c| Chapter {
                        name: c.name.clone(),
                        start_ms: c.start_ms,
                        end_ms: c.end_ms,
                    })
                    .collect(),
                bookmarks: s
                    .script
                    .bookmarks
                    .iter()
                    .map(|b| Bookmark {
                        name: b.name.clone(),
                        at_ms: b.at_ms,
                    })
                    .collect(),
                metadata: serde_json::Value::Object(s.script.metadata).to_string(),
            })
            .collect())
    }
}

#[napi(ts_return_type = "Promise<Array<EditorScript>>")]
pub fn read_scripts(path: String, script_folders: Option<Vec<String>>) -> AsyncTask<ReadScripts> {
    AsyncTask::new(ReadScripts { path, script_folders: script_folders.unwrap_or_default() })
}

#[napi(object)]
pub struct ScriptInput {
    pub at: Float64Array,
    pub pos: Float64Array,
    pub chapters: Option<Vec<Chapter>>,
    pub bookmarks: Option<Vec<Bookmark>>,
    pub metadata: Option<String>,
    pub duration_seconds: Option<f64>,
}

fn script_from_arrays(at: &[f64], pos: &[f64]) -> Result<bp_script::Script> {
    if at.len() != pos.len() {
        return Err(err(format!(
            "{} times for {} positions",
            at.len(),
            pos.len()
        )));
    }
    let mut actions: Vec<bp_script::Action> = at
        .iter()
        .zip(pos)
        .filter(|(t, p)| t.is_finite() && p.is_finite())
        .map(|(t, p)| bp_script::Action {
            at: t.max(0.0),
            pos: p.clamp(0.0, 1.0),
        })
        .collect();
    actions.sort_by(|a, b| a.at.total_cmp(&b.at));
    actions.dedup_by(|later, earlier| {
        if later.at == earlier.at {
            earlier.pos = later.pos;
            true
        } else {
            false
        }
    });
    Ok(bp_script::Script {
        actions,
        ..Default::default()
    })
}

fn script_from_input(input: &ScriptInput) -> Result<bp_script::Script> {
    let mut script = script_from_arrays(&input.at, &input.pos)?;
    script.chapters = input
        .chapters
        .iter()
        .flatten()
        .map(|c| bp_script::Chapter {
            name: c.name.clone(),
            start_ms: c.start_ms,
            end_ms: c.end_ms,
        })
        .collect();
    script.bookmarks = input
        .bookmarks
        .iter()
        .flatten()
        .map(|b| bp_script::Bookmark {
            name: b.name.clone(),
            at_ms: b.at_ms,
        })
        .collect();
    if let Some(text) = input.metadata.as_deref().filter(|t| !t.trim().is_empty()) {
        match serde_json::from_str::<serde_json::Value>(text).map_err(|e| err(e.to_string()))? {
            serde_json::Value::Object(map) => script.metadata = map,
            _ => return Err(err("metadata must be a JSON object".into())),
        }
    }
    Ok(script)
}

#[napi]
pub fn funscript_json(script: ScriptInput) -> Result<String> {
    Ok(script_from_input(&script)?.to_json_with(script.duration_seconds))
}

#[napi]
pub fn funscript_bundle(root: ScriptInput, axes: Vec<AxisKeyframes>) -> Result<String> {
    let script = script_from_input(&root)?;
    let others = axes
        .iter()
        .map(|a| Ok((axis(&a.axis)?, script_from_arrays(&a.at, &a.pos)?)))
        .collect::<Result<Vec<_>>>()?;
    let refs: Vec<(bp_script::Axis, &bp_script::Script)> =
        others.iter().map(|(a, s)| (*a, s)).collect();
    Ok(script.to_bundle_json(&refs, root.duration_seconds))
}

#[napi]
pub fn simplify_indices(at: Float64Array, pos: Float64Array, eps: f64) -> Result<Uint32Array> {
    if at.len() != pos.len() {
        return Err(err(format!(
            "{} times for {} positions",
            at.len(),
            pos.len()
        )));
    }
    Ok(Uint32Array::new(
        bp_script::rdp_indices(&at, &pos, eps)
            .into_iter()
            .map(|i| i as u32)
            .collect(),
    ))
}
