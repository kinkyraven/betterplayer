mod provider;
mod settings;

use std::sync::Arc;

use bp_script::{Action, Axis, Interpolation, Script, expand, interp};

pub use provider::Provider;
pub use settings::{AxisSettings, SmartLimit};

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Fallback {
    #[default]
    None,
    Value(f64),
    Provider(Provider),
}

impl Fallback {
    fn value(&self, st: &mut provider::State, dt_ms: f64) -> Option<f64> {
        match self {
            Fallback::None => None,
            Fallback::Value(v) => Some(*v),
            Fallback::Provider(p) => p.value(st, dt_ms),
        }
    }
}

pub type Frame = [f64; Axis::COUNT];

#[derive(Default)]
struct AxisState {
    last: f64,
    idle_ms: f64,
    home_from: f64,
    provider: provider::State,
    fallback: provider::State,
    ramp_from: f64,
    ramp_ms: f64,
    ramp_len_ms: f64,
    ramp_onset: bool,
    colour_speed_limited: bool,
}

impl AxisState {
    fn start_ramp(&mut self, duration_ms: f64, onset: bool) {
        self.ramp_from = self.last;
        self.ramp_ms = 0.0;
        self.ramp_len_ms = duration_ms;
        self.ramp_onset = onset;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StrokeEnd {
    Top,
    Bottom,
}

#[derive(Clone, Copy)]
pub struct StrokePark {
    pub endpoint: StrokeEnd,
    pub ready: bool,
}

pub const ONSET_MS: f64 = 1000.0;

pub struct ScriptTable {
    loaded: Vec<(Axis, Arc<Script>)>,
    scripts: [Option<Arc<Script>>; Axis::COUNT],
    derived: [bool; Axis::COUNT],
    expand_stroke: bool,
    electrodes: bool,
}

impl ScriptTable {
    pub fn build(loaded: Vec<(Axis, Arc<Script>)>, expand_stroke: bool) -> ScriptTable {
        let mut scripts: [Option<Arc<Script>>; Axis::COUNT] = std::array::from_fn(|_| None);
        let mut derived = [false; Axis::COUNT];
        for (axis, script) in &loaded {
            scripts[axis.index()] = Some(script.clone());
        }
        let has = |a: Axis| scripts[a.index()].is_some();
        if expand_stroke && has(Axis::L0) && !has(Axis::EA) && !has(Axis::EB) {
            let (alpha, beta) = expand::stroke_to_alpha_beta(scripts[Axis::L0.index()].as_ref().unwrap());
            scripts[Axis::EA.index()] = Some(Arc::new(alpha));
            scripts[Axis::EB.index()] = Some(Arc::new(beta));
            derived[Axis::EA.index()] = true;
            derived[Axis::EB.index()] = true;
        }
        let electrodes = expand_stroke && !ELECTRODES.iter().any(|a| scripts[a.index()].is_some());
        for a in ELECTRODES {
            derived[a.index()] = electrodes;
        }
        ScriptTable { loaded, scripts, derived, expand_stroke, electrodes }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ScriptEffect {
    pub stroke_speed: Option<f64>,
    pub start_ms: f64,
    pub end_ms: f64,
    pub tempo: f64,
    pub intensity: f64,
    pub min: f64,
    pub max: f64,
}

pub struct Mixer {
    effects: [Option<ScriptEffect>; Axis::COUNT],
    max_override: [Option<f64>; Axis::COUNT],
    scripts: [Option<Arc<Script>>; Axis::COUNT],
    extents: [Option<(f64, f64)>; Axis::COUNT],
    loaded: Vec<(Axis, Arc<Script>)>,
    derived: [bool; Axis::COUNT],
    expand_stroke: bool,
    electrodes: bool,
    electrode_contrast: f64,
    settings: [AxisSettings; Axis::COUNT],
    external: [Option<f64>; Axis::COUNT],
    fallback: [Fallback; Axis::COUNT],
    live: [Option<f64>; Axis::COUNT],
    park: Option<StrokePark>,
    state: [AxisState; Axis::COUNT],
    driven: [bool; Axis::COUNT],
    live_orbit: Orbit,
    pub global_offset_ms: f64,
    pub sync_ms: f64,
    last_values: Frame,
}

impl Default for Mixer {
    fn default() -> Mixer {
        Mixer::new()
    }
}

impl Mixer {
    pub fn new() -> Mixer {
        let mut m = Mixer {
            effects: [None; Axis::COUNT],
            max_override: [None; Axis::COUNT],
            scripts: std::array::from_fn(|_| None),
            extents: [None; Axis::COUNT],
            loaded: Vec::new(),
            derived: [false; Axis::COUNT],
            expand_stroke: false,
            electrodes: false,
            electrode_contrast: 0.0,
            settings: std::array::from_fn(|i| AxisSettings::default_for(Axis::ALL[i])),
            external: [None; Axis::COUNT],
            fallback: std::array::from_fn(|_| Fallback::None),
            live: [None; Axis::COUNT],
            park: None,
            state: std::array::from_fn(|_| AxisState::default()),
            driven: [false; Axis::COUNT],
            live_orbit: Orbit::default(),
            global_offset_ms: 0.0,
            sync_ms: 4000.0,
            last_values: [0.0; Axis::COUNT],
        };
        for a in Axis::ALL {
            let s = &mut m.state[a.index()];
            s.last = a.default_value();
            s.home_from = s.last;
            s.ramp_len_ms = m.sync_ms;
        }
        m.last_values = std::array::from_fn(|i| m.state[i].last);
        m
    }

    pub fn set_script_effect(&mut self, axis: Axis, effect: Option<ScriptEffect>) {
        self.effects[axis.index()] = effect;
    }

    pub fn set_max_override(&mut self, axis: Axis, max: Option<f64>) {
        self.max_override[axis.index()] = max;
    }

    pub fn set_scripts(&mut self, scripts: impl IntoIterator<Item = (Axis, Script)>) {
        let loaded = scripts.into_iter().map(|(a, s)| (a, Arc::new(s))).collect();
        self.install(ScriptTable::build(loaded, self.expand_stroke));
        self.resync();
    }

    pub fn install(&mut self, table: ScriptTable) {
        let ScriptTable { loaded, scripts, derived, expand_stroke, electrodes } = table;
        self.loaded = loaded;
        self.extents = std::array::from_fn(|i| scripts[i].as_ref().and_then(|s| s.extent()));
        self.scripts = scripts;
        self.derived = derived;
        self.expand_stroke = expand_stroke;
        self.electrodes = electrodes;
        if !electrodes {
            for a in ELECTRODES {
                self.external[a.index()] = None;
            }
        }
    }

    pub fn loaded(&self) -> &[(Axis, Arc<Script>)] {
        &self.loaded
    }

    pub fn expand_stroke(&self) -> bool {
        self.expand_stroke
    }

    pub fn set_script_live(&mut self, axis: Axis, script: Option<Arc<Script>>) {
        self.loaded.retain(|(a, _)| *a != axis);
        if let Some(s) = &script {
            self.loaded.push((axis, s.clone()));
        }
        if axis == Axis::L0 && self.expand_stroke {
            self.rebuild();
        } else {
            self.extents[axis.index()] = script.as_ref().and_then(|s| s.extent());
            self.scripts[axis.index()] = script;
        }
    }

    pub fn set_expand_stroke(&mut self, on: bool) {
        if self.expand_stroke != on {
            self.expand_stroke = on;
            self.rebuild();
        }
    }

    pub fn set_electrode_contrast(&mut self, contrast: f64) {
        self.electrode_contrast = contrast.clamp(0.0, 1.0);
    }

    pub fn electrode_contrast(&self) -> f64 {
        self.electrode_contrast
    }

    fn rebuild(&mut self) {
        let loaded = std::mem::take(&mut self.loaded);
        self.install(ScriptTable::build(loaded, self.expand_stroke));
    }

    pub fn has_script(&self, axis: Axis) -> bool {
        self.scripts[axis.index()].is_some()
    }

    pub fn is_derived(&self, axis: Axis) -> bool {
        self.derived[axis.index()]
    }

    pub fn is_live(&self, axis: Axis) -> bool {
        self.live[axis.index()].is_some()
    }

    pub fn has_external(&self, axis: Axis) -> bool {
        self.external[axis.index()].is_some()
    }

    pub fn driven(&self) -> &[bool; Axis::COUNT] {
        &self.driven
    }

    pub fn settings(&self, axis: Axis) -> &AxisSettings {
        &self.settings[axis.index()]
    }

    fn range_max(&self, axis: Axis) -> f64 {
        let cfg = &self.settings[axis.index()];
        self.max_override[axis.index()].map_or(cfg.max, |m| m.clamp(cfg.min, 1.0))
    }

    pub fn next_keyframe(&self, axis: Axis, media_ms: f64) -> Option<Action> {
        let i = axis.index();
        let cfg = &self.settings[i];
        if !cfg.enabled
            || (axis == Axis::L0 && self.park.is_some())
            || self.external[i].is_some()
            || self.live[i].is_some()
            || cfg.provider != Provider::None
            || cfg.smart_limit.is_some()
            || cfg.speed_limit > 0.0
        {
            return None;
        }
        let offset = self.global_offset_ms + cfg.offset_ms;
        let t = media_ms - offset;
        if self.effects[i].is_some_and(|e| t >= e.start_ms && t < e.end_ms) {
            return None;
        }
        let source = cfg.link.unwrap_or(axis);
        let script = self.scripts[source.index()].as_deref()?;
        let next = script.actions.get(script.index_at(t)? + 1)?;
        let extent = self.extents[source.index()].filter(|(lo, hi)| cfg.extend_range && hi - lo > 1e-6);
        let v = extent.map_or(next.pos, |(lo, hi)| ((next.pos - lo) / (hi - lo)).clamp(0.0, 1.0));
        let v = shape(cfg, axis.default_value(), v);
        Some(Action { at: next.at + offset, pos: cfg.min + v * (self.range_max(axis) - cfg.min) })
    }

    pub fn set_settings(&mut self, axis: Axis, settings: AxisSettings) {
        if axis == Axis::L0 && !settings.enabled {
            self.set_stroke_park(None);
        }
        self.settings[axis.index()] = settings;
    }

    pub fn set_external(&mut self, axis: Axis, value: Option<f64>) {
        self.external[axis.index()] = value.map(|v| v.clamp(0.0, 1.0));
    }

    pub fn set_source(&mut self, axis: Axis, value: Option<f64>) {
        let i = axis.index();
        if value.is_some() && self.external[i].is_none() && !(axis == Axis::L0 && self.park.is_some()) {
            self.state[i].start_ramp(ONSET_MS, true);
        }
        self.set_external(axis, value);
    }

    pub fn set_fallback(&mut self, axis: Axis, fallback: Fallback) {
        self.fallback[axis.index()] = match fallback {
            Fallback::Value(v) => Fallback::Value(v.clamp(0.0, 1.0)),
            other => other,
        };
    }

    pub fn fallback(&self, axis: Axis) -> &Fallback {
        &self.fallback[axis.index()]
    }

    pub fn set_live(&mut self, axis: Axis, value: Option<f64>) {
        if axis == Axis::L0 && value.is_some() {
            self.set_stroke_park(None);
        }
        self.live[axis.index()] = value.map(|v| v.clamp(0.0, 1.0));
    }

    pub fn set_stroke_park(&mut self, park: Option<StrokePark>) {
        if self.park.map(|p| p.endpoint) != park.map(|p| p.endpoint) {
            self.state[Axis::L0.index()].start_ramp(300.0, true);
        }
        self.park = park;
    }

    pub fn stroke_park(&self) -> Option<StrokePark> {
        self.park
    }

    pub fn forget_stroke_park(&mut self) {
        let i = Axis::L0.index();
        let home = (self.settings[i].min + self.range_max(Axis::L0)) * 0.5;
        self.state[i].last = home;
        self.state[i].home_from = home;
        self.set_stroke_park(None);
    }

    pub fn ramping(&self, axis: Axis) -> bool {
        let st = &self.state[axis.index()];
        axis != Axis::EV && st.ramp_ms < st.ramp_len_ms
    }

    pub fn resync(&mut self) {
        for (i, s) in self.state.iter_mut().enumerate() {
            if i == Axis::L0.index() && self.park.is_some() { continue; }
            s.start_ramp(self.sync_ms, false);
        }
    }

    pub fn tick(&mut self, media_ms: f64, dt_ms: f64) -> Frame {
        self.expand_live(dt_ms);
        let previous = self.last_values;
        let mut out = previous;
        for axis in Axis::ALL {
            if axis == Axis::E1 && self.electrodes {
                let e = expand::contrast(expand::electrodes(out[Axis::EA.index()], out[Axis::EB.index()]), self.electrode_contrast);
                let active = self.driven[Axis::EA.index()] || self.driven[Axis::EB.index()];
                for (a, v) in ELECTRODES.into_iter().zip(e) {
                    self.external[a.index()] = active.then_some(v);
                }
            }
            out[axis.index()] = self.tick_axis(axis, media_ms, dt_ms, &previous);
        }
        self.last_values = out;
        out
    }

    fn expand_live(&mut self, dt_ms: f64) {
        let wants = self.expand_stroke
            && [Axis::EA, Axis::EB].into_iter().all(|a| {
                self.scripts[a.index()].is_none() || self.derived[a.index()]
            });
        let Some(v) = self.external[Axis::L0.index()].filter(|_| wants) else {
            if self.live_orbit.active {
                self.live_orbit = Orbit::default();
                self.external[Axis::EA.index()] = None;
                self.external[Axis::EB.index()] = None;
            }
            return;
        };
        let o = &mut self.live_orbit;
        if !o.active {
            *o = Orbit { active: true, last: v, start: v, dir: 0.0, orbit: 1.0, elapsed_ms: 0.0, half_ms: 500.0, seed: 0 };
        }
        let d = v - o.last;
        if d.abs() > 0.005 {
            let dir = d.signum();
            if dir != o.dir && o.dir != 0.0 {
                o.half_ms = o.elapsed_ms.max(100.0);
                o.elapsed_ms = 0.0;
                o.start = o.last;
                if provider::next_random(&mut o.seed) < 0.1 {
                    o.orbit = -o.orbit;
                }
            }
            o.dir = dir;
            o.last = v;
        }
        o.elapsed_ms += dt_ms;
        let theta = std::f64::consts::PI * (o.elapsed_ms / o.half_ms).min(1.0);
        let r = (v - o.start).abs() / 2.0;
        let orbit = (0.5 + r * o.orbit * theta.sin()).clamp(0.0, 1.0);
        let beta = self.external[Axis::L2.index()].unwrap_or(orbit);
        self.external[Axis::EA.index()] = Some(v);
        self.external[Axis::EB.index()] = Some(beta);
    }

    fn tick_axis(&mut self, axis: Axis, media_ms: f64, dt_ms: f64, previous: &Frame) -> f64 {
        let i = axis.index();
        let cfg = &self.settings[i];
        let default = axis.default_value();
        if !cfg.enabled {
            self.driven[i] = false;
            return default;
        }
        let t = media_ms - self.global_offset_ms - cfg.offset_ms;
        if axis == Axis::S0 {
            let value = self.scripts[i].as_deref().and_then(|script| interp::sample(script, t, cfg.interpolation));
            self.driven[i] = value.is_some();
            return value.map_or(0.0, |v| cfg.min + shape(cfg, 0.0, v) * (cfg.max - cfg.min));
        }
        let effect = self.effects[i].filter(|e| t >= e.start_ms && t < e.end_ms);


        let source = cfg.link.unwrap_or(axis);
        let script = self.scripts[source.index()].as_deref();
        let external = self.external[i];
        let extent = self.extents[source.index()].filter(|(lo, hi)| cfg.extend_range && hi - lo > 1e-6);
        let sampled = external.or_else(|| {
            let script = script?;
            let base = interp::sample(script, t, cfg.interpolation)?;
            let value = effect.map_or(base, |e| {
                let shifted = e.start_ms + (t - e.start_ms) * e.tempo;
                let target = interp::sample(script, shifted, cfg.interpolation).unwrap_or(base);
                let centre = (e.min + e.max) / 2.0;
                let target = (centre + (target - centre) * e.intensity).clamp(e.min, e.max);
                let fade = 150.0_f64.min((e.end_ms - e.start_ms) / 2.0);
                let weight = smoothstep(((t - e.start_ms).min(e.end_ms - t) / fade).clamp(0.0, 1.0));
                base + (target - base) * weight
            });
            Some(extent.map_or(value, |(lo, hi)| ((value - lo) / (hi - lo)).clamp(0.0, 1.0)))
        });
        let in_gap = external.is_none() && cfg.provider != Provider::None && script.is_some_and(|s| gap_at(s, t) > cfg.fill_gaps_over_ms);
        let sampled = sampled.filter(|_| !in_gap).or_else(|| self.fallback[i].value(&mut self.state[i].fallback, dt_ms));
        let scripted = sampled.map(|v| shape(cfg, default, v));

        let max = self.range_max(axis);
        let st = &mut self.state[i];
        let provided = cfg.provider.value(&mut st.provider, dt_ms);
        let mut value = match (scripted, provided) {
            (Some(s), Some(p)) => Some(s + (p - s) * cfg.provider_blend),
            (Some(s), None) => Some(s),
            (None, p) => p,
        };

        if let Some(park) = self.park.filter(|_| axis == Axis::L0) {
            if !park.ready {
                self.driven[i] = true;
                return st.last;
            }
            value = Some(match park.endpoint { StrokeEnd::Top => 1.0, StrokeEnd::Bottom => 0.0 });
        }
        self.driven[i] = value.is_some() || self.live[i].is_some();

        if value.is_some() {
            st.idle_ms = 0.0;
            st.home_from = st.last;
        } else {
            st.idle_ms += dt_ms;
        }
        let mut in_range = value.map(|v| cfg.min + v * (max - cfg.min));
        let target_home = cfg.min + default * (max - cfg.min);
        if in_range.is_none() && cfg.auto_home_delay_ms > 0.0 && st.idle_ms >= cfg.auto_home_delay_ms {
            let u = ((st.idle_ms - cfg.auto_home_delay_ms) / cfg.auto_home_duration_ms.max(1.0)).clamp(0.0, 1.0);
            in_range = Some(st.home_from + (target_home - st.home_from) * smoothstep(u));
        }
        if in_range.is_none() && st.home_from != st.last {
            st.home_from = st.last;
        }

        if let Some(live) = self.live[i] {
            value = Some(live);
            in_range = Some(live);
        }
        let _ = value;
        let mut out = in_range.unwrap_or(st.last);

        let colour_speed = effect.and_then(|e| e.stroke_speed);
        if st.colour_speed_limited && colour_speed.is_none() && st.ramp_len_ms - st.ramp_ms <= 150.0 {
            st.start_ramp(150.0, true);
        }
        st.colour_speed_limited = colour_speed.is_some();

        if axis != Axis::EV && st.ramp_ms < st.ramp_len_ms {
            st.ramp_ms += dt_ms;
            let u = (st.ramp_ms / st.ramp_len_ms).min(1.0);
            let k = if st.ramp_onset { 1.0 - smoothstep(u) } else { (2f64).powf(-10.0 * u) };
            out = out + (st.ramp_from - out) * k;
        }

        if let Some(sl) = &cfg.smart_limit {
            let factor = sl.factor(previous[sl.input.index()] * 100.0);
            out = target_home + (out - target_home) * factor;
        }

        let speed_limit = match colour_speed {
            Some(speed) if cfg.speed_limit > 0.0 => speed.min(cfg.speed_limit),
            Some(speed) => speed,
            None => cfg.speed_limit,
        };
        if speed_limit > 0.0 {
            let max_step = speed_limit * dt_ms / 1000.0;
            out = st.last + (out - st.last).clamp(-max_step, max_step);
        }

        let out = out.clamp(0.0, 1.0);
        st.last = out;
        out
    }
}

fn shape(cfg: &AxisSettings, default: f64, v: f64) -> f64 {
    let v = default + (v - default) * cfg.amplitude;
    let v = if cfg.invert { 1.0 - v } else { v };
    v.clamp(0.0, 1.0)
}

const ELECTRODES: [Axis; 4] = [Axis::E1, Axis::E2, Axis::E3, Axis::E4];

#[derive(Default)]
struct Orbit {
    active: bool,
    last: f64,
    start: f64,
    dir: f64,
    orbit: f64,
    elapsed_ms: f64,
    half_ms: f64,
    seed: u64,
}

fn gap_at(script: &Script, t: f64) -> f64 {
    match script.index_at(t) {
        Some(i) => script.actions.get(i + 1).map_or(0.0, |n| n.at - script.actions[i].at),
        None => 0.0,
    }
}

fn smoothstep(u: f64) -> f64 {
    u * u * (3.0 - 2.0 * u)
}

pub fn interpolation_from(s: &str) -> Interpolation {
    Interpolation::from_str(s).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(pts: &[(f64, f64)]) -> Script {
        Script { actions: pts.iter().map(|(at, pos)| Action { at: *at, pos: *pos }).collect(), ..Default::default() }
    }

    fn settled(m: &mut Mixer) {
        m.sync_ms = 0.0;
        m.resync();
    }

    #[test]
    fn shock_requires_its_own_script_and_releases_at_its_end() {
        let mut m = Mixer::new();
        m.set_scripts([(Axis::L0, script(&[(0.0, 1.0), (1000.0, 1.0)]))]);
        m.set_live(Axis::S0, Some(1.0));
        m.set_external(Axis::S0, Some(1.0));
        m.set_fallback(Axis::S0, Fallback::Value(1.0));
        m.settings[Axis::S0.index()].link = Some(Axis::L0);
        assert_eq!(m.tick(500.0, 10.0)[Axis::S0.index()], 0.0);
        assert!(!m.driven()[Axis::S0.index()]);
        m.set_scripts([(Axis::S0, script(&[(100.0, 0.2), (1000.0, 0.8)]))]);
        assert!((m.tick(550.0, 10.0)[Axis::S0.index()] - 0.5).abs() < 1e-9);
        assert!(m.driven()[Axis::S0.index()]);
        assert_eq!(m.tick(1001.0, 10.0)[Axis::S0.index()], 0.0);
        assert!(!m.driven()[Axis::S0.index()]);
        assert_eq!(m.tick(0.0, 10.0)[Axis::S0.index()], 0.0);
        m.set_scripts([]);
        assert_eq!(m.tick(550.0, 10.0)[Axis::S0.index()], 0.0);
    }

    #[test]
    fn next_keyframe_carries_offsets_and_shaping() {
        let mut m = Mixer::new();
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.0), (1000.0, 1.0), (2000.0, 0.5)]))]);
        m.global_offset_ms = 100.0;
        let mut cfg = m.settings(Axis::L0).clone();
        cfg.offset_ms = 50.0;
        cfg.invert = true;
        cfg.min = 0.2;
        cfg.max = 0.8;
        m.set_settings(Axis::L0, cfg);
        assert_eq!(m.next_keyframe(Axis::L0, 100.0), None);
        let k = m.next_keyframe(Axis::L0, 500.0).unwrap();
        assert_eq!(k.at, 1150.0);
        assert!((k.pos - 0.2).abs() < 1e-9, "{}", k.pos);
        let k = m.next_keyframe(Axis::L0, 1150.0).unwrap();
        assert_eq!((k.at, k.pos), (2150.0, 0.5));
        assert_eq!(m.next_keyframe(Axis::L0, 2150.0), None);
        m.set_source(Axis::L0, Some(0.3));
        assert_eq!(m.next_keyframe(Axis::L0, 500.0), None);
    }

    #[test]
    fn colour_stroke_speed_caps_travel_and_releases_at_expiry() {
        let mut m = Mixer::new();
        m.sync_ms = 0.0;
        m.set_scripts([(Axis::L0, script(&[(0.0, 1.0), (3000.0, 1.0)]))]);
        m.set_script_effect(Axis::L0, Some(ScriptEffect {
            start_ms: 0.0, end_ms: 1000.0, tempo: 1.0, intensity: 1.0,
            min: 0.0, max: 1.0, stroke_speed: Some(0.5),
        }));
        let before = Axis::L0.default_value();
        let limited = m.tick(500.0, 100.0)[Axis::L0.index()];
        assert!((limited - before).abs() <= 0.050001);
        let release = m.tick(1000.0, 1.0)[Axis::L0.index()];
        assert!((release - limited).abs() < 0.001);
        let restored = m.tick(1150.0, 150.0)[Axis::L0.index()];
        assert!((restored - 1.0).abs() < 1e-6);
    }

    #[test]
    fn colour_speed_release_preserves_seek_and_pause_resync() {
        let mut m = Mixer::new();
        m.sync_ms = 0.0;
        m.set_scripts([(Axis::L0, script(&[(0.0, 1.0), (3000.0, 1.0)]))]);
        m.set_script_effect(Axis::L0, Some(ScriptEffect {
            start_ms: 0.0, end_ms: 1000.0, tempo: 1.0, intensity: 1.0,
            min: 0.0, max: 1.0, stroke_speed: Some(0.5),
        }));
        m.tick(500.0, 100.0);
        m.sync_ms = 4000.0;
        m.resync();
        m.set_script_effect(Axis::L0, None);
        let value = m.tick(500.0, 200.0)[Axis::L0.index()];
        assert!(value < 0.75, "the pause ramp was replaced by the shorter colour release");
        assert_eq!(m.state[Axis::L0.index()].ramp_len_ms, 4000.0);
    }

    #[test]
    fn timed_script_effect_respects_offsets_limits_and_expiry() {
        let mut m = Mixer::new();
        m.sync_ms = 0.0;
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.2), (1000.0, 0.8), (2000.0, 0.2), (3000.0, 0.8)]))]);
        m.global_offset_ms = 100.0;
        m.set_script_effect(Axis::L0, Some(ScriptEffect {
            start_ms: 1000.0, end_ms: 2000.0, tempo: 2.0, intensity: 2.0, min: 0.2, max: 0.8, stroke_speed: None,
        }));
        let unaffected = m.tick(600.0, 10.0)[Axis::L0.index()];
        assert!((unaffected - 0.5).abs() < 1e-6);
        let boosted = m.tick(1100.0, 10.0)[Axis::L0.index()];
        assert!((boosted - 0.8).abs() < 1e-6);
        let accelerated = m.tick(1350.0, 10.0)[Axis::L0.index()];
        assert!((accelerated - 0.5).abs() < 1e-6);
        let before_expiry = m.tick(2099.9, 10.0)[Axis::L0.index()];
        let expired = m.tick(2100.0, 10.0)[Axis::L0.index()];
        assert!((expired - 0.2).abs() < 1e-6);
        assert!((before_expiry - expired).abs() < 0.001);
        m.set_script_effect(Axis::L0, None);
        let restored = m.tick(1350.0, 10.0)[Axis::L0.index()];
        assert!((restored - 0.65).abs() < 1e-6);
    }

    #[test]
    fn max_override_moves_the_ceiling_and_lets_go() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::V0, script(&[(0.0, 1.0), (1000.0, 1.0)]))]);
        let mut s = AxisSettings::default_for(Axis::V0);
        s.max = 0.5;
        s.speed_limit = 0.0;
        m.set_settings(Axis::V0, s);
        assert!((m.tick(100.0, 10.0)[Axis::V0.index()] - 0.5).abs() < 1e-9);
        m.set_max_override(Axis::V0, Some(1.0));
        assert!((m.tick(110.0, 10.0)[Axis::V0.index()] - 1.0).abs() < 1e-9);
        m.set_max_override(Axis::V0, Some(-1.0));
        assert!((m.tick(120.0, 10.0)[Axis::V0.index()] - 0.0).abs() < 1e-9);
        m.set_max_override(Axis::V0, None);
        assert!((m.tick(130.0, 10.0)[Axis::V0.index()] - 0.5).abs() < 1e-9);
    }

    #[test]
    fn script_flows_through_range_and_invert() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.0), (1000.0, 1.0)]))]);
        let mut s = AxisSettings::default();
        s.min = 0.2;
        s.max = 0.8;
        s.invert = true;
        s.speed_limit = 0.0;
        s.interpolation = Interpolation::Linear;
        m.set_settings(Axis::L0, s);
        let f = m.tick(250.0, 10.0);
        assert!((f[Axis::L0.index()] - 0.65).abs() < 1e-9, "{}", f[0]);
        assert_eq!(f[Axis::R0.index()], 0.5);
    }

    #[test]
    fn parking_uses_physical_endpoints_and_reverses_from_the_current_position() {
        let mut m = Mixer::new();
        m.set_settings(Axis::L0, AxisSettings {
            min: 0.2, max: 0.8, invert: true, speed_limit: 0.0, ..AxisSettings::default()
        });
        let top = StrokePark { endpoint: StrokeEnd::Top, ready: true };
        let bottom = StrokePark { endpoint: StrokeEnd::Bottom, ready: true };
        m.set_stroke_park(Some(StrokePark { ready: false, ..top }));
        assert_eq!(m.tick(0.0, 1500.0)[0], 0.5, "a connect glide doesn't consume the ramp");
        m.set_stroke_park(Some(top));
        assert!((m.tick(0.0, 150.0)[0] - 0.65).abs() < 1e-9);
        m.resync();
        m.set_stroke_park(Some(top));
        assert!((m.tick(0.0, 150.0)[0] - 0.8).abs() < 1e-9);
        assert!((m.tick(0.0, 5000.0)[0] - 0.8).abs() < 1e-9);
        m.set_stroke_park(Some(bottom));
        assert!((m.tick(0.0, 150.0)[0] - 0.5).abs() < 1e-9);
        m.set_stroke_park(Some(top));
        assert!((m.tick(0.0, 150.0)[0] - 0.65).abs() < 1e-9);
        m.set_stroke_park(Some(bottom));
        assert!((m.tick(0.0, 300.0)[0] - 0.2).abs() < 1e-9);
    }

    #[test]
    fn parking_respects_speed_and_releases_to_the_script() {
        let mut m = Mixer::new();
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.0), (1000.0, 0.0)]))]);
        m.set_settings(Axis::L0, AxisSettings { speed_limit: 1.0, ..AxisSettings::default() });
        m.set_stroke_park(Some(StrokePark { endpoint: StrokeEnd::Top, ready: true }));
        assert!((m.tick(0.0, 300.0)[0] - 0.8).abs() < 1e-9);
        assert_eq!(m.tick(0.0, 200.0)[0], 1.0);
        m.set_settings(Axis::L0, AxisSettings::default());
        assert!(m.next_keyframe(Axis::L0, 0.0).is_none());
        m.set_stroke_park(None);
        assert_eq!(m.tick(0.0, 1000.0)[0], 0.0);
        assert!(m.next_keyframe(Axis::L0, 0.0).is_some());
    }

    #[test]
    fn speed_limit_caps_the_step() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.0), (1.0, 1.0), (5000.0, 1.0)]))]);
        let mut s = AxisSettings::default();
        s.speed_limit = 2.0;
        m.set_settings(Axis::L0, s);
        let a = m.tick(100.0, 10.0)[0];
        assert!((a - 0.52).abs() < 1e-9, "{a}");
    }

    #[test]
    fn sync_ramp_eases_from_last_value() {
        let mut m = Mixer::new();
        m.set_scripts([(Axis::L0, script(&[(0.0, 1.0), (10_000.0, 1.0)]))]);
        let mut s = AxisSettings::default();
        s.speed_limit = 0.0;
        m.set_settings(Axis::L0, s);
        let first = m.tick(0.0, 10.0)[0];
        assert!(first > 0.5 && first < 0.6, "starts near the rest value: {first}");
        for _ in 0..500 {
            m.tick(0.0, 10.0);
        }
        assert!((m.tick(0.0, 10.0)[0] - 1.0).abs() < 1e-6);
        assert!(!m.ramping(Axis::L0));
        m.resync();
        assert!(m.ramping(Axis::L0));
    }

    #[test]
    fn external_onset_eases_in_over_a_second() {
        let mut m = Mixer::new();
        settled(&mut m);
        let mut s = AxisSettings::default();
        s.speed_limit = 0.0;
        m.set_settings(Axis::L0, s);
        m.set_source(Axis::L0, Some(1.0));
        assert!(m.has_external(Axis::L0) && !m.has_external(Axis::R0));
        let first = m.tick(0.0, 10.0)[0];
        assert!(first < 0.51, "barely moved on the first tick: {first}");
        for _ in 0..49 {
            m.tick(0.0, 10.0);
        }
        let half = m.tick(0.0, 10.0)[0];
        assert!((half - 0.75).abs() < 0.02, "halfway at 500 ms: {half}");
        for _ in 0..50 {
            m.tick(0.0, 10.0);
        }
        assert!((m.tick(0.0, 10.0)[0] - 1.0).abs() < 1e-9, "there after a second");
        m.set_source(Axis::L0, Some(0.2));
        assert!((m.tick(0.0, 10.0)[0] - 0.2).abs() < 1e-9);
        m.set_source(Axis::L0, None);
        assert!(!m.has_external(Axis::L0));
        m.tick(0.0, 10.0);
        m.set_source(Axis::L0, Some(0.9));
        let again = m.tick(0.0, 10.0)[0];
        assert!(again < 0.21, "eases from where it was: {again}");
    }

    #[test]
    fn range_extender_stretches_a_narrow_script() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.3), (100.0, 0.7), (200.0, 0.5)]))]);
        let mut s = AxisSettings::default();
        s.speed_limit = 0.0;
        m.set_settings(Axis::L0, s.clone());
        assert!((m.tick(0.0, 10.0)[0] - 0.3).abs() < 1e-9, "plays as written");
        s.extend_range = true;
        m.set_settings(Axis::L0, s);
        assert!((m.tick(0.0, 10.0)[0] - 0.0).abs() < 1e-9);
        assert!((m.tick(100.0, 10.0)[0] - 1.0).abs() < 1e-9);
        assert!((m.tick(200.0, 10.0)[0] - 0.5).abs() < 1e-9);
    }

    #[test]
    fn auto_home_after_script_ends() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::L0, script(&[(0.0, 1.0), (100.0, 1.0)]))]);
        let mut s = AxisSettings::default();
        s.speed_limit = 0.0;
        s.auto_home_delay_ms = 1000.0;
        s.auto_home_duration_ms = 1000.0;
        m.set_settings(Axis::L0, s);
        assert_eq!(m.tick(50.0, 10.0)[0], 1.0);
        assert_eq!(m.tick(500.0, 10.0)[0], 1.0, "holds after the script ends");
        for _ in 0..100 {
            m.tick(500.0, 10.0);
        }
        let mid = m.tick(500.0, 500.0)[0];
        assert!(mid < 1.0 && mid > 0.5, "easing home: {mid}");
        for _ in 0..10 {
            m.tick(500.0, 500.0);
        }
        assert!((m.tick(500.0, 10.0)[0] - 0.5).abs() < 1e-9);
    }

    #[test]
    fn provider_fills_gaps_and_live_overrides() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.0), (100.0, 0.0), (20_000.0, 0.0)]))]);
        let mut s = AxisSettings::default();
        s.speed_limit = 0.0;
        s.provider = Provider::Sine { period_ms: 1000.0 };
        s.fill_gaps_over_ms = 5000.0;
        m.set_settings(Axis::L0, s);
        assert_eq!(m.tick(50.0, 10.0)[0], 0.0, "script wins where it has keyframes");
        let mut moved = false;
        for _ in 0..50 {
            if (m.tick(5000.0, 10.0)[0] - 0.0).abs() > 0.05 {
                moved = true;
            }
        }
        assert!(moved, "sine fills the 20 s gap");
        m.set_live(Axis::L0, Some(0.9));
        assert_eq!(m.tick(50.0, 10.0)[0], 0.9);
    }

    #[test]
    fn live_stroke_orbits_alpha_and_beta() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_expand_stroke(true);
        let mut plain = AxisSettings::default();
        plain.speed_limit = 0.0;
        for a in [Axis::L0, Axis::EA, Axis::EB] {
            m.set_settings(a, plain.clone());
        }
        let mut beta_swing: f64 = 0.0;
        let mut alpha_err: f64 = 0.0;
        for i in 0..300 {
            let t = i as f64 * 10.0;
            let v = 0.5 + 0.4 * (t / 1000.0 * std::f64::consts::TAU).sin();
            m.set_external(Axis::L0, Some(v));
            let f = m.tick(t, 10.0);
            if i >= 200 {
                alpha_err = alpha_err.max((f[Axis::EA.index()] - v).abs());
                beta_swing = beta_swing.max((f[Axis::EB.index()] - 0.5).abs());
            }
        }
        assert!(alpha_err < 1e-6, "alpha is the stroke: {alpha_err}");
        assert!(beta_swing > 0.15, "beta swings out mid-stroke: {beta_swing}");
        m.set_external(Axis::L0, None);
        m.tick(3000.0, 10.0);
        assert!(!m.driven()[Axis::EB.index()], "beta released with the stroke");
    }

    #[test]
    fn slow_stroke_keeps_orbiting_at_different_tick_rates() {
        for hz in [100.0, 200.0, 500.0] {
            let mut m = Mixer::new();
            settled(&mut m);
            plain_estim(&mut m);
            m.set_expand_stroke(true);
            let mut swing: f64 = 0.0;
            for i in 0..(hz * 12.0) as usize {
                let t = i as f64 / hz;
                let phase = t % 4.0;
                let v = if phase < 2.0 { 0.1 + 0.4 * phase } else { 0.9 - 0.4 * (phase - 2.0) };
                m.set_external(Axis::L0, Some(v));
                let f = m.tick(t * 1000.0, 1000.0 / hz);
                if t > 8.0 {
                    swing = swing.max((f[Axis::EB.index()] - 0.5).abs());
                    assert!((f[Axis::EA.index()] - v).abs() < 1e-6);
                }
            }
            assert!(swing > 0.15, "beta stalled at {hz} Hz: {swing}");
        }
    }

    #[test]
    fn tracked_stroke_overrides_derived_scripts_and_releases_them() {
        let mut m = Mixer::new();
        settled(&mut m);
        plain_estim(&mut m);
        m.set_expand_stroke(true);
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.0), (1000.0, 1.0)]))]);
        m.set_external(Axis::L0, Some(0.9));
        m.set_external(Axis::L2, Some(0.3));
        let f = m.tick(0.0, 10.0);
        assert_eq!(f[Axis::EA.index()], 0.9);
        assert_eq!(f[Axis::EB.index()], 0.3);
        m.set_external(Axis::L0, None);
        let f = m.tick(0.0, 10.0);
        assert_eq!(f[Axis::EA.index()], 0.0);
        assert_eq!(f[Axis::EB.index()], 0.5);
    }

    #[test]
    fn tracked_stroke_preserves_explicit_estim_scripts() {
        let mut m = Mixer::new();
        settled(&mut m);
        plain_estim(&mut m);
        m.set_expand_stroke(true);
        m.set_scripts([(Axis::EA, script(&[(0.0, 0.2), (1000.0, 0.2)]))]);
        m.set_external(Axis::L0, Some(0.9));
        assert_eq!(m.tick(0.0, 10.0)[Axis::EA.index()], 0.2);
    }

    fn plain_estim(m: &mut Mixer) {
        for a in [Axis::L0, Axis::EA, Axis::EB, Axis::E1, Axis::E2, Axis::E3, Axis::E4] {
            let mut s = AxisSettings::default_for(a);
            s.speed_limit = 0.0;
            m.set_settings(a, s);
        }
    }

    fn electrodes_of(f: &Frame) -> [f64; 4] {
        [f[Axis::E1.index()], f[Axis::E2.index()], f[Axis::E3.index()], f[Axis::E4.index()]]
    }

    #[test]
    fn electrodes_follow_scripted_alpha_and_beta() {
        let mut m = Mixer::new();
        settled(&mut m);
        plain_estim(&mut m);
        m.set_expand_stroke(true);
        m.set_scripts([(Axis::EA, script(&[(0.0, 1.0), (1000.0, 1.0)])), (Axis::EB, script(&[(0.0, 0.5), (1000.0, 0.5)]))]);
        let f = m.tick(500.0, 10.0);
        let e = electrodes_of(&f);
        assert!((e[0] - 1.0).abs() < 1e-9 && e[1..].iter().all(|v| v.abs() < 1e-9), "{e:?}");
        assert!(m.driven()[Axis::E1.index()] && m.driven()[Axis::E4.index()]);
        assert!(m.is_derived(Axis::E1) && !m.is_derived(Axis::EA), "scripted alpha is not derived; the electrodes are");
        let mut s = AxisSettings::default_for(Axis::E1);
        s.speed_limit = 0.0;
        s.max = 0.4;
        m.set_settings(Axis::E1, s);
        assert!((m.tick(500.0, 10.0)[Axis::E1.index()] - 0.4).abs() < 1e-9);
    }

    #[test]
    fn electrodes_follow_the_pair_derived_from_a_stroke() {
        let mut m = Mixer::new();
        settled(&mut m);
        plain_estim(&mut m);
        m.set_expand_stroke(true);
        m.set_scripts([(Axis::L0, script(&[(0.0, 1.0), (1000.0, 0.0), (2000.0, 1.0)]))]);
        assert!(m.is_derived(Axis::EA) && m.is_derived(Axis::E2));
        let f = m.tick(500.0, 10.0);
        let e = electrodes_of(&f);
        assert_eq!(e, expand::contrast(expand::electrodes(f[Axis::EA.index()], f[Axis::EB.index()]), 0.0));
        assert!(e.iter().any(|v| *v > 0.3), "mid-stroke beta swings out, so an electrode is on: {e:?}");
        assert!(e.iter().any(|v| *v == 0.0), "one electrode is always zero");
    }

    #[test]
    fn electrodes_follow_the_live_orbit() {
        let mut m = Mixer::new();
        settled(&mut m);
        plain_estim(&mut m);
        m.set_expand_stroke(true);
        let mut max_e2: f64 = 0.0;
        for i in 0..300 {
            let t = i as f64 * 10.0;
            let v = 0.5 + 0.4 * (t / 1000.0 * std::f64::consts::TAU).sin();
            m.set_external(Axis::L0, Some(v));
            let f = m.tick(t, 10.0);
            assert_eq!(electrodes_of(&f), expand::contrast(expand::electrodes(f[Axis::EA.index()], f[Axis::EB.index()]), 0.0));
            max_e2 = max_e2.max(f[Axis::E2.index()].max(f[Axis::E3.index()]));
        }
        assert!(max_e2 > 0.1, "beta's orbit reaches electrodes 2 to 4: {max_e2}");
    }

    #[test]
    fn contrast_shapes_relative_balance_but_not_scripted_electrodes() {
        let mut m = Mixer::new();
        settled(&mut m);
        plain_estim(&mut m);
        m.set_expand_stroke(true);
        m.set_scripts([(Axis::EA, script(&[(0.0, 0.75), (1000.0, 0.75)])), (Axis::EB, script(&[(0.0, 0.75), (1000.0, 0.75)]))]);
        let plain = m.tick(500.0, 10.0)[Axis::E1.index()];
        assert!(plain > 0.0 && plain < 1.0, "{plain}");
        assert_eq!(m.tick(500.0, 10.0)[Axis::E3.index()], 1.0);
        m.set_electrode_contrast(1.0);
        let lifted = m.tick(500.0, 10.0)[Axis::E1.index()];
        assert!((lifted - plain.powf(0.25)).abs() < 1e-9, "{lifted}");
        assert_eq!(m.tick(500.0, 10.0)[Axis::E3.index()], 1.0);
        assert_eq!(m.tick(500.0, 10.0)[Axis::E2.index()], 0.0, "the silent electrode stays silent");
        m.set_scripts([(Axis::E1, script(&[(0.0, 0.2), (1000.0, 0.2)]))]);
        assert!((m.tick(500.0, 10.0)[Axis::E1.index()] - 0.2).abs() < 1e-9);
    }

    #[test]
    fn volume_resync_keeps_scripted_silence_for_the_output_envelope() {
        let mut m = Mixer::new();
        m.set_scripts([(Axis::EV, script(&[(0.0, 0.8), (1000.0, 0.8), (1100.0, 0.0), (2000.0, 0.0)]))]);
        assert_eq!(m.tick(500.0, 10.0)[Axis::EV.index()], 0.8);
        m.resync();
        assert_eq!(m.tick(1500.0, 10.0)[Axis::EV.index()], 0.0);
        assert!(m.driven()[Axis::EV.index()]);
        m.resync();
        assert_eq!(m.tick(500.0, 10.0)[Axis::EV.index()], 0.8, "the output envelope owns the next fade");
    }

    #[test]
    fn derived_electrodes_release_when_the_position_source_stops() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_expand_stroke(true);
        m.tick(0.0, 10.0);
        assert!(ELECTRODES.iter().all(|a| !m.driven()[a.index()]));
        m.set_external(Axis::EA, Some(0.8));
        m.tick(0.0, 10.0);
        assert!(ELECTRODES.iter().all(|a| m.driven()[a.index()]));
        let mut settings = m.settings(Axis::EA).clone();
        settings.enabled = false;
        m.set_settings(Axis::EA, settings);
        m.tick(0.0, 10.0);
        assert!(!m.driven()[Axis::EA.index()]);
        assert!(ELECTRODES.iter().all(|a| !m.driven()[a.index()]));
    }

    #[test]
    fn electrodes_are_left_alone_when_a_script_ships_them_or_without_restim() {
        let mut m = Mixer::new();
        settled(&mut m);
        plain_estim(&mut m);
        m.set_expand_stroke(true);
        m.set_scripts([(Axis::EA, script(&[(0.0, 1.0), (1000.0, 1.0)])), (Axis::E3, script(&[(0.0, 0.2), (1000.0, 0.2)]))]);
        let f = m.tick(500.0, 10.0);
        assert!((f[Axis::E3.index()] - 0.2).abs() < 1e-9, "the file's e3 plays as written");
        assert_eq!(f[Axis::E1.index()], 0.0, "and nothing is derived beside it");
        assert!(!m.is_derived(Axis::E1) && !m.driven()[Axis::E1.index()]);
        m.set_scripts([(Axis::EA, script(&[(0.0, 1.0), (1000.0, 1.0)]))]);
        assert!(m.tick(500.0, 10.0)[Axis::E1.index()] > 0.99);
        m.set_expand_stroke(false);
        m.tick(500.0, 10.0);
        assert!(!m.driven()[Axis::E1.index()] && !m.is_derived(Axis::E1));
    }

    #[test]
    fn external_replaces_the_script_and_keeps_the_pipeline() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::L0, script(&[(0.0, 0.0), (1000.0, 0.0)]))]);
        let mut s = AxisSettings::default();
        s.min = 0.2;
        s.max = 0.8;
        s.invert = true;
        s.speed_limit = 0.0;
        m.set_settings(Axis::L0, s);
        m.set_external(Axis::L0, Some(0.25));
        assert!((m.tick(500.0, 10.0)[0] - 0.65).abs() < 1e-9);
        assert!(m.driven()[Axis::L0.index()]);
        m.set_external(Axis::L0, None);
        assert!((m.tick(500.0, 10.0)[0] - 0.8).abs() < 1e-9, "back to the script");
    }

    #[test]
    fn fallback_fills_where_the_script_has_no_keyframe() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::C0, script(&[(1000.0, 0.0), (2000.0, 0.0)]))]);
        let mut s = AxisSettings::default_for(Axis::C0);
        s.speed_limit = 0.0;
        s.min = 0.2;
        s.max = 0.8;
        s.invert = true;
        m.set_settings(Axis::C0, s);
        m.tick(0.0, 10.0);
        assert!(!m.driven()[Axis::C0.index()], "nothing drives the carrier before its script");
        m.set_fallback(Axis::C0, Fallback::Value(0.25));
        assert!((m.tick(0.0, 10.0)[Axis::C0.index()] - 0.65).abs() < 1e-9);
        assert!(m.driven()[Axis::C0.index()], "a fallback counts as driven");
        assert!((m.tick(1500.0, 10.0)[Axis::C0.index()] - 0.8).abs() < 1e-9);
        assert!((m.tick(3000.0, 10.0)[Axis::C0.index()] - 0.65).abs() < 1e-9);
        m.set_fallback(Axis::P0, Fallback::Provider(Provider::Sine { period_ms: 1000.0 }));
        let mut p = AxisSettings::default_for(Axis::P0);
        p.speed_limit = 0.0;
        p.min = 0.4;
        p.max = 0.6;
        m.set_settings(Axis::P0, p);
        let (mut lo, mut hi) = (1.0f64, 0.0f64);
        for _ in 0..100 {
            let v = m.tick(3000.0, 10.0)[Axis::P0.index()];
            lo = lo.min(v);
            hi = hi.max(v);
        }
        assert!(lo >= 0.4 - 1e-9 && hi <= 0.6 + 1e-9 && hi - lo > 0.15, "{lo} {hi}");
        m.set_fallback(Axis::P0, Fallback::None);
        m.tick(3000.0, 10.0);
        assert!(!m.driven()[Axis::P0.index()], "cleared: not sent");
    }

    #[test]
    fn smart_limit_pulls_toward_home() {
        let mut m = Mixer::new();
        settled(&mut m);
        m.set_scripts([(Axis::L0, script(&[(0.0, 1.0), (1000.0, 1.0)])), (Axis::R1, script(&[(0.0, 1.0), (1000.0, 1.0)]))]);
        let mut s = AxisSettings::default();
        s.speed_limit = 0.0;
        s.smart_limit = Some(SmartLimit::default_for(Axis::L0));
        m.set_settings(Axis::R1, s);
        let mut l0 = AxisSettings::default();
        l0.speed_limit = 0.0;
        m.set_settings(Axis::L0, l0);
        m.tick(500.0, 10.0);
        let f = m.tick(500.0, 10.0);
        assert_eq!(f[Axis::L0.index()], 1.0);
        assert!((f[Axis::R1.index()] - 0.5).abs() < 1e-9, "stroke at 100 zeroes roll: {}", f[Axis::R1.index()]);
    }
}
