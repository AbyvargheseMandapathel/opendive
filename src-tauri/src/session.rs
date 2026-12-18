//! The one owner of a run's state.
//!
//! Everything that can start, stop, pause or answer a run (the UI, the hotkey, Esc,
//! the planner itself) sends a message here. Only this thread changes state, so there
//! are no races between them by construction.
//!
//! - **States** are explicit, and every legal move is in `next`, a pure function.
//! - **Generations** number each run. Events carry their run's number, so a late
//!   event from an old run can never be mistaken for the current one.
//! - **Structural cancellation**: each run is a thread the owner holds. Stopping sets
//!   the run's cancel flag, and the owner only goes back to Ready after joining that
//!   thread and releasing any held keys. There are no detached runs.
//! - **Newest wins**: starting while busy stops the old run, then starts the new one.

use serde::Serialize;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ready,
    Running,
    /// Waiting for a yes or no on a risky step.
    Reviewing,
    /// A person took over; waiting for Resume or Stop.
    Paused,
    /// Stop was asked; waiting for the run to wind down.
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Start,
    NeedConfirm,
    Answered,
    Takeover,
    Resume,
    Stop,
    JobDone,
}

/// Every legal move. `None` means the event does not apply in that state and is ignored.
pub fn next(s: State, e: Event) -> Option<State> {
    use Event::*;
    use State::*;
    Some(match (s, e) {
        (Ready, Start) => Running,
        (Running, NeedConfirm) => Reviewing,
        (Reviewing, Answered) => Running,
        (Running, Takeover) => Paused,
        (Paused, Resume) => Running,
        (Running | Reviewing | Paused, Stop) => Stopping,
        (Running | Reviewing | Paused | Stopping, JobDone) => Ready,
        _ => return None,
    })
}

/// How long a risky step waits for an answer before it counts as "no".
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(90);

enum Reply {
    Yes,
    No,
    Resume,
}

enum Msg {
    Start { text: String, mode: String, done: Option<Sender<()>> },
    Stop,
    Resume,
    Answer(bool),
    /// From a run: it needs a person (a confirm, or a takeover pause).
    Ask { gen: u64, ev: Event },
    Done { gen: u64 },
}

struct Shared {
    state: Mutex<State>,
    generation: AtomicU64,
}

/// A cheap handle to the owner. Clone it freely.
#[derive(Clone)]
pub struct Handle {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
}

/// What a run gets from the owner.
pub struct JobCtx {
    pub generation: u64,
    pub cancel: Arc<AtomicBool>,
    replies: Receiver<Reply>,
    owner: Handle,
}

pub type Runner = Arc<dyn Fn(&JobCtx, &str, &str) + Send + Sync>;
/// Called on every state change with the new state and the current generation.
pub type Notify = Arc<dyn Fn(State, u64) + Send + Sync>;
/// Called after every run, once it has been joined: release held inputs here.
pub type Cleanup = Arc<dyn Fn() + Send + Sync>;

impl Handle {
    pub fn spawn(runner: Runner, notify: Notify, cleanup: Cleanup) -> Handle {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared { state: Mutex::new(State::Ready), generation: AtomicU64::new(0) });
        let handle = Handle { tx, shared };
        let owner = Owner { rx, handle: handle.clone(), runner, notify, cleanup, job: None, pending: None };
        std::thread::Builder::new().name("opendive-owner".into()).spawn(move || owner.run()).expect("owner thread");
        handle
    }

    /// Start a run. The receiver completes when that run is over and the owner is idle again.
    pub fn start(&self, text: &str, mode: &str) -> Receiver<()> {
        let (done_tx, done_rx) = channel();
        let _ = self.tx.send(Msg::Start { text: text.into(), mode: mode.into(), done: Some(done_tx) });
        done_rx
    }
    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
    }
    pub fn resume(&self) {
        let _ = self.tx.send(Msg::Resume);
    }
    pub fn answer(&self, allow: bool) {
        let _ = self.tx.send(Msg::Answer(allow));
    }
    pub fn state(&self) -> State {
        *self.shared.state.lock().unwrap()
    }
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::SeqCst)
    }
}

impl JobCtx {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    /// A handle for helper threads that need to ask for a stop (the Esc watcher).
    pub fn owner(&self) -> Handle {
        self.owner.clone()
    }

    fn ask(&self, ev: Event, limit: Option<Duration>) -> Option<Reply> {
        let _ = self.owner.tx.send(Msg::Ask { gen: self.generation, ev });
        let t = Instant::now();
        loop {
            match self.replies.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => return Some(r),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => {
                    if self.cancelled() || limit.is_some_and(|l| t.elapsed() > l) {
                        self.owner.stop();
                        return None;
                    }
                }
            }
        }
    }

    /// Ask for a yes or no on a risky step. Blocks; `false` on no, stop or timeout.
    pub fn confirm(&self) -> bool {
        matches!(self.ask(Event::NeedConfirm, Some(CONFIRM_TIMEOUT)), Some(Reply::Yes))
    }

    /// A person took over. Blocks until Resume (`true`) or Stop (`false`).
    pub fn paused(&self) -> bool {
        matches!(self.ask(Event::Takeover, None), Some(Reply::Resume))
    }
}

struct Job {
    gen: u64,
    cancel: Arc<AtomicBool>,
    reply: Sender<Reply>,
    handle: JoinHandle<()>,
    done: Option<Sender<()>>,
}

struct Owner {
    rx: Receiver<Msg>,
    handle: Handle,
    runner: Runner,
    notify: Notify,
    cleanup: Cleanup,
    job: Option<Job>,
    pending: Option<(String, String, Option<Sender<()>>)>,
}

impl Owner {
    fn run(mut self) {
        while let Ok(msg) = self.rx.recv() {
            match msg {
                Msg::Start { text, mode, done } => {
                    if self.state() == State::Ready {
                        self.begin(text, mode, done);
                    } else {
                        self.pending = Some((text, mode, done)); // newest wins
                        self.stop();
                    }
                }
                Msg::Stop => {
                    self.pending = None;
                    self.stop();
                }
                Msg::Resume => {
                    if self.go(Event::Resume) {
                        self.reply(Reply::Resume);
                    }
                }
                Msg::Answer(allow) => {
                    if self.go(Event::Answered) {
                        self.reply(if allow { Reply::Yes } else { Reply::No });
                    }
                }
                Msg::Ask { gen, ev } => {
                    if self.job.as_ref().is_some_and(|j| j.gen == gen) && !self.go(ev) {
                        self.reply(Reply::No); // not a good moment (for example already stopping): decline
                    }
                }
                Msg::Done { gen } => self.finish(gen),
            }
        }
    }

    fn state(&self) -> State {
        self.handle.state()
    }

    /// Apply an event if it is legal now. Returns whether it applied.
    fn go(&mut self, ev: Event) -> bool {
        match next(self.state(), ev) {
            Some(s) => {
                self.set(s);
                true
            }
            None => false,
        }
    }

    fn set(&self, s: State) {
        *self.handle.shared.state.lock().unwrap() = s;
        (self.notify)(s, self.handle.generation());
    }

    fn reply(&self, r: Reply) {
        if let Some(j) = &self.job {
            let _ = j.reply.send(r);
        }
    }

    fn stop(&mut self) {
        if self.go(Event::Stop) {
            if let Some(j) = &self.job {
                j.cancel.store(true, Ordering::SeqCst);
            }
            self.reply(Reply::No); // unblocks a run that is waiting on a person
        }
    }

    fn begin(&mut self, text: String, mode: String, done: Option<Sender<()>>) {
        let gen = self.handle.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let (reply, replies) = channel();
        let ctx = JobCtx { generation: gen, cancel: cancel.clone(), replies, owner: self.handle.clone() };
        let (runner, tx) = (self.runner.clone(), self.handle.tx.clone());
        let handle = std::thread::Builder::new()
            .name("opendive-run".into())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| runner(&ctx, &text, &mode)));
                let _ = tx.send(Msg::Done { gen }); // always, even if the run panicked
            })
            .expect("run thread");
        self.job = Some(Job { gen, cancel, reply, handle, done });
        self.go(Event::Start);
    }

    fn finish(&mut self, gen: u64) {
        if !self.job.as_ref().is_some_and(|j| j.gen == gen) {
            return;
        }
        let job = self.job.take().unwrap();
        let _ = job.handle.join();
        (self.cleanup)();
        self.go(Event::JobDone);
        if let Some(d) = job.done {
            let _ = d.send(());
        }
        if let Some((text, mode, done)) = self.pending.take() {
            self.begin(text, mode, done);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn wait_for(h: &Handle, want: State) {
        let t = Instant::now();
        while h.state() != want {
            assert!(t.elapsed() < Duration::from_secs(3), "never reached {want:?}, stuck in {:?}", h.state());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn rig(runner: impl Fn(&JobCtx, &str, &str) + Send + Sync + 'static) -> (Handle, Arc<AtomicUsize>) {
        let cleanups = Arc::new(AtomicUsize::new(0));
        let c = cleanups.clone();
        let h = Handle::spawn(Arc::new(runner), Arc::new(|_, _| {}), Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));
        (h, cleanups)
    }

    #[test]
    fn legal_moves() {
        use Event::*;
        use State::*;
        assert_eq!(next(Ready, Start), Some(Running));
        assert_eq!(next(Running, NeedConfirm), Some(Reviewing));
        assert_eq!(next(Reviewing, Answered), Some(Running));
        assert_eq!(next(Running, Takeover), Some(Paused));
        assert_eq!(next(Paused, Resume), Some(Running));
        assert_eq!(next(Paused, Stop), Some(Stopping));
        assert_eq!(next(Stopping, JobDone), Some(Ready));
        // Not legal: ignored rather than guessed at.
        assert_eq!(next(Ready, Stop), None);
        assert_eq!(next(Stopping, Stop), None);
        assert_eq!(next(Running, Resume), None);
        assert_eq!(next(Ready, Answered), None);
        assert_eq!(next(Running, Start), None);
    }

    #[test]
    fn a_run_goes_back_to_ready_and_cleans_up() {
        let (h, cleanups) = rig(|_, _, _| {});
        h.start("go", "drive").recv().unwrap();
        assert_eq!(h.state(), State::Ready);
        assert_eq!(h.generation(), 1);
        assert_eq!(cleanups.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stop_unblocks_a_run_and_waits_for_it() {
        let (h, cleanups) = rig(|ctx, _, _| {
            while !ctx.cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let done = h.start("go", "drive");
        wait_for(&h, State::Running);
        h.stop();
        done.recv().unwrap();
        assert_eq!(h.state(), State::Ready);
        assert_eq!(cleanups.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn confirm_waits_for_an_answer() {
        let answers = Arc::new(Mutex::new(Vec::new()));
        let a = answers.clone();
        let (h, _) = rig(move |ctx, _, _| {
            let yes = ctx.confirm();
            a.lock().unwrap().push(yes);
        });
        let done = h.start("go", "drive");
        wait_for(&h, State::Reviewing);
        h.answer(true);
        done.recv().unwrap();
        assert_eq!(*answers.lock().unwrap(), vec![true]);

        let done = h.start("again", "drive");
        wait_for(&h, State::Reviewing);
        h.answer(false);
        done.recv().unwrap();
        assert_eq!(*answers.lock().unwrap(), vec![true, false]);
    }

    #[test]
    fn stopping_while_reviewing_means_no() {
        let answers = Arc::new(Mutex::new(Vec::new()));
        let a = answers.clone();
        let (h, _) = rig(move |ctx, _, _| a.lock().unwrap().push(ctx.confirm()));
        let done = h.start("go", "drive");
        wait_for(&h, State::Reviewing);
        h.stop();
        done.recv().unwrap();
        assert_eq!(*answers.lock().unwrap(), vec![false]);
    }

    #[test]
    fn takeover_pauses_until_resume() {
        let resumed = Arc::new(Mutex::new(None));
        let r = resumed.clone();
        let (h, _) = rig(move |ctx, _, _| *r.lock().unwrap() = Some(ctx.paused()));
        let done = h.start("go", "drive");
        wait_for(&h, State::Paused);
        h.resume();
        done.recv().unwrap();
        assert_eq!(*resumed.lock().unwrap(), Some(true));
    }

    #[test]
    fn stopping_a_paused_run_does_not_resume_it() {
        let resumed = Arc::new(Mutex::new(None));
        let r = resumed.clone();
        let (h, _) = rig(move |ctx, _, _| *r.lock().unwrap() = Some(ctx.paused()));
        let done = h.start("go", "drive");
        wait_for(&h, State::Paused);
        h.stop();
        done.recv().unwrap();
        assert_eq!(*resumed.lock().unwrap(), Some(false));
    }

    #[test]
    fn starting_while_busy_replaces_the_old_run() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let (h, _) = rig(move |ctx, text, _| {
            s.lock().unwrap().push(format!("start {text}"));
            while !ctx.cancelled() && text == "first" {
                std::thread::sleep(Duration::from_millis(5));
            }
            s.lock().unwrap().push(format!("end {text}"));
        });
        let _first = h.start("first", "drive");
        wait_for(&h, State::Running);
        let second = h.start("second", "drive");
        second.recv().unwrap();
        assert_eq!(*seen.lock().unwrap(), vec!["start first", "end first", "start second", "end second"]);
        assert_eq!(h.generation(), 2);
        assert_eq!(h.state(), State::Ready);
    }

    #[test]
    fn a_panicking_run_does_not_wedge_the_owner() {
        let (h, cleanups) = rig(|_, text, _| {
            if text == "boom" {
                panic!("boom");
            }
        });
        h.start("boom", "drive").recv().unwrap();
        assert_eq!(h.state(), State::Ready);
        assert_eq!(cleanups.load(Ordering::SeqCst), 1);
        h.start("fine", "drive").recv().unwrap();
        assert_eq!(h.generation(), 2);
    }

    #[test]
    fn stop_with_nothing_running_is_harmless() {
        let (h, _) = rig(|_, _, _| {});
        h.stop();
        h.resume();
        h.answer(true);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(h.state(), State::Ready);
    }
}
