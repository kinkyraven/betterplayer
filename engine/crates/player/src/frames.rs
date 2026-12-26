use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub type External = [(usize, usize); 3];

pub(crate) fn frame_len(width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err("invalid frame dimensions".into());
    }
    (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4))
        .filter(|n| *n <= isize::MAX as usize)
        .ok_or_else(|| "frame size overflow".into())
}

pub(crate) fn validate_size(width: u32, height: u32, external: Option<External>) -> Result<(), String> {
    let len = frame_len(width, height)?;
    if let Some(slots) = external {
        for (i, &(ptr, capacity)) in slots.iter().enumerate() {
            if ptr == 0 || capacity < len || ptr.checked_add(len).is_none() {
                return Err(format!("invalid frame buffer {i}"));
            }
            for &(other, _) in &slots[..i] {
                if ptr < other + len && other < ptr + len {
                    return Err("frame buffers must not overlap".into());
                }
            }
        }
    }
    Ok(())
}

pub struct FrameSlot {
    ptr: *mut u8,
    len: usize,
    owned: bool,
}
unsafe impl Send for FrameSlot {}
unsafe impl Sync for FrameSlot {}

impl FrameSlot {
    fn owned(len: usize) -> FrameSlot {
        let v: Vec<u8> = vec![0; len];
        let ptr = Box::leak(v.into_boxed_slice()).as_mut_ptr();
        FrameSlot { ptr, len, owned: true }
    }
    fn external(ptr: usize, len: usize) -> FrameSlot {
        FrameSlot { ptr: ptr as *mut u8, len, owned: false }
    }
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    pub unsafe fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for FrameSlot {
    fn drop(&mut self) {
        if self.owned {
            unsafe { drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.ptr, self.len))) };
        }
    }
}

struct Unread {
    index: usize,
    published: Instant,
    pts: Option<f64>,
    serial: u64,
    moment: Option<Instant>,
}

#[derive(Clone, Copy, Default)]
struct Mean {
    seen: u32,
    value: f64,
}

impl Mean {
    const SPAN: u32 = 128;

    fn add(&mut self, value: f64) {
        self.seen = (self.seen + 1).min(Self::SPAN);
        self.value += (value - self.value) / self.seen as f64;
    }
}

struct State {
    slots: [Arc<FrameSlot>; 3],
    width: u32,
    height: u32,
    writing: usize,
    ready: Option<Unread>,
    next: Option<Unread>,
    early: u32,
    serial: u64,
    taken: u64,
    dropped: u64,
    late: Mean,
    gap: Mean,
    asked: Option<Instant>,
    reading: usize,
    hold: bool,
}

const HOLD: Duration = Duration::from_millis(250);

const EARLY: Duration = Duration::from_millis(2);
const TRIM: u32 = 8;

const PAUSE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug)]
pub struct Acquired {
    pub index: usize,
    pub waited: Duration,
    pub pts: Option<f64>,
    pub serial: u64,
}

pub type FrameTap = Arc<dyn Fn(&[u8], u32, u32, u64) + Send + Sync>;

pub struct Frames {
    state: Mutex<State>,
    tap: Mutex<Option<FrameTap>>,
    published: Condvar,
    taken: Condvar,
}

impl Frames {
    pub fn new(width: u32, height: u32, hold: bool) -> Frames {
        Frames { state: Mutex::new(State::new(width, height, None, hold)), tap: Mutex::new(None), published: Condvar::new(), taken: Condvar::new() }
    }

    pub fn reset(&self, width: u32, height: u32, external: Option<External>) {
        let mut s = self.state.lock().unwrap();
        *s = State { serial: s.serial, taken: s.taken, dropped: s.dropped, late: s.late, gap: s.gap, asked: s.asked, ..State::new(width, height, external, s.hold) };
    }

    pub fn size(&self) -> (u32, u32) {
        let s = self.state.lock().unwrap();
        (s.width, s.height)
    }

    pub fn writing(&self) -> Arc<FrameSlot> {
        let mut s = self.state.lock().unwrap();
        s.drop_older();
        s.slots[s.writing].clone()
    }

    pub fn slot(&self, index: usize) -> Arc<FrameSlot> {
        self.state.lock().unwrap().slots[index].clone()
    }

    pub fn set_tap(&self, tap: Option<FrameTap>) {
        *self.tap.lock().unwrap() = tap;
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn taken(&self) -> u64 {
        self.state.lock().unwrap().taken
    }

    pub fn dropped(&self) -> u64 {
        self.state.lock().unwrap().dropped
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn extra_lateness(&self) -> Option<f64> {
        let s = self.state.lock().unwrap();
        (s.late.seen >= Mean::SPAN / 2).then(|| (s.late.value - s.gap.value).max(0.0))
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn forget_lateness(&self) {
        let mut s = self.state.lock().unwrap();
        (s.late, s.gap) = Default::default();
    }

    pub fn publish(&self, pts: Option<f64>) {
        self.put(pts, None);
    }

    pub fn queue(&self, moment: Instant) {
        self.put(None, Some(moment));
    }

    fn put(&self, pts: Option<f64>, moment: Option<Instant>) {
        let tap = self.tap.lock().unwrap().clone();
        let (slot, width, height, serial) = {
            let mut s = self.state.lock().unwrap();
            s.drop_older();
            s.serial += 1;
            (s.slots[s.writing].clone(), s.width, s.height, s.serial)
        };
        if let Some(tap) = tap {
            tap(unsafe { slot.as_slice() }, width, height, serial);
        }
        let mut s = self.state.lock().unwrap();
        if s.hold && s.ready.is_some() {
            s = self.taken.wait_timeout_while(s, HOLD, |s| s.ready.is_some()).unwrap().0;
        }
        let frame = Unread { index: s.writing, published: Instant::now(), pts, serial, moment };
        if moment.is_some() && !s.hold && s.ready.is_some() {
            s.next = Some(frame);
            return;
        }
        s.writing = match s.ready.take() {
            Some(stale) => {
                s.dropped += 1;
                stale.index
            }
            None => (0..3).find(|i| *i != frame.index && *i != s.reading).unwrap(),
        };
        s.ready = Some(frame);
        drop(s);
        self.published.notify_one();
    }

    pub fn acquire(&self) -> Option<Acquired> {
        let mut s = self.state.lock().unwrap();
        self.take(&mut s)
    }

    pub fn acquire_wait(&self, timeout: Duration) -> Option<Acquired> {
        let s = self.state.lock().unwrap();
        let (mut s, _) = self.published.wait_timeout_while(s, timeout, |s| s.ready.is_none()).unwrap();
        self.take(&mut s)
    }

    fn take(&self, s: &mut State) -> Option<Acquired> {
        s.early = if s.next.as_ref().is_some_and(|next| next.published.elapsed() >= EARLY) { s.early + 1 } else { 0 };
        if s.early >= TRIM {
            s.early = 0;
            s.drop_older();
        }
        let now = Instant::now();
        if let Some(gap) = s.asked.replace(now).map(|before| now - before).filter(|gap| *gap < PAUSE) {
            s.gap.add(gap.as_secs_f64());
        }
        let Unread { index, published, pts, serial, moment } = s.ready.take()?;
        if let Some(late) = moment.map(|moment| now.saturating_duration_since(moment)).filter(|late| *late < PAUSE) {
            s.late.add(late.as_secs_f64());
        }
        let free = std::mem::replace(&mut s.reading, index);
        if let Some(next) = s.next.take() {
            s.ready = Some(next);
            s.writing = free;
        }
        s.taken += 1;
        if s.hold {
            self.taken.notify_one();
        }
        Some(Acquired { index, waited: published.elapsed(), pts, serial })
    }
}

impl State {
    fn new(width: u32, height: u32, external: Option<External>, hold: bool) -> State {
        let len = width as usize * height as usize * 4;
        let slot = |i: usize| match external {
            Some(ext) => FrameSlot::external(ext[i].0, ext[i].1.min(len)),
            None => FrameSlot::owned(len),
        };
        State {
            slots: [Arc::new(slot(0)), Arc::new(slot(1)), Arc::new(slot(2))],
            width,
            height,
            writing: 0,
            ready: None,
            next: None,
            early: 0,
            serial: 0,
            taken: 0,
            dropped: 0,
            late: Mean::default(),
            gap: Mean::default(),
            asked: None,
            reading: 2,
            hold,
        }
    }

    fn drop_older(&mut self) {
        if let Some(stale) = self.next.take().and_then(|next| self.ready.replace(next)) {
            self.writing = stale.index;
            self.dropped += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_buffers_that_could_overwrite_host_memory() {
        assert!(frame_len(0, 10).is_err());
        assert!(frame_len(u32::MAX, u32::MAX).is_err());
        assert!(validate_size(2, 2, Some([(0, 16), (32, 16), (64, 16)])).is_err());
        assert!(validate_size(2, 2, Some([(16, 15), (32, 16), (64, 16)])).is_err());
        assert!(validate_size(2, 2, Some([(16, 16), (24, 16), (64, 16)])).is_err());
        assert!(validate_size(2, 2, Some([(16, 16), (32, 16), (usize::MAX - 8, 16)])).is_err());
        assert!(validate_size(2, 2, Some([(16, 16), (32, 16), (48, 16)])).is_ok());
    }

    #[test]
    fn rotation_never_hands_out_the_reading_slot() {
        let f = Frames::new(2, 2, false);
        assert!(f.acquire().is_none());
        f.publish(None);
        let a = f.acquire().unwrap().index;
        f.publish(Some(1.5));
        assert_eq!(f.dropped(), 0);
        f.publish(None);
        assert_eq!(f.dropped(), 1, "second publish before acquire replaces the unread frame");
        let b = f.acquire().unwrap().index;
        assert_ne!(a, b);
        let w = f.state.lock().unwrap().writing;
        assert_ne!(w, b);
    }

    #[test]
    fn held_publish_waits_for_the_reader() {
        let f = Arc::new(Frames::new(2, 2, true));
        f.publish(Some(0.0));
        let reader = {
            let f = f.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                f.acquire().unwrap().pts
            })
        };
        let t0 = Instant::now();
        f.publish(Some(1.0));
        assert_eq!(f.dropped(), 0, "waited for the first frame to be taken rather than replacing it");
        assert!(t0.elapsed() >= Duration::from_millis(20));
        assert_eq!(reader.join().unwrap(), Some(0.0));
        assert_eq!(f.acquire().unwrap().pts, Some(1.0));
        f.publish(None);
        let t0 = Instant::now();
        f.queue(Instant::now());
        assert_eq!(f.dropped(), 1, "no reader: replaced after the hold ran out, never queued");
        assert!(t0.elapsed() >= HOLD);
    }

    #[test]
    fn the_tap_sees_each_frame_with_the_serial_the_reader_gets() {
        let f = Frames::new(2, 2, false);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let tap = seen.clone();
        f.set_tap(Some(Arc::new(move |b: &[u8], w, h, serial| tap.lock().unwrap().push((b.len(), w, h, serial)))));
        f.publish(None);
        f.publish(None);
        assert_eq!(f.acquire().unwrap().serial, 2);
        f.reset(4, 2, None);
        f.publish(None);
        assert_eq!(f.acquire().unwrap().serial, 3, "counts on across a resize");
        assert_eq!(*seen.lock().unwrap(), vec![(16, 2, 2, 1), (16, 2, 2, 2), (32, 4, 2, 3)]);
    }

    fn put(f: &Frames, value: u8, queued: bool) {
        unsafe { f.writing().as_ptr().write_bytes(value, f.writing().len) };
        if queued { f.queue(Instant::now()) } else { f.publish(None) }
    }

    fn read(f: &Frames) -> Option<u8> {
        f.acquire().map(|a| unsafe { f.slot(a.index).as_slice()[0] })
    }

    #[test]
    fn a_queued_picture_comes_after_the_unread_one_and_never_into_its_slot() {
        let f = Frames::new(2, 2, false);
        for n in [1, 3, 5] {
            put(&f, n, true);
            put(&f, n + 1, true);
            assert_eq!((read(&f), read(&f), read(&f)), (Some(n), Some(n + 1), None));
        }
        assert_eq!((f.dropped(), f.taken()), (0, 6));
        for n in 7..=10 {
            put(&f, n, true);
        }
        assert_eq!((read(&f), read(&f)), (Some(9), Some(10)), "the oldest go");
        put(&f, 11, true);
        for n in 12..20 {
            put(&f, n, true);
            assert_eq!(read(&f), Some(n - 1));
        }
        assert_eq!((f.dropped(), read(&f)), (2, Some(19)));
    }

    #[test]
    fn a_plain_frame_and_a_resize_drop_what_is_queued() {
        let f = Frames::new(2, 2, false);
        put(&f, 1, true);
        put(&f, 2, true);
        put(&f, 3, false);
        assert_eq!((read(&f), read(&f)), (Some(3), None));
        put(&f, 4, true);
        put(&f, 5, true);
        f.reset(4, 2, None);
        assert_eq!(read(&f), None);
        put(&f, 6, true);
        put(&f, 7, true);
        assert_eq!((read(&f), read(&f)), (Some(6), Some(7)));
    }

    #[test]
    fn a_queue_that_stays_full_is_trimmed_and_one_just_in_time_is_not() {
        let run = |early: Duration| {
            let f = Frames::new(2, 2, false);
            put(&f, 0, true);
            let mut got = Vec::new();
            for n in 1..=TRIM as u8 + 2 {
                put(&f, n, true);
                if let Some(next) = &mut f.state.lock().unwrap().next {
                    next.published -= early;
                }
                got.push(read(&f).unwrap());
            }
            (got, f.dropped())
        };
        let (got, dropped) = run(EARLY);
        assert_eq!(got, (0..=TRIM as u8 + 2).filter(|n| *n != TRIM as u8 - 1).collect::<Vec<_>>());
        assert_eq!(dropped, 1, "once, and the queue is empty after");
        assert_eq!(run(Duration::ZERO), ((0..TRIM as u8 + 2).collect(), 0));
    }

    #[test]
    fn the_tap_sees_a_queued_picture_before_the_host_can() {
        let f = Arc::new(Frames::new(2, 2, false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tap, frames) = (seen.clone(), Arc::downgrade(&f));
        f.set_tap(Some(Arc::new(move |b: &[u8], _, _, serial| {
            let queued = frames.upgrade().unwrap().state.lock().unwrap().next.is_some();
            tap.lock().unwrap().push((b[0], serial, queued));
        })));
        put(&f, 1, true);
        put(&f, 2, true);
        assert_eq!(*seen.lock().unwrap(), [(1, 1, false), (2, 2, false)]);
        assert_eq!((f.acquire().unwrap().serial, f.acquire().unwrap().serial), (1, 2));
    }

    #[test]
    fn extra_lateness_is_past_the_hosts_next_request() {
        let f = Frames::new(2, 2, false);
        for n in 0..Mean::SPAN as u64 {
            assert_eq!(f.extra_lateness().is_some(), n >= Mean::SPAN as u64 / 2, "after {n}");
            f.queue(Instant::now() - Duration::from_millis(if n % 2 == 0 { 20 } else { 30 }));
            f.state.lock().unwrap().asked = Some(Instant::now() - Duration::from_millis(if n % 8 == 0 { 1000 } else { 10 }));
            f.acquire();
        }
        let extra = f.extra_lateness().unwrap();
        assert!((extra - 0.015).abs() < 0.003, "{extra}");
        f.queue(Instant::now() - Duration::from_secs(1));
        f.acquire();
        assert!((f.extra_lateness().unwrap() - extra).abs() < 0.001, "unread while the host was away");
        f.forget_lateness();
        assert_eq!(f.extra_lateness(), None);
    }
}
