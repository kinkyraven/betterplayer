use std::ptr;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::enhance::{DlssRequest, DlssShared};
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
const BEHIND_LIMIT: Duration = Duration::from_secs(1);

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
        if self.started.elapsed() >= Duration::from_secs(2) {
            return Err("DLSS GPU readback timed out".into());
        }
        unsafe {
            match gl::ClientWaitSync(self.fence, 0, 0) {
                gl::TIMEOUT_EXPIRED => Ok(false),
                gl::ALREADY_SIGNALED | gl::CONDITION_SATISFIED => Ok(true),
                _ => Err("DLSS GPU readback failed".into()),
            }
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

#[derive(Default)]
struct Flight {
    serial: u64,
    pending: Option<u64>,
    completed: Option<u64>,
}

impl Flight {
    fn advance(&mut self) -> bool {
        self.serial = self.serial.wrapping_add(1);
        self.completed = None;
        self.pending.take().is_some()
    }
    fn complete(&mut self, serial: u64) -> bool {
        if self.pending != Some(serial) || self.serial != serial { return false; }
        self.pending = None;
        self.completed = Some(serial);
        true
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
    pixels: PixelBuffer,
    capture: Option<Capture>,
    flight: Flight,
    behind_since: Option<Instant>,
    completed: Option<Vec<u8>>,
    frame: Option<(u32, u32, u32)>,
    hidden: Option<Instant>,
    show: bool,
}

impl DlssRender {
    pub fn new(shared: Arc<Mutex<DlssShared>>, wake: mpsc::Sender<Msg>) -> Self {
        Self {
            shared, wake, host: dlss5::available(), request: DlssRequest::default(),
            changed_at: Instant::now(), surfaces: Surfaces::new(), worker: None,
            failure: None, pixels: PixelBuffer::default(), capture: None, flight: Flight::default(), behind_since: None,
            completed: None, frame: None, hidden: None, show: false,
        }
    }

    fn report(&self, factor: f64, reason: Option<String>) {
        let mut shared = self.shared.lock().unwrap();
        if shared.request == self.request {
            shared.factor = factor;
            shared.reason = reason;
        }
    }

    fn cancel(&mut self) {
        if let Some(worker) = &mut self.worker { worker.cancel(); }
        self.capture = None;
        self.flight.pending = None;
        self.flight.completed = None;
        self.behind_since = None;
        self.completed = None;
    }

    fn fail(&mut self, reason: String) {
        self.cancel();
        self.failure = Some(reason.clone());
        self.report(0.0, Some(reason));
    }

    pub fn new_frame(&mut self) {
        if self.flight.advance() {
            self.capture = None;
            let since = *self.behind_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= BEHIND_LIMIT {
                self.fail("DLSS cannot keep up with this video's frame rate; using Sharp. Turn DLSS off and on to retry".into());
            }
        }
        self.completed = None;
    }

    pub fn redrawn(&mut self) {
        self.flight.advance();
        self.capture = None;
        self.completed = None;
    }

    pub fn suspend(&mut self) {
        self.cancel();
        self.request.enabled = false;
    }

    pub fn hide(&mut self) {
        self.hidden.get_or_insert_with(Instant::now);
        self.capture = None;
        self.flight.pending = None;
        self.behind_since = None;
        self.show = true;
    }

    pub fn poll(&mut self) {
        if self.hidden.is_some_and(|at| at.elapsed() >= HIDDEN_LIMIT) {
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
                    if self.flight.complete(serial) {
                        self.completed = Some(pixels);
                        self.behind_since = None;
                    }
                }
                Ok(WorkerEvent::Failed(error)) => { self.fail(error); }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let unexpected = !worker.stopping;
                    self.worker = None;
                    if unexpected { self.fail("DLSS worker stopped; using Sharp".into()); }
                    break;
                }
            }
        }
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
            Err(error) => { self.fail(error); return Draw::Target; }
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
        if let Err(error) = self.send_captured() { self.fail(error); return Draw::Target; }
        if self.completed.is_some() { return Draw::Ready; }
        if show {
            self.redrawn();
            let _ = self.wake.send(Msg::Redraw);
            return Draw::Target;
        }
        if self.flight.pending.is_some() { return Draw::Wait; }
        let fbo = self.surfaces.input((w, h));
        self.frame = Some((fbo, w, h));
        Draw::Input(fbo, w, h)
    }

    fn send_captured(&mut self) -> Result<(), String> {
        let Some(capture) = &self.capture else { return Ok(()) };
        if !capture.poll()? { return Ok(()); }
        let input = self.worker.as_ref().and_then(|w| w.input.as_ref()).ok_or("DLSS worker queue unavailable; using Sharp")?;
        let mut pixels = input.spare();
        self.pixels.read(&mut pixels)?;
        input.send(InputFrame { serial: capture.serial, pixels });
        self.capture = None;
        Ok(())
    }

    pub fn process(&mut self, target: u32, target_w: u32, target_h: u32) -> bool {
        if let Some((fbo, w, h)) = self.frame.take() {
            match Capture::start(&mut self.pixels, fbo, (w, h), self.flight.serial) {
                Ok(capture) => {
                    self.capture = Some(capture);
                    self.flight.pending = Some(self.flight.serial);
                    return false;
                }
                Err(error) => {
                    self.fail(error);
                    let _ = self.wake.send(Msg::Redraw);
                    return false;
                }
            }
        }
        if let Some(pixels) = &self.completed {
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

    #[test]
    fn newer_frames_reject_pending_and_completed_reconstructions() {
        let mut flight = Flight::default();
        flight.pending = Some(0);
        assert!(flight.advance(), "an over-budget frame requires fallback");
        assert!(!flight.complete(0), "late output must never be displayed");
        flight.pending = Some(1);
        assert!(flight.complete(1));
        assert_eq!(flight.completed, Some(1));
        assert!(!flight.advance(), "finished work does not stall the next frame");
        assert_eq!(flight.completed, None);
    }

    #[test]
    fn late_frames_fall_back_only_after_the_behind_limit() {
        let (wake, _) = mpsc::channel();
        let mut render = DlssRender::new(Arc::new(Mutex::new(DlssShared::default())), wake);
        let (events, rx) = mpsc::channel();
        render.worker = Some(Worker {
            header: header((1280, 720)),
            input: Some(Mailbox::default()), events: rx, control: SessionControl::new(), ready: true, stopping: false,
        });
        render.flight.pending = Some(render.flight.serial);
        render.new_frame();
        assert!(render.failure.is_none(), "a GPU clocking up after a pause misses a few frames");
        render.flight.pending = Some(render.flight.serial);
        events.send(WorkerEvent::Frame { serial: render.flight.serial, pixels: vec![] }).unwrap();
        render.poll();
        assert!(render.behind_since.is_none(), "an on-time frame ends the run");
        render.flight.pending = Some(render.flight.serial);
        render.new_frame();
        render.behind_since = Some(Instant::now() - BEHIND_LIMIT);
        render.flight.pending = Some(render.flight.serial);
        render.new_frame();
        assert!(render.failure.as_deref().is_some_and(|f| f.contains("cannot keep up")));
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
        let mut render = DlssRender::new(shared, tx);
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
        let mut render = DlssRender::new(shared.clone(), wake);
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
        let mut render = DlssRender::new(shared.clone(), wake);
        render.host = Ok(std::path::PathBuf::from("unused-test-host"));
        let events = running(&mut render, header((1280, 720)));
        assert_eq!(render.prepare(2560, 1440), Draw::Target, "a changed request shows the plain picture meanwhile");
        let serial = render.flight.serial;
        render.flight.pending = Some(serial);
        assert_eq!(render.prepare(2560, 1440), Draw::Wait);
        events.send(WorkerEvent::Frame { serial, pixels: vec![] }).unwrap();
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
        let mut render = DlssRender::new(shared, wake);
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
    fn showing_the_window_again_retries_a_failure_once() {
        let wanted = request((1280, 720), (2560, 1440));
        let shared = Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() }));
        let (wake, _wakes) = mpsc::channel();
        let mut render = DlssRender::new(shared.clone(), wake);
        render.host = Ok(std::path::PathBuf::from("unused-test-host"));
        render.request = wanted;
        render.fail("DLSS cannot keep up".into());
        render.hide();
        shared.lock().unwrap().request.enabled = false;
        shared.lock().unwrap().request.enabled = true;
        assert_eq!(render.prepare(2560, 1440), Draw::Target);
        assert!(render.failure.is_none());
        assert!(render.next_wake(true).is_some_and(|d| d > Duration::ZERO), "the retry is debounced");
        render.fail("DLSS cannot keep up".into());
        for _ in 0..10 { assert_eq!(render.prepare(2560, 1440), Draw::Target); }
        assert!(render.failure.is_some() && render.worker.is_none(), "one try per show");
    }

    #[test]
    fn a_result_from_before_a_plain_draw_is_never_shown() {
        for hidden in [false, true] {
            let wanted = request((1280, 720), (2560, 1440));
            let (wake, wakes) = mpsc::channel();
            let mut render = DlssRender::new(Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() })), wake);
            render.host = Ok(std::path::PathBuf::from("unused-test-host"));
            render.request = wanted;
            let events = running(&mut render, header((1280, 720)));
            let old = render.flight.serial;
            render.flight.pending = Some(old);
            let size = if hidden { render.hide(); (2560, 1440) } else { (1920, 1080) };
            assert_eq!(render.prepare(size.0, size.1), Draw::Target);
            assert!(matches!(wakes.try_recv(), Ok(Msg::Redraw)), "the picture is captured next");
            render.flight.pending = Some(render.flight.serial);
            events.send(WorkerEvent::Frame { serial: old, pixels: vec![] }).unwrap();
            assert_eq!(render.prepare(size.0, size.1), Draw::Wait, "hidden: {hidden}");
        }
    }

    #[test]
    fn a_picture_mpv_redraws_is_reconstructed_again() {
        let (wake, _) = mpsc::channel();
        let mut render = DlssRender::new(Arc::default(), wake);
        render.flight.pending = Some(0);
        assert!(render.flight.complete(0));
        render.completed = Some(vec![]);
        render.redrawn();
        assert!(render.completed.is_none() && render.flight.pending.is_none());
        assert!(render.behind_since.is_none(), "only a new picture can be late");
    }

    #[test]
    fn changing_settings_waits_for_the_old_worker_to_exit() {
        let wanted = request((1920, 1080), (1280, 720));
        let shared = Arc::new(Mutex::new(DlssShared { request: wanted, ..Default::default() }));
        let (wake, _) = mpsc::channel();
        let mut render = DlssRender::new(shared, wake);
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
