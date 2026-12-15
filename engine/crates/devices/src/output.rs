use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

use bp_script::{Axis, Kind, Script};

use crate::howl::HowlStatus;
use crate::interval::{Interval, Point};
use crate::openshock::OpenShockTrigger;
use crate::ossm::OssmStatus;
use crate::ramp::{Ramp, RampProgress, Volume, VolumeSettings};
use crate::tcode::{self, AxisClamp, Profile, Units};
use crate::toys::{LevelMap, follows_speed};
use crate::transport::{self, Link, Transport};
use crate::{PercentilesUs, percentiles};

const RETRY: Duration = Duration::from_secs(2);
const IDENTIFY_WINDOW: Duration = Duration::from_secs(2);
pub const CONNECT_GLIDE_MS: u32 = 1500;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Connected,
    Error(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Media {
    pub title: String,
    pub hwl: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Keyframe {
    pub at_ms: f64,
    pub pos: f64,
    pub in_ms: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct TickContext {
    pub media_ms: f64,
    pub stroke_next: Option<Keyframe>,
    pub points: [Option<Point>; Axis::COUNT],
    pub playing: bool,
    pub manual_axes: [bool; Axis::COUNT],
    pub estim_manual: bool,
    pub stop_on_pause: bool,
    pub estim_volume: VolumeSettings,
    pub rate: f64,
    pub interval_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vibration {
    pub source: Axis,
    pub depth: f64,
    pub hz: f64,
}

impl Vibration {
    pub fn offset(&self, source_value: f64, phase: &mut f64, dt_ms: f64) -> f64 {
        *phase = (*phase + std::f64::consts::TAU * self.hz.max(0.0) * dt_ms / 1000.0).rem_euclid(std::f64::consts::TAU);
        self.depth.max(0.0) * source_value.clamp(0.0, 1.0) * phase.sin()
    }
}

fn is_position(axis: Axis) -> bool {
    matches!(axis.kind(), Kind::Position | Kind::Rotation)
}

fn session_clamps(mut clamps: [AxisClamp; Axis::COUNT], position: f64, level: f64, profile: Profile) -> [AxisClamp; Axis::COUNT] {
    if profile == Profile::Stroker {
        for axis in Axis::ALL {
            let c = &mut clamps[axis.index()];
            match axis.kind() {
                Kind::Position | Kind::Rotation => {
                    let centre = (c.min + c.max) / 2.0;
                    c.min = centre + (c.min - centre) * position;
                    c.max = centre + (c.max - centre) * position;
                }
                Kind::Intensity | Kind::Aux => { c.min *= level; c.max *= level; }
                _ => {}
            }
        }
    }
    clamps
}

enum State {
    Connecting(Receiver<io::Result<Link>>),
    Connected(Link),
    Error(String),
}

pub struct Output {
    pub id: u32,
    pub transport: Transport,
    pub profile: Profile,
    pub clamps: [AxisClamp; Axis::COUNT],
    pub ramp: Ramp,
    pub session_scale: f64,
    pub sensation_scale: f64,
    pub stroke_parked: bool,
    park_target: bool,
    sent_park: bool,
    pub pain_frame: Option<crate::pain::Frame>,
    pain_previous: Option<[f64; 4]>,
    sensation_muted: bool,
    rest: [Option<f64>; Axis::COUNT],
    at: [Option<f64>; Axis::COUNT],
    volume: Volume,
    state: State,
    last: Units,
    sent: Units,
    line: String,
    retry_at: Instant,
    connected_at: Option<Instant>,
    glide: Option<(Instant, bool)>,
    pub device: Option<String>,
    pub tcode: Option<String>,
    received: VecDeque<String>,
    inputs: VecDeque<String>,
    slider: Option<f64>,
    hosted: Option<(Vec<(Axis, Arc<Script>)>, Media)>,
    lines_sent: u64,
    write_us: VecDeque<u32>,
    last_line_at: Option<Instant>,
    feature_axes: HashMap<u32, Option<Axis>>,
    feature_levels: HashMap<u32, LevelMap>,
    vibration: Option<Vibration>,
    vibration_phase: f64,
    interval: Interval,
    pub delay_ms: f64,
}

#[derive(Clone, Debug)]
pub struct FeatureSnapshot {
    pub index: u32,
    pub kind: &'static str,
    pub description: String,
    pub axis: Option<Axis>,
    pub speed: bool,
    pub level: bool,
    pub input: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct OutputSnapshot {
    pub sent: Units,
    pub id: u32,
    pub kind: &'static str,
    pub address: String,
    pub profile: Profile,
    pub status: Status,
    pub device: Option<String>,
    pub tcode: Option<String>,
    pub ramp: Option<RampProgress>,
    pub howl: Option<HowlStatus>,
    pub ossm: Option<OssmStatus>,
    pub features: Vec<FeatureSnapshot>,
    pub battery: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct OutputStats {
    pub lines_sent: u64,
    pub write: PercentilesUs,
    pub received: Vec<String>,
}

impl Output {
    pub fn new(id: u32, transport: Transport, profile: Profile) -> Output {
        let mut o = Output {
            id,
            transport,
            profile,
            clamps: [AxisClamp::default(); Axis::COUNT],
            ramp: Ramp::default(),
            session_scale: 1.0,
            sensation_scale: 1.0,
            stroke_parked: false,
            park_target: false,
            sent_park: false,
            pain_frame: None,
            pain_previous: None,
            sensation_muted: false,
            rest: [None; Axis::COUNT],
            at: [None; Axis::COUNT],
            volume: Volume::default(),
            state: State::Error(String::new()),
            last: [None; Axis::COUNT],
            sent: [None; Axis::COUNT],
            line: String::with_capacity(128),
            retry_at: Instant::now(),
            connected_at: None,
            glide: None,
            device: None,
            tcode: None,
            received: VecDeque::new(),
            inputs: VecDeque::new(),
            slider: None,
            hosted: None,
            lines_sent: 0,
            write_us: VecDeque::new(),
            last_line_at: None,
            feature_axes: HashMap::new(),
            feature_levels: HashMap::new(),
            vibration: None,
            vibration_phase: 0.0,
            interval: Interval::default(),
            delay_ms: 0.0,
        };
        o.connect();
        o
    }

    fn connect(&mut self) {
        let (tx, rx) = channel();
        let t = self.transport.clone();
        let previous = std::mem::replace(&mut self.state, State::Connecting(rx));
        thread::spawn(move || {
            drop(previous);
            let _ = tx.send(transport::open(&t));
        });
    }

    pub fn set_profile(&mut self, profile: Profile) {
        if self.profile != profile {
            self.mute_restim();
            if self.profile == Profile::Restim {
                self.connect();
            }
        }
        self.profile = profile;
        self.last = [None; Axis::COUNT];
        self.begin_glide();
    }

    fn begin_glide(&mut self) {
        self.park_target = false;
        self.sent_park = false;
        self.sent = [None; Axis::COUNT];
        self.volume = Volume::default();
        if self.profile == Profile::Restim {
            self.glide = None;
            return;
        }
        self.glide = Some((
            Instant::now() + Duration::from_millis(CONNECT_GLIDE_MS as u64),
            false,
        ));
    }

    fn line_interval(&mut self, now: Instant, interval_ms: u32) -> Option<u32> {
        match self.glide {
            Some((until, false)) => {
                self.glide = Some((until, true));
                Some(CONNECT_GLIDE_MS)
            }
            Some((until, true)) if now < until => None,
            Some(_) => {
                self.glide = None;
                Some(interval_ms)
            }
            None => Some(interval_ms),
        }
    }

    pub fn poll(&mut self) {
        match &mut self.state {
            State::Connecting(rx) => match rx.try_recv() {
                Ok(Ok(mut link)) => {
                    self.last = [None; Axis::COUNT];
                    self.device = None;
                    self.tcode = None;
                    self.connected_at = Some(Instant::now());
                    self.begin_glide();
                    self.ramp.restart();
                    match &mut link {
                        Link::Lines(conn) => {
                            let _ = conn.send("D0\nD1\n");
                        }
                        Link::Coyote(coyote) => self.device = Some(coyote.device()),
                        Link::Ossm(o) => self.device = Some(o.name().to_string()),
                        Link::Handy(h) => {
                            self.device = Some(h.device.clone());
                            h.set_stroke(stroke(self.hosted.as_ref()));
                        }
                        Link::Howl(h) => {
                            self.device = Some("Howl".into());
                            if let Some((scripts, media)) = &self.hosted {
                                h.set_source(scripts, media);
                            }
                        }
                        Link::Buttplug(bp) => bp.interval = self.interval,
                        Link::Toy(toy) => {
                            toy.interval = self.interval;
                            toy.set_axes(&self.feature_axes);
                            toy.set_levels(&self.feature_levels);
                        }
                        Link::OpenShock(o) => {
                            if let Transport::OpenShock { trigger, .. } = &self.transport { o.set_trigger(*trigger); }
                            self.device = Some(o.device.clone());
                        },
                        Link::PiShock(o) => {
                            if let Transport::PiShock { trigger, .. } = &self.transport { o.set_trigger(*trigger); }
                            self.device = Some(o.device.clone());
                        },
                    }
                    self.state = State::Connected(link);
                }
                Ok(Err(e)) => self.fail(e.to_string()),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.fail("connect thread died".into()),
            },
            State::Connected(Link::Lines(conn)) => {
                for line in conn.recv_lines() {
                    self.note(line);
                }
            }
            State::Connected(Link::Coyote(coyote)) => match coyote.poll() {
                Ok(true) => self.device = Some(coyote.device()),
                Ok(false) => {}
                Err(e) => self.fail(format!("coyote: {e}")),
            },
            State::Connected(Link::Buttplug(bp)) => match bp.poll() {
                Ok(()) => {
                    if bp.devices_changed() {
                        self.device = Some(bp.device_names());
                        for line in bp.take_log() {
                            self.note(line);
                        }
                    }
                }
                Err(e) => self.fail(format!("buttplug: {e}")),
            },
            State::Connected(Link::Handy(h)) => match h.poll() {
                Ok(lines) => {
                    for line in lines {
                        self.note(line);
                    }
                }
                Err(e) => self.fail(format!("handy: {e}")),
            },
            State::Connected(Link::Ossm(o)) => match o.poll() {
                Ok(lines) => {
                    for line in lines {
                        self.note(line);
                    }
                }
                Err(e) => self.fail(format!("ossm: {e}")),
            },
            State::Connected(Link::Howl(h)) => {
                if let Err(e) = h.poll() {
                    self.fail(format!("howl: {e}"));
                }
            }
            State::Connected(Link::Toy(toy)) => {
                if let Some(error) = toy.error() {
                    self.fail(error);
                }
            }
            State::Connected(Link::PiShock(o)) => {
                if let Err(e) = o.poll() { self.fail(e); }
            }
            State::Connected(Link::OpenShock(o)) => {
                if let Err(e) = o.poll() {
                    self.fail(format!("openshock: {e}"));
                }
            }
            State::Error(_) => {
                if Instant::now() >= self.retry_at {
                    self.connect();
                }
            }
        }
    }

    fn fail(&mut self, message: String) {
        self.state = State::Error(message);
        self.retry_at = Instant::now() + RETRY;
        self.connected_at = None;
    }

    fn note(&mut self, line: String) {
        let l = line.trim();
        if l.is_empty() {
            return;
        }
        let fresh = self
            .connected_at
            .is_some_and(|t| t.elapsed() < IDENTIFY_WINDOW);
        if l.starts_with("TCode v") {
            self.tcode = Some(l.to_string());
        } else if fresh && self.device.is_none() && crate::probe::is_identity(l) {
            self.device = Some(l.to_string());
        }
        if let Some(v) = slider_value(l) {
            self.slider = Some(v);
        } else if let Some(input) = l.strip_prefix('#') {
            if self.inputs.len() < 64 {
                self.inputs.push_back(input.to_string());
            }
        }
        if self.received.len() == 20 {
            self.received.pop_front();
        }
        self.received.push_back(l.to_string());
    }

    pub fn target_stroke(&mut self, now: Instant) -> Option<bool> {
        if let State::Connected(Link::Buttplug(link)) = &mut self.state { link.target_stroke(); }
        let ready = self.position_ready(now);
        self.park_target = ready.is_some();
        ready
    }

    pub fn stroke_ready(&self, now: Instant) -> Option<bool> {
        self.park_target.then(|| self.position_ready(now)).flatten()
    }

    fn position_ready(&self, now: Instant) -> Option<bool> {
        if self.profile != Profile::Stroker || !self.clamps[Axis::L0.index()].enabled || self.session_scale <= 0.0 {
            return None;
        }
        match &self.state {
            State::Connected(Link::Lines(_)) => Some(self.glide.is_none_or(|(until, _)| now >= until)),
            State::Connected(Link::Ossm(link)) => link.stroke_ready(now),
            State::Connected(Link::Buttplug(link)) => link.stroke_ready(now),
            State::Connected(Link::Toy(toy)) => toy.stroke_ready(now),
            _ => None,
        }
    }

    pub fn send(
        &mut self,
        values: &[f64; Axis::COUNT],
        driven: &[bool; Axis::COUNT],
        ctx: &TickContext,
    ) -> bool {
        let t0 = Instant::now();
        let scale = self.session_scale * self.sensation_scale;
        let media_ctx = ctx;
        let muted = scale == 0.0;
        let just_muted = self.sensation_scale == 0.0 && !self.sensation_muted;
        let was_parked = self.sent_park;
        self.sent_park = self.stroke_parked && self.park_target && !muted;
        self.sensation_muted = self.sensation_scale == 0.0;
        if self.sensation_scale == 1.0 { self.rest = [None; Axis::COUNT]; }
        if just_muted {
            self.rest = std::array::from_fn(|i| {
                let moving = driven[i] || (i == Axis::L0.index() && was_parked);
                (moving && is_position(Axis::ALL[i])).then(|| self.at[i].unwrap_or(values[i]))
            });
            let rest: [f64; Axis::COUNT] = std::array::from_fn(|i| self.rest[i].unwrap_or(values[i]));
            let stopped = match &mut self.state {
                State::Connected(Link::Buttplug(link)) => link.stop(),
                State::Connected(Link::Toy(link)) => link.stop(),
                State::Connected(Link::Lines(conn)) if self.profile == Profile::Stroker => {
                    let mut positions = [false; Axis::COUNT];
                    let mut clamps = session_clamps(self.clamps, self.session_scale, self.session_scale, self.profile);
                    for axis in Axis::ALL {
                        positions[axis.index()] = self.rest[axis.index()].is_some();
                        if positions[axis.index()] {
                            self.last[axis.index()] = None;
                        } else if is_position(axis) {
                            clamps[axis.index()].enabled = false;
                        }
                    }
                    tcode::encode(self.profile, &rest, &positions, &clamps, &mut self.last, 1, &mut self.line);
                    if self.line.is_empty() { Ok(()) } else { conn.send(&self.line) }
                }
                _ => Ok(()),
            };
            if let Err(error) = stopped {
                self.fail(format!("stop: {error}"));
                return false;
            }
        }
        let muted_ctx = TickContext { playing: false, manual_axes: [false; Axis::COUNT], estim_manual: false, stop_on_pause: true, stroke_next: None, ..*ctx };
        let pain = (self.profile == Profile::Restim).then_some(self.pain_frame).flatten();
        let pain_ctx = TickContext { estim_manual: true, manual_axes: std::array::from_fn(|i| ctx.manual_axes[i] || [Axis::EV, Axis::E1, Axis::E2, Axis::E3, Axis::E4].iter().any(|a| a.index() == i)), ..*ctx };
        let ctx = if muted { &muted_ctx } else if pain.is_some_and(|p| p.testing) { &pain_ctx } else { ctx };
        let mut ramped = (*values, *driven);
        let mut clamps = session_clamps(self.clamps, self.session_scale, scale, self.profile);
        if self.stroke_parked && !self.park_target {
            clamps[Axis::L0.index()].enabled = false;
        }
        let (values, driven) =
            if self.profile == Profile::Restim && matches!(self.state, State::Connected(_)) {
                self.ramp.advance(media_ctx.playing, ctx.interval_ms as f64);
                self.ramp.apply(&mut ramped.0, &mut ramped.1);
                let i = Axis::EV.index();
                let c = self.clamps[i];
                let volume = if ramped.1[i] { ramped.0[i] } else { 1.0 };
                let boost_axis = ctx.estim_volume.boost.axis.index();
                let manual_stroke = self.stroke_parked && boost_axis == Axis::L0.index();
                let boost_source = (driven[boost_axis] && !manual_stroke).then_some(values[boost_axis]);
                let target = ctx.estim_volume.target(volume, c.min, c.max, boost_source) * self.session_scale;
                let source_active = [Axis::EA, Axis::EB, Axis::EV, Axis::E1, Axis::E2, Axis::E3, Axis::E4]
                    .into_iter().any(|a| driven[a.index()] && self.clamps[a.index()].enabled);
                let active = c.enabled && source_active && (media_ctx.playing || media_ctx.estim_manual);
                ramped.0[i] = self.volume.apply(target, active, ctx.interval_ms as f64) * self.sensation_scale;
                ramped.1[i] = true;
                if let Some(pain) = pain {
                    if self.pain_previous.is_none() {
                        self.pain_previous = Some([Axis::E1, Axis::E2, Axis::E3, Axis::E4].map(|axis| {
                            let index = axis.index();
                            self.sent[index].map(|u| u as f64 / 9999.0).unwrap_or_else(|| {
                                let clamp = self.clamps[index];
                                clamp.min + values[index].clamp(0.0, 1.0) * (clamp.max - clamp.min)
                            })
                        }));
                    }
                    let active = pain.testing || media_ctx.playing || !media_ctx.stop_on_pause || media_ctx.estim_manual;
                    ramped.0[i] = if c.enabled && active { pain.volume.min(c.max) * self.session_scale * self.sensation_scale * self.ramp.value().unwrap_or(1.0) } else { 0.0 };
                    for (axis, value) in [Axis::E1, Axis::E2, Axis::E3, Axis::E4].into_iter().zip(pain.channels) {
                        ramped.0[axis.index()] = value;
                        ramped.1[axis.index()] = true;
                        clamps[axis.index()].min = 0.0;
                    }
                }
                else if let Some(previous) = self.pain_previous.take() {
                    for (axis, value) in [Axis::E1, Axis::E2, Axis::E3, Axis::E4].into_iter().zip(previous) {
                        let index = axis.index();
                        if !driven[index] {
                            ramped.0[index] = value.min(self.clamps[index].max);
                            ramped.1[index] = true;
                            clamps[index] = AxisClamp { enabled: self.clamps[index].enabled, ..AxisClamp::default() };
                        }
                    }
                }
                clamps[i] = AxisClamp::default();
                (&ramped.0, &ramped.1)
            } else {
                (values, driven)
            };
        let eased: [f64; Axis::COUNT];
        let values = if self.profile == Profile::Stroker && !muted && self.sensation_scale < 1.0 {
            let s = self.sensation_scale;
            let spin = !matches!(self.state, State::Connected(Link::Lines(_)));
            eased = std::array::from_fn(|i| {
                let rest = if spin && Axis::ALL[i].kind() == Kind::Rotation { Some(0.5) } else { self.rest[i] };
                rest.map_or(values[i], |rest| rest + (values[i] - rest) * s)
            });
            &eased
        } else {
            values
        };
        if !muted {
            for i in 0..Axis::COUNT {
                if driven[i] && is_position(Axis::ALL[i]) && clamps[i].enabled { self.at[i] = Some(values[i]); }
            }
        }
        let shaken: [f64; Axis::COUNT];
        let mut shaking = false;
        let values = match self.vibration {
            Some(v) if !self.stroke_parked && self.profile == Profile::Stroker && driven[v.source.index()] && matches!(self.state, State::Connected(Link::Lines(_) | Link::Ossm(_))) => {
                shaking = true;
                let offset = v.offset(values[v.source.index()], &mut self.vibration_phase, ctx.interval_ms as f64);
                let mut out = *values;
                let i = Axis::L0.index();
                out[i] = (out[i] + offset * self.sensation_scale).clamp(0.0, 1.0);
                shaken = out;
                &shaken
            }
            _ => values,
        };
        let level_active: [bool; Axis::COUNT] =
            std::array::from_fn(|i| ctx.playing || ctx.manual_axes[i] || !ctx.stop_on_pause);
        let stroke_next = ctx
            .stroke_next
            .filter(|_| ctx.playing && driven[Axis::L0.index()] && !ctx.manual_axes[Axis::L0.index()] && !shaking && self.sensation_scale == 1.0);
        let points: [Option<Point>; Axis::COUNT] =
            std::array::from_fn(|i| ctx.points[i].filter(|_| ctx.playing && driven[i] && !ctx.manual_axes[i]));
        let rested: [f64; Axis::COUNT];
        let (values, clamps) = if self.profile == Profile::Stroker
            && matches!(self.state, State::Connected(Link::Lines(_)))
            && level_active.iter().any(|a| !a)
        {
            let mut out = *values;
            for a in Axis::ALL {
                let i = a.index();
                if !level_active[i] && driven[i] && matches!(a.kind(), Kind::Intensity | Kind::Aux) {
                    out[i] = 0.0;
                    clamps[i] = AxisClamp { enabled: clamps[i].enabled, min: 0.0, max: 1.0 };
                }
            }
            rested = out;
            (&rested, clamps)
        } else {
            (values, clamps)
        };
        let interval_ms = match &self.state {
            State::Connected(Link::Lines(conn)) => {
                let min = conn.min_interval_ms();
                if min > 0
                    && self
                        .last_line_at
                        .is_some_and(|t| t0.duration_since(t) < Duration::from_millis(min as u64))
                {
                    return false;
                }
                match self.line_interval(t0, ctx.interval_ms.max(min)) {
                    Some(ms) => ms,
                    None => return false,
                }
            }
            _ => ctx.interval_ms,
        };
        let mut write_us = None;
        let result = match &mut self.state {
            State::Connected(Link::Lines(conn)) => {
                let mut clamps = clamps;
                if muted && self.profile == Profile::Stroker {
                    for axis in Axis::ALL {
                        if matches!(axis.kind(), Kind::Position | Kind::Rotation) {
                            clamps[axis.index()].enabled = false;
                        }
                    }
                }
                if tcode::encode(
                    self.profile,
                    values,
                    driven,
                    &clamps,
                    &mut self.last,
                    interval_ms,
                    &mut self.line,
                ) == 0
                {
                    return false;
                }
                self.last_line_at = Some(t0);
                let r = conn.send(&self.line);
                write_us = conn.last_write_us();
                r
            }
            State::Connected(Link::Buttplug(bp)) => {
                let mut clamps = clamps;
                if muted { clamps[Axis::L0.index()].enabled = false; }
                match bp.send(values, &clamps, ctx.interval_ms, &level_active, stroke_next, points[Axis::V0.index()], self.stroke_parked) {
                    Ok(true) => Ok(()),
                    Ok(false) => return false,
                    Err(e) => Err(e),
                }
            }
            State::Connected(Link::Coyote(coyote)) => {
                let volume = if driven[Axis::V0.index()] {
                    values[Axis::V0.index()]
                } else {
                    1.0
                };
                match coyote.send(
                    values[Axis::L0.index()],
                    volume * scale,
                    driven[Axis::L0.index()],
                    ctx.playing,
                    ctx.interval_ms,
                ) {
                    Ok(true) => Ok(()),
                    Ok(false) => return false,
                    Err(e) => Err(e),
                }
            }
            State::Connected(Link::Ossm(o)) => {
                let c = clamps[Axis::L0.index()];
                if let Err(e) = o.set_sensation_scale(self.sensation_scale) {
                    self.fail(format!("write: {e}"));
                    return false;
                }
                if muted || !c.enabled {
                    return false;
                }
                let ranged = |v: f64| c.min + v.clamp(0.0, 1.0) * (c.max - c.min);
                match o.send(ranged(values[Axis::L0.index()]), stroke_next.map(|k| Keyframe { pos: ranged(k.pos), ..k })) {
                    Ok(true) => Ok(()),
                    Ok(false) => return false,
                    Err(e) => Err(e),
                }
            }
            State::Connected(Link::Handy(h)) => {
                h.tick(ctx, &clamps);
                return false;
            }
            State::Connected(Link::Howl(h)) => {
                h.tick(ctx);
                return false;
            }
            State::Connected(Link::Toy(toy)) => {
                let active = std::array::from_fn(|i| driven[i] && level_active[i]);
                match toy.send_scaled(values, &clamps, ctx.interval_ms, &active, scale, stroke_next, &points, self.stroke_parked) {
                    Ok(true) => Ok(()),
                    Ok(false) => return false,
                    Err(e) => Err(e),
                }
            }
            State::Connected(Link::PiShock(o)) => {
                if !o.tick_scaled(values, driven, ctx.playing, scale) { return false; }
                Ok(())
            }
            State::Connected(Link::OpenShock(o)) => {
                if !o.tick_scaled(values, driven, ctx.playing, scale) {
                    return false;
                }
                Ok(())
            }
            _ => return false,
        };
        match result {
            Ok(()) => {
                if self.profile == Profile::Restim && matches!(self.state, State::Connected(Link::Lines(_))) {
                    for (sent, last) in self.sent.iter_mut().zip(self.last) {
                        if let Some(value) = last { *sent = Some(value); }
                    }
                }
                self.lines_sent += 1;
                if self.write_us.len() == 1000 {
                    self.write_us.pop_front();
                }
                self.write_us
                    .push_back(write_us.unwrap_or(t0.elapsed().as_micros() as u32));
                true
            }
            Err(e) => {
                self.fail(format!("write: {e}"));
                false
            }
        }
    }

    pub fn take_inputs(&mut self) -> Vec<String> {
        self.inputs.drain(..).collect()
    }

    pub fn slider(&self) -> Option<f64> {
        self.slider
    }

    pub fn set_strength(&mut self, a: u8, b: u8) -> bool {
        if let Transport::Coyote {
            strength_a,
            strength_b,
            ..
        } = &mut self.transport
        {
            (*strength_a, *strength_b) = (a, b);
        } else {
            return false;
        }
        if let State::Connected(Link::Coyote(coyote)) = &mut self.state {
            coyote.set_strength(a, b);
        }
        true
    }

    pub fn set_openshock_trigger(&mut self, trigger: OpenShockTrigger) -> bool {
        if let Transport::OpenShock { trigger: kept, .. } | Transport::PiShock { trigger: kept, .. } = &mut self.transport {
            *kept = trigger;
        } else {
            return false;
        }
        match &mut self.state {
            State::Connected(Link::OpenShock(o)) => o.set_trigger(trigger),
            State::Connected(Link::PiShock(o)) => o.set_trigger(trigger),
            _ => {},
        }
        true
    }

    pub fn set_vibration(&mut self, vibration: Option<Vibration>) -> bool {
        if !matches!(
            self.transport,
            Transport::Serial { .. } | Transport::Udp { .. } | Transport::Tcp { .. } | Transport::WebSocket { .. } | Transport::Ble { .. } | Transport::Ossm { .. }
        ) {
            return false;
        }
        self.vibration = vibration;
        self.vibration_phase = 0.0;
        true
    }

    pub fn set_interval(&mut self, interval: Interval) -> bool {
        if !matches!(self.transport, Transport::Toy { .. } | Transport::Buttplug { .. }) {
            return false;
        }
        self.interval = interval;
        match &mut self.state {
            State::Connected(Link::Buttplug(bp)) => bp.interval = interval,
            State::Connected(Link::Toy(toy)) => toy.interval = interval,
            _ => {}
        }
        true
    }

    pub fn wants_points(&self) -> bool {
        self.interval == Interval::Points && self.connected()
    }

    pub fn set_delay(&mut self, ms: f64) -> bool {
        if matches!(self.transport, Transport::Handy { .. } | Transport::Howl { .. }) {
            return false;
        }
        self.delay_ms = ms;
        true
    }

    pub fn set_feature_axis(&mut self, index: u32, axis: Option<Axis>) -> bool {
        if !matches!(self.transport, Transport::Toy { .. }) {
            return false;
        }
        self.feature_axes.insert(index, axis);
        if let State::Connected(Link::Toy(toy)) = &mut self.state {
            toy.set_axes(&self.feature_axes);
        }
        true
    }

    pub fn set_feature_level(&mut self, index: u32, level: Option<LevelMap>) -> bool {
        if !matches!(self.transport, Transport::Toy { .. }) {
            return false;
        }
        match level {
            Some(l) => self.feature_levels.insert(index, l.validated()),
            None => self.feature_levels.remove(&index),
        };
        if let State::Connected(Link::Toy(toy)) = &mut self.state {
            toy.set_levels(&self.feature_levels);
        }
        true
    }

    pub fn set_scripts(&mut self, scripts: &[(Axis, Arc<Script>)], media: &Media) {
        if !matches!(
            self.transport,
            Transport::Handy { .. } | Transport::Howl { .. }
        ) {
            return;
        }
        self.hosted = Some((scripts.to_vec(), media.clone()));
        match &mut self.state {
            State::Connected(Link::Handy(h)) => h.set_stroke(stroke(self.hosted.as_ref())),
            State::Connected(Link::Howl(h)) => h.set_source(scripts, media),
            _ => {}
        }
    }

    pub fn test(&mut self) -> bool {
        match &mut self.state {
            State::Connected(Link::Howl(h)) => {
                h.test();
                true
            }
            State::Connected(Link::Toy(toy)) => {
                toy.test();
                true
            }
            State::Connected(Link::OpenShock(o)) => o.pulse(self.session_scale * self.sensation_scale),
            State::Connected(Link::PiShock(o)) => o.pulse(self.session_scale * self.sensation_scale),
            _ => false,
        }
    }

    pub fn connected(&self) -> bool {
        matches!(self.state, State::Connected(_))
    }

    pub fn status(&self) -> Status {
        match &self.state {
            State::Connecting(_) => Status::Connecting,
            State::Connected(_) => Status::Connected,
            State::Error(e) => Status::Error(e.clone()),
        }
    }

    pub fn snapshot(&self) -> OutputSnapshot {
        let (features, battery) = match &self.state {
            State::Connected(Link::Toy(toy)) => (
                toy.axes()
                    .map(|(f, axis, input)| FeatureSnapshot {
                        index: f.index,
                        kind: f.kind.as_str(),
                        description: f.description.clone(),
                        axis,
                        speed: axis.is_some_and(|a| follows_speed(f, a)),
                        level: f.is_level(),
                        input,
                    })
                    .collect(),
                toy.battery(),
            ),
            _ => (Vec::new(), None),
        };
        OutputSnapshot {
            sent: self.sent,
            id: self.id,
            kind: self.transport.kind(),
            address: self.transport.address(),
            profile: self.profile,
            status: self.status(),
            device: self.device.clone(),
            tcode: self.tcode.clone(),
            ramp: (self.profile == Profile::Restim)
                .then(|| self.ramp.progress())
                .flatten(),
            howl: match &self.state {
                State::Connected(Link::Howl(h)) => Some(h.status.clone()),
                _ => None,
            },
            ossm: match &self.state {
                State::Connected(Link::Ossm(o)) => Some(o.status.clone()),
                _ => None,
            },
            features,
            battery,
        }
    }

    pub fn stats(&self) -> OutputStats {
        OutputStats {
            lines_sent: self.lines_sent,
            write: percentiles(&self.write_us),
            received: self.received.iter().rev().take(10).cloned().collect(),
        }
    }

    fn mute_restim(&mut self) {
        if self.profile == Profile::Restim {
            if let State::Connected(Link::Lines(conn)) = &mut self.state {
                if conn.send("V00000I0\n").is_ok() {
                    self.sent[Axis::EV.index()] = Some(0);
                }
            }
        }
    }

    pub fn disconnect(mut self) {
        self.mute_restim();
        thread::spawn(move || drop(self));
    }
}

fn stroke(hosted: Option<&(Vec<(Axis, Arc<Script>)>, Media)>) -> Option<&Script> {
    hosted?
        .0
        .iter()
        .find(|(a, s)| *a == Axis::L0 && !s.is_empty())
        .map(|(_, s)| s.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restim() -> (Output, std::net::UdpSocket) {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut output = Output::new(1, Transport::Udp {
            host: "127.0.0.1".into(), port: receiver.local_addr().unwrap().port(),
        }, Profile::Restim);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !output.connected() {
            assert!(Instant::now() < deadline);
            output.poll();
            thread::sleep(Duration::from_millis(1));
        }
        (output, receiver)
    }

    #[test]
    fn stroke_restarts_from_where_it_rested_instead_of_the_centre() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut o = Output::new(1, Transport::Udp { host: "127.0.0.1".into(), port: receiver.local_addr().unwrap().port() }, Profile::Stroker);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !o.connected() {
            assert!(Instant::now() < deadline);
            o.poll();
            thread::sleep(Duration::from_millis(1));
        }
        o.glide = None;
        let mut values = [0.0; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::L0.index()] = true;
        values[Axis::L0.index()] = 0.2;
        let ctx = context();
        o.send(&values, &driven, &ctx);
        o.sensation_scale = 0.0;
        o.send(&values, &driven, &ctx);
        values[Axis::L0.index()] = 0.9;
        o.sensation_scale = 0.1;
        o.send(&values, &driven, &ctx);
        let units = o.last[Axis::L0.index()].unwrap() as f64 / 9999.0;
        assert!((units - 0.27).abs() < 0.01, "eases out from 0.2, not the centre: {units}");
        receiver.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let mut buf = [0u8; 512];
        receiver.set_nonblocking(true).unwrap();
        while receiver.recv(&mut buf).is_ok() {}
        receiver.set_nonblocking(false).unwrap();
        o.sensation_scale = 0.0;
        o.send(&values, &driven, &ctx);
        let n = receiver.recv(&mut buf).unwrap();
        let line = std::str::from_utf8(&buf[..n]).unwrap();
        let digits: String = line.split("L0").nth(1).unwrap().chars().take_while(char::is_ascii_digit).collect();
        let held = digits.parse::<f64>().unwrap() / 10f64.powi(digits.len() as i32);
        assert!((held - 0.27).abs() < 0.01, "a stop mid restart holds where the device is: {line}");
        o.sensation_scale = 0.5;
        o.send(&values, &driven, &ctx);
        let units = o.last[Axis::L0.index()].unwrap() as f64 / 9999.0;
        assert!((units - 0.585).abs() < 0.01, "and eases out from there: {units}");
        o.sensation_scale = 1.0;
        o.send(&values, &driven, &ctx);
        let units = o.last[Axis::L0.index()].unwrap() as f64 / 9999.0;
        assert!((units - 0.9).abs() < 0.01, "{units}");
    }

    fn context() -> TickContext {
        TickContext { media_ms: 0.0, stroke_next: None, points: [None; Axis::COUNT], playing: true, manual_axes: [false; Axis::COUNT], estim_manual: false, stop_on_pause: true, estim_volume: crate::ramp::VolumeSettings::default(), rate: 1.0, interval_ms: 10 }
    }

    fn volume_units(o: &Output) -> u16 {
        o.last[Axis::EV.index()].expect("restim always owns volume")
    }

    #[test]
    fn sensation_scales_after_estim_limits_without_restarting_the_onset_fade() {
        let (mut o, _receiver) = restim();
        let values = [0.5; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EA.index()] = true;
        o.session_scale = 0.5;
        let mut ctx = context();
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 5000);
        o.sensation_scale = 0.0;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        o.sensation_scale = 0.5;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 2500);
        o.sensation_scale = 1.0;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 5000);
        assert_eq!(o.session_scale, 0.5);
        ctx.playing = false;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0, "resuming sensation cannot unpause stimulation");
    }

    #[test]
    fn pain_respects_caps_pause_and_sensation_and_restores_electrodes() {
        let (mut o, _receiver) = restim();
        let values = [0.3; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EA.index()] = true;
        let mut ctx = context();
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        o.clamps[Axis::EV.index()].max = 0.3;
        o.pain_frame = Some(crate::pain::Frame { volume: 1.0, channels: [0.8; 4], testing: false });
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 3000);
        assert_eq!(o.last[Axis::E1.index()], Some(7999));
        ctx.playing = false;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0, "AI pain obeys pause");
        o.pain_frame.as_mut().unwrap().testing = true;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 3000, "a user calibration may run paused");
        o.sensation_scale = 0.0;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0, "sensation mute wins over tests");
        o.pain_frame = None;
        o.send(&values, &driven, &ctx);
        assert_eq!(o.last[Axis::E1.index()], Some(3000), "undriven electrodes restore their prior value");
        assert!(o.pain_previous.is_none());
        assert_eq!(volume_units(&o), 0);
    }

    #[test]
    fn restim_sent_history_tracks_final_values_and_retains_inactive_axes() {
        let (mut o, _receiver) = restim();
        assert!(o.snapshot().sent.iter().all(Option::is_none));
        let mut values = [0.5; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EA.index()] = true;
        driven[Axis::P0.index()] = true;
        driven[Axis::E1.index()] = true;
        o.clamps[Axis::E1.index()] = AxisClamp { enabled: true, min: 0.2, max: 0.6 };
        let mut ctx = context();
        o.send(&values, &driven, &ctx);
        assert_eq!(o.snapshot().sent[Axis::EV.index()], Some(0));
        assert_eq!(o.snapshot().sent[Axis::E1.index()], Some(4000));
        assert_eq!(o.snapshot().sent[Axis::C0.index()], None);
        assert_eq!(o.snapshot().sent[Axis::P0.index()], Some(5000));
        driven[Axis::P0.index()] = false;
        values[Axis::P0.index()] = 0.9;
        for _ in 0..200 { o.send(&values, &driven, &ctx); }
        assert_eq!(o.snapshot().sent[Axis::EV.index()], Some(9999));
        assert_eq!(o.snapshot().sent[Axis::P0.index()], Some(5000));
        ctx.playing = false;
        o.send(&values, &driven, &ctx);
        assert_eq!(o.snapshot().sent[Axis::EV.index()], Some(0));
        o.begin_glide();
        assert!(o.snapshot().sent.iter().all(Option::is_none));
    }

    #[test]
    fn restim_fades_volume_for_two_seconds_and_scales_the_combined_ramp_and_script() {
        let (mut o, _receiver) = restim();
        o.ramp.set_config(crate::RampConfig { enabled: true, start: 0.75, max: 0.75, duration_ms: 1000.0 });
        let mut values = [0.5; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EA.index()] = true;
        driven[Axis::EV.index()] = true;
        values[Axis::EV.index()] = 0.1;
        let ctx = context();
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0, "first command is silent");
        assert!(o.line.contains("V00000I10"), "no stroker connection delay: {}", o.line);
        for _ in 0..100 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 3843, "halfway through the fade");
        for _ in 0..100 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 7687, "script times ramp scaled into the 75..100% range");
        let alpha = o.last[Axis::EA.index()];
        values[Axis::EV.index()] = 0.0;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0, "explicit silence bypasses the floor");
        values[Axis::EV.index()] = 0.1;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0, "stimulation after silence fades again");
        assert_eq!(o.last[Axis::EA.index()], alpha, "volume does not scale steering");
    }

    #[test]
    fn restim_mutes_on_pause_and_fades_on_resume_manual_test_and_reconnect() {
        let (mut o, _receiver) = restim();
        let values = [0.5; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EA.index()] = true;
        let mut ctx = context();
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 9999, "fade applies with the session ramp off and no volume script");
        ctx.playing = false;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        ctx.playing = true;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        for _ in 0..100 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 5000);
        o.begin_glide();
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        ctx.playing = false;
        o.send(&values, &driven, &ctx);
        ctx.estim_manual = true;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        for _ in 0..200 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 9999);
        ctx.estim_manual = false;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        ctx.playing = true;
        driven[Axis::EA.index()] = false;
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 0, "playing without a stimulation source stays silent");
        o.ramp.set_config(crate::RampConfig { enabled: true, ..Default::default() });
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 0, "the session ramp alone cannot start stimulation");
    }

    #[test]
    fn restim_manual_test_requires_an_enabled_source_on_this_output() {
        let (mut o, _receiver) = restim();
        let values = [0.5; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EA.index()] = true;
        o.clamps[Axis::EA.index()].enabled = false;
        let ctx = TickContext { playing: false, estim_manual: true, ..context() };
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 0);
        o.clamps[Axis::EA.index()].enabled = true;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0, "enabling the source starts a new fade");
        for _ in 0..200 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 9999);
    }

    #[test]
    fn restim_sends_silence_before_profile_change_and_disconnect() {
        for disconnect in [false, true] {
            let (mut o, receiver) = restim();
            let values = [0.5; Axis::COUNT];
            let mut driven = [false; Axis::COUNT];
            driven[Axis::EA.index()] = true;
            for _ in 0..201 { o.send(&values, &driven, &context()); }
            let mut buffer = [0; 1024];
            receiver.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            loop {
                let n = receiver.recv(&mut buffer).unwrap();
                if std::str::from_utf8(&buffer[..n]).unwrap().contains("V09999I10") { break; }
            }
            if disconnect { o.disconnect(); } else { o.set_profile(Profile::Stroker); }
            let n = receiver.recv(&mut buffer).unwrap();
            assert_eq!(&buffer[..n], b"V00000I0\n");
        }
    }

    #[test]
    fn profile_change_drains_a_queued_restim_mute_before_reconnecting() {
        struct QueuedConn {
            pending: String,
            flushed: Arc<std::sync::Mutex<String>>,
        }
        impl transport::Conn for QueuedConn {
            fn send(&mut self, line: &str) -> io::Result<()> {
                self.pending = line.into();
                Ok(())
            }
            fn recv_lines(&mut self) -> Vec<String> { Vec::new() }
        }
        impl Drop for QueuedConn {
            fn drop(&mut self) { *self.flushed.lock().unwrap() = self.pending.clone(); }
        }
        let (mut o, _receiver) = restim();
        let flushed = Arc::new(std::sync::Mutex::new(String::new()));
        o.state = State::Connected(Link::Lines(Box::new(QueuedConn {
            pending: "V09999I10\n".into(), flushed: flushed.clone(),
        })));
        o.set_profile(Profile::Stroker);
        assert!(!o.connected(), "new profile cannot overwrite the queued mute");
        let deadline = Instant::now() + Duration::from_secs(1);
        while !o.connected() {
            assert!(Instant::now() < deadline);
            o.poll();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(*flushed.lock().unwrap(), "V00000I0\n");
    }

    #[test]
    fn restim_volume_range_can_change_during_stimulation() {
        let (mut o, _receiver) = restim();
        let mut values = [0.5; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EV.index()] = true;
        values[Axis::EV.index()] = 0.1;
        let mut ctx = context();
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 7749);
        ctx.estim_volume.min = 0.4;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 4600);
        ctx.estim_volume.min = 0.0;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 1000);
        ctx.estim_volume.min = 0.9;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 9099);
    }

    #[test]
    fn restim_boost_follows_only_the_selected_driven_axis_and_preserves_fades_and_silence() {
        let (mut o, _receiver) = restim();
        let mut values = [0.5; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EV.index()] = true;
        values[Axis::L1.index()] = 1.0;
        let mut ctx = context();
        ctx.estim_volume.max = 0.85;
        ctx.estim_volume.boost.enabled = true;
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 7999, "inactive surge adds nothing");
        driven[Axis::L1.index()] = true;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 9999, "surge adds twenty points past the normal limit");
        ctx.estim_volume.boost.axis = Axis::L2;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 7999, "changing the source removes the old boost");
        driven[Axis::L2.index()] = true;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 8999, "half sway adds ten points");
        values[Axis::EV.index()] = 0.0;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0, "boost never overrides explicit silence");
        values[Axis::EV.index()] = 0.5;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        for _ in 0..100 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 4500, "boost passes through the two-second fade");
        ctx.playing = false;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        ctx.playing = true;
        driven[Axis::EV.index()] = false;
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 0, "a boost source alone cannot start stimulation");
    }

    #[test]
    fn restim_keeps_output_caps_and_range_minimum_cannot_raise_silence() {
        let (mut o, _receiver) = restim();
        o.clamps[Axis::EV.index()] = AxisClamp { enabled: true, min: 0.4, max: 0.6 };
        let values = [0.5; Axis::COUNT];
        let mut driven = [false; Axis::COUNT];
        driven[Axis::EA.index()] = true;
        let mut ctx = context();
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        for _ in 0..200 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 5999, "an explicit output cap wins over the floor");
        ctx.playing = false;
        o.send(&values, &driven, &ctx);
        assert_eq!(volume_units(&o), 0);
        ctx.playing = true;
        o.clamps[Axis::EV.index()].enabled = false;
        for _ in 0..201 { o.send(&values, &driven, &ctx); }
        assert_eq!(volume_units(&o), 0, "a disabled volume axis stays silent");
    }

    #[test]
    fn glide_sends_one_long_line_then_holds() {
        let mut o = Output::new(
            1,
            Transport::Udp {
                host: "127.0.0.1".into(),
                port: 1,
            },
            Profile::Stroker,
        );
        o.begin_glide();
        let t0 = Instant::now();
        assert_eq!(o.line_interval(t0, 10), Some(CONNECT_GLIDE_MS));
        assert_eq!(o.line_interval(t0 + Duration::from_millis(500), 10), None);
        assert_eq!(
            o.line_interval(t0 + Duration::from_millis(CONNECT_GLIDE_MS as u64 + 1), 10),
            Some(10)
        );
        assert_eq!(
            o.line_interval(t0 + Duration::from_millis(CONNECT_GLIDE_MS as u64 + 20), 10),
            Some(10)
        );
    }
}

fn slider_value(line: &str) -> Option<f64> {
    if let Some(rest) = line.strip_prefix("#pos").or_else(|| line.strip_prefix("#slider")) {
        let text = rest.trim();
        let v: f64 = text.parse().ok()?;
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        return Some(if text.contains('.') || v <= 1.0 { v.min(1.0) } else if v <= 100.0 { v / 100.0 } else { (v / 999.0).min(1.0) });
    }
    let digits = line.strip_prefix("L0")?;
    if digits.is_empty() || digits.len() > 4 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let v: f64 = digits.parse().ok()?;
    let full = 10f64.powi(digits.len() as i32) - 1.0;
    Some((v / full).min(1.0))
}

#[cfg(test)]
mod vibration_tests {
    use super::*;

    #[test]
    fn a_driven_source_shakes_the_stroke_and_a_resting_one_leaves_it() {
        let mut o = Output::new(1, Transport::Udp { host: "127.0.0.1".into(), port: 1 }, Profile::Stroker);
        o.set_vibration(Some(Vibration { source: Axis::V0, depth: 0.1, hz: 10.0 }));
        let mut phase = 0.0;
        let v = o.vibration.unwrap();
        let steps: Vec<i32> = (0..4).map(|_| (v.offset(1.0, &mut phase, 25.0) * 1000.0).round() as i32).collect();
        assert_eq!(steps, vec![100, 0, -100, 0]);
        assert!((v.offset(0.5, &mut phase, 25.0) - 0.05).abs() < 1e-9);
        assert_eq!(v.offset(0.0, &mut phase, 25.0), 0.0);
    }
}

#[cfg(test)]
mod slider_tests {
    use super::slider_value;

    #[test]
    fn reads_the_three_slider_forms() {
        assert_eq!(slider_value("#pos 0.25"), Some(0.25));
        assert_eq!(slider_value("#slider 50"), Some(0.5));
        assert_eq!(slider_value("#pos 999"), Some(1.0));
        assert_eq!(slider_value("L0500"), Some(500.0 / 999.0));
        assert_eq!(slider_value("L05000"), Some(5000.0 / 9999.0));
        assert_eq!(slider_value("#ok"), None);
        assert_eq!(slider_value("L0"), None);
        assert_eq!(slider_value("TCode v0.3"), None);
    }
}

#[cfg(test)]
mod toy_tests {
    use super::*;
    use crate::toys::{tests::{fixture, output_value}, FeatureKind};

    #[test]
    fn a_toy_rotation_restarts_from_still_not_at_full_speed() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (mut link, mut rx) = fixture(&[FeatureKind::Rotate]);
        link.set_axes(&HashMap::from([(0, Some(Axis::R0))]));
        let mut o = Output::new(1, Transport::Udp { host: "127.0.0.1".into(), port: receiver.local_addr().unwrap().port() }, Profile::Stroker);
        o.state = State::Connected(Link::Toy(link));
        let ctx = TickContext { media_ms: 0.0, stroke_next: None, points: [None; Axis::COUNT], playing: true, manual_axes: [false; Axis::COUNT], estim_manual: false, stop_on_pause: true, estim_volume: VolumeSettings::default(), rate: 1.0, interval_ms: 100 };
        let mut values = [0.5; Axis::COUNT];
        values[Axis::R0.index()] = 0.9;
        let mut driven = [false; Axis::COUNT];
        driven[Axis::R0.index()] = true;
        o.send(&values, &driven, &ctx);
        assert!((output_value(&mut rx).1 - 0.8).abs() < 1e-6);
        o.sensation_scale = 0.0;
        o.send(&values, &driven, &ctx);
        assert!(matches!(rx.try_recv(), Ok(crate::toys::DevCmd::Stop)));
        o.sensation_scale = 0.1;
        o.send(&values, &driven, &ctx);
        assert!((output_value(&mut rx).1 - 0.08).abs() < 1e-6, "speed grows from still");
    }

    #[test]
    fn session_scaling_attenuates_the_mapped_level_and_off_overrides_manual_hold() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (mut link, mut rx) = fixture(&[FeatureKind::Vibrate]);
        link.set_axes(&HashMap::from([(0, Some(Axis::V0))]));
        link.set_levels(&HashMap::from([(0, LevelMap { floor: 0.4, cap: 0.8, ..LevelMap::default() })]));
        let mut o = Output::new(1, Transport::Udp { host: "127.0.0.1".into(), port: receiver.local_addr().unwrap().port() }, Profile::Stroker);
        o.state = State::Connected(Link::Toy(link));
        let ctx = TickContext { media_ms: 0.0, stroke_next: None, points: [None; Axis::COUNT], playing: true, manual_axes: [true; Axis::COUNT], estim_manual: true, stop_on_pause: false, estim_volume: VolumeSettings::default(), rate: 1.0, interval_ms: 100 };
        let values = [1.0; Axis::COUNT];
        let driven = [true; Axis::COUNT];
        o.session_scale = 0.5;
        o.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.4);
        o.sensation_scale = 0.0;
        o.send(&values, &driven, &ctx);
        assert!(matches!(rx.try_recv(), Ok(crate::toys::DevCmd::Stop)), "sensation pause cancels all actuators even during manual hold");
        o.sensation_scale = 0.5;
        o.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.2, "the restart multiplies session pacing after the toy map");
        o.sensation_scale = 1.0;
        o.session_scale = 0.0;
        o.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.0);
        o.session_scale = 1.0;
        o.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.8);
    }

    #[test]
    fn session_ranges_preserve_device_limits_and_estim_balance() {
        let mut original = [AxisClamp::default(); Axis::COUNT];
        original[Axis::L0.index()] = AxisClamp { min: 0.2, max: 0.8, enabled: true };
        original[Axis::V0.index()] = AxisClamp { min: 0.4, max: 0.8, enabled: true };
        let half = session_clamps(original, 0.5, 0.5, Profile::Stroker);
        assert!((half[Axis::L0.index()].min - 0.35).abs() < 1e-9);
        assert!((half[Axis::L0.index()].max - 0.65).abs() < 1e-9);
        assert_eq!(half[Axis::V0.index()].min, 0.2);
        assert_eq!(half[Axis::V0.index()].max, 0.4);
        let estim = session_clamps(original, 0.0, 0.0, Profile::Restim);
        assert_eq!(estim[Axis::EA.index()], original[Axis::EA.index()]);
        assert_eq!(original[Axis::L0.index()].min, 0.2);
    }

    #[test]
    fn pause_and_source_release_stop_toys_but_manual_overrides_work() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (mut link, mut rx) = fixture(&[FeatureKind::Vibrate]);
        link.set_axes(&HashMap::from([(0, Some(Axis::V0))]));
        let mut output = Output::new(1, Transport::Udp { host: "127.0.0.1".into(), port: receiver.local_addr().unwrap().port() }, Profile::Stroker);
        output.state = State::Connected(Link::Toy(link));
        let mut ctx = TickContext { media_ms: 0.0, stroke_next: None, points: [None; Axis::COUNT], playing: true, manual_axes: [false; Axis::COUNT], estim_manual: false, stop_on_pause: true, estim_volume: crate::ramp::VolumeSettings::default(), rate: 1.0, interval_ms: 100 };
        let mut driven = [false; Axis::COUNT];
        driven[Axis::V0.index()] = true;
        let values = [0.6; Axis::COUNT];
        output.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.6);
        ctx.playing = false;
        output.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.0);
        ctx.manual_axes[Axis::V0.index()] = true;
        output.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.6);
        driven[Axis::V0.index()] = false;
        output.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.0);
        assert!(output.test(), "toy test must bypass the renderer's global sweep");
    }

    #[test]
    fn holding_on_pause_keeps_a_toys_level_and_the_map_survives_a_reconnect() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (mut link, mut rx) = fixture(&[FeatureKind::Vibrate]);
        link.set_axes(&HashMap::from([(0, Some(Axis::V0))]));
        let mut output = Output::new(1, Transport::Udp { host: "127.0.0.1".into(), port: receiver.local_addr().unwrap().port() }, Profile::Stroker);
        assert!(!output.set_feature_level(0, None), "not a toy yet");
        output.transport = Transport::Toy { name: "Nora".into(), address: "A".into() };
        assert!(output.set_feature_level(0, Some(LevelMap { cap: 0.5, ..LevelMap::default() })));
        link.set_levels(&output.feature_levels);
        output.state = State::Connected(Link::Toy(link));
        let mut ctx = TickContext { media_ms: 0.0, stroke_next: None, points: [None; Axis::COUNT], playing: true, manual_axes: [false; Axis::COUNT], estim_manual: false, stop_on_pause: false, estim_volume: crate::ramp::VolumeSettings::default(), rate: 1.0, interval_ms: 100 };
        let mut driven = [false; Axis::COUNT];
        driven[Axis::V0.index()] = true;
        let values = [1.0; Axis::COUNT];
        output.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.5, "the cap holds the toy at half");
        ctx.playing = false;
        assert!(!output.send(&values, &driven, &ctx), "held: nothing new to send");
        assert!(rx.try_recv().is_err());
        ctx.stop_on_pause = true;
        output.send(&values, &driven, &ctx);
        assert_eq!(output_value(&mut rx).1, 0.0, "stopping on pause rests it at once");
        assert!(output.set_feature_level(0, None), "back to the default map");
        assert!(output.feature_levels.is_empty());
        let snapshot = output.snapshot();
        assert!(snapshot.features[0].level);
        assert_eq!(snapshot.features[0].input, None, "paused and stopped: no input");
    }

    #[test]
    fn a_paused_tcode_board_zeroes_its_levels_and_holds_its_positions() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut o = Output::new(1, Transport::Udp { host: "127.0.0.1".into(), port: receiver.local_addr().unwrap().port() }, Profile::Stroker);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !o.connected() {
            assert!(Instant::now() < deadline);
            o.poll();
            thread::sleep(Duration::from_millis(1));
        }
        o.glide = None;
        o.clamps[Axis::V0.index()].min = 0.4;
        let mut ctx = TickContext { media_ms: 0.0, stroke_next: None, points: [None; Axis::COUNT], playing: true, manual_axes: [false; Axis::COUNT], estim_manual: false, stop_on_pause: true, estim_volume: crate::ramp::VolumeSettings::default(), rate: 1.0, interval_ms: 10 };
        let mut driven = [false; Axis::COUNT];
        driven[Axis::L0.index()] = true;
        driven[Axis::V0.index()] = true;
        driven[Axis::A1.index()] = true;
        let values = [0.5; Axis::COUNT];
        o.send(&values, &driven, &ctx);
        assert_eq!(o.last[Axis::V0.index()], Some(6999), "playing: the range applies");
        assert_eq!(o.last[Axis::A1.index()], Some(5000));
        ctx.playing = false;
        assert!(o.send(&values, &driven, &ctx));
        assert_eq!(o.last[Axis::V0.index()], Some(0), "paused: zero, below the range's floor");
        assert_eq!(o.last[Axis::A1.index()], Some(0));
        assert_eq!(o.last[Axis::L0.index()], Some(5000), "the stroke stays put");
        assert!(o.line.starts_with("V00000I") && o.line.contains("A10000I"), "{}", o.line);
        ctx.manual_axes[Axis::V0.index()] = true;
        o.send(&values, &driven, &ctx);
        assert_eq!(o.last[Axis::V0.index()], Some(6999), "a manual source keeps its level");
        ctx.manual_axes[Axis::V0.index()] = false;
        ctx.stop_on_pause = false;
        o.send(&values, &driven, &ctx);
        assert_eq!(o.last[Axis::V0.index()], Some(6999), "holding keeps the scripted level");
    }
}
