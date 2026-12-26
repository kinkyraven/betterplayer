use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::render::Half;

const LIMIT: Duration = Duration::from_secs(10);
const TOO_SLOW: &str = "render thread did not start in time";

enum Phase {
    Starting,
    Ready,
    Failed(String),
    Closed,
}

struct State {
    phase: Phase,
    over: bool,
    half: Option<Half>,
}

pub struct Startup {
    state: Mutex<State>,
    changed: Condvar,
    deadline: Instant,
}

impl Startup {
    pub(crate) fn new() -> (Arc<Startup>, Starting) {
        Startup::with_limit(LIMIT)
    }

    fn with_limit(limit: Duration) -> (Arc<Startup>, Starting) {
        let startup = Arc::new(Startup {
            state: Mutex::new(State { phase: Phase::Starting, over: false, half: None }),
            changed: Condvar::new(),
            deadline: Instant::now() + limit,
        });
        (startup.clone(), Starting(startup))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_while(&self, pending: impl Fn(&State) -> bool) -> MutexGuard<'_, State> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        self.changed.wait_timeout_while(self.state(), left, |s| pending(s)).unwrap_or_else(PoisonError::into_inner).0
    }

    pub fn wait(&self) -> Result<(), String> {
        let mut s = self.wait_while(|s| matches!(s.phase, Phase::Starting));
        if matches!(s.phase, Phase::Starting) {
            s.phase = Phase::Failed(TOO_SLOW.into());
            self.changed.notify_all();
        }
        s.phase.result()
    }

    pub fn closed(&self) -> bool {
        matches!(self.state().phase, Phase::Closed)
    }

    pub(crate) fn resize(&self, half: Option<Half>, apply: impl FnOnce()) -> Result<bool, String> {
        let mut s = self.state();
        if !matches!(s.phase, Phase::Starting) {
            return s.phase.result().map(|()| false);
        }
        s.half = half;
        apply();
        Ok(true)
    }

    pub(crate) fn ready_to_resize(&self) -> bool {
        matches!(self.state().phase, Phase::Ready)
    }

    pub(crate) fn close(&self) {
        let mut s = self.state();
        if matches!(s.phase, Phase::Starting) {
            s.phase = Phase::Closed;
            self.changed.notify_all();
        }
    }

    pub(crate) fn over(&self) -> bool {
        self.wait_while(|s| !s.over).over
    }
}

impl Phase {
    fn result(&self) -> Result<(), String> {
        match self {
            Phase::Starting | Phase::Ready => Ok(()),
            Phase::Failed(e) => Err(e.clone()),
            Phase::Closed => Err("player closed".into()),
        }
    }
}

pub(crate) struct Starting(Arc<Startup>);

impl Starting {
    pub fn abandoned(&self) -> bool {
        !matches!(self.0.state().phase, Phase::Starting)
    }

    pub fn fail(self, error: String) {
        self.settle(Phase::Failed(error));
    }

    pub fn ready<T>(self, make: impl FnOnce(Option<Half>) -> Result<T, String>) -> Option<T> {
        let mut s = self.0.state();
        if !matches!(s.phase, Phase::Starting) {
            return None;
        }
        s.over = true;
        match make(s.half) {
            Ok(made) => {
                s.phase = Phase::Ready;
                Some(made)
            }
            Err(e) => {
                s.phase = Phase::Failed(e);
                None
            }
        }
    }

    fn settle(&self, phase: Phase) {
        let mut s = self.0.state();
        if matches!(s.phase, Phase::Starting) {
            s.phase = phase;
        }
        s.over = true;
        self.0.changed.notify_all();
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        self.settle(Phase::Failed("render thread stopped while starting".into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::thread;

    fn waiter(startup: &Arc<Startup>) -> std::sync::mpsc::Receiver<Result<(), String>> {
        let (tx, rx) = channel();
        let startup = startup.clone();
        thread::spawn(move || tx.send(startup.wait()));
        rx
    }

    const SOON: Duration = Duration::from_secs(5);

    #[test]
    fn a_wait_lasts_until_the_thread_is_ready() {
        let (startup, starting) = Startup::new();
        let answer = waiter(&startup);
        assert!(answer.recv_timeout(Duration::from_millis(50)).is_err(), "answered before the start was over");
        assert_eq!(starting.ready(|_| Ok(7)), Some(7));
        assert_eq!(answer.recv_timeout(SOON).unwrap(), Ok(()));
        assert!(startup.over());
        startup.close();
        assert_eq!(startup.wait(), Ok(()), "closing a running player is not a failed start");
    }

    #[test]
    fn every_waiter_gets_the_reason_a_start_failed() {
        let (startup, starting) = Startup::new();
        let waiters = [waiter(&startup), waiter(&startup)];
        starting.fail("no GPU".into());
        for answer in waiters {
            assert_eq!(answer.recv_timeout(SOON).unwrap(), Err("no GPU".into()));
        }
        assert_eq!(startup.wait(), Err("no GPU".into()));
        assert_eq!(startup.resize(None, || panic!("resized a failed player")), Err("no GPU".into()));

        let (startup, starting) = Startup::new();
        assert_eq!(starting.ready(|_| Err::<(), _>("no target".into())), None);
        assert_eq!(startup.wait(), Err("no target".into()));

        let (startup, starting) = Startup::new();
        let answer = waiter(&startup);
        let _ = thread::spawn(move || {
            let _starting = starting;
            panic!("expected by this test");
        }).join();
        assert!(answer.recv_timeout(SOON).unwrap().is_err(), "a panic must not leave a waiter hanging");
    }

    #[test]
    fn a_start_past_the_limit_has_failed_even_if_it_finishes_later() {
        let (startup, starting) = Startup::with_limit(Duration::from_millis(20));
        assert_eq!(startup.wait(), Err(TOO_SLOW.into()));
        assert!(!startup.over(), "a stuck thread cannot be joined");
        assert_eq!(starting.ready(|_| -> Result<(), String> { panic!("drew into slots the host may have released") }), None);
        assert_eq!(startup.wait(), Err(TOO_SLOW.into()));
        assert!(startup.over());
    }

    #[test]
    fn closing_gives_up_the_start() {
        let (startup, starting) = Startup::new();
        let answer = waiter(&startup);
        assert!(!starting.abandoned());
        startup.close();
        assert!(answer.recv_timeout(SOON).unwrap().is_err());
        assert!(startup.closed() && starting.abandoned());
        assert_eq!(starting.ready(|_| -> Result<(), String> { panic!("made a target for a closed player") }), None);
        assert!(startup.over());
    }

    #[test]
    fn a_resize_during_the_start_is_what_the_target_is_made_for() {
        let (startup, starting) = Startup::new();
        let mut applied = 0;
        assert_eq!(startup.resize(Some(Half::Left), || applied += 1), Ok(true));
        assert_eq!(startup.resize(Some(Half::Right), || applied += 1), Ok(true));
        assert_eq!(applied, 2);
        assert_eq!(starting.ready(Ok), Some(Some(Half::Right)));
        assert_eq!(startup.resize(None, || panic!("only the render thread may now")), Ok(false));
    }
}
