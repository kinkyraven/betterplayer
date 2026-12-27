use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::frames::{Frames, Made, Slots, frame_len};
use crate::gl_context::{GlContext, Gpu};
use crate::mpv::*;
use crate::startup::{Starting, Startup};
use crate::stats::RenderStats;
use crate::vr::{Headset, VrStatus, VrView};
use crate::SharedSlots;
#[cfg(windows)]
use crate::windows::dlss::Draw;

#[derive(Clone, Copy, Debug)]
pub struct RenderConfig {
    pub bgra: bool,
    pub async_readback: bool,
    pub stamp: bool,
}

pub enum Msg {
    Update(Instant),
    Redraw,
    Resize(u32, u32, Slots, Option<Half>, Arc<ResizeReply>),
    Presenting(bool),
    PictureBack,
    Wanted(Instant),
    #[cfg(windows)]
    Made,
    VrStart(Sender<Result<(), String>>),
    VrStop(Sender<Result<(), String>>),
    VrEnded,
    VrView(VrView),
    VrRecentre { keep_recline: bool },
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Half {
    Left,
    Right,
    Top,
    Bottom,
}

impl Half {
    pub fn layout(half: Option<Half>, w: u32, h: u32) -> ((u32, u32), (u32, u32)) {
        match half {
            None => ((w, h), (0, 0)),
            Some(Half::Left) => ((w * 2, h), (0, 0)),
            Some(Half::Right) => ((w * 2, h), (w, 0)),
            Some(Half::Top) => ((w, h * 2), (0, 0)),
            Some(Half::Bottom) => ((w, h * 2), (0, h)),
        }
    }
}

#[derive(Default)]
pub struct ResizeReply {
    result: Mutex<Option<Result<SharedSlots, String>>>,
    ready: Condvar,
}

impl ResizeReply {
    pub fn wait(&self, timeout: Duration) -> Result<SharedSlots, String> {
        let result = self.result.lock().unwrap();
        let (mut result, _) = self.ready.wait_timeout_while(result, timeout, |r| r.is_none()).unwrap();
        result.get_or_insert_with(|| Err("resize timed out".into())).clone()
    }

    fn finish(&self, apply: impl FnOnce() -> Result<SharedSlots, String>) -> bool {
        let mut result = self.result.lock().unwrap();
        if result.is_some() { return false; }
        let applied = apply();
        let ok = applied.is_ok();
        *result = Some(applied);
        self.ready.notify_one();
        ok
    }
}

const POLL: Duration = Duration::from_micros(500);
const WAIT_NS: u64 = 200_000_000;

fn wait_for_gpu(mut poll: impl FnMut() -> u32, timeout: Duration) -> u32 {
    let deadline = Instant::now() + timeout;
    loop {
        let result = poll();
        if result != gl::TIMEOUT_EXPIRED { return result; }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return result; }
        thread::sleep(POLL.min(remaining));
    }
}

#[derive(Default)]
struct FeedPace {
    last: Option<i64>,
    held: Option<(i64, Instant)>,
}

impl FeedPace {
    const PERIOD: Duration = Duration::from_micros(1_000_000 / 30);
    const SLACK_US: i64 = 2_000;

    fn display_us(target_time: i64, now_us: i64) -> i64 {
        if target_time > now_us.saturating_mul(10) { target_time / 1000 } else { target_time }
    }

    fn due(&mut self, at_us: i64, now: Instant) -> bool {
        self.held = Some((at_us, now));
        let period = Self::PERIOD.as_micros() as i64 - Self::SLACK_US;
        at_us <= 0 || self.last.is_none_or(|last| at_us < last || at_us - last >= period)
    }

    fn overdue(&self, now: Instant) -> Option<i64> {
        self.held.filter(|&(_, drawn)| now.duration_since(drawn) >= Self::PERIOD).map(|(at, _)| at)
    }

    fn copied(&mut self, at_us: Option<i64>) {
        if at_us.is_some() {
            self.last = at_us;
        }
        self.held = None;
    }
}

unsafe extern "C" fn on_update(ctx: *mut c_void) {
    let tx = unsafe { &*(ctx as *const Sender<Msg>) };
    let _ = tx.send(Msg::Update(Instant::now()));
}

unsafe extern "C" fn get_proc(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let gl = unsafe { &*(ctx as *const GlContext) };
    gl.get_proc_address(unsafe { CStr::from_ptr(name) })
}

#[derive(Clone, Copy)]
enum Source {
    Video(Option<f64>),
    #[cfg_attr(not(windows), allow(dead_code))]
    Generated(Made),
}

#[derive(Clone, Copy)]
struct Inflight {
    into: usize,
    fence: gl::types::GLsync,
    issued: Instant,
    render_ms: f32,
    source: Source,
}

struct Target {
    fbo: u32,
    tex: u32,
    w: u32,
    h: u32,
    read: (u32, u32, u32, u32),
    len: usize,
    cfg: RenderConfig,
    pbos: [u32; 2],
    cur: usize,
    inflight: VecDeque<Inflight>,
    #[cfg(windows)]
    shared: Option<crate::windows::shared::SharedFrames>,
    owed: Option<(Source, f32)>,
    gpu: Gpu,
}

struct Done {
    slot: usize,
    t0: Instant,
    render_ms: f32,
    source: Source,
}

impl Target {
    fn new(fw: u32, fh: u32, half: Option<Half>, pixels: bool, cfg: RenderConfig, gpu: Gpu) -> Result<Target, String> {
        let _gpu = gpu.section();
        let len = frame_len(fw, fh)?;
        let ((w, h), (rx, ry)) = Half::layout(half, fw, fh);
        let mut limit = 0;
        unsafe { gl::GetIntegerv(gl::MAX_TEXTURE_SIZE, &mut limit) };
        if w > limit as u32 || h > limit as u32 || limit <= 0 {
            return Err(format!("frame size {w}x{h} exceeds GL texture limit {limit}"));
        }
        let mut tex = 0;
        let mut fbo = 0;
        unsafe {
            gl::ActiveTexture(gl::TEXTURE0);
            gl::GenTextures(1, &mut tex);
            gl::BindTexture(gl::TEXTURE_2D, tex);
            gl::TexImage2D(gl::TEXTURE_2D, 0, gl::RGBA8 as i32, w as i32, h as i32, 0, gl::RGBA, gl::UNSIGNED_BYTE, ptr::null());
            gl::TexParameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::NEAREST as i32);
            gl::TexParameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::NEAREST as i32);
            gl::GenFramebuffers(1, &mut fbo);
            gl::BindFramebuffer(gl::FRAMEBUFFER, fbo);
            gl::FramebufferTexture2D(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0, gl::TEXTURE_2D, tex, 0);
            let status = gl::CheckFramebufferStatus(gl::FRAMEBUFFER);
            gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
            gl::BindTexture(gl::TEXTURE_2D, 0);
            if status != gl::FRAMEBUFFER_COMPLETE {
                gl::DeleteFramebuffers(1, &fbo);
                gl::DeleteTextures(1, &tex);
                return Err(format!("framebuffer incomplete: 0x{status:x}"));
            }
        }
        let mut pbos = [0u32; 2];
        if cfg.async_readback && pixels {
            unsafe {
                gl::GenBuffers(2, pbos.as_mut_ptr());
                for p in pbos {
                    gl::BindBuffer(gl::PIXEL_PACK_BUFFER, p);
                    gl::BufferData(gl::PIXEL_PACK_BUFFER, len as isize, ptr::null(), gl::STREAM_READ);
                }
                gl::BindBuffer(gl::PIXEL_PACK_BUFFER, 0);
            }
        }
        let target = Target {
            fbo, tex, w, h, read: (rx, ry, fw, fh), len, cfg, pbos, cur: 0, inflight: VecDeque::with_capacity(2),
            #[cfg(windows)]
            shared: None,
            owed: None,
            gpu,
        };
        if let Some(e) = take_gl_error() {
            return Err(format!("framebuffer allocation: GL error 0x{e:x}"));
        }
        Ok(target)
    }

    #[cfg(windows)]
    fn share(&mut self, device: &windows::Win32::Graphics::Direct3D11::ID3D11Device) -> Result<SharedSlots, String> {
        let _gpu = self.gpu.section();
        let shared = crate::windows::shared::SharedFrames::new(self.gpu, device, (self.read.2, self.read.3))?;
        let drawn = unsafe {
            let fence = gl::FenceSync(gl::SYNC_GPU_COMMANDS_COMPLETE, 0);
            gl::Flush();
            let r = wait_for_gpu(|| gl::ClientWaitSync(fence, 0, 0), Duration::from_nanos(WAIT_NS));
            gl::DeleteSync(fence);
            r == gl::ALREADY_SIGNALED || r == gl::CONDITION_SATISFIED
        };
        match take_gl_error() {
            Some(e) => return Err(format!("shared frames: GL error 0x{e:x}")),
            None if !drawn => return Err("shared frames: the GPU did not answer".into()),
            None => {}
        }
        let slots = SharedSlots { set: 0, handles: shared.handles(), adapter: crate::windows::shared::adapter(device) };
        self.shared = Some(shared);
        Ok(slots)
    }

    fn sharing(&self) -> bool {
        #[cfg(windows)]
        return self.shared.is_some();
        #[cfg(not(windows))]
        false
    }

    fn format(&self) -> (u32, u32) {
        if !self.cfg.bgra {
            (gl::RGBA, gl::UNSIGNED_BYTE)
        } else if cfg!(windows) {
            (gl::BGRA, gl::UNSIGNED_BYTE)
        } else {
            (gl::BGRA, gl::UNSIGNED_INT_8_8_8_8_REV)
        }
    }

    fn busy(&self) -> bool {
        !self.inflight.is_empty()
    }

    fn room(&self, frames: &Frames) -> bool {
        self.inflight.len() < 2 && (!self.sharing() || self.owed.is_none() && frames.has_free())
    }

    #[cfg(windows)]
    fn copy_out(&mut self, frames: &Frames, stats: &RenderStats, render_ms: f32, source: Source) {
        let Some(shared) = &self.shared else { return };
        let Some(into) = frames.claim() else {
            self.owed = Some((source, render_ms));
            return;
        };
        self.owed = None;
        shared.draw(self.fbo, (self.read.0, self.read.1), into);
        if !self.fence(stats, into, render_ms, source) {
            frames.give_back(into);
        }
    }

    fn fence(&mut self, stats: &RenderStats, into: usize, render_ms: f32, source: Source) -> bool {
        if let Some(e) = take_gl_error() {
            stats.gl_error(e);
            return false;
        }
        let fence = unsafe { gl::FenceSync(gl::SYNC_GPU_COMMANDS_COMPLETE, 0) };
        if fence.is_null() {
            stats.gl_error(take_gl_error().unwrap_or(gl::INVALID_OPERATION));
            return false;
        }
        unsafe { gl::Flush() };
        self.inflight.push_back(Inflight { into, fence, issued: Instant::now(), render_ms, source });
        true
    }

    fn readback(&mut self, ctx: *mut mpv_render_context, frames: &Frames, stats: &RenderStats, render_ms: f32, source: Source) -> Option<Done> {
        let _gpu = self.gpu.section();
        #[cfg(windows)]
        if self.sharing() {
            self.copy_out(frames, stats, render_ms, source);
            return None;
        }
        let (fmt, ty) = self.format();
        let (rx, ry, rw, rh) = self.read;
        unsafe {
            gl::BindFramebuffer(gl::READ_FRAMEBUFFER, self.fbo);
            gl::PixelStorei(gl::PACK_ALIGNMENT, 4);
            gl::PixelStorei(gl::PACK_ROW_LENGTH, 0);
            gl::PixelStorei(gl::PACK_SKIP_ROWS, 0);
            gl::PixelStorei(gl::PACK_SKIP_PIXELS, 0);
        }
        if !self.cfg.async_readback {
            let t0 = Instant::now();
            let slot = frames.claim()?;
            unsafe {
                gl::BindBuffer(gl::PIXEL_PACK_BUFFER, 0);
                gl::ReadPixels(rx as i32, ry as i32, rw as i32, rh as i32, fmt, ty, frames.slot(slot).as_ptr() as *mut c_void);
                gl::BindFramebuffer(gl::READ_FRAMEBUFFER, 0);
            }
            if let Some(e) = take_gl_error() {
                stats.gl_error(e);
                frames.give_back(slot);
                return None;
            }
            return Some(Done { slot, t0, render_ms, source });
        }
        if self.inflight.iter().any(|f| f.into == self.cur) {
            self.poll(ctx, frames, stats, true);
        }
        unsafe {
            gl::BindBuffer(gl::PIXEL_PACK_BUFFER, self.pbos[self.cur]);
            gl::ReadPixels(rx as i32, ry as i32, rw as i32, rh as i32, fmt, ty, ptr::null_mut());
            gl::BindFramebuffer(gl::READ_FRAMEBUFFER, 0);
            gl::BindBuffer(gl::PIXEL_PACK_BUFFER, 0);
        }
        if self.fence(stats, self.cur, render_ms, source) {
            self.cur = 1 - self.cur;
        }
        None
    }

    fn poll(&mut self, ctx: *mut mpv_render_context, frames: &Frames, stats: &RenderStats, wait: bool) {
        #[cfg(windows)]
        if let Some((source, render_ms)) = self.owed.filter(|_| frames.has_free()) {
            let _gpu = self.gpu.section();
            self.copy_out(frames, stats, render_ms, source);
        }
        if self.inflight.is_empty() {
            return;
        }
        let _gpu = self.gpu.section();
        let mut waited = false;
        while let Some(&f) = self.inflight.front() {
            let block = wait && !waited;
            waited = true;
            let timeout = if block { Duration::from_nanos(WAIT_NS) } else { Duration::ZERO };
            let r = wait_for_gpu(|| unsafe { gl::ClientWaitSync(f.fence, 0, 0) }, timeout);
            let done = r == gl::ALREADY_SIGNALED || r == gl::CONDITION_SATISFIED;
            if r == gl::TIMEOUT_EXPIRED && !block && f.issued.elapsed() < Duration::from_nanos(WAIT_NS) {
                break;
            }
            unsafe {
                if done && self.sharing() {
                    deliver(ctx, frames, stats, f.into, f.source, f.render_ms, f.issued);
                } else if done {
                    gl::BindBuffer(gl::PIXEL_PACK_BUFFER, self.pbos[f.into]);
                    let p = gl::MapBufferRange(gl::PIXEL_PACK_BUFFER, 0, self.len as isize, gl::MAP_READ_BIT) as *const u8;
                    if let Some(slot) = (!p.is_null()).then(|| frames.claim()).flatten() {
                        ptr::copy_nonoverlapping(p, frames.slot(slot).as_ptr(), self.len);
                        if gl::UnmapBuffer(gl::PIXEL_PACK_BUFFER) == gl::TRUE {
                            deliver(ctx, frames, stats, slot, f.source, f.render_ms, f.issued);
                        } else {
                            frames.give_back(slot);
                            stats.gl_error(take_gl_error().unwrap_or(gl::INVALID_OPERATION));
                        }
                    } else {
                        stats.gl_error(take_gl_error().unwrap_or(gl::INVALID_OPERATION));
                    }
                    gl::BindBuffer(gl::PIXEL_PACK_BUFFER, 0);
                } else {
                    if self.sharing() {
                        frames.give_back(f.into);
                    }
                    stats.gl_error(take_gl_error().unwrap_or(r));
                }
                gl::DeleteSync(f.fence);
            }
            self.inflight.pop_front();
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let _gpu = self.gpu.section();
        unsafe {
            for f in &self.inflight {
                gl::DeleteSync(f.fence);
            }
            if self.pbos != [0; 2] {
                gl::DeleteBuffers(2, self.pbos.as_ptr());
            }
            gl::DeleteFramebuffers(1, &self.fbo);
            gl::DeleteTextures(1, &self.tex);
        }
    }
}

pub fn spawn(
    mpv: Arc<Mpv>,
    frames: Arc<Frames>,
    stats: Arc<RenderStats>,
    cfg: RenderConfig,
    has_video: Arc<AtomicBool>,
    vr: Arc<Mutex<Option<VrStatus>>>,
    started: impl FnOnce(String) + Send + 'static,
    #[cfg(target_os = "macos")] apple: Arc<std::sync::Mutex<crate::enhance::AppleUpscaling>>,
    #[cfg(windows)] dlss: Arc<std::sync::Mutex<crate::enhance::DlssShared>>,
    #[cfg(windows)] frame_gen: Arc<std::sync::Mutex<crate::enhance::FrameGenShared>>,
) -> Result<(Sender<Msg>, JoinHandle<()>, Arc<Startup>), String> {
    let (tx, rx) = channel::<Msg>();
    let callback = Box::new(tx.clone());
    let (startup, starting) = Startup::new();
    #[cfg(any(target_os = "macos", windows))]
    let wake = tx.clone();
    #[cfg(windows)]
    let (picture_lag, jump) = (mpv.picture_lag.clone(), mpv.jump.clone());

    let handle = thread::Builder::new()
        .name("bp-render".into())
        .spawn(move || {
            run(
                mpv,
                rx,
                callback,
                frames,
                stats,
                cfg,
                has_video,
                vr,
                starting,
                started,
                #[cfg(target_os = "macos")]
                crate::macos::Upscaler::new(apple, wake),
                #[cfg(windows)]
                crate::windows::dlss::DlssRender::new(dlss, wake, picture_lag, jump),
                #[cfg(windows)]
                frame_gen,
            )
        })
        .map_err(|e| e.to_string())?;
    Ok((tx, handle, startup))
}

fn idle(rx: Receiver<Msg>) {
    while !matches!(rx.recv(), Ok(Msg::Stop) | Err(_)) {}
}

fn run(
    mpv: Arc<Mpv>,
    rx: Receiver<Msg>,
    callback: Box<Sender<Msg>>,
    frames: Arc<Frames>,
    stats: Arc<RenderStats>,
    cfg: RenderConfig,
    has_video: Arc<AtomicBool>,
    vr: Arc<Mutex<Option<VrStatus>>>,
    starting: Starting,
    started: impl FnOnce(String),
    #[cfg(target_os = "macos")] mut apple: crate::macos::Upscaler,
    #[cfg(windows)] mut dlss: crate::windows::dlss::DlssRender,
    #[cfg(windows)] frame_gen: Arc<Mutex<crate::enhance::FrameGenShared>>,
) {
    if starting.abandoned() {
        drop(starting);
        return idle(rx);
    }
    let gl = match GlContext::new() {
        Ok(g) => Box::new(g),
        Err(e) => {
            starting.fail(e);
            return idle(rx);
        }
    };
    if starting.abandoned() {
        drop(gl);
        drop(starting);
        return idle(rx);
    }
    let load_gl = || gl::load_with(|s| {
        let name = CString::new(s).unwrap();
        gl.get_proc_address(&name) as *const c_void
    });
    static LOAD_GL: std::sync::Once = std::sync::Once::new();
    LOAD_GL.call_once(load_gl);

    let mut init = mpv_opengl_init_params { get_proc_address: Some(get_proc), get_proc_address_ctx: &*gl as *const GlContext as *mut c_void };
    #[cfg(target_os = "linux")]
    let mut drm = mpv_opengl_drm_params_v2 {
        fd: -1, crtc_id: 0, connector_id: 0, atomic_request_ptr: ptr::null_mut(), render_fd: gl.render_fd(),
    };
    let mut advanced: c_int = 1;
    let mut params = [
        mpv_render_param { type_: MPV_RENDER_PARAM_API_TYPE, data: c"opengl".as_ptr() as *mut c_void },
        mpv_render_param { type_: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, data: &mut init as *mut _ as *mut c_void },
        #[cfg(target_os = "linux")]
        mpv_render_param { type_: MPV_RENDER_PARAM_DRM_DISPLAY_V2, data: &mut drm as *mut _ as *mut c_void },
        mpv_render_param { type_: MPV_RENDER_PARAM_ADVANCED_CONTROL, data: &mut advanced as *mut _ as *mut c_void },
        mpv_render_param { type_: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
    ];
    let gpu = gl.gpu();
    #[cfg(windows)]
    let mut generate = crate::windows::framegen::FrameGen::new(frame_gen, mpv.clone(), gpu, gl.angle().d3d11().clone(), (*callback).clone());
    let mut ctx: *mut mpv_render_context = ptr::null_mut();
    let r = unsafe { mpv_render_context_create(&mut ctx, mpv.handle, params.as_mut_ptr()) };
    if r < 0 {
        starting.fail(format!("mpv_render_context_create: {}", error_string(r)));
        drop(gl);
        return idle(rx);
    }

    unsafe { mpv_render_context_set_update_callback(ctx, Some(on_update), &*callback as *const Sender<Msg> as *mut c_void) };
    started(gl.describe());
    let target = starting.ready(|half| {
        let (w, h) = frames.size();
        Target::new(w, h, half, true, cfg, gpu)
    });
    let Some(mut target) = target else {
        unsafe { mpv_render_context_free(ctx) };
        drop(gl);
        return idle(rx);
    };

    let mut presenting = true;
    let mut skipped_frame = false;
    let wanted = |presenting: bool| presenting && has_video.load(Ordering::Relaxed) && mpv.picture_ready.load(Ordering::Relaxed);
    let mut headset: Option<Headset> = None;
    let mut view = VrView::default();
    let mut pace = FeedPace::default();
    let source = || {
        let s = mpv.observed_size.load(Ordering::Relaxed);
        ((s >> 32) as u32, s as u32)
    };
    loop {
        #[cfg(windows)]
        if dlss.has_worker() {
            let _gpu = gpu.section();
            dlss.poll();
        }
        #[cfg(windows)]
        let enhancement_wake = dlss.next_wake(wanted(presenting) && !cfg.stamp);
        #[cfg(not(windows))]
        let enhancement_wake: Option<Duration> = None;
        let timeout = match (target.busy() || target.owed.is_some(), enhancement_wake) {
            (true, Some(delay)) => Some(POLL.min(delay)),
            (true, None) => Some(POLL),
            (false, delay) => delay,
        };
        let timeout = match timeout {
            _ if headset.is_none() || !presenting => timeout,
            Some(t) => Some(t.min(FeedPace::PERIOD)),
            None => Some(FeedPace::PERIOD),
        };
        let msg = if let Some(timeout) = timeout {
            match rx.recv_timeout(timeout) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => {
                    #[cfg(windows)]
                    if enhancement_wake.is_some_and(|delay| delay <= timeout) && wanted(presenting) {
                        Some(Msg::Redraw)
                    } else { None }
                    #[cfg(not(windows))]
                    { None }
                },
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            }
        };
        match msg {
            #[cfg_attr(not(windows), allow(unused_variables))]
            Some(Msg::Update(since)) => {
                let flags = {
                    let _gpu = gpu.section();
                    unsafe { mpv_render_context_update(ctx) }
                };
                if flags & MPV_RENDER_UPDATE_FRAME != 0 {
                    let mut info = mpv_render_frame_info::default();
                    unsafe {
                        mpv_render_context_get_info(
                            ctx,
                            mpv_render_param { type_: MPV_RENDER_PARAM_NEXT_FRAME_INFO, data: &mut info as *mut _ as *mut c_void },
                        );
                    }
                    let decoded = info.flags & MPV_RENDER_FRAME_INFO_PRESENT != 0
                        && info.flags & (MPV_RENDER_FRAME_INFO_REDRAW | MPV_RENDER_FRAME_INFO_REPEAT) == 0;
                    if decoded {
                        #[cfg(windows)]
                        {
                            let _gpu = gpu.section();
                            dlss.new_frame(since);
                            if !mpv.picture_ready.load(Ordering::Relaxed) {
                                generate.restart();
                            }
                        }
                        mpv.picture_ready.store(true, Ordering::Relaxed);
                    } else {
                        #[cfg(windows)]
                        if dlss.has_worker() {
                            let _gpu = gpu.section();
                            dlss.redrawn();
                        }
                    }
                    if let Some(h) = headset.as_mut().filter(|_| wanted(true)) {
                        skipped_frame = false;
                        let drew = h.draw_video(ctx, source(), presenting);
                        if decoded && drew {
                            crate::portals::drawn();
                        }
                        if !drew {
                            stats.render_error();
                        } else if presenting {
                            let at = FeedPace::display_us(info.target_time, unsafe { mpv_get_time_us(mpv.handle) });
                            if pace.due(at, Instant::now()) && feed(h, ctx, &mut target, &frames, &stats) {
                                pace.copied(Some(at));
                            }
                        }
                    } else if wanted(presenting) {
                        let pts = if cfg.stamp && decoded {
                            Some(f64::from_bits(mpv.observed_time.load(Ordering::Relaxed)))
                        } else {
                            None
                        };
                        if cfg.stamp && pts.is_none() {
                            skip_one(gpu, ctx);
                        } else {
                            skipped_frame = false;
                            render_one(
                                ctx,
                                &mut target,
                                &frames,
                                &stats,
                                pts,
                                #[cfg(target_os = "macos")]
                                &mut apple,
                                #[cfg(windows)]
                                &mut dlss,
                                #[cfg(windows)]
                                (&mut generate, decoded.then_some(since)),
                            );
                        }
                    } else {
                        if (presenting || headset.is_some()) && decoded {
                            skipped_frame = true;
                            stats.skipped();
                        }
                        skip_one(gpu, ctx);
                    }
                }
            }
            Some(Msg::PictureBack) => {
                if let Some(h) = headset.as_mut().filter(|_| skipped_frame && wanted(true)) {
                    skipped_frame = false;
                    if h.draw_video(ctx, source(), presenting) && presenting && feed(h, ctx, &mut target, &frames, &stats) {
                        pace.copied(None);
                    }
                } else if skipped_frame && wanted(presenting) {
                    skipped_frame = false;
                    while target.busy() {
                        target.poll(ctx, &frames, &stats, true);
                    }
                    render_one(
                        ctx,
                        &mut target,
                        &frames,
                        &stats,
                        None,
                        #[cfg(target_os = "macos")]
                        &mut apple,
                        #[cfg(windows)]
                        &mut dlss,
                        #[cfg(windows)]
                        (&mut generate, None),
                    );
                }
            }
            Some(Msg::Presenting(on)) => {
                #[cfg(windows)]
                if !on {
                    let _gpu = gpu.section();
                    dlss.hide();
                }
                let resumed = on && !presenting;
                presenting = on;
                if !on {
                    target.owed = None;
                }
                if let Some(h) = headset.as_mut().filter(|_| resumed && wanted(on)) {
                    if h.draw_video(ctx, source(), true) && feed(h, ctx, &mut target, &frames, &stats) {
                        pace.copied(None);
                    }
                } else if resumed && wanted(on) {
                    render_one(
                        ctx,
                        &mut target,
                        &frames,
                        &stats,
                        None,
                        #[cfg(target_os = "macos")]
                        &mut apple,
                        #[cfg(windows)]
                        &mut dlss,
                        #[cfg(windows)]
                        (&mut generate, None),
                    );
                }
            }
            Some(Msg::Resize(w, h, slots, half, done)) => {
                let next = match slots {
                    Slots::Memory(_) => Target::new(w, h, half, true, cfg, gpu).map(|t| (t, SharedSlots::default())),
                    #[cfg(windows)]
                    Slots::Shared => Target::new(w, h, half, false, cfg, gpu).and_then(|mut t| t.share(gl.angle().d3d11()).map(|shared| (t, shared))),
                    #[cfg(not(windows))]
                    Slots::Shared => Err("frames are shared on Windows only".into()),
                };
                let mut old = None;
                let applied = done.finish(|| {
                    let (next, shared) = next?;
                    frames.reset(w, h, slots);
                    old = Some(std::mem::replace(&mut target, next));
                    Ok(shared)
                });
                drop(old);
                if !applied { continue; }
                #[cfg(windows)]
                dlss.resized();
                if wanted(presenting) && headset.is_none() {
                    render_one(
                        ctx,
                        &mut target,
                        &frames,
                        &stats,
                        None,
                        #[cfg(target_os = "macos")]
                        &mut apple,
                        #[cfg(windows)]
                        &mut dlss,
                        #[cfg(windows)]
                        (&mut generate, None),
                    );
                }
            }
            Some(Msg::Redraw) => {
                if let Some(h) = headset.as_mut() {
                    if wanted(true) && h.draw_video(ctx, source(), presenting) && presenting && feed(h, ctx, &mut target, &frames, &stats) {
                        pace.copied(None);
                    }
                } else if wanted(presenting) && !cfg.stamp {
                    while target.busy() {
                        target.poll(ctx, &frames, &stats, true);
                    }
                    render_one(
                        ctx,
                        &mut target,
                        &frames,
                        &stats,
                        None,
                        #[cfg(target_os = "macos")]
                        &mut apple,
                        #[cfg(windows)]
                        &mut dlss,
                        #[cfg(windows)]
                        (&mut generate, None),
                    );
                }
            }
            Some(Msg::VrStart(reply)) => {
                if headset.is_none() {
                    #[cfg(windows)]
                    {
                        let _gpu = gpu.section();
                        dlss.suspend();
                        generate.suspend();
                    }
                    match Headset::start(&gl, view, vr.clone(), (*callback).clone()) {
                        Ok(mut h) => {
                            if wanted(true) {
                                h.draw_video(ctx, source(), presenting);
                            }
                            headset = Some(h);
                            pace = FeedPace::default();
                        }
                        Err(e) => {
                            let _ = reply.send(Err(e));
                            continue;
                        }
                    }
                }
                let _ = reply.send(Ok(()));
            }
            Some(Msg::VrStop(reply)) => {
                if headset.take().is_some() && wanted(presenting) {
                    render_one(
                        ctx,
                        &mut target,
                        &frames,
                        &stats,
                        None,
                        #[cfg(target_os = "macos")]
                        &mut apple,
                        #[cfg(windows)]
                        &mut dlss,
                        #[cfg(windows)]
                        (&mut generate, None),
                    );
                }
                *vr.lock().unwrap() = None;
                let _ = reply.send(Ok(()));
            }
            Some(Msg::VrView(v)) => {
                view = v;
                if let Some(h) = headset.as_mut() {
                    h.view(v);
                }
            }
            Some(Msg::VrRecentre { keep_recline }) => {
                if let Some(h) = headset.as_mut() {
                    h.recentre(keep_recline);
                }
            }
            Some(Msg::VrEnded) => {}
            #[cfg_attr(not(windows), allow(unused_variables))]
            Some(Msg::Wanted(at)) => {
                #[cfg(windows)]
                if headset.is_none() && wanted(presenting) {
                    generate.asked(at);
                }
            }
            #[cfg(windows)]
            Some(Msg::Made) => {}
            Some(Msg::Stop) => break,
            None => {}
        }
        if let Some(h) = headset.as_mut().filter(|_| presenting && wanted(true)) {
            if let Some(at) = pace.overdue(Instant::now()) {
                if feed(h, ctx, &mut target, &frames, &stats) {
                    pace.copied(Some(at));
                }
            }
        }
        if headset.as_ref().is_some_and(Headset::ended) {
            headset = None;
            if wanted(presenting) {
                render_one(
                    ctx,
                    &mut target,
                    &frames,
                    &stats,
                    None,
                    #[cfg(target_os = "macos")]
                    &mut apple,
                    #[cfg(windows)]
                    &mut dlss,
                    #[cfg(windows)]
                    (&mut generate, None),
                );
            }
        }
        #[cfg(windows)]
        if headset.is_none() && wanted(presenting) {
            generated(ctx, &mut target, &frames, &stats, &mut generate);
        }
        target.poll(ctx, &frames, &stats, false);
    }
    drop(headset);

    unsafe {
        mpv_render_context_set_update_callback(ctx, None, ptr::null_mut());
        mpv_render_context_free(ctx);
    }
    #[cfg(windows)]
    drop(generate);
    drop(target);
    #[cfg(target_os = "macos")]
    drop(apple);
    #[cfg(windows)]
    drop(dlss);
    drop(gl);
}

fn render_one(
    ctx: *mut mpv_render_context,
    target: &mut Target,
    frames: &Frames,
    stats: &RenderStats,
    pts: Option<f64>,
    #[cfg(target_os = "macos")] apple: &mut crate::macos::Upscaler,
    #[cfg(windows)] dlss: &mut crate::windows::dlss::DlssRender,
    #[cfg(windows)] (generate, arrived): (&mut crate::windows::framegen::FrameGen, Option<Instant>),
) {
    let t0 = Instant::now();
    let gpu = target.gpu.section();
    #[cfg(target_os = "macos")]
    let redirect = apple.prepare();
    #[cfg(windows)]
    let draw = if target.cfg.stamp { Draw::Target } else { dlss.prepare(target.w, target.h) };
    #[cfg(windows)]
    if draw != Draw::Target {
        generate.settle();
    }
    #[cfg(windows)]
    let (redirect, ready) = match draw {
        Draw::Target => (None, false),
        Draw::Input(fbo, w, h) => (Some((fbo, w, h)), false),
        Draw::Ready => (None, true),
        Draw::Wait => return,
    };
    #[cfg(not(windows))]
    let ready = false;
    #[cfg(not(any(target_os = "macos", windows)))]
    let redirect: Option<(u32, u32, u32)> = None;
    let (draw_fbo, draw_w, draw_h) = redirect.unwrap_or((target.fbo, target.w, target.h));
    let r = if ready { 0 } else { draw_mpv(ctx, draw_fbo, draw_w, draw_h, 0) };
    if r < 0 {
        stats.render_error();
        return;
    }
    #[cfg(target_os = "macos")]
    if redirect.is_some() {
        apple.process(target.fbo, target.w, target.h);
    }
    #[cfg(windows)]
    if !target.cfg.stamp && !dlss.process(target.fbo, target.w, target.h) {
        unsafe { mpv_render_context_report_swap(ctx); }
        return;
    }
    target.owed = None;
    if let Some(e) = take_gl_error() {
        stats.gl_error(e);
        return;
    }
    #[cfg(windows)]
    if !target.cfg.stamp {
        if arrived.is_some_and(|at| !generate.frame(target.fbo, target.read, at, frames)) {
            unsafe { mpv_render_context_report_swap(ctx) };
            return;
        }
        generate.caught_up();
    }
    let done = target.readback(ctx, frames, stats, ms(t0.elapsed()), Source::Video(pts));
    drop(gpu);
    publish(ctx, frames, stats, done);
}

fn publish(ctx: *mut mpv_render_context, frames: &Frames, stats: &RenderStats, done: Option<Done>) {
    if let Some(d) = done {
        deliver(ctx, frames, stats, d.slot, d.source, d.render_ms, d.t0);
    }
}

fn deliver(ctx: *mut mpv_render_context, frames: &Frames, stats: &RenderStats, slot: usize, source: Source, render_ms: f32, copied: Instant) {
    match source {
        Source::Video(pts) => frames.publish(slot, pts),
        Source::Generated(made) => frames.queue(slot, made),
    }
    unsafe { mpv_render_context_report_swap(ctx) };
    stats.record(render_ms, ms(copied.elapsed()), frames.dropped());
}

#[cfg(windows)]
fn generated(ctx: *mut mpv_render_context, target: &mut Target, frames: &Frames, stats: &RenderStats, generate: &mut crate::windows::framegen::FrameGen) {
    while generate.ready() && target.room(frames) {
        let t0 = Instant::now();
        let gpu = target.gpu.section();
        let Some(made) = generate.draw(target.fbo, target.read) else { continue };
        if let Some(e) = take_gl_error() {
            stats.gl_error(e);
            return;
        }
        let done = target.readback(ctx, frames, stats, ms(t0.elapsed()), Source::Generated(made));
        drop(gpu);
        publish(ctx, frames, stats, done);
    }
}

fn feed(h: &mut Headset, ctx: *mut mpv_render_context, target: &mut Target, frames: &Frames, stats: &RenderStats) -> bool {
    if !target.cfg.async_readback {
        return true;
    }
    target.poll(ctx, frames, stats, false);
    if !target.room(frames) {
        return false;
    }
    let t0 = Instant::now();
    let _gpu = target.gpu.section();
    if !h.copy_video(target.fbo, target.w, target.h) {
        stats.render_error();
        return true;
    }
    target.readback(ctx, frames, stats, ms(t0.elapsed()), Source::Video(None));
    true
}

pub(crate) fn draw_mpv(ctx: *mut mpv_render_context, fbo: u32, w: u32, h: u32, mut depth: c_int) -> c_int {
    let mut fbo = mpv_opengl_fbo { fbo: fbo as c_int, w: w as c_int, h: h as c_int, internal_format: 0 };
    let mut flip: c_int = 0;
    let mut block: c_int = 0;
    let mut params = [
        mpv_render_param { type_: MPV_RENDER_PARAM_OPENGL_FBO, data: &mut fbo as *mut _ as *mut c_void },
        mpv_render_param { type_: MPV_RENDER_PARAM_FLIP_Y, data: &mut flip as *mut _ as *mut c_void },
        mpv_render_param { type_: MPV_RENDER_PARAM_DEPTH, data: &mut depth as *mut _ as *mut c_void },
        mpv_render_param { type_: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: &mut block as *mut _ as *mut c_void },
        mpv_render_param { type_: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
    ];
    unsafe { mpv_render_context_render(ctx, params.as_mut_ptr()) }
}

pub(crate) fn take_gl_error() -> Option<u32> {
    let first = unsafe { gl::GetError() };
    if first == gl::NO_ERROR { return None; }
    for _ in 0..16 {
        if unsafe { gl::GetError() } == gl::NO_ERROR { break; }
    }
    Some(first)
}

pub(crate) fn skip_one(gpu: Gpu, ctx: *mut mpv_render_context) {
    let _gpu = gpu.section();
    let mut skip: c_int = 1;
    let mut params = [
        mpv_render_param { type_: MPV_RENDER_PARAM_SKIP_RENDERING, data: &mut skip as *mut _ as *mut c_void },
        mpv_render_param { type_: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
    ];
    unsafe {
        mpv_render_context_render(ctx, params.as_mut_ptr());
        mpv_render_context_report_swap(ctx);
    }
}

fn ms(d: Duration) -> f32 {
    d.as_secs_f32() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn early_gpu_timeouts_do_not_discard_a_pending_copy() {
        let mut calls = 0;
        let result = wait_for_gpu(|| {
            calls += 1;
            if calls < 3 { gl::TIMEOUT_EXPIRED } else { gl::CONDITION_SATISFIED }
        }, Duration::from_secs(1));
        assert_eq!(result, gl::CONDITION_SATISFIED);
        assert_eq!(calls, 3);
    }

    #[test]
    fn gpu_poll_is_nonblocking_and_failed_waits_return_immediately() {
        for expected in [gl::TIMEOUT_EXPIRED, gl::WAIT_FAILED, gl::ALREADY_SIGNALED] {
            let mut calls = 0;
            let timeout = if expected == gl::TIMEOUT_EXPIRED { Duration::ZERO } else { Duration::from_secs(1) };
            assert_eq!(wait_for_gpu(|| { calls += 1; expected }, timeout), expected);
            assert_eq!(calls, 1);
        }
        let start = Instant::now();
        let timeout = Duration::from_millis(3);
        assert_eq!(wait_for_gpu(|| gl::TIMEOUT_EXPIRED, timeout), gl::TIMEOUT_EXPIRED);
        assert!(start.elapsed() >= timeout);
    }

    fn copied(fps: f64, n: u32) -> Vec<u32> {
        let mut pace = FeedPace::default();
        let now = Instant::now();
        (0..n)
            .filter(|&i| {
                let at = 1_000_000 + (i as f64 * 1_000_000.0 / fps) as i64;
                let due = pace.due(at, now);
                if due {
                    pace.copied(Some(at));
                }
                due
            })
            .collect()
    }

    #[test]
    fn the_windows_copy_of_headset_frames_is_held_to_30_a_second() {
        assert_eq!(copied(60.0, 8), [0, 2, 4, 6]);
        assert_eq!(copied(59.94, 8), [0, 2, 4, 6]);
        assert_eq!(copied(120.0, 9), [0, 4, 8]);
        assert_eq!(copied(30.0, 4), [0, 1, 2, 3]);
        assert_eq!(copied(29.97, 4), [0, 1, 2, 3]);
        assert_eq!(copied(24.0, 4), [0, 1, 2, 3]);
        assert_eq!(FeedPace::display_us(5_020_000_000, 5_000_000), 5_020_000);
        assert_eq!(FeedPace::display_us(5_020_000, 5_000_000), 5_020_000);
        assert_eq!(FeedPace::display_us(0, 5_000_000), 0);
        let mut pace = FeedPace::default();
        let now = Instant::now();
        assert!(pace.due(0, now) && pace.due(0, now));
        pace.copied(Some(5_000_000));
        assert!(pace.due(1_000_000, now));
    }

    #[test]
    fn a_held_frame_is_copied_once_nothing_newer_follows() {
        let mut pace = FeedPace::default();
        let t = Instant::now();
        assert!(pace.due(1_000_000, t));
        pace.copied(Some(1_000_000));
        assert!(!pace.due(1_016_667, t));
        assert_eq!(pace.overdue(t + Duration::from_millis(20)), None);
        assert_eq!(pace.overdue(t + Duration::from_millis(34)), Some(1_016_667));
        pace.copied(Some(1_016_667));
        assert_eq!(pace.overdue(t + Duration::from_secs(1)), None);
    }

    #[test]
    fn timed_out_resize_never_attaches_released_buffers() {
        let reply = ResizeReply::default();
        assert!(reply.wait(Duration::ZERO).is_err());
        let touched = Cell::new(false);
        assert!(!reply.finish(|| { touched.set(true); Ok(SharedSlots::default()) }));
        assert!(!touched.get());
    }

    #[test]
    fn committed_resize_wins_over_timeout_and_errors_are_returned() {
        let reply = ResizeReply::default();
        let slots = SharedSlots { handles: vec![4], ..Default::default() };
        assert!(reply.finish(|| Ok(slots.clone())));
        assert_eq!(reply.wait(Duration::ZERO), Ok(slots));
        let reply = ResizeReply::default();
        assert!(!reply.finish(|| Err("allocation failed".into())));
        assert_eq!(reply.wait(Duration::ZERO), Err("allocation failed".into()));
    }

    thread_local! {
        static ERROR: Cell<u32> = const { Cell::new(gl::NO_ERROR) };
        static FAULT: Cell<u8> = const { Cell::new(0) };
    }

    extern "system" fn bind(_: u32, _: u32) {}
    extern "system" fn store(_: u32, _: i32) {}
    extern "system" fn flush() {}
    extern "system" fn delete(_: i32, _: *const u32) {}
    extern "system" fn delete_sync(_: gl::types::GLsync) {}
    extern "system" fn error() -> u32 { ERROR.with(|e| e.replace(gl::NO_ERROR)) }
    extern "system" fn read(_: i32, _: i32, _: i32, _: i32, _: u32, _: u32, _: *mut c_void) {
        if FAULT.get() == 1 { ERROR.set(gl::INVALID_OPERATION); }
    }
    extern "system" fn fence(_: u32, _: u32) -> gl::types::GLsync { ptr::null_mut() }
    extern "system" fn wait(_: gl::types::GLsync, _: u32, _: u64) -> u32 {
        match FAULT.get() {
            4 => gl::WAIT_FAILED,
            5 => gl::TIMEOUT_EXPIRED,
            _ => gl::ALREADY_SIGNALED,
        }
    }
    extern "system" fn map(_: u32, _: isize, _: isize, _: u32) -> *mut c_void {
        static PIXELS: [u8; 16] = [0x7f; 16];
        if FAULT.get() == 2 { ptr::null_mut() } else { PIXELS.as_ptr() as *mut c_void }
    }
    extern "system" fn unmap(_: u32) -> u8 { gl::FALSE }

    #[test]
    fn failed_gpu_copies_are_discarded() {
        gl::load_with(|name| match name {
            "glBindFramebuffer" | "glBindBuffer" => bind as *const (),
            "glPixelStorei" => store as *const (),
            "glReadPixels" => read as *const (),
            "glGetError" => error as *const (),
            "glFenceSync" => fence as *const (),
            "glFlush" => flush as *const (),
            "glClientWaitSync" => wait as *const (),
            "glMapBufferRange" => map as *const (),
            "glUnmapBuffer" => unmap as *const (),
            "glDeleteSync" => delete_sync as *const (),
            "glDeleteBuffers" | "glDeleteFramebuffers" | "glDeleteTextures" => delete as *const (),
            _ => ptr::null(),
        } as *const c_void);
        for fault in 0..=5 {
            for async_readback in [false, true] {
                if !async_readback && fault != 1 { continue; }
                FAULT.set(fault);
                let frames = Frames::new(2, 2, false);
                let stats = RenderStats::new();
                let mut target = Target {
                    fbo: 1, tex: 2, w: 2, h: 2, read: (0, 0, 2, 2), len: 16,
                    cfg: RenderConfig { bgra: false, async_readback, stamp: false },
                    pbos: [3, 4], cur: 0, inflight: VecDeque::new(), gpu: Gpu::none(),
                    #[cfg(windows)]
                    shared: None,
                    owed: None,
                };
                if fault <= 1 {
                    target.readback(ptr::null_mut(), &frames, &stats, 0.0, Source::Video(None));
                } else {
                    target.inflight.push_back(Inflight {
                        into: 0, fence: ptr::null_mut(),
                        issued: Instant::now() - Duration::from_secs(1), render_ms: 0.0, source: Source::Video(None),
                    });
                    target.poll(ptr::null_mut(), &frames, &stats, false);
                }
                assert!(!target.busy(), "fault {fault} left a readback stuck");
                assert!(frames.acquire().is_none(), "fault {fault} published invalid pixels");
                assert_eq!(stats.snapshot().gl_errors, 1);
            }
        }
    }
}
