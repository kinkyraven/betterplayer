use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

use super::egl::{D3dImage, Gpu};
use super::fruc::{self, FrucThread};
use crate::enhance::{FrameGenShared, OffReason, SwitchedOff};
use crate::frames::{Frames, Made};
use crate::mpv::Mpv;
use crate::render::Msg;

const SNAP: f64 = 0.06;
const NEED: f64 = 1.4;
const KEEP: f64 = 1.26;
const STEP: f64 = 0.35;
const MAX_INTERVAL: f64 = 0.2;
const SETTLE: Duration = Duration::from_millis(800);
const EARLY: f64 = 0.2;
static SESSIONS: AtomicU32 = AtomicU32::new(0);
const MAX_SESSIONS: u32 = 48;
const WINDOW: u32 = 48;
const KEEPS_UP: f64 = 0.7;
const EXTRA_STEP: f64 = 0.004;

fn extra_lateness(applied: Option<f64>, measured: Option<f64>) -> Option<f64> {
    measured.filter(|now| applied.is_none_or(|extra| (extra - now).abs() > EXTRA_STEP)).or(applied)
}

#[derive(Default)]
struct Lag {
    applied: f64,
    other: f64,
    held: u32,
}

impl Lag {
    const HELD: u32 = 8;
    const SAME: f64 = 0.002;

    fn measured(&mut self, lag: f64) -> f64 {
        if (lag - self.applied).abs() < Self::SAME {
            self.held = 0;
        } else if self.held > 0 && (lag - self.other).abs() < Self::SAME {
            self.held += 1;
        } else {
            (self.other, self.held) = (lag, 1);
        }
        if self.applied == 0.0 || self.held >= Self::HELD {
            (self.applied, self.held) = (lag, 0);
        }
        self.applied
    }
}

#[derive(Default)]
struct Pace {
    newest: Option<f64>,
    interval: Option<f64>,
    pair: bool,
}

impl Pace {
    fn arrived(&mut self, now: f64) -> bool {
        let gap = self.newest.map(|at| now - at);
        (self.newest, self.interval, self.pair) = match (gap, self.interval) {
            (Some(gap), Some(interval)) if (gap - interval).abs() <= interval * STEP => {
                let off = gap - interval;
                (Some(now - off * 0.75), Some(interval + off * 0.1), true)
            }
            (Some(gap), _) if gap > 0.0 && gap <= MAX_INTERVAL => (Some(now), Some(gap), false),
            _ => (Some(now), None, false),
        };
        self.pair
    }

    fn phase(&self, now: f64) -> f64 {
        match (self.pair, self.newest, self.interval) {
            (true, Some(newest), Some(interval)) => ((now - newest) / interval).clamp(0.0, 1.0),
            _ => 1.0,
        }
    }

    fn forget(&mut self) {
        *self = Pace::default();
    }
}

#[derive(Default)]
struct Timeline {
    pace: Pace,
    newest: u64,
    shown: f64,
    due: f64,
    cut: bool,
    load: Load,
}

#[derive(Default)]
struct Load {
    pairs: u32,
    delivered: u64,
    asked_now: u32,
    taken: u64,
}

impl Timeline {
    fn arrived(&mut self, now: f64, wanted: f64, taken: u64) -> bool {
        let asked = std::mem::take(&mut self.load.asked_now);
        let delivered = taken - std::mem::replace(&mut self.load.taken, taken);
        if self.pace.pair && !self.cut && asked as f64 >= wanted * 0.9 {
            self.load.pairs += 1;
            self.load.delivered += delivered;
        }
        self.newest += 1;
        self.cut = false;
        self.pace.arrived(now)
    }

    fn kept_up(&mut self, per_pair: f64) -> Option<f64> {
        if self.load.pairs < WINDOW {
            return None;
        }
        let (pairs, delivered) = (std::mem::take(&mut self.load.pairs), std::mem::take(&mut self.load.delivered));
        Some(delivered as f64 / (pairs as f64 * per_pair))
    }

    fn asked(&mut self, now: f64, interval: f64) -> Option<f64> {
        if !self.pace.pair {
            return None;
        }
        let phase = self.pace.phase(now);
        let phase = if phase > 1.0 - SNAP {
            1.0
        } else if phase < SNAP || self.cut {
            0.0
        } else {
            phase
        };
        let position = (self.newest - 1) as f64 + phase;
        if position <= self.shown {
            return None;
        }
        self.load.asked_now += 1;
        (now + interval * EARLY >= self.due).then_some(position)
    }

    fn started(&mut self, position: f64, now: f64, interval: f64) {
        self.shown = position;
        self.due = (self.due + interval).max(now + interval * 0.75);
    }

    fn moment(&self, position: f64) -> f64 {
        let (newest, interval) = (self.pace.newest.unwrap_or(0.0), self.pace.interval.unwrap_or(0.0));
        newest + (position - (self.newest - 1) as f64) * interval
    }

    fn cut(&mut self, position: f64) {
        self.cut |= position > (self.newest - 1) as f64;
    }

    fn caught_up(&mut self) {
        self.shown = self.newest as f64;
    }
}

struct Surface {
    image: D3dImage,
    tex: ID3D11Texture2D,
}

impl Surface {
    fn new(gpu: Gpu, device: &ID3D11Device, size: (u32, u32)) -> Result<Surface, String> {
        let tex = fruc::texture(device, size)?;
        Ok(Surface { image: gpu.wrap_d3d11(&tex)?, tex })
    }
}

struct Session {
    fruc: FrucThread,
    made: bool,
    frames: [Surface; 3],
    between: Surface,
    earlier: Surface,
    size: (u32, u32),
    fed: Option<u64>,
}

impl Session {
    fn new(gpu: Gpu, device: &ID3D11Device, size: (u32, u32), wake: Sender<Msg>) -> Result<Session, String> {
        let new = || Surface::new(gpu, device, size);
        let (frames, between, earlier) = ([new()?, new()?, new()?], new()?, new()?);
        let textures = frames.iter().chain([&between, &earlier]).map(|s| s.tex.clone()).collect();
        let fruc = FrucThread::start(device, size, textures, move || {
            let _ = wake.send(Msg::Made);
        })?;
        Ok(Session { fruc, made: false, frames, between, earlier, size, fed: None })
    }

    fn frame(&self, n: u64) -> &Surface {
        &self.frames[(n % 3) as usize]
    }

    fn interpolate(&mut self, position: f64) -> Result<(), String> {
        let n = position.ceil() as u64;
        let before = self.fed != Some(n) && self.fed != Some(n - 1);
        if before {
            blit(self.frame(n - 1).image.fbo, (0, 0), self.earlier.image.fbo, (0, 0), self.size);
        }
        unsafe { gl::Flush() };
        self.fed = Some(n);
        let input = &self.frames[(n % 3) as usize].tex;
        self.fruc.process(before.then_some((&self.earlier.tex, (n - 1) as f64)), (input, n as f64), (&self.between.tex, position))
    }
}

fn blit(from: u32, from_at: (u32, u32), to: u32, to_at: (u32, u32), size: (u32, u32)) {
    let [fx, fy, tx, ty, w, h] = [from_at.0, from_at.1, to_at.0, to_at.1, size.0, size.1].map(|v| v as i32);
    unsafe {
        gl::Disable(gl::SCISSOR_TEST);
        gl::BindFramebuffer(gl::READ_FRAMEBUFFER, from);
        gl::BindFramebuffer(gl::DRAW_FRAMEBUFFER, to);
        gl::BlitFramebuffer(fx, fy, fx + w, fy + h, tx, ty, tx + w, ty + h, gl::COLOR_BUFFER_BIT, gl::NEAREST);
        gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
    }
}

type Rect = (u32, u32, u32, u32);

struct Job {
    position: f64,
    stale: bool,
}

enum Ready {
    Frame(u64),
    Between,
    Failed(String),
}

pub(crate) struct FrameGen {
    shared: Arc<Mutex<FrameGenShared>>,
    mpv: Arc<Mpv>,
    gpu: Gpu,
    device: ID3D11Device,
    wake: Sender<Msg>,
    epoch: Instant,
    target_fps: f64,
    rate: f64,
    failure: Option<String>,
    size: (u32, u32),
    sized_at: Instant,
    session: Option<Session>,
    timeline: Timeline,
    making: bool,
    extra: Option<f64>,
    lag: Lag,
    request: Option<(f64, f64)>,
    job: Option<Job>,
    ready: Option<Ready>,
    made: Made,
}

impl FrameGen {
    pub fn new(shared: Arc<Mutex<FrameGenShared>>, mpv: Arc<Mpv>, gpu: Gpu, device: ID3D11Device, wake: Sender<Msg>) -> FrameGen {
        let now = Instant::now();
        FrameGen { shared, mpv, gpu, device, wake, epoch: now, target_fps: 0.0, rate: 0.0, failure: None, size: (0, 0), sized_at: now, session: None, timeline: Timeline::default(), making: false, extra: None, lag: Lag::default(), request: None, job: None, ready: None, made: Made { asked: now, moment: now } }
    }

    fn secs(&self, at: Instant) -> f64 {
        at.duration_since(self.epoch).as_secs_f64()
    }

    fn report(&mut self, active: bool, off: Option<SwitchedOff>) {
        self.making = active;
        let lag = if active {
            self.lag.measured(self.timeline.pace.interval.unwrap_or(0.0) + self.extra.unwrap_or(0.0))
        } else {
            self.lag = Lag::default();
            0.0
        };
        self.mpv.picture_lag.store(lag.to_bits(), Ordering::Relaxed);
        let mut shared = self.shared.lock().unwrap();
        if shared.target_fps == self.target_fps {
            shared.active = active;
            shared.reason = off.as_ref().map(|off| off.detail.clone());
            shared.switched_off = off;
        }
    }

    fn fail(&mut self, reason: String) {
        self.switch_off(OffReason::Failed, reason);
    }

    fn switch_off(&mut self, why: OffReason, reason: String) {
        self.stop(Some(SwitchedOff::new("frameGen", why, &reason)));
        self.failure = Some(reason);
    }

    pub fn suspend(&mut self) {
        self.stop(None);
    }

    pub fn settle(&mut self) {
        if self.session.is_some() && self.shared.lock().unwrap().target_fps <= 0.0 {
            self.suspend();
        }
    }

    fn stop(&mut self, off: Option<SwitchedOff>) {
        (self.session, self.request, self.job, self.ready) = (None, None, None, None);
        self.timeline.pace.forget();
        self.report(false, off);
    }

    pub fn restart(&mut self) {
        (self.rate, self.failure) = (self.target_fps, None);
    }

    pub fn caught_up(&mut self) {
        self.timeline.caught_up();
        self.request = None;
        if let Some(job) = &mut self.job {
            job.stale = true;
        }
        if let Some(Ready::Failed(e)) = self.ready.take() {
            self.fail(e);
        }
    }

    pub fn frame(&mut self, fbo: u32, rect: Rect, at: Instant, frames: &Frames) -> bool {
        let target_fps = self.shared.lock().unwrap().target_fps;
        let size = (rect.2, rect.3);
        if target_fps != self.target_fps || size != self.size {
            if size != self.size {
                (self.size, self.sized_at) = (size, at);
            }
            (self.target_fps, self.rate, self.failure) = (target_fps, target_fps, None);
        }
        if self.target_fps <= 0.0 || self.failure.is_some() {
            if self.session.is_some() {
                self.suspend();
            }
            return true;
        }
        if self.session.as_ref().is_none_or(|s| s.size != size) {
            if self.session.is_some() || self.making {
                self.suspend();
            }
            if at.duration_since(self.sized_at) < SETTLE {
                return true;
            }
            if SESSIONS.fetch_add(1, Ordering::Relaxed) >= MAX_SESSIONS {
                self.switch_off(OffReason::UntilRestart, "frame generation is off until the app is restarted".into());
                return true;
            }
            match Session::new(self.gpu, &self.device, size, self.wake.clone()) {
                Ok(session) => self.session = Some(session),
                Err(e) => self.fail(e),
            }
            return true;
        }
        if let Some(session) = self.session.as_mut().filter(|s| !s.made) {
            match session.fruc.reply(false) {
                None => return true,
                Some(Ok(_)) => session.made = true,
                Some(Err(e)) => {
                    self.fail(e);
                    return true;
                }
            }
        }
        let per_pair = |stage: &FrameGen| stage.timeline.pace.interval.unwrap_or(0.0) * stage.rate;
        let pair = self.timeline.arrived(self.secs(at), per_pair(self), frames.taken());
        if pair && self.making && self.timeline.kept_up(per_pair(self)).is_some_and(|share| share < KEEPS_UP) {
            self.rate /= 2.0;
            if per_pair(self) < NEED {
                self.switch_off(OffReason::TooSlow, "frame generation cannot keep up at this size".into());
                return true;
            }
        }
        let over = |position: f64| position.ceil() as u64 + 2 <= self.timeline.newest;
        if self.request.is_some_and(|(position, _)| over(position)) {
            self.request = None;
        }
        if matches!(self.ready, Some(Ready::Frame(n)) if over(n as f64)) {
            self.ready = None;
        }
        if self.job.as_ref().is_some_and(|job| over(job.position)) {
            self.collect(true);
        }
        let Some(session) = &self.session else { return true };
        blit(fbo, (rect.0, rect.1), session.frame(self.timeline.newest).image.fbo, (0, 0), size);
        let wanted = pair && per_pair(self) >= if self.making { KEEP } else { NEED };
        if pair {
            if self.making {
                self.extra = extra_lateness(self.extra, frames.extra_lateness());
            } else if wanted {
                self.extra = None;
                frames.forget_lateness();
            }
            self.report(wanted, None);
        }
        !wanted
    }

    pub fn asked(&mut self, at: Instant) {
        if self.session.as_ref().is_some_and(|s| s.made) {
            let now = self.secs(at);
            if let Some(position) = self.timeline.asked(now, 1.0 / self.rate) {
                self.request = Some((position, now));
            }
        }
    }

    fn collect(&mut self, wait: bool) {
        let Some(reply) = self.job.as_ref().and(self.session.as_mut()).and_then(|s| s.fruc.reply(wait)) else { return };
        let Some(Job { position, stale }) = self.job.take() else { return };
        match reply {
            Ok(repeated) => {
                if repeated {
                    self.timeline.cut(position);
                    self.request = self.request.filter(|(next, _)| *next >= position.ceil());
                }
                if !stale {
                    self.ready = Some(Ready::Between);
                }
            }
            Err(e) if stale => self.fail(e),
            Err(e) => self.ready = Some(Ready::Failed(e)),
        }
    }

    pub fn ready(&mut self) -> bool {
        self.collect(false);
        if self.ready.is_some() || self.job.is_some() {
            return self.ready.is_some();
        }
        let (Some((position, at)), Some(session)) = (self.request.take(), &mut self.session) else { return false };
        self.timeline.started(position, at, 1.0 / self.rate);
        let instant = |secs: f64| self.epoch + Duration::from_secs_f64(secs.max(0.0));
        self.made = Made { asked: instant(at), moment: instant(self.timeline.moment(position)) };
        if position.fract() == 0.0 {
            self.ready = Some(Ready::Frame(position as u64));
            return true;
        }
        let _gpu = self.gpu.section();
        match session.interpolate(position) {
            Ok(()) => self.job = Some(Job { position, stale: false }),
            Err(e) => self.ready = Some(Ready::Failed(e)),
        }
        self.ready.is_some()
    }

    pub fn draw(&mut self, fbo: u32, rect: Rect) -> Option<Made> {
        let ready = self.ready.take()?;
        let session = self.session.as_ref().filter(|s| s.size == (rect.2, rect.3));
        if let Some(session) = session {
            let from = match &ready {
                Ready::Frame(n) => session.frame(*n),
                Ready::Between => &session.between,
                Ready::Failed(_) => session.frame(self.timeline.newest),
            };
            blit(from.image.fbo, (0, 0), fbo, (rect.0, rect.1), (rect.2, rect.3));
        }
        let drawn = session.map(|_| self.made);
        if let Ready::Failed(e) = ready {
            self.timeline.caught_up();
            self.fail(e);
        }
        drawn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lag_in_effect_stays_until_another_holds() {
        let mut lag = Lag::default();
        assert_eq!(lag.measured(0.0417), 0.0417, "the first at once");
        for off in [0.052, 0.032, 0.061, 0.040, 0.056, 0.027, 0.061, 0.034, 0.059, 0.044] {
            assert_eq!(lag.measured(off), 0.0417, "frames out of step after a resume");
        }
        let changes: Vec<f64> = (0..Lag::HELD + 2).map(|_| lag.measured(0.0333)).collect();
        assert_eq!(changes.iter().filter(|now| **now == 0.0417).count() as u32, Lag::HELD - 1);
        assert_eq!(changes.last(), Some(&0.0333), "another file, or a new speed");
    }

    #[test]
    fn frames_in_step_are_pairs_and_one_out_of_step_starts_again() {
        let mut pace = Pace::default();
        assert!(!pace.arrived(10.0), "one frame is no pair");
        assert_eq!(pace.phase(10.01), 1.0, "so it is shown itself");
        assert!(!pace.arrived(10.04), "nor are two: the gap between them may be anything");
        assert!(pace.arrived(10.08));
        assert!((pace.phase(10.09) - 0.25).abs() < 1e-9);
        assert_eq!(pace.phase(10.2), 1.0, "the next frame is late: the newest holds");
        assert!(pace.arrived(10.122));
        let phase = pace.phase(10.122 + 0.02);
        assert!(phase > 0.52 && phase < 0.55, "{phase}");
        assert!(!pace.arrived(10.9));
        assert!(!pace.arrived(10.94));
        assert!(pace.arrived(10.98));
        assert!(!pace.arrived(11.0));
        assert!(pace.arrived(11.02));
        assert!((pace.interval.unwrap() - 0.02).abs() < 1e-9);
        let mut at = 12.0;
        for gap in [0.066, 0.005, 0.085, 0.013, 0.067, 0.004] {
            at += gap;
            assert!(!pace.arrived(at), "{gap}");
        }
    }

    fn shown(target_fps: f64, hz: f64, cut_at: Option<f64>) -> Vec<f64> {
        let mut timeline = Timeline { newest: 2, ..Default::default() };
        for frame in -1..=1 {
            timeline.arrived(1.0 + frame as f64 / 24.0, 0.0, 0);
        }
        timeline.shown = 4.0;
        let mut positions = Vec::new();
        let mut now = 1.0 + 1.0 / 24.0;
        while now < 1.0 + 3.0 / 24.0 {
            if let Some(position) = timeline.asked(now, 1.0 / target_fps) {
                timeline.started(position, now, 1.0 / target_fps);
                let cut = cut_at.is_some_and(|cut| (cut - position).abs() < 0.01);
                if cut {
                    timeline.cut(position);
                }
                positions.push(if cut { position.floor() } else { (position * 100.0).round() / 100.0 });
            }
            now += 1.0 / hz;
        }
        positions
    }

    #[test]
    fn pictures_come_on_the_targets_grid_and_never_go_back() {
        assert_eq!(shown(60.0, 120.0, None), [4.2, 4.6, 5.0]);
        assert_eq!(shown(120.0, 120.0, None), [4.2, 4.4, 4.6, 4.8, 5.0]);
        assert_eq!(shown(120.0, 60.0, None), [4.4, 4.8, 5.0]);
    }

    fn share(rate: f64, hz: f64, watching: f64, nth: u64, refused: bool) -> Option<f64> {
        let (mut timeline, mut made) = (Timeline::default(), 0);
        let per_pair = rate / 24.0;
        for frame in 0..3 * WINDOW {
            let at = frame as f64 / 24.0;
            timeline.arrived(at, per_pair, made / nth);
            if let Some(share) = timeline.kept_up(per_pair) {
                return Some(share);
            }
            let mut now = at;
            while now < at + 1.0 / 24.0 {
                if now.fract() < watching {
                    if let Some(position) = timeline.asked(now, 1.0 / rate) {
                        made += 1;
                        timeline.started(position, now, 1.0 / rate);
                        if refused && frame % 2 == 0 && timeline.load.asked_now >= 3 && position.fract() > 0.0 {
                            timeline.cut(position);
                        }
                    }
                }
                now += 1.0 / hz;
            }
        }
        None
    }

    #[test]
    fn a_gpu_that_does_not_keep_up_is_found_out_and_a_host_that_asks_little_is_not() {
        assert!(share(120.0, 120.0, 1.0, 1, false).unwrap() > 0.9, "24 into 120, all made");
        assert!(share(120.0, 120.0, 1.0, 2, false).unwrap() < KEEPS_UP, "all made and every other replaced unread: 60 would be even");
        assert!(share(60.0, 144.0, 1.0, 1, false).unwrap() > 0.9, "a faster display than the target");
        assert_eq!(share(120.0, 60.0, 1.0, 1, false), None, "a 60 Hz display asks for no more than it gets");
        assert!(share(60.0, 144.0, 0.5, 1, false).unwrap() > KEEPS_UP);
        assert!(share(120.0, 240.0, 1.0, 1, true).unwrap() > 0.9, "pairs the library refuses are not judged");
    }

    #[test]
    fn a_frame_shown_as_it_is_has_nothing_from_before_it_shown_after() {
        let ask = |timeline: &mut Timeline, from: f64| (0..100).filter_map(|i| timeline.asked(from + i as f64 / 120.0, 1.0 / 120.0)).collect::<Vec<_>>();
        let mut timeline = Timeline::default();
        for at in [0.96, 1.0, 1.04] {
            timeline.arrived(at, 0.0, 0);
        }
        timeline.caught_up();
        assert!(ask(&mut timeline, 1.05).is_empty());
        assert_eq!(timeline.load.asked_now, 0, "which is not the GPU failing to keep up");
        for at in [3.0, 3.04] {
            timeline.arrived(at, 0.0, 0);
            timeline.caught_up();
            assert!(ask(&mut timeline, at).is_empty());
        }
        timeline.arrived(3.08, 0.0, 0);
        let after = ask(&mut timeline, 3.08);
        assert!(after.first().is_some_and(|first| *first > timeline.newest as f64 - 1.0) && after.is_sorted(), "{after:?}");
    }

    #[test]
    fn extra_lateness_is_applied_once_and_then_only_when_it_really_moved() {
        let (mut applied, mut changes) = (None, 0);
        for measured in [None, None, Some(0.0084), Some(0.0095), Some(0.0052), Some(0.0121), None, Some(0.0129), Some(0.0085)] {
            let next = extra_lateness(applied, measured);
            changes += (next != applied) as u32;
            applied = next;
        }
        assert_eq!((applied, changes), (Some(0.0085), 3));
    }

    #[test]
    fn a_cut_holds_the_earlier_frame_until_the_newest() {
        assert_eq!(shown(120.0, 120.0, Some(4.2)), [4.0, 5.0]);
        let mut timeline = Timeline { newest: 6, ..Default::default() };
        timeline.cut(4.2);
        assert!(!timeline.cut);
        for frame in 0..4 {
            timeline.arrived(2.0 + frame as f64 * 0.04, 0.0, 0);
        }
        assert!((timeline.moment(9.5) - 2.14).abs() < 1e-6 && (timeline.moment(8.5) - 2.10).abs() < 1e-6);
    }
}
