use std::collections::VecDeque;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::enhance::{DlssRequest, DlssShared, OffReason, SwitchedOff};
use crate::mpv::Jump;
use crate::render::Msg;
use crate::windows::dlss5::{self, Session, SessionControl, VideoHeader};

#[derive(Debug, PartialEq)]
pub(crate) enum Draw {
    Target,
    Input(u32, u32, u32),
    Ready,
    Wait,
}

const DEBOUNCE: Duration = Duration::from_millis(400);
const IN_FLIGHT: usize = 2;
const WINDOW: Duration = Duration::from_secs(3);
const KEEPS_UP: f64 = 0.75;
const UNCOUNTED: u32 = 24;
const PAUSE: Duration = Duration::from_millis(500);
const STUCK: Duration = Duration::from_secs(1);
const SEEK_POLL: Duration = Duration::from_millis(20);
const MEASURED: usize = 24;
const LASTING: usize = 12 * MEASURED;
const LAG_STEP: f64 = 0.015;

const HIDDEN_LIMIT: Duration = Duration::from_secs(30);

struct Surfaces {
    in_fbo: u32,
    in_tex: u32,
    in_size: (u32, u32),
    out_fbo: u32,
    out_tex: u32,
    out_size: (u32, u32),
}

impl Surfaces {
    fn new() -> Surfaces {
        Surfaces { in_fbo: 0, in_tex: 0, in_size: (0, 0), out_fbo: 0, out_tex: 0, out_size: (0, 0) }
    }

    fn ensure(fbo: &mut u32, tex: &mut u32, current: &mut (u32, u32), size: (u32, u32)) {
        if *current == size && *fbo != 0 {
            return;
        }
        unsafe {
            if *tex == 0 {
                gl::GenTextures(1, tex);
                gl::GenFramebuffers(1, fbo);
            }
            gl::BindTexture(gl::TEXTURE_2D, *tex);
            gl::TexImage2D(gl::TEXTURE_2D, 0, gl::RGBA8 as i32, size.0 as i32, size.1 as i32, 0, gl::RGBA, gl::UNSIGNED_BYTE, ptr::null());
            gl::TexParameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::LINEAR as i32);
            gl::TexParameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::LINEAR as i32);
            gl::BindFramebuffer(gl::FRAMEBUFFER, *fbo);
            gl::FramebufferTexture2D(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0, gl::TEXTURE_2D, *tex, 0);
            gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
        }
        *current = size;
    }

    fn input(&mut self, size: (u32, u32)) -> u32 {
        Surfaces::ensure(&mut self.in_fbo, &mut self.in_tex, &mut self.in_size, size);
        self.in_fbo
    }

    fn output(&mut self, size: (u32, u32)) -> u32 {
        Surfaces::ensure(&mut self.out_fbo, &mut self.out_tex, &mut self.out_size, size);
        self.out_fbo
    }
}

impl Drop for Surfaces {
    fn drop(&mut self) {
        unsafe {
            for fbo in [self.in_fbo, self.out_fbo] {
                if fbo != 0 {
                    gl::DeleteFramebuffers(1, &fbo);
                }
            }
            for tex in [self.in_tex, self.out_tex] {
                if tex != 0 {
                    gl::DeleteTextures(1, &tex);
                }
            }
        }
    }
}

#[derive(Default)]
struct PixelBuffer {
    id: u32,
    len: usize,
}

impl PixelBuffer {
    fn bind(&mut self, len: usize) {
        unsafe {
            if self.id == 0 { gl::GenBuffers(1, &mut self.id); }
            gl::BindBuffer(gl::PIXEL_PACK_BUFFER, self.id);
            if self.len != len {
                gl::BufferData(gl::PIXEL_PACK_BUFFER, len as isize, ptr::null(), gl::STREAM_READ);
                self.len = len;
            }
        }
    }

    fn read(&self, pixels: &mut Vec<u8>) -> Result<(), String> {
        unsafe {
            gl::BindBuffer(gl::PIXEL_PACK_BUFFER, self.id);
            let data = gl::MapBufferRange(gl::PIXEL_PACK_BUFFER, 0, self.len as isize, gl::MAP_READ_BIT);
            if data.is_null() {
                gl::BindBuffer(gl::PIXEL_PACK_BUFFER, 0);
                return Err("DLSS GPU readback could not be mapped".into());
            }
            pixels.clear();
            pixels.extend_from_slice(std::slice::from_raw_parts(data as *const u8, self.len));
            let ok = gl::UnmapBuffer(gl::PIXEL_PACK_BUFFER) == gl::TRUE;
            gl::BindBuffer(gl::PIXEL_PACK_BUFFER, 0);
            if ok { Ok(()) } else { Err("DLSS GPU readback was invalidated".into()) }
        }
    }
}

impl Drop for PixelBuffer {
    fn drop(&mut self) {
        if self.id != 0 { unsafe { gl::DeleteBuffers(1, &self.id) } }
    }
}

struct Capture {
    fence: gl::types::GLsync,
    serial: u64,
    started: Instant,
}

impl Capture {
    fn start(buffer: &mut PixelBuffer, fbo: u32, size: (u32, u32), serial: u64) -> Result<Self, String> {
        buffer.bind(size.0 as usize * size.1 as usize * 4);
        unsafe {
            gl::BindFramebuffer(gl::READ_FRAMEBUFFER, fbo);
            gl::PixelStorei(gl::PACK_ALIGNMENT, 4);
            gl::ReadPixels(0, 0, size.0 as i32, size.1 as i32, gl::RGBA, gl::UNSIGNED_BYTE, ptr::null_mut());
            let fence = gl::FenceSync(gl::SYNC_GPU_COMMANDS_COMPLETE, 0);
            gl::BindBuffer(gl::PIXEL_PACK_BUFFER, 0);
            gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
            gl::Flush();
            let capture = Self { fence, serial, started: Instant::now() };
            if fence.is_null() || gl::GetError() != gl::NO_ERROR {
                return Err("DLSS GPU readback could not be queued".into());
            }
            Ok(capture)
        }
    }

    fn poll(&self) -> Result<bool, String> {
        Self::finished(unsafe { gl::ClientWaitSync(self.fence, 0, 0) }, self.started.elapsed())
    }

    fn finished(fence: gl::types::GLenum, age: Duration) -> Result<bool, String> {
        match fence {
            gl::ALREADY_SIGNALED | gl::CONDITION_SATISFIED => Ok(true),
            gl::TIMEOUT_EXPIRED if age < STUCK => Ok(false),
            gl::TIMEOUT_EXPIRED => Err("DLSS GPU readback timed out".into()),
            _ => Err("DLSS GPU readback failed".into()),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if !self.fence.is_null() { unsafe { gl::DeleteSync(self.fence) } }
    }
}

struct InputFrame { serial: u64, pixels: Vec<u8> }

#[derive(Clone, Default)]
struct Mailbox(Arc<(Mutex<Slot>, std::sync::Condvar)>);

#[derive(Default)]
struct Slot {
    waiting: Option<InputFrame>,
    spare: Vec<u8>,
    closed: bool,
}

impl Mailbox {
    fn send(&self, frame: InputFrame) {
        let mut slot = self.0.0.lock().unwrap();
        if let Some(unread) = slot.waiting.replace(frame) { slot.spare = unread.pixels; }
        self.0.1.notify_one();
    }

    fn spare(&self) -> Vec<u8> { std::mem::take(&mut self.0.0.lock().unwrap().spare) }

    fn recycle(&self, pixels: Vec<u8>) { self.0.0.lock().unwrap().spare = pixels; }

    fn close(&self) {
        self.0.0.lock().unwrap().closed = true;
        self.0.1.notify_one();
    }

    fn recv(&self) -> Option<InputFrame> {
        let mut slot = self.0.0.lock().unwrap();
        loop {
            if slot.closed { return None; }
            if let Some(frame) = slot.waiting.take() { return Some(frame); }
            slot = self.0.1.wait(slot).unwrap();
        }
    }
}
enum WorkerEvent {
    Ready,
    Frame { serial: u64, pixels: Vec<u8> },
    Failed(String),
}

struct Worker {
    header: VideoHeader,
    input: Option<Mailbox>,
    events: mpsc::Receiver<WorkerEvent>,
    control: SessionControl,
    ready: bool,
    stopping: bool,
}

impl Worker {
    fn start(host: std::path::PathBuf, header: VideoHeader, wake: mpsc::Sender<Msg>) -> Result<Self, String> {
        let session_header = header.clone();
        let control = SessionControl::new();
        let child_control = control.clone();
        let input = Mailbox::default();
        let rx = input.clone();
        let (events, result) = mpsc::channel();
        std::thread::Builder::new().name("bp-dlss-worker".into()).spawn(move || {
            let run = || -> Result<(), String> {
                let mut session = Session::start_cancellable(&host, session_header, child_control.clone())?;
                session.warm_up()?;
                events.send(WorkerEvent::Ready).map_err(|_| "render thread closed")?;
                let _ = wake.send(Msg::Redraw);
                let motion = vec![0; session.input_bytes().1];
                while let Some(frame) = rx.recv() {
                    let mut pixels = vec![0; session.output_bytes()];
                    session.process(&frame.pixels, &motion, frame.serial as i64, true, &mut pixels)?;
                    rx.recycle(frame.pixels);
                    events.send(WorkerEvent::Frame { serial: frame.serial, pixels }).map_err(|_| "render thread closed")?;
                    let _ = wake.send(Msg::Redraw);
                }
                Ok(())
            };
            if let Err(error) = run() { let _ = events.send(WorkerEvent::Failed(error)); }
            child_control.cancel();
            child_control.wait_stopped();
            drop(events);
            let _ = wake.send(Msg::Redraw);
        }).map_err(|e| format!("starting DLSS thread: {e}"))?;
        Ok(Self { header, input: Some(input), events: result, control, ready: false, stopping: false })
    }

    fn cancel(&mut self) {
        self.stopping = true;
        if let Some(input) = self.input.take() { input.close(); }
        self.control.cancel();
    }
}

impl Drop for Worker {
    fn drop(&mut self) { self.cancel(); }
}

#[derive(Clone, Copy)]
struct Picture { serial: u64, came: Option<Instant> }

#[derive(Default)]
struct Flight {
    serial: u64,
    drawn: bool,
    came: Option<Instant>,
    waiting: Option<Picture>,
    out: VecDeque<Picture>,
}

impl Flight {
    fn due(&mut self, came: Option<Instant>) {
        (self.drawn, self.came) = (false, came);
    }

    fn drew(&mut self) {
        self.serial = self.serial.wrapping_add(1);
        self.drawn = true;
        self.waiting = Some(Picture { serial: self.serial, came: self.came.take() });
    }

    fn next(&mut self) -> Option<Picture> {
        let picture = if self.out.len() < IN_FLIGHT { self.waiting.take() } else { None };
        self.out.extend(picture);
        picture
    }

    fn complete(&mut self, serial: u64) -> Option<Picture> {
        let at = self.out.iter().position(|p| p.serial == serial)?;
        self.out.drain(..=at).last()
    }

    fn settled(&self) -> bool {
        self.drawn && self.waiting.is_none() && self.out.is_empty()
    }

    fn clear(&mut self) {
        *self = Flight { serial: self.serial, ..Default::default() };
    }
}

#[derive(Default)]
struct Pace {
    uncounted: u32,
    since: Option<Instant>,
    came: u32,
    shown: u32,
    delays: Vec<f64>,
}

impl Pace {
    fn counts(&mut self) -> bool {
        let counts = self.uncounted >= UNCOUNTED;
        if counts { self.came += 1 } else { self.uncounted += 1 }
        counts
    }

    fn judged(&mut self, at: Instant) -> Option<f64> {
        if self.came == 0 { self.since = Some(at); }
        if at.saturating_duration_since(self.since?) < WINDOW { return None; }
        self.since = Some(at);
        Some(std::mem::take(&mut self.shown) as f64 / std::mem::take(&mut self.came) as f64)
    }

    fn showed(&mut self, delay: f64, applied: f64) -> Option<f64> {
        self.shown += 1;
        self.delays.push(delay);
        if self.delays.len() % MEASURED != 0 { return None; }
        let median = |delays: &[f64]| {
            let mut delays = delays.to_vec();
            delays.sort_by(f64::total_cmp);
            delays[delays.len() / 2]
        };
        let off = |delay: f64| applied == 0.0 || (delay - applied).abs() > LAG_STEP;
        if !off(median(&self.delays[self.delays.len() - MEASURED..])) {
            self.delays.clear();
            return None;
        }
        if applied != 0.0 && self.delays.len() < LASTING { return None; }
        Some(median(&std::mem::take(&mut self.delays))).filter(|delay| off(*delay))
    }
}

pub(crate) struct DlssRender {
    shared: Arc<Mutex<DlssShared>>,
    wake: mpsc::Sender<Msg>,
    host: Result<std::path::PathBuf, String>,
    request: DlssRequest,
    changed_at: Instant,
    surfaces: Surfaces,
    worker: Option<Worker>,
    failure: Option<String>,
    switched_off: Option<SwitchedOff>,
    pixels: PixelBuffer,
    capture: Option<Capture>,
    flight: Flight,
    pace: Pace,
    picture_lag: Arc<AtomicU64>,
    lag: f64,
    jump: Arc<Mutex<Jump>>,
    jumped: Option<Instant>,
    sought: Option<Instant>,
    rushed: bool,
    last: Option<Instant>,
    owed: Option<Instant>,
    completed: Option<Vec<u8>>,
    unshown: bool,
    came: Option<Instant>,
    frame: Option<(u32, u32, u32)>,
    hidden: Option<Instant>,
    rested: bool,
    show: bool,
}

impl DlssRender {
    pub fn new(shared: Arc<Mutex<DlssShared>>, wake: mpsc::Sender<Msg>, picture_lag: Arc<AtomicU64>, jump: Arc<Mutex<Jump>>) -> Self {
        Self {
            shared, wake, host: dlss5::available(), request: DlssRequest::default(),
            changed_at: Instant::now(), surfaces: Surfaces::new(), worker: None,
            failure: None, switched_off: None, pixels: PixelBuffer::default(), capture: None, flight: Flight::default(), pace: Pace::default(),
            picture_lag, lag: 0.0, jump, jumped: None, sought: None, rushed: false, last: None, owed: None, completed: None, unshown: false, came: None, frame: None, hidden: None, rested: false, show: false,
        }
    }

    fn report(&self, factor: f64, reason: Option<String>) {
        let mut shared = self.shared.lock().unwrap();
        if shared.request == self.request {
            shared.factor = factor;
            shared.reason = reason;
            shared.switched_off = self.switched_off.clone().filter(|_| self.failure.is_some());
        }
    }

    fn cancel(&mut self) {
        if let Some(worker) = &mut self.worker { worker.cancel(); }
        self.give_up();
        (self.sought, self.rested, self.owed) = (None, false, None);
        self.set_lag(0.0);
    }

    fn give_up(&mut self) {
        self.clear();
        self.flight.clear();
        self.completed = None;
    }

    fn follow_jump(&mut self, came: Option<Instant>) {
        let jump = *self.jump.lock().unwrap();
        if jump.at != self.jumped {
            (self.jumped, self.sought) = (jump.at, Some(Instant::now()));
            self.rushed = self.completed.is_none() && !self.flight.out.is_empty();
            self.give_up();
        }
        if self.sought.is_none() { return; }
        self.sought = Some(Instant::now());
        if jump.over || came.is_some() && came > jump.at {
            self.sought = None;
            self.flight.clear();
            self.show |= self.rushed;
        }
    }

    fn clear(&mut self) {
        self.capture = None;
        self.unshown = false;
        self.pace = Pace::default();
        if !self.flight.settled() { self.flight.clear(); }
    }

    fn set_lag(&mut self, lag: f64) {
        if self.lag != lag {
            self.lag = lag;
            self.picture_lag.store(lag.to_bits(), Ordering::Relaxed);
        }
    }

    fn fail(&mut self, reason: String) {
        self.switch_off(Some(OffReason::Failed), reason);
    }

    fn switch_off(&mut self, why: Option<OffReason>, reason: String) {
        self.cancel();
        self.switched_off = why.map(|why| SwitchedOff::new("dlss", why, &reason));
        self.failure = Some(reason.clone());
        self.report(0.0, Some(reason));
    }

    pub fn new_frame(&mut self, at: Instant) {
        self.follow_jump(Some(at));
        if self.hidden.is_some() { self.give_up(); }
        if self.last.replace(at).is_some_and(|last| at.saturating_duration_since(last) > PAUSE) {
            self.pace = Pace::default();
        }
        self.flight.due(Some(at));
        if self.pace.judged(at).is_some_and(|share| share < KEEPS_UP) {
            self.switch_off(Some(OffReason::TooSlow), "DLSS cannot keep up with this video's frame rate; using Sharp. Turn DLSS off and on to retry".into());
        }
    }

    pub fn redrawn(&mut self) {
        self.flight.due(None);
    }

    pub fn resized(&mut self) {
        self.show = true;
    }

    pub fn suspend(&mut self) {
        self.cancel();
        self.request.enabled = false;
    }

    pub fn hide(&mut self) {
        self.hidden.get_or_insert_with(Instant::now);
        self.clear();
        (self.rested, self.owed) = (self.worker.is_some(), None);
        self.show = true;
    }

    pub fn poll(&mut self) {
        if self.hidden.is_some_and(|at| at.elapsed() >= HIDDEN_LIMIT || !self.shared.lock().unwrap().request.enabled) {
            self.cancel();
            self.report(0.0, None);
        }
        self.poll_worker();
    }

    pub fn has_worker(&self) -> bool { self.worker.is_some() }

    pub fn next_wake(&self, drawing: bool) -> Option<Duration> {
        if !drawing {
            let running = self.worker.as_ref().is_some_and(|w| !w.stopping);
            return self.hidden.filter(|_| running).map(|at| HIDDEN_LIMIT.saturating_sub(at.elapsed()));
        }
        if self.capture.is_some() {
            return Some(Duration::from_millis(2));
        }
        if let Some(looked) = self.sought.filter(|_| self.worker.as_ref().is_some_and(|w| w.ready && !w.stopping)) {
            return Some(SEEK_POLL.saturating_sub(looked.elapsed()));
        }
        if let Some(owed) = self.owed { return Some(STUCK.saturating_sub(owed.elapsed())); }
        if self.request.enabled && self.failure.is_none() && self.worker.is_none() {
            return Some(DEBOUNCE.saturating_sub(self.changed_at.elapsed()));
        }
        None
    }

    fn sizes(request: &DlssRequest) -> Result<((u32, u32), (u32, u32)), String> {
        request.options.validate()?;
        let (sw, sh) = request.source;
        let (tw, th) = request.output;
        if sw == 0 || sh == 0 || tw == 0 || th == 0 { return Err("waiting for the video and display size".into()); }
        let fit = (tw as f64 / sw as f64).min(th as f64 / sh as f64);
        let scale = (fit / request.options.factor).min(1.0);
        let scale = if request.options.input_height == 0 { scale } else {
            scale.min(request.options.input_height as f64 / sh as f64)
        };
        let input = dlss5::exact_input(((sw as f64 * scale) as u32, (sh as f64 * scale) as u32), request.options.factor);
        if input.0 < 64 || input.1 < 64 { return Err("display is too small for DLSS; using Sharp".into()); }
        let output = dlss5::output_size(input, request.options.factor)?;
        Ok((input, output))
    }

    fn poll_worker(&mut self) {
        loop {
            let Some(worker) = &mut self.worker else { break };
            match worker.events.try_recv() {
                Ok(_) if worker.stopping => {},
                Ok(WorkerEvent::Ready) => worker.ready = true,
                Ok(WorkerEvent::Frame { serial, pixels }) => {
                    if let Some(picture) = self.flight.complete(serial) {
                        (self.completed, self.unshown, self.came) = (Some(pixels), true, picture.came);
                        self.rested = false;
                    }
                    let more = self.flight.out.len() > self.capture.is_some() as usize;
                    self.owed = more.then(Instant::now);
                }
                Ok(WorkerEvent::Failed(error)) => { self.worker_failed(error); }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let unexpected = !worker.stopping;
                    self.worker = None;
                    if unexpected { self.worker_failed("DLSS worker stopped".into()); }
                    break;
                }
            }
        }
    }

    fn worker_failed(&mut self, error: String) {
        if !self.rested { return self.fail(error); }
        self.cancel();
        self.changed_at = Instant::now();
    }

    pub fn prepare(&mut self, target_w: u32, target_h: u32) -> Draw {
        self.frame = None;
        if self.hidden.take().is_some() && self.failure.take().is_some() { self.changed_at = Instant::now(); }
        let mut request = self.shared.lock().unwrap().request;
        request.output = (target_w, target_h);
        if request != self.request {
            self.request = request;
            self.changed_at = Instant::now();
            self.failure = None;
            self.show = true;
        }
        let show = std::mem::take(&mut self.show);
        if !request.enabled {
            self.cancel();
            self.poll_worker();
            return Draw::Target;
        }
        let header = Self::sizes(&request).and_then(|(input, _)| VideoHeader::live(input, &request.options));
        if self.worker.as_ref().is_some_and(|w| header.as_ref() != Ok(&w.header)) { self.cancel(); }
        self.poll_worker();
        if let Some(error) = &self.failure { self.report(0.0, Some(error.clone())); return Draw::Target; }
        let host = match &self.host {
            Ok(host) => host.clone(),
            Err(error) => { self.fail(error.clone()); return Draw::Target; }
        };
        let header = match header {
            Ok(header) => header,
            Err(error) => { self.switch_off(None, error); return Draw::Target; }
        };
        let (w, h) = header.input;
        if self.worker.is_none() && self.changed_at.elapsed() >= DEBOUNCE {
            match Worker::start(host, header, self.wake.clone()) {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => { self.fail(error); return Draw::Target; }
            }
        }
        if !self.worker.as_ref().is_some_and(|w| w.ready && !w.stopping) {
            self.report(0.0, Some("starting DLSS; using Sharp".into()));
            return Draw::Target;
        }
        self.follow_jump(None);
        if let Err(error) = self.advance() { self.fail(error); return Draw::Target; }
        if show && !self.flight.settled() {
            self.clear();
            let _ = self.wake.send(Msg::Redraw);
            self.unshown = self.completed.is_some();
            return if self.unshown { Draw::Ready } else { Draw::Target };
        }
        if !self.flight.drawn {
            let fbo = self.surfaces.input((w, h));
            self.frame = Some((fbo, w, h));
            return Draw::Input(fbo, w, h);
        }
        self.unshown |= self.flight.settled();
        if self.unshown { Draw::Ready } else { Draw::Wait }
    }

    fn advance(&mut self) -> Result<(), String> {
        if self.owed.is_some_and(|since| since.elapsed() >= STUCK) { return Err("DLSS stopped answering".into()); }
        if let Some(capture) = &self.capture {
            if !capture.poll()? { return Ok(()); }
            let input = self.worker.as_ref().and_then(|w| w.input.as_ref()).ok_or("DLSS worker queue unavailable")?;
            let mut pixels = input.spare();
            self.pixels.read(&mut pixels)?;
            input.send(InputFrame { serial: capture.serial, pixels });
            self.owed.get_or_insert_with(Instant::now);
            self.capture = None;
        }
        if self.sought.is_some() { return Ok(()); }
        if let Some(picture) = self.flight.next() {
            self.capture = Some(Capture::start(&mut self.pixels, self.surfaces.in_fbo, self.surfaces.in_size, picture.serial)?);
        }
        Ok(())
    }

    fn drew(&mut self) {
        self.flight.came = self.flight.came.filter(|_| self.pace.counts());
        self.flight.drew();
    }

    fn showed(&mut self) {
        self.unshown = false;
        let delay = self.came.take().map(|came| came.elapsed().as_secs_f64());
        if let Some(lag) = delay.and_then(|delay| self.pace.showed(delay, self.lag)) { self.set_lag(lag); }
    }

    pub fn process(&mut self, target: u32, target_w: u32, target_h: u32) -> bool {
        if self.frame.take().is_some() {
            self.drew();
            if let Err(error) = self.advance() {
                self.fail(error);
                let _ = self.wake.send(Msg::Redraw);
                return false;
            }
            if !self.unshown { return false; }
        }
        if let Some(pixels) = self.completed.as_ref().filter(|_| self.unshown) {
            let Some(worker) = &self.worker else { return true };
            let (w, h) = worker.header.output;
            let fbo = self.surfaces.output((w, h));
            unsafe {
                gl::BindBuffer(gl::PIXEL_UNPACK_BUFFER, 0);
                gl::BindTexture(gl::TEXTURE_2D, self.surfaces.out_tex);
                gl::PixelStorei(gl::UNPACK_ALIGNMENT, 4);
                gl::TexSubImage2D(gl::TEXTURE_2D, 0, 0, 0, w as i32, h as i32, gl::RGBA, gl::UNSIGNED_BYTE, pixels.as_ptr() as *const _);
                gl::BindTexture(gl::TEXTURE_2D, 0);
                gl::BindFramebuffer(gl::READ_FRAMEBUFFER, fbo);
                gl::BindFramebuffer(gl::DRAW_FRAMEBUFFER, target);
                gl::BlitFramebuffer(0, 0, w as i32, h as i32, 0, 0, target_w as i32, target_h as i32, gl::COLOR_BUFFER_BIT, gl::LINEAR);
                gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
            }
            self.showed();
            self.report(self.request.options.factor, None);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enhance::DlssOptions;

    fn request(source: (u32, u32), output: (u32, u32)) -> DlssRequest {
        DlssRequest { enabled: true, source, output, options: DlssOptions::default() }
    }

    #[test]
    fn auto_sizes_fit_the_display_without_pre_upscaling() {
        assert_eq!(DlssRender::sizes(&request((2560, 1440), (3840, 2160))).unwrap(), ((2560, 1440), (3840, 2160)));
        assert_eq!(DlssRender::sizes(&request((1920, 1080), (960, 540))).unwrap(), ((640, 360), (960, 540)));
        assert_eq!(DlssRender::sizes(&request((1280, 720), (3840, 2160))).unwrap(), ((1280, 720), (1920, 1080)));
        assert!(DlssRender::sizes(&request((1920, 1080), (32, 32))).is_err());
    }

    fn header(input: (u32, u32)) -> VideoHeader {
        VideoHeader::live(input, &DlssOptions::default()).unwrap()
    }

    fn running(render: &mut DlssRender, header: VideoHeader) -> mpsc::Sender<WorkerEvent> {
        let (events, rx) = mpsc::channel();
        render.worker = Some(Worker { header, input: Some(Mailbox::default()), events: rx, control: SessionControl::new(), ready: true, stopping: false });
        events
    }

    #[test]
    fn every_window_size_gets_an_input_the_worker_renders_exactly() {
        for source in [(1920, 1080), (1280, 720), (3840, 2160), (1080, 1920), (1440, 1080), (2560, 1080)] {
            for factor in [1.0, 1.5, 1.724, 2.0, 3.0] {
                for rows in 300..=2160 {
                    let mut r = request(source, (rows * 16 / 9, rows));
                    r.options.factor = factor;
                    let Ok((input, output)) = DlssRender::sizes(&r) else { continue };
                    assert_eq!(dlss5::render_size(output, factor), Some(input), "{source:?} into {:?} at {factor}", r.output);
                    let fit = (r.output.0 as f64 / source.0 as f64).min(r.output.1 as f64 / source.1 as f64);
                    let scale = (fit / factor).min(1.0);
                    for (side, full) in [(input.0, source.0 as f64 * scale), (input.1, source.1 as f64 * scale)] {
                        assert!(side as f64 <= full && full - (side as f64) < 6.0, "{side} of {full}");
                    }
                }
            }
        }
    }

    #[test]
    fn explicit_budget_and_portrait_fit_are_respected() {
        let mut r = request((2560, 1440), (3840, 2160));
        r.options.input_height = 720;
        assert_eq!(DlssRender::sizes(&r).unwrap(), ((1280, 720), (1920, 1080)));
        assert_eq!(DlssRender::sizes(&request((1080, 1920), (1080, 1920))).unwrap(), ((720, 1280), (1080, 1920)));
        let (_, output) = DlssRender::sizes(&request((1920, 1080), (1000, 1000))).unwrap();
        assert!(output.0 <= 1000 && output.1 < 600);
    }

    fn playing() -> (std::mem::ManuallyDrop<DlssRender>, mpsc::Sender<WorkerEvent>, mpsc::Receiver<Msg>) {
        let wanted = request((1280, 720), (2560, 1440));
        let (wake, wakes) = mpsc::channel();
        let mut render = DlssRender::new(Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() })), wake, Arc::default(), Arc::default());
        render.host = Ok(std::path::PathBuf::from("unused-test-host"));
        render.request = wanted;
        (render.surfaces.in_fbo, render.surfaces.in_size) = (1, (1280, 720));
        let events = running(&mut render, header((1280, 720)));
        (std::mem::ManuallyDrop::new(render), events, wakes)
    }

    fn came(render: &mut DlssRender, ago: Duration) -> u64 {
        render.new_frame(Instant::now() - ago);
        render.drew();
        render.flight.next();
        render.flight.serial
    }

    fn finish(events: &mpsc::Sender<WorkerEvent>, serial: u64) {
        events.send(WorkerEvent::Frame { serial, pixels: vec![serial as u8] }).unwrap();
    }

    fn shown(render: &mut DlssRender) -> Option<u8> {
        (render.prepare(2560, 1440) == Draw::Ready).then(|| {
            render.showed();
            render.completed.as_ref().unwrap()[0]
        })
    }

    #[test]
    fn a_late_picture_is_shown_and_none_out_of_order() {
        let (mut render, events, _wakes) = playing();
        let first = came(&mut render, Duration::ZERO);
        let second = came(&mut render, Duration::ZERO);
        assert_eq!(shown(&mut render), None, "the one before stays, not a plain picture");
        assert_eq!(render.prepare(2560, 1440), Draw::Wait);
        finish(&events, first);
        assert_eq!(shown(&mut render), Some(first as u8), "one newer was drawn since");
        assert_eq!(render.prepare(2560, 1440), Draw::Wait, "once, while the next is under way");
        finish(&events, second);
        finish(&events, first);
        assert_eq!(shown(&mut render), Some(second as u8));
        assert_eq!(render.completed, Some(vec![second as u8]), "one from before a shown one is dropped");
    }

    #[test]
    fn two_pictures_are_under_way_and_the_newest_waits() {
        let mut flight = Flight::default();
        for _ in 0..2 { flight.drew(); assert!(flight.next().is_some()); }
        for _ in 0..2 { flight.drew(); assert!(flight.next().is_none()); }
        assert_eq!(flight.complete(1).map(|p| p.serial), Some(1));
        assert_eq!(flight.next().map(|p| p.serial), Some(4), "the third was replaced by a newer one");
        assert_eq!(flight.complete(4).map(|p| p.serial), Some(4), "the second never came");
        assert!(flight.settled() && flight.complete(2).is_none());
    }

    fn play(render: &mut DlssRender, events: &mpsc::Sender<WorkerEvent>, from: Instant, fps: u32, secs: u32, answers: impl Fn(u32) -> bool) -> Option<f64> {
        for n in 0..fps * secs {
            render.new_frame(from + Duration::from_secs(1) * n / fps);
            if render.failure.is_some() { return Some(n as f64 / fps as f64); }
            render.drew();
            render.flight.next();
            if answers(n) {
                for _ in 0..2 {
                    for picture in &render.flight.out { finish(events, picture.serial); }
                    render.poll();
                    render.flight.next();
                }
                shown(render);
            }
        }
        None
    }

    #[test]
    fn one_hiccup_keeps_dlss_and_a_lasting_shortage_does_not() {
        let from = Instant::now() - Duration::from_secs(15);
        for fps in [24, 30, 60] {
            for start in (2 * fps..6 * fps).step_by(fps as usize / 4) {
                for ms in [300, 500] {
                    let (mut render, events, _wakes) = playing();
                    let over = play(&mut render, &events, from, fps, 12, |n| !(start..start + fps * ms / 1000).contains(&n));
                    assert_eq!(over, None, "{fps} fps, {ms} ms from picture {start}");
                }
                let (mut render, events, _wakes) = playing();
                let over = play(&mut render, &events, from, fps, 14, |n| n < start || n % 3 != 0);
                let after = over.expect("it never keeps up again") - start as f64 / fps as f64;
                assert!(after <= 2.0 * WINDOW.as_secs_f64() + 0.1, "{fps} fps from picture {start}: {after} s");
                assert!(render.failure.as_deref().is_some_and(|f| f.contains("cannot keep up")));
                assert_eq!(render.switched_off.as_ref().unwrap().why, OffReason::TooSlow);
            }
            let (mut render, events, _wakes) = playing();
            let over = play(&mut render, &events, from, fps, 14, |n| n % 3 != 0).expect("it never keeps up");
            assert!(over <= 4.1, "{fps} fps from the start: {over} s");
        }
    }

    #[test]
    fn the_delay_is_told_once_steady_and_taken_back() {
        let (mut render, events, _wakes) = playing();
        let mut told = Vec::new();
        for n in 0..4 * MEASURED {
            let serial = came(&mut render, Duration::from_millis(40 + (n % 3) as u64));
            finish(&events, serial);
            shown(&mut render);
            let lag = f64::from_bits(render.picture_lag.load(Ordering::Relaxed));
            if told.last() != Some(&lag) { told.push(lag); }
        }
        assert_eq!(told.len(), 2, "from none to one delay: {told:?}");
        assert!((0.040..0.046).contains(&told[1]), "{told:?}");
        render.request.enabled = false;
        render.shared.lock().unwrap().request.enabled = false;
        assert_eq!(render.prepare(2560, 1440), Draw::Target);
        assert_eq!(render.picture_lag.load(Ordering::Relaxed), 0);
        render.picture_lag.store(1, Ordering::Relaxed);
        render.prepare(2560, 1440);
        assert_eq!(render.picture_lag.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn the_delay_follows_a_lasting_change_only() {
        let told = |series: &[(usize, f64)]| {
            let (mut pace, mut lag, mut changes) = (Pace::default(), 0.0, 0);
            for (medians, ms) in series {
                for _ in 0..medians * MEASURED {
                    if let Some(new) = pace.showed(ms / 1000.0, lag) { (lag, changes) = (new, changes + 1); }
                }
            }
            (changes, (lag * 1000.0).round())
        };
        assert_eq!(told(&[(2, 41.5), (4, 29.7), (3, 43.1), (2, 31.6), (1, 42.4), (2, 32.2), (1, 40.3), (1, 32.3), (5, 48.1), (2, 38.7), (5, 31.8), (2, 39.7), (2, 31.2), (1, 42.7), (6, 28.8), (1, 22.4)]).0, 1);
        assert_eq!(told(&[(1, 45.3), (1, 36.0), (5, 27.6), (1, 44.4), (5, 28.0), (1, 36.0), (2, 49.2), (1, 41.1), (2, 25.9), (3, 36.2), (7, 43.0), (3, 29.4), (3, 23.1), (6, 29.6)]).0, 2);
        assert_eq!(told(&[(1, 58.3), (1, 43.8), (1, 86.0), (1, 76.9), (1, 138.1), (2, 49.5), (4, 112.4), (1, 144.7)]).0, 1);
        assert_eq!(told(&[(1, 33.4), (1, 39.6), (13, 31.0)]).0, 1);
        assert_eq!(told(&[(1, 40.0), (11, 70.0), (1, 40.0), (11, 70.0)]), (1, 40.0), "it came back each time");
        assert_eq!(told(&[(1, 40.0), (30, 70.0)]), (2, 70.0));
        assert_eq!(told(&[(1, 8.0), (30, 8.0)]), (1, 8.0), "a short one is told too");
    }

    #[test]
    fn the_first_pictures_after_a_start_a_seek_or_a_pause_do_not_count() {
        for after in ["start", "seek", "pause"] {
            let (mut render, events, _wakes) = playing();
            let mut at = Instant::now();
            if after != "start" {
                assert_eq!(play(&mut render, &events, at, 24, 2, |_| true), None);
                at += Duration::from_secs(2);
            }
            if after == "seek" { seek(&render, at - Duration::from_millis(1)); }
            if after == "pause" { at += 2 * PAUSE; }
            assert_eq!(play(&mut render, &events, at, 24, 5, |n| n >= UNCOUNTED), None, "{after}");
            assert!(render.pace.came < 2 * UNCOUNTED, "{after}: a window was judged");
        }
    }

    #[test]
    fn a_finished_copy_is_good_however_late_it_is_looked_at() {
        assert_eq!(Capture::finished(gl::ALREADY_SIGNALED, 2 * STUCK), Ok(true));
        assert_eq!(Capture::finished(gl::CONDITION_SATISFIED, STUCK), Ok(true));
        assert_eq!(Capture::finished(gl::TIMEOUT_EXPIRED, STUCK / 2), Ok(false));
        assert!(Capture::finished(gl::TIMEOUT_EXPIRED, STUCK).is_err());
        assert!(Capture::finished(gl::WAIT_FAILED, Duration::ZERO).is_err());
    }

    #[test]
    fn a_stuck_worker_gives_way_to_sharp_within_a_second() {
        let (mut render, _events, _wakes) = playing();
        came(&mut render, Duration::ZERO);
        render.owed = Some(Instant::now());
        assert_eq!(render.prepare(2560, 1440), Draw::Wait);
        assert!(render.next_wake(true).is_some_and(|d| d <= Duration::from_secs(1)), "paused, nothing else wakes the loop");
        render.owed = Instant::now().checked_sub(STUCK);
        assert_eq!(render.prepare(2560, 1440), Draw::Target);
        assert!(render.failure.as_deref().is_some_and(|f| f.contains("stopped answering")));
        assert!(render.worker.as_ref().is_some_and(|w| w.stopping));
    }

    #[test]
    fn a_picture_back_starts_the_wait_for_the_next() {
        let (mut render, events, _wakes) = playing();
        let first = came(&mut render, Duration::ZERO);
        let second = came(&mut render, Duration::ZERO);
        render.owed = Instant::now().checked_sub(STUCK);
        finish(&events, first);
        assert_eq!(shown(&mut render), Some(first as u8), "slow is for the share to judge");
        assert!(render.owed.is_some_and(|since| since.elapsed() < STUCK));
        finish(&events, second);
        render.poll();
        assert!(render.owed.is_none(), "an idle worker owes nothing");
    }

    fn seek(render: &DlssRender, at: Instant) {
        *render.jump.lock().unwrap() = Jump { at: Some(at), over: false };
    }

    #[test]
    fn after_a_seek_nothing_from_before_it_is_shown() {
        let (mut render, events, _wakes) = playing();
        let old = came(&mut render, Duration::ZERO);
        finish(&events, old);
        assert_eq!(shown(&mut render), Some(old as u8));
        for _ in 0..3 {
            let done = came(&mut render, Duration::ZERO);
            let under_way = came(&mut render, Duration::ZERO);
            finish(&events, done);
            render.poll();
            seek(&render, Instant::now());
            finish(&events, under_way);
            assert_eq!(shown(&mut render), None);
            render.drew();
            assert!(render.advance().is_ok() && render.capture.is_none());
            assert_eq!(render.prepare(2560, 1440), Draw::Wait);
            assert!(render.completed.is_none());
        }
        let before = render.jumped.unwrap() - Duration::from_millis(1);
        render.new_frame(before);
        assert!(render.sought.is_some());
        let after = came(&mut render, Duration::ZERO);
        assert!(render.sought.is_none());
        finish(&events, after);
        assert_eq!(shown(&mut render), Some(after as u8));
    }

    #[test]
    fn scrubbing_faster_than_dlss_shows_plain_pictures() {
        let (mut render, events, _wakes) = playing();
        let old = came(&mut render, Duration::ZERO);
        finish(&events, old);
        shown(&mut render);
        for n in 0..4 {
            seek(&render, Instant::now());
            assert_ne!(render.prepare(2560, 1440), Draw::Target, "never the picture before the seek");
            render.new_frame(Instant::now());
            let plain = render.prepare(2560, 1440) == Draw::Target;
            assert_eq!(plain, n > 0, "seek {n}");
            render.drew();
            render.flight.next();
        }
        let last = render.flight.serial;
        finish(&events, last);
        assert_eq!(shown(&mut render), Some(last as u8));
    }

    #[test]
    fn paused_a_seek_heard_of_after_its_picture_still_ends_on_it() {
        let (mut render, events, _wakes) = playing();
        let old = came(&mut render, Duration::ZERO);
        finish(&events, old);
        shown(&mut render);
        came(&mut render, Duration::from_millis(5));
        seek(&render, Instant::now());
        assert_eq!(shown(&mut render), None);
        render.drew();
        assert_eq!(render.prepare(2560, 1440), Draw::Wait, "it may be from before the seek");
        render.sought = Instant::now().checked_sub(SEEK_POLL);
        assert_eq!(render.next_wake(true), Some(Duration::ZERO));
        assert_eq!(render.prepare(2560, 1440), Draw::Wait);
        assert!(render.next_wake(true).is_some_and(|d| !d.is_zero() && d <= SEEK_POLL), "looked at again later");
        render.jump.lock().unwrap().over = true;
        assert!(matches!(render.prepare(2560, 1440), Draw::Input(..)), "the current picture is drawn again");
        render.drew();
        render.flight.next();
        let current = render.flight.serial;
        finish(&events, current);
        assert_eq!(shown(&mut render), Some(current as u8));
    }

    #[test]
    fn new_slots_get_the_last_reconstruction_and_what_is_under_way_is_given_up() {
        let (mut render, events, wakes) = playing();
        let first = came(&mut render, Duration::ZERO);
        finish(&events, first);
        assert_eq!(shown(&mut render), Some(first as u8));
        let second = came(&mut render, Duration::ZERO);
        render.resized();
        assert_eq!(shown(&mut render), Some(first as u8), "no plain picture in between");
        assert!(matches!(wakes.try_recv(), Ok(Msg::Redraw)), "the current picture is captured next");
        assert!(!render.flight.drawn);
        finish(&events, second);
        render.poll();
        assert_eq!(render.completed, Some(vec![first as u8]));
    }

    #[test]
    fn paused_it_ends_on_the_current_picture() {
        let (mut render, events, _wakes) = playing();
        let [first, second, third] = [(); 3].map(|_| came(&mut render, Duration::ZERO));
        finish(&events, first);
        render.poll();
        assert_eq!(render.flight.next().map(|p| p.serial), Some(third));
        assert_eq!(shown(&mut render), Some(first as u8));
        finish(&events, second);
        assert_eq!(shown(&mut render), Some(second as u8));
        finish(&events, third);
        assert_eq!(shown(&mut render), Some(third as u8));
        assert_eq!(shown(&mut render), Some(third as u8), "a redraw for the frame tap gets it again");
    }

    #[test]
    fn a_worker_that_died_behind_a_hidden_window_is_replaced_once() {
        let (mut render, events, _wakes) = playing();
        render.hide();
        assert_eq!(render.prepare(2560, 1440), Draw::Target);
        came(&mut render, Duration::ZERO);
        events.send(WorkerEvent::Failed("the pipe has been ended".into())).unwrap();
        drop(events);
        assert_eq!(render.prepare(2560, 1440), Draw::Target);
        assert!(render.failure.is_none() && render.worker.is_none());
        assert!(render.next_wake(true).is_some(), "another is started");
        let events = running(&mut render, header((1280, 720)));
        events.send(WorkerEvent::Failed("the pipe has been ended".into())).unwrap();
        render.poll();
        assert!(render.failure.is_some());
    }

    #[test]
    fn turned_off_behind_a_hidden_window_the_worker_goes_at_once() {
        let (mut render, _events, _wakes) = playing();
        render.hide();
        render.poll();
        assert!(render.worker.as_ref().is_some_and(|w| !w.stopping));
        render.shared.lock().unwrap().request.enabled = false;
        render.poll();
        assert!(render.worker.as_ref().is_some_and(|w| w.stopping));
    }

    #[test]
    fn mailbox_keeps_only_the_newest_frame() {
        let mailbox = Mailbox::default();
        mailbox.send(InputFrame { serial: 1, pixels: vec![] });
        mailbox.send(InputFrame { serial: 2, pixels: vec![] });
        assert_eq!(mailbox.recv().map(|f| f.serial), Some(2));
        mailbox.send(InputFrame { serial: 3, pixels: vec![3] });
        mailbox.send(InputFrame { serial: 4, pixels: vec![4] });
        assert_eq!(mailbox.spare(), [3], "the buffer of an unread frame is used again");
        mailbox.close();
        assert!(mailbox.recv().is_none());
    }

    #[test]
    fn paused_debounce_has_a_deadline_and_failure_does_not_retry() {
        let (tx, _) = mpsc::channel();
        let shared = Arc::new(Mutex::new(DlssShared::default()));
        let mut render = DlssRender::new(shared, tx, Arc::default(), Arc::default());
        render.request = request((1920, 1080), (1280, 720));
        assert!(render.next_wake(true).is_some_and(|d| d <= DEBOUNCE));
        render.changed_at = Instant::now() - DEBOUNCE;
        assert_eq!(render.next_wake(true), Some(Duration::ZERO));
        render.fail("unsupported model".into());
        assert_eq!(render.next_wake(true), None);
        render.request.enabled = false;
        render.failure = None;
        assert_eq!(render.next_wake(true), None);
    }

    #[test]
    fn a_failed_start_stays_latched_until_the_request_changes() {
        let wanted = request((1920, 1080), (1280, 720));
        let shared = Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() }));
        let (wake, _) = mpsc::channel();
        let mut render = DlssRender::new(shared.clone(), wake, Arc::default(), Arc::default());
        render.host = Ok(std::path::PathBuf::from("unused-test-host"));
        render.request = wanted;
        render.changed_at = Instant::now() - DEBOUNCE;
        let (events, rx) = mpsc::channel();
        events.send(WorkerEvent::Failed("unsupported model".into())).unwrap();
        drop(events);
        render.worker = Some(Worker {
            header: header((852, 480)),
            input: None, events: rx, control: SessionControl::new(), ready: false, stopping: false,
        });
        for _ in 0..100 {
            assert_eq!(render.prepare(1280, 720), Draw::Target);
            assert!(render.worker.is_none(), "a failed request must not respawn");
            assert_eq!(render.next_wake(true), None);
        }
        assert_eq!(shared.lock().unwrap().reason.as_deref(), Some("unsupported model"));
        let told = shared.lock().unwrap().switched_off.clone().unwrap();
        assert_eq!((told.why, told.detail.as_str()), (OffReason::Failed, "unsupported model"));
        *shared.lock().unwrap() = DlssShared { request: wanted, ..Default::default() };
        assert_eq!(render.prepare(1280, 720), Draw::Target);
        assert_eq!(shared.lock().unwrap().switched_off, Some(told), "the same switch off");
        shared.lock().unwrap().request.options.input_height = 480;
        assert_eq!(render.prepare(1280, 720), Draw::Target);
        assert!(render.failure.is_none());
        assert!(render.next_wake(true).is_some(), "changed settings must schedule paused startup");
    }

    #[test]
    fn the_worker_is_kept_until_something_it_was_started_with_changes() {
        let wanted = request((1280, 720), (2560, 1440));
        let shared = Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() }));
        let (wake, _wakes) = mpsc::channel();
        let mut render = DlssRender::new(shared.clone(), wake, Arc::default(), Arc::default());
        render.host = Ok(std::path::PathBuf::from("unused-test-host"));
        let events = running(&mut render, header((1280, 720)));
        assert_eq!(render.prepare(2560, 1440), Draw::Target, "a changed request shows the plain picture meanwhile");
        let serial = came(&mut render, Duration::ZERO);
        assert_eq!(render.prepare(2560, 1440), Draw::Wait);
        finish(&events, serial);
        assert_eq!(render.prepare(2560, 1440), Draw::Ready);
        assert_eq!(render.prepare(1920, 1080), Draw::Ready, "a resize fits the same result again");
        {
            let options = &mut shared.lock().unwrap().request.options;
            options.rate = crate::enhance::DlssRate::Source;
            options.guide = crate::enhance::GuideQuality::Quality;
            options.buffer_seconds = 12.0;
        }
        assert_eq!(render.prepare(1920, 1080), Draw::Ready, "options that never reach the worker");
        assert!(render.worker.as_ref().is_some_and(|w| !w.stopping));
        shared.lock().unwrap().request.options.intensity = 0.5;
        assert_eq!(render.prepare(1920, 1080), Draw::Target);
        assert!(render.worker.as_ref().is_some_and(|w| w.stopping));
    }

    #[test]
    fn a_hidden_window_keeps_the_worker_for_a_while() {
        let wanted = request((1280, 720), (2560, 1440));
        let shared = Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() }));
        let (wake, _wakes) = mpsc::channel();
        let mut render = DlssRender::new(shared, wake, Arc::default(), Arc::default());
        render.host = Ok(std::path::PathBuf::from("unused-test-host"));
        let _events = running(&mut render, header((1280, 720)));
        assert_eq!(render.next_wake(false), None, "between files nothing is hidden");
        render.hide();
        assert!(render.next_wake(false).is_some_and(|d| d <= HIDDEN_LIMIT && d > HIDDEN_LIMIT / 2));
        render.poll();
        assert_eq!(render.prepare(2560, 1440), Draw::Target, "shown again: a picture at once");
        render.hidden = Instant::now().checked_sub(HIDDEN_LIMIT);
        render.poll();
        assert!(render.worker.as_ref().is_some_and(|w| w.stopping));
        assert_eq!(render.next_wake(false), None);
    }

    #[test]
    fn a_size_with_nothing_for_dlss_to_do_is_not_told_as_switched_off() {
        for size in [(0, 0), (64, 36)] {
            let wanted = request((1280, 720), size);
            let shared = Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() }));
            let (wake, _) = mpsc::channel();
            let mut render = DlssRender::new(shared.clone(), wake, Arc::default(), Arc::default());
            render.host = Ok(std::path::PathBuf::from("unused-test-host"));
            assert_eq!(render.prepare(size.0, size.1), Draw::Target);
            let shared = shared.lock().unwrap();
            assert!(shared.reason.is_some());
            assert_eq!(shared.switched_off, None);
        }
    }

    #[test]
    fn showing_the_window_again_retries_a_failure_once() {
        let wanted = request((1280, 720), (2560, 1440));
        let shared = Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() }));
        let (wake, _wakes) = mpsc::channel();
        let mut render = DlssRender::new(shared.clone(), wake, Arc::default(), Arc::default());
        render.host = Ok(std::path::PathBuf::from("unused-test-host"));
        render.request = wanted;
        render.fail("DLSS cannot keep up".into());
        render.hide();
        shared.lock().unwrap().request.enabled = false;
        shared.lock().unwrap().request.enabled = true;
        assert_eq!(render.prepare(2560, 1440), Draw::Target);
        assert!(render.failure.is_none());
        assert!(render.next_wake(true).is_some_and(|d| d > Duration::ZERO), "the retry is debounced");
        assert_eq!(shared.lock().unwrap().switched_off, None, "on again until it fails again");
        render.fail("DLSS cannot keep up".into());
        for _ in 0..10 { assert_eq!(render.prepare(2560, 1440), Draw::Target); }
        assert!(render.failure.is_some() && render.worker.is_none(), "one try per show");
    }

    #[test]
    fn a_result_from_before_a_plain_draw_is_never_shown() {
        for hidden in [false, true] {
            let wanted = request((1280, 720), (2560, 1440));
            let (wake, wakes) = mpsc::channel();
            let mut render = DlssRender::new(Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() })), wake, Arc::default(), Arc::default());
            render.host = Ok(std::path::PathBuf::from("unused-test-host"));
            render.request = wanted;
            let events = running(&mut render, header((1280, 720)));
            let old = came(&mut render, Duration::ZERO);
            let size = if hidden { render.hide(); (2560, 1440) } else { (1920, 1080) };
            assert_eq!(render.prepare(size.0, size.1), Draw::Target);
            assert!(matches!(wakes.try_recv(), Ok(Msg::Redraw)), "the picture is captured next");
            render.drew();
            render.flight.next();
            finish(&events, old);
            assert_eq!(render.prepare(size.0, size.1), Draw::Wait, "hidden: {hidden}");
        }
    }

    #[test]
    fn a_picture_mpv_redraws_is_reconstructed_again() {
        let (mut render, events, _wakes) = playing();
        let first = came(&mut render, Duration::ZERO);
        finish(&events, first);
        assert_eq!(shown(&mut render), Some(first as u8));
        let counted = render.pace.came;
        render.redrawn();
        assert!(!render.flight.drawn);
        render.drew();
        assert_eq!(render.pace.came, counted, "only a new picture can be late");
        assert!(render.flight.next().is_some() && !render.flight.settled());
    }

    #[test]
    fn changing_settings_waits_for_the_old_worker_to_exit() {
        let wanted = request((1920, 1080), (1280, 720));
        let shared = Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() }));
        let (wake, _) = mpsc::channel();
        let mut render = DlssRender::new(shared, wake, Arc::default(), Arc::default());
        render.host = Ok(std::path::PathBuf::from("unused-test-host"));
        let (events, rx) = mpsc::channel();
        render.worker = Some(Worker {
            header: header((1280, 720)),
            input: Some(Mailbox::default()), events: rx, control: SessionControl::new(), ready: false, stopping: false,
        });
        assert_eq!(render.prepare(1280, 720), Draw::Target);
        render.changed_at = Instant::now() - DEBOUNCE;
        events.send(WorkerEvent::Ready).unwrap();
        assert_eq!(render.prepare(1280, 720), Draw::Target);
        assert!(render.worker.as_ref().is_some_and(|worker| worker.stopping && !worker.ready));
        assert_eq!(render.next_wake(true), None, "worker exit wakes cleanup without repeatedly redrawing fallback frames");
        drop(events);
        render.poll();
        assert!(render.worker.is_none(), "replacement is permitted only after the old thread exits");
    }
}
