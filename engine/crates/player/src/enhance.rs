use crate::mpv::Mpv;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Upscaler {
    #[default]
    Off,
    Sharp,
    Fsr,
    Rtx,
    Dlss,
    Apple,
}

impl Upscaler {
    pub fn as_str(self) -> &'static str {
        match self {
            Upscaler::Off => "off",
            Upscaler::Sharp => "sharp",
            Upscaler::Fsr => "fsr",
            Upscaler::Rtx => "rtx",
            Upscaler::Dlss => "dlss",
            Upscaler::Apple => "apple",
        }
    }

    pub fn parse(s: &str) -> Option<Upscaler> {
        match s {
            "off" => Some(Upscaler::Off),
            "sharp" => Some(Upscaler::Sharp),
            "fsr" => Some(Upscaler::Fsr),
            "rtx" => Some(Upscaler::Rtx),
            "dlss" => Some(Upscaler::Dlss),
            "apple" => Some(Upscaler::Apple),
            _ => None,
        }
    }
}

pub const DLSS_INPUT_HEIGHTS: [u32; 6] = [0, 480, 720, 1080, 1440, 2160];
pub const DLSS_STRENGTH_RANGE: (f32, f32) = (0.0, 2.0);
pub const DLSS_SKIN_RANGE: (f32, f32) = (-1.0, 2.0);
pub const DLSS_BUFFER_RANGE: (f64, f64) = (2.0, 30.0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NrPreset {
    #[default]
    Default,
    One,
    Two,
    Three,
}

impl NrPreset {
    pub fn parse(s: &str) -> Option<NrPreset> {
        match s {
            "default" => Some(NrPreset::Default),
            "1" => Some(NrPreset::One),
            "2" => Some(NrPreset::Two),
            "3" => Some(NrPreset::Three),
            _ => None,
        }
    }

    pub fn code(self) -> u32 {
        self as u32
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NrStyle {
    #[default]
    Default,
    Natural,
    Cinematic,
}

impl NrStyle {
    pub fn parse(s: &str) -> Option<NrStyle> {
        match s {
            "default" => Some(NrStyle::Default),
            "natural" => Some(NrStyle::Natural),
            "cinematic" => Some(NrStyle::Cinematic),
            _ => None,
        }
    }

    pub fn code(self) -> u32 {
        self as u32
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelPreset {
    #[default]
    Default,
    J,
    K,
    L,
    M,
}

impl ModelPreset {
    pub fn parse(s: &str) -> Option<ModelPreset> {
        match s {
            "default" => Some(ModelPreset::Default),
            "j" => Some(ModelPreset::J),
            "k" => Some(ModelPreset::K),
            "l" => Some(ModelPreset::L),
            "m" => Some(ModelPreset::M),
            _ => None,
        }
    }

    pub fn code(self) -> u32 {
        match self {
            ModelPreset::Default => 0,
            ModelPreset::J => 10,
            ModelPreset::K => 11,
            ModelPreset::L => 12,
            ModelPreset::M => 13,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DlssRate {
    #[default]
    Auto,
    Source,
    Fixed(f64),
}

impl DlssRate {
    pub fn parse(s: &str) -> Option<DlssRate> {
        match s {
            "auto" => Some(DlssRate::Auto),
            "source" => Some(DlssRate::Source),
            other => other.parse::<f64>().ok().filter(|f| *f > 0.0 && f.is_finite()).map(DlssRate::Fixed),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuideQuality {
    #[default]
    Fast,
    Quality,
}

impl GuideQuality {
    pub fn parse(s: &str) -> Option<GuideQuality> {
        match s {
            "fast" => Some(GuideQuality::Fast),
            "quality" => Some(GuideQuality::Quality),
            _ => None,
        }
    }

    pub fn flow_width(self) -> u32 {
        match self {
            GuideQuality::Fast => 320,
            GuideQuality::Quality => 640,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DlssOptions {
    pub nr_preset: NrPreset,
    pub nr_style: NrStyle,
    pub intensity: f32,
    pub local_tone: f32,
    pub local_structure: f32,
    pub skin_structure: f32,
    pub auto_mask: bool,
    pub model_preset: ModelPreset,
    pub factor: f64,
    pub input_height: u32,
    pub rate: DlssRate,
    pub guide: GuideQuality,
    pub buffer_seconds: f64,
}

impl Default for DlssOptions {
    fn default() -> DlssOptions {
        DlssOptions {
            nr_preset: NrPreset::Default,
            nr_style: NrStyle::Default,
            intensity: 1.0,
            local_tone: 1.0,
            local_structure: 1.0,
            skin_structure: -1.0,
            auto_mask: false,
            model_preset: ModelPreset::Default,
            factor: 1.5,
            input_height: 0,
            rate: DlssRate::Auto,
            guide: GuideQuality::Fast,
            buffer_seconds: 6.0,
        }
    }
}

impl DlssOptions {
    pub fn validate(&self) -> Result<(), String> {
        fn within(name: &str, v: f32, (lo, hi): (f32, f32)) -> Result<(), String> {
            if v.is_finite() && (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(format!("{name} must be between {lo} and {hi}, not {v}"))
            }
        }
        within("intensity", self.intensity, DLSS_STRENGTH_RANGE)?;
        within("local tone", self.local_tone, DLSS_STRENGTH_RANGE)?;
        within("local structure", self.local_structure, DLSS_STRENGTH_RANGE)?;
        within("skin structure", self.skin_structure, DLSS_SKIN_RANGE)?;
        if dlss_mode(self.factor).is_none() {
            return Err(format!("scaling factor {} is not one of NVIDIA's DLSS modes", self.factor));
        }
        if !DLSS_INPUT_HEIGHTS.contains(&self.input_height) {
            return Err(format!("processing height {} is not one of the offered sizes", self.input_height));
        }
        let (lo, hi) = DLSS_BUFFER_RANGE;
        if !(self.buffer_seconds.is_finite() && (lo..=hi).contains(&self.buffer_seconds)) {
            return Err(format!("playback buffer must be between {lo} and {hi} seconds, not {}", self.buffer_seconds));
        }
        Ok(())
    }
}

pub fn dlss_mode(factor: f64) -> Option<(&'static str, u32)> {
    const MODES: [(f64, &str, u32); 5] = [(1.0, "DLAA", 5), (1.5, "Quality", 2), (1.724, "Balanced", 1), (2.0, "Performance", 0), (3.0, "Ultra Performance", 3)];
    MODES.iter().find(|(f, _, _)| (f - factor).abs() < 1e-6).map(|(_, name, pq)| (*name, *pq))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EnhanceOptions {
    pub upscaler: Upscaler,
    pub target_fps: Option<f64>,
    pub dlss: DlssOptions,
}

#[derive(Clone, Debug)]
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

impl EnhanceCapabilities {
    pub fn none(reason: &str) -> EnhanceCapabilities {
        EnhanceCapabilities {
            vsr: false,
            apple_vsr: false,
            frame_gen: false,
            dlss: false,
            vsr_reason: Some(reason.into()),
            apple_vsr_reason: Some("macOS only".into()),
            frame_gen_reason: Some(reason.into()),
            dlss_reason: Some(reason.into()),
            gpu: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchedOff {
    pub id: u32,
    pub feature: &'static str,
    pub why: OffReason,
    pub detail: String,
}

impl SwitchedOff {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn new(feature: &'static str, why: OffReason, detail: &str) -> SwitchedOff {
        static LAST: AtomicU32 = AtomicU32::new(0);
        static RESTART: OnceLock<u32> = OnceLock::new();
        let next = || LAST.fetch_add(1, Ordering::Relaxed) + 1;
        let id = if why == OffReason::UntilRestart { *RESTART.get_or_init(next) } else { next() };
        SwitchedOff { id, feature, why, detail: detail.into() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum OffReason {
    TooSlow,
    Failed,
    UntilRestart,
}

impl OffReason {
    pub fn as_str(self) -> &'static str {
        match self {
            OffReason::TooSlow => "slow",
            OffReason::Failed => "failed",
            OffReason::UntilRestart => "restart",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct EnhanceState {
    pub upscaler: Upscaler,
    pub upscaling: bool,
    pub factor: f64,
    pub source: (u32, u32),
    pub output: (u32, u32),
    pub frame_gen: bool,
    pub target_fps: f64,
    pub reason: Option<String>,
    pub switched_off: Option<SwitchedOff>,
}

const VSR_MAX_SOURCE_ROWS: u32 = 1440;
const VSR_MAX_OUTPUT_ROWS: u32 = 2160;
#[cfg(target_os = "linux")]
pub(crate) const DEFAULT_SCALE: &str = "spline64";
#[cfg(not(target_os = "linux"))]
pub(crate) const DEFAULT_SCALE: &str = "lanczos";
const SHARP_SCALE: &str = "ewa_lanczossharp";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Applied {
    scale: String,
    vf: String,
    glsl_shaders: String,
}

impl Applied {
    fn plain() -> Applied {
        Applied { scale: DEFAULT_SCALE.into(), vf: String::new(), glsl_shaders: String::new() }
    }
}

const FSR_SHADER: &str = include_str!("../shaders/fsr.glsl");

fn fsr_shader_path() -> Result<&'static str, &'static str> {
    static PATH: OnceLock<Result<String, String>> = OnceLock::new();
    PATH.get_or_init(|| {
        let path = std::env::temp_dir().join("betterplayer-fsr-1.0.2.glsl");
        std::fs::write(&path, FSR_SHADER).map_err(|e| format!("FSR shader could not be written to {}: {e}", path.display()))?;
        path.to_str().map(str::to_owned).ok_or_else(|| "FSR shader path is not UTF-8".into())
    })
    .as_ref()
    .map(String::as_str)
    .map_err(String::as_str)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AppleRequest {
    pub enabled: bool,
    pub source: (u32, u32),
    pub output: (u32, u32),
}

#[derive(Default)]
pub(crate) struct AppleUpscaling {
    pub request: AppleRequest,
    pub factor: f64,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DlssRequest {
    pub enabled: bool,
    pub source: (u32, u32),
    pub output: (u32, u32),
    pub options: DlssOptions,
}

#[derive(Default)]
pub(crate) struct DlssShared {
    pub request: DlssRequest,
    pub factor: f64,
    pub reason: Option<String>,
    pub switched_off: Option<SwitchedOff>,
}

#[derive(Default)]
pub(crate) struct FrameGenShared {
    pub target_fps: f64,
    pub active: bool,
    pub reason: Option<String>,
    pub switched_off: Option<SwitchedOff>,
}

pub struct Enhance {
    options: EnhanceOptions,
    caps: EnhanceCapabilities,
    source: (u32, u32),
    output: (u32, u32),
    applied: Applied,
    apple: Arc<Mutex<AppleUpscaling>>,
    dlss: Arc<Mutex<DlssShared>>,
    frame_gen: Arc<Mutex<FrameGenShared>>,
    vr: bool,
}

impl Enhance {
    pub fn new(caps: EnhanceCapabilities, output: (u32, u32)) -> Enhance {
        Enhance {
            options: EnhanceOptions::default(),
            caps,
            source: (0, 0),
            output,
            applied: Applied::plain(),
            apple: Arc::default(),
            dlss: Arc::default(),
            frame_gen: Arc::default(),
            vr: false,
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn apple(&self) -> Arc<Mutex<AppleUpscaling>> {
        self.apple.clone()
    }

    #[cfg(windows)]
    pub(crate) fn dlss(&self) -> Arc<Mutex<DlssShared>> {
        self.dlss.clone()
    }

    #[cfg(windows)]
    pub(crate) fn frame_gen(&self) -> Arc<Mutex<FrameGenShared>> {
        self.frame_gen.clone()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn set_gpu(&mut self, gpu: String) {
        self.caps.gpu = Some(gpu);
    }

    pub fn capabilities(&self) -> EnhanceCapabilities {
        self.caps.clone()
    }

    pub fn options(&self) -> EnhanceOptions {
        self.options
    }

    pub fn set_options(&mut self, mpv: &Mpv, options: EnhanceOptions) -> Result<(), String> {
        self.options = options;
        self.apply(mpv)
    }

    pub fn set_source(&mut self, mpv: &Mpv, source: (u32, u32)) -> Result<(), String> {
        self.source = source;
        self.apply(mpv)
    }

    pub fn set_output(&mut self, mpv: &Mpv, output: (u32, u32)) -> Result<(), String> {
        self.output = output;
        self.apply(mpv)
    }

    pub fn set_vr(&mut self, mpv: &Mpv, on: bool) -> Result<(), String> {
        self.vr = on;
        self.apply(mpv)
    }

    fn apply(&mut self, mpv: &Mpv) -> Result<(), String> {
        {
            let request = AppleRequest { enabled: self.options.upscaler == Upscaler::Apple && self.caps.apple_vsr, source: self.source, output: self.output };
            let mut apple = self.apple.lock().unwrap();
            if apple.request != request {
                *apple = AppleUpscaling { request, ..AppleUpscaling::default() };
            }
        }
        {
            let request = DlssRequest { enabled: self.options.upscaler == Upscaler::Dlss && self.caps.dlss, source: self.source, output: self.output, options: self.options.dlss };
            let mut dlss = self.dlss.lock().unwrap();
            if dlss.request != request {
                *dlss = DlssShared { request, ..DlssShared::default() };
            }
        }
        {
            let target_fps = self.frame_gen_target();
            let mut frame_gen = self.frame_gen.lock().unwrap();
            if frame_gen.target_fps != target_fps {
                *frame_gen = FrameGenShared { target_fps, ..FrameGenShared::default() };
            }
        }
        let want = self.desired();
        if want.scale != self.applied.scale {
            mpv.set_property("scale", &want.scale)?;
            self.applied.scale = want.scale.clone();
        }
        if want.vf != self.applied.vf {
            mpv.set_property("vf", &want.vf)?;
            self.applied.vf = want.vf.clone();
        }
        if want.glsl_shaders != self.applied.glsl_shaders {
            mpv.set_property("glsl-shaders", &want.glsl_shaders)?;
            self.applied.glsl_shaders = want.glsl_shaders.clone();
        }
        Ok(())
    }

    fn desired(&self) -> Applied {
        if self.vr {
            return Applied::plain();
        }
        let fsr = self.options.upscaler == Upscaler::Fsr && fsr_shader_path().is_ok();
        let sharp = matches!(self.options.upscaler, Upscaler::Sharp | Upscaler::Apple | Upscaler::Dlss) || (self.options.upscaler == Upscaler::Fsr && !fsr);
        let scale = if sharp { SHARP_SCALE } else { DEFAULT_SCALE };
        let vf = match self.vsr_factor() {
            Some(f) => vsr_filter(f),
            None => String::new(),
        };
        let glsl_shaders = if fsr { fsr_shader_path().unwrap_or_default().to_owned() } else { String::new() };
        Applied { scale: scale.into(), vf, glsl_shaders }
    }

    fn frame_gen_target(&self) -> f64 {
        if self.vr || !self.caps.frame_gen || self.options.upscaler == Upscaler::Dlss {
            return 0.0;
        }
        self.options.target_fps.unwrap_or(0.0)
    }

    fn vsr_factor(&self) -> Option<f64> {
        if self.options.upscaler != Upscaler::Rtx || !self.caps.vsr {
            return None;
        }
        vsr_factor(self.source.1, self.output.1)
    }

    pub fn state(&self) -> EnhanceState {
        let mut reason = None;
        let apple = self.apple.lock().unwrap();
        let dlss = self.dlss.lock().unwrap();
        let upscaler = match self.options.upscaler {
            Upscaler::Apple if !self.caps.apple_vsr => {
                reason = self.caps.apple_vsr_reason.clone();
                Upscaler::Sharp
            }
            Upscaler::Apple if apple.factor == 0.0 => {
                reason = apple.reason.clone();
                Upscaler::Sharp
            }
            Upscaler::Fsr if fsr_shader_path().is_err() => {
                reason = fsr_shader_path().err().map(str::to_owned);
                Upscaler::Sharp
            }
            Upscaler::Rtx if !self.caps.vsr => {
                reason = self.caps.vsr_reason.clone();
                Upscaler::Off
            }
            Upscaler::Rtx if self.source.1 > VSR_MAX_SOURCE_ROWS => {
                reason = Some(format!("RTX Video takes sources up to {VSR_MAX_SOURCE_ROWS}p"));
                Upscaler::Off
            }
            Upscaler::Dlss if !self.caps.dlss => {
                reason = self.caps.dlss_reason.clone();
                Upscaler::Sharp
            }
            Upscaler::Dlss => {
                if dlss.factor == 0.0 {
                    reason = dlss.reason.clone();
                    Upscaler::Sharp
                } else {
                    Upscaler::Dlss
                }
            }
            u => u,
        };
        let factor = match upscaler {
            _ if self.vr => 0.0,
            Upscaler::Apple => apple.factor,
            Upscaler::Rtx => self.vsr_factor().unwrap_or(0.0),
            Upscaler::Dlss => dlss.factor,
            Upscaler::Sharp | Upscaler::Fsr if self.source.1 > 0 && self.output.1 > self.source.1 => self.output.1 as f64 / self.source.1 as f64,
            _ => 0.0,
        };
        let frame_gen = self.frame_gen.lock().unwrap();
        if self.options.target_fps.is_some() && !frame_gen.active && reason.is_none() {
            reason = if !self.caps.frame_gen {
                self.caps.frame_gen_reason.clone()
            } else if self.options.upscaler == Upscaler::Dlss {
                Some("frame generation is off with DLSS 5".into())
            } else {
                frame_gen.reason.clone()
            };
        }
        EnhanceState {
            upscaler,
            upscaling: factor > 0.0,
            factor,
            source: self.source,
            output: self.output,
            frame_gen: frame_gen.active,
            target_fps: self.options.target_fps.unwrap_or(0.0),
            reason,
            switched_off: if self.options.upscaler == Upscaler::Dlss { dlss.switched_off.clone() } else { frame_gen.switched_off.clone() },
        }
    }
}

pub fn vsr_factor(source_rows: u32, output_rows: u32) -> Option<f64> {
    if source_rows == 0 || output_rows == 0 || source_rows > VSR_MAX_SOURCE_ROWS {
        return None;
    }
    let f = (output_rows as f64 / source_rows as f64).min(VSR_MAX_OUTPUT_ROWS as f64 / source_rows as f64);
    let f = (f * 100.0).round() / 100.0;
    (f > 1.0).then_some(f)
}

pub fn vsr_filter(factor: f64) -> String {
    format!("d3d11vpp=scale={factor:.2}:scaling-mode=nvidia")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factor_fits_the_output_and_vsr_limits() {
        assert_eq!(vsr_factor(1080, 1440), Some(1.33));
        assert_eq!(vsr_factor(720, 2160), Some(3.0));
        assert_eq!(vsr_factor(1080, 4320), Some(2.0));
        assert_eq!(vsr_factor(1440, 1080), None);
        assert_eq!(vsr_factor(1080, 1084), None, "a factor that rounds to 1 clears the filter");
        assert_eq!(vsr_factor(2160, 4320), None, "above VSR's input limit");
        assert_eq!(vsr_factor(0, 1440), None);
    }

    #[test]
    fn filter_string_matches_mpv_syntax() {
        assert_eq!(vsr_filter(1.5), "d3d11vpp=scale=1.50:scaling-mode=nvidia");
    }

    fn unsupported() -> EnhanceCapabilities {
        EnhanceCapabilities::none("Windows only")
    }

    fn rtx() -> EnhanceCapabilities {
        EnhanceCapabilities { vsr: true, vsr_reason: None, dlss_reason: Some("runtime not installed".into()), gpu: Some("RTX".into()), ..EnhanceCapabilities::none("no render path") }
    }

    #[test]
    fn dlss_without_the_runtime_falls_back_with_its_reason() {
        let mut e = Enhance::new(rtx(), (2560, 1440));
        e.source = (1920, 1080);
        e.options.upscaler = Upscaler::Dlss;
        assert_eq!(e.desired(), Applied { scale: SHARP_SCALE.into(), ..Applied::plain() });
        let s = e.state();
        assert_eq!(s.upscaler, Upscaler::Sharp);
        assert!(s.upscaling);
        assert_eq!(s.reason.as_deref(), Some("runtime not installed"));
        e.caps.dlss = true;
        e.caps.dlss_reason = None;
        assert_eq!(e.state().upscaler, Upscaler::Sharp);
        assert_eq!(e.state().factor, 1440.0 / 1080.0, "Sharp fallback reports its actual scale");
        e.dlss.lock().unwrap().factor = 1.5;
        assert_eq!(e.state().factor, 1.5);
        assert!(e.state().upscaling);
        {
            let mut dlss = e.dlss.lock().unwrap();
            dlss.factor = 0.0;
            dlss.reason = Some("Unsupported video size".into());
        }
        assert_eq!(e.state().upscaler, Upscaler::Sharp);
        assert!(e.state().upscaling);
        assert_eq!(e.state().reason.as_deref(), Some("Unsupported video size"));
    }

    #[test]
    fn dlss_options_parse_and_validate_like_the_runtime() {
        assert_eq!(NrPreset::parse("2"), Some(NrPreset::Two));
        assert_eq!(NrPreset::Three.code(), 3);
        assert_eq!(NrStyle::parse("cinematic").map(NrStyle::code), Some(2));
        assert_eq!(ModelPreset::parse("k").map(ModelPreset::code), Some(11));
        assert_eq!(ModelPreset::Default.code(), 0);
        assert_eq!(DlssRate::parse("60"), Some(DlssRate::Fixed(60.0)));
        assert_eq!(DlssRate::parse("source"), Some(DlssRate::Source));
        assert_eq!(DlssRate::parse("-1"), None);
        assert_eq!(GuideQuality::parse("quality").map(GuideQuality::flow_width), Some(640));
        assert_eq!(dlss_mode(1.724), Some(("Balanced", 1)));
        assert_eq!(dlss_mode(1.7), None);

        let mut o = DlssOptions::default();
        assert_eq!(o.validate(), Ok(()));
        o.skin_structure = -1.0;
        assert_eq!(o.validate(), Ok(()), "-1 is skin structure's native default");
        o.intensity = -0.1;
        assert!(o.validate().unwrap_err().starts_with("intensity"));
        o = DlssOptions { factor: 1.7, ..DlssOptions::default() };
        assert!(o.validate().unwrap_err().contains("scaling factor"));
        o = DlssOptions { input_height: 900, ..DlssOptions::default() };
        assert!(o.validate().unwrap_err().contains("processing height"));
        o = DlssOptions { buffer_seconds: 31.0, ..DlssOptions::default() };
        assert!(o.validate().unwrap_err().contains("playback buffer"));
    }

    #[test]
    fn desired_properties_follow_options_and_sizes() {
        let mut e = Enhance::new(rtx(), (2560, 1440));
        e.source = (1920, 1080);
        assert_eq!(e.desired(), Applied::plain());
        e.options.upscaler = Upscaler::Rtx;
        assert_eq!(e.desired().vf, "d3d11vpp=scale=1.33:scaling-mode=nvidia");
        assert!(e.state().upscaling);
        e.options.upscaler = Upscaler::Sharp;
        assert_eq!(e.desired(), Applied { scale: SHARP_SCALE.into(), ..Applied::plain() });
        assert!(e.state().upscaling);
        e.output = (960, 540);
        assert!(!e.state().upscaling);
    }

    #[test]
    fn a_headset_turns_upscaling_off_until_it_is_left() {
        let mut e = Enhance::new(rtx(), (2560, 1440));
        e.source = (1920, 1080);
        e.options.upscaler = Upscaler::Rtx;
        e.vr = true;
        assert_eq!(e.desired(), Applied::plain());
        assert!(!e.state().upscaling);
        e.options.upscaler = Upscaler::Sharp;
        assert!(!e.state().upscaling);
        e.options.upscaler = Upscaler::Rtx;
        e.vr = false;
        assert_eq!(e.desired().vf, "d3d11vpp=scale=1.33:scaling-mode=nvidia");
    }

    #[test]
    fn fsr_hands_mpv_the_bundled_shader() {
        let mut e = Enhance::new(unsupported(), (2560, 1440));
        e.source = (1920, 1080);
        e.options.upscaler = Upscaler::Fsr;
        let want = e.desired();
        assert_eq!(want.scale, DEFAULT_SCALE);
        assert!(want.vf.is_empty());
        assert!(want.glsl_shaders.ends_with("betterplayer-fsr-1.0.2.glsl"), "{}", want.glsl_shaders);
        assert_eq!(std::fs::read_to_string(&want.glsl_shaders).unwrap(), FSR_SHADER);
        let s = e.state();
        assert_eq!(s.upscaler, Upscaler::Fsr);
        assert_eq!(s.factor, 1440.0 / 1080.0);
        assert!(s.reason.is_none());
        e.options.upscaler = Upscaler::Off;
        assert!(e.desired().glsl_shaders.is_empty());
    }

    #[test]
    fn unsupported_rtx_falls_back_with_the_reason() {
        let mut e = Enhance::new(unsupported(), (2560, 1440));
        e.source = (1920, 1080);
        e.options = EnhanceOptions { upscaler: Upscaler::Rtx, target_fps: Some(60.0), dlss: DlssOptions::default() };
        assert_eq!(e.desired().vf, "");
        let s = e.state();
        assert_eq!(s.upscaler, Upscaler::Off);
        assert!(!s.frame_gen);
        assert_eq!(s.reason.as_deref(), Some("Windows only"));
    }

    #[test]
    fn frame_generation_is_asked_of_the_stage_and_reported_from_it() {
        let mut e = Enhance::new(EnhanceCapabilities { frame_gen: true, frame_gen_reason: None, dlss: true, dlss_reason: None, ..rtx() }, (2560, 1440));
        e.options.target_fps = Some(120.0);
        assert_eq!(e.frame_gen_target(), 120.0);
        assert!(!e.state().frame_gen, "not until the stage has a pair of frames");
        e.frame_gen.lock().unwrap().active = true;
        assert!(e.state().frame_gen);
        e.frame_gen.lock().unwrap().active = false;
        e.frame_gen.lock().unwrap().reason = Some("this GPU has no optical flow".into());
        assert_eq!(e.state().reason.as_deref(), Some("this GPU has no optical flow"));
        let failed = SwitchedOff::new("frameGen", OffReason::Failed, "NvOFFRUCProcess failed with code 5");
        e.frame_gen.lock().unwrap().switched_off = Some(failed.clone());
        e.options.upscaler = Upscaler::Rtx;
        e.source = (3840, 2160);
        assert!(e.state().reason.unwrap().starts_with("RTX Video"));
        assert_eq!(e.state().switched_off, Some(failed));
        e.vr = true;
        assert_eq!(e.frame_gen_target(), 0.0);
        e.vr = false;
        e.options.upscaler = Upscaler::Dlss;
        e.dlss.lock().unwrap().factor = 1.5;
        assert_eq!(e.frame_gen_target(), 0.0);
        assert_eq!(e.state().reason.as_deref(), Some("frame generation is off with DLSS 5"));
        assert_eq!(e.state().switched_off, None, "DLSS is what is picked, and it runs");
        let slow = SwitchedOff::new("dlss", OffReason::TooSlow, "");
        e.dlss.lock().unwrap().switched_off = Some(slow.clone());
        assert_eq!(e.state().switched_off, Some(slow));
    }

    #[test]
    fn each_switch_off_has_its_own_number_but_until_the_restart_has_one() {
        let id = |why| SwitchedOff::new("frameGen", why, "").id;
        let (first, restart) = (id(OffReason::TooSlow), id(OffReason::UntilRestart));
        assert!(first < restart);
        assert!(restart < id(OffReason::TooSlow));
        assert_eq!(id(OffReason::UntilRestart), restart);
    }

    #[test]
    fn apple_reports_processed_frames_and_preserves_sharp_fallback() {
        let mut e = Enhance::new(EnhanceCapabilities { apple_vsr: true, apple_vsr_reason: None, ..unsupported() }, (1280, 720));
        e.source = (640, 360);
        e.options.upscaler = Upscaler::Apple;
        assert_eq!(e.desired().scale, SHARP_SCALE);
        assert!(e.desired().vf.is_empty());
        assert_eq!(e.state().upscaler, Upscaler::Sharp, "loading is not reported as AI processing");
        e.apple.lock().unwrap().factor = 2.0;
        assert_eq!(e.state().upscaler, Upscaler::Apple);
        assert_eq!(e.state().factor, 2.0);
        {
            let mut apple = e.apple.lock().unwrap();
            apple.factor = 0.0;
            apple.reason = Some("Unsupported video size".into());
        }
        assert_eq!(e.state().upscaler, Upscaler::Sharp);
        assert_eq!(e.state().reason.as_deref(), Some("Unsupported video size"));
        e.caps = unsupported();
        assert_eq!(e.state().upscaler, Upscaler::Sharp);
        assert_eq!(e.state().reason.as_deref(), Some("macOS only"));
        assert_eq!(Upscaler::parse("apple"), Some(Upscaler::Apple));
    }
}
