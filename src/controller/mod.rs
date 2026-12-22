//! The app's brain, on the UI thread: the jobs, their schedule, the runs on worker threads, the
//! tray, and the window while it exists. The window is a view: it is made when opened, filled
//! from here, and destroyed (not just hidden) when closed, so the tray process stays small.
//!
//! Workers report through one channel and a wake-up (`Env::wake`); `poll` takes in what came.
//! This file: state, scheduling, runs, the tray. `view` builds and fills the window, `form` the
//! job form, `detail` a job's history and old versions.

mod about;
mod detail;
mod form;
mod view;

use crate::autostart::Autostart;
use crate::format::{self, count};
use crate::history::{Outcome, Record};
use crate::job::{self, Job, JobState, Jobs};
use crate::plan::Plan;
use crate::run::{self, Control, Live, Phase};
use crate::schedule::{self, Schedule};
use crate::time::Zone;
use crate::tray::State as TrayState;
use crate::{Prefs, ToastKind, prefs};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

pub use about::{About, Fetcher};
pub use view::View;

/// A test's hook into each run step and restore write (`Env::step_hook`).
pub type StepHook = Arc<dyn Fn(&str) + Send + Sync>;

/// What the app asks of Windows (the tests answer with a fake).
pub trait Shell {
    /// A folder picker; `done` (on any thread) hears the choice.
    fn pick_folder(&self, owner: Option<isize>, title: &str, start: Option<PathBuf>, done: Box<dyn FnOnce(Option<PathBuf>) + Send>);
    fn save_file(&self, owner: Option<isize>, title: &str, start: Option<PathBuf>, name: &str, done: Box<dyn FnOnce(Option<PathBuf>) + Send>);
    /// Explorer at a folder, or with a file selected.
    fn reveal(&self, path: &Path, select: bool) -> Result<(), String>;
    /// The tray icon's state and tooltip.
    fn tray(&self, state: TrayState, tip: &str);
    /// A balloon from the tray (problems only; kind 0 info, 1 warn, 2 error).
    fn notify(&self, title: &str, text: &str, kind: u8);
    /// The tray's native menu; the picked id.
    fn menu(&self, entries: &[(u32, String, bool, bool)]) -> Option<u32>;
    /// Leave the event loop (the app exits).
    fn quit(&self);
}

pub struct Env {
    /// %APPDATA%\com.tedkj.vibebackup (jobs.json, prefs.json).
    pub config: PathBuf,
    /// %LOCALAPPDATA%\com.tedkj.vibebackup (per job: state, history, file lists).
    pub local: PathBuf,
    pub zone: Arc<dyn Zone + Send + Sync>,
    pub clock: Rc<dyn Fn() -> i64>,
    pub autostart: Autostart,
    pub shell: Rc<dyn Shell>,
    /// Called by workers (any thread) when they have sent something: get `poll` to run.
    pub wake: Arc<dyn Fn() + Send + Sync>,
    /// Tests only (None in the app): called by every run before each of its steps, and by a
    /// restore before it writes (`restore <rel>`).
    pub step_hook: Option<StepHook>,
    /// About's link and its install check (`about`); the tests hand in fakes.
    pub about: About,
    /// Installed, or a portable copy (and whether its folder can be written).
    pub place: crate::portable::Mode,
}

/// What a portable copy still leaves on a PC (the chip's tip).
const PORTABLE_TRACE: &str = "Nothing goes to this PC's profile or registry but the backups you make, and Windows still records that a program ran (Prefetch, recent-programs lists) and the folders you pick.";

/// A portable copy whose folder cannot be written, said once when the window first opens.
const READ_ONLY: &str = "Portable, read-only: settings and jobs will not be kept, and backups don't run from here.";

/// A job a portable copy saved on another PC, on its card: it waits for a run by hand here.
pub const FROM_ANOTHER_PC: &str = "Made on another PC: runs on its schedule once you run it here";
/// A job with no PC saved with it (a job list copied from an installed copy), on its card: it
/// waits the same way, but it may well have been made on this PC.
pub const NO_PC_SAVED: &str = "Saved without a PC name: runs on its schedule once you run it here";
/// A job's line when its source or destination was changed and no run has started since.
pub const NOT_SINCE_MOVED: &str = "Not backed up since its folders were changed";

pub(crate) enum Msg {
    Ran { job: String, out: run::Output },
    /// A dry run's plan, and the destination's free space.
    Dry { seq: u64, result: Result<Plan, String>, free: Option<u64> },
    /// The job form's folders, looked at.
    Probed { seq: u64, probe: job::Probe },
    /// Open backup: whether the destination is there.
    Opened { seq: u64, path: PathBuf, there: bool },
    Found { seq: u64, found: crate::versions::Found },
    Picked { what: Pick, path: Option<PathBuf> },
    /// A Save as into the source: whether a file is there now (asked on a worker).
    SaveTarget { seq: u64, version: PathBuf, target: PathBuf, when: String, exists: bool },
    /// A restore or save-as finished: the line for the user.
    Done { result: Result<String, String> },
    /// Look again at what could not be read at start (`left` more quick looks after this one).
    Reread { left: u32 },
}

/// A user's change to a job's state (pause, resume, "Run anyway", a new schedule), kept while
/// the job is blind and put onto its state.json as read once it can be read.
type StateChange = Rc<dyn Fn(&mut JobState)>;

/// Quick looks again (100 ms apart, on a worker's wake-up) at a job list or job files that could
/// not be read at start, before the 30 s beat takes over (no sleep on the UI
/// thread).
const REREADS: u32 = 10;

/// Good news stays this long (problems stay until dismissed).
const TOAST_SECS: u64 = 6;

pub(crate) enum Pick {
    Source,
    Dest,
    SaveAs { job: String, version: PathBuf, when: String },
}

struct Active {
    ctl: Arc<Control>,
    /// The destination's drive or share: one run at a time each.
    volume: String,
    /// The destination the run was started with: a "Use this folder anyway" it used up is
    /// cleared only while the job still has it (Settings may give the job another one meanwhile).
    dest: PathBuf,
    /// When the job's folders were last changed, as saved when the run started (`JobState::since`).
    since: Option<i64>,
}

/// A dialog's question waiting for its answer.
pub(crate) enum Confirm {
    RemoveJob(String),
    SaveToSource { version: PathBuf, target: PathBuf, when: String },
}

/// At most this many runs at once (different destinations).
pub const PARALLEL: usize = 2;
/// Runs remembered per job for the cards (the strip shows 24); the detail view reads the file.
const RECENT: usize = 50;

pub struct App {
    pub(crate) env: Env,
    me: Weak<App>,
    pub prefs: prefs::Store<Prefs>,
    store: Jobs,
    pub(crate) jobs: RefCell<Vec<Job>>,
    pub(crate) states: RefCell<HashMap<String, JobState>>,
    /// Jobs whose state.json or history is there but could not be read (and why): their state
    /// is unknown, so they do not run and nothing is written over the files until a read works.
    pub(crate) blind: RefCell<HashMap<String, String>>,
    /// A blind job's user changes since it went blind, oldest first.
    blind_changes: RefCell<HashMap<String, Vec<StateChange>>>,
    /// Blind jobs whose skipped run was told in a balloon (once per blind spell).
    blind_told: RefCell<std::collections::HashSet<String>>,
    /// `reread_soon`'s quick looks are still on their way: the job list's trouble is told by
    /// the last of them, not by a beat before it.
    quick_looks: Cell<bool>,
    pub(crate) recent: RefCell<HashMap<String, Vec<Record>>>,
    active: RefCell<HashMap<String, Active>>,
    queue: RefCell<Vec<String>>,
    /// Jobs whose source or destination drive is not there: what they wait for.
    pub(crate) waiting: RefCell<HashMap<String, PathBuf>>,
    /// Jobs whose folders were changed while a run of the old ones was in progress: when that
    /// run ends, the first run with the new folders follows a minute later.
    pub(crate) again: RefCell<std::collections::HashSet<String>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub(crate) view: RefCell<Option<View>>,
    last_tick: Cell<Option<i64>>,
    pub(crate) form: RefCell<form::FormState>,
    pub(crate) detail: RefCell<detail::DetailState>,
    pub(crate) confirm: RefCell<Option<Confirm>>,
    pub(crate) toasts: RefCell<Vec<(i32, String, ToastKind)>>,
    toast_seq: Cell<i32>,
    /// Good-news toasts still on their clock: how often each was armed (only the newest counts).
    toast_time: RefCell<HashMap<i32, u32>>,
    /// The status line's note (the last thing done: "Restored report.txt").
    pub(crate) note: RefCell<String>,
    note_timer: RefCell<Option<slint::Timer>>,
    /// Said before the window existed (a damaged job list): shown when it opens.
    pending: RefCell<Vec<String>>,
    /// The job list is damaged (kept aside) or cannot be read: the tray and status say so
    /// until a job is added or the file can be read again.
    pub(crate) list_problem: RefCell<Option<String>>,
    /// Numbers the window's looks at folders (never reset: a stale answer never matches).
    seq: Cell<u64>,
    /// Looks at folders still out on workers (for the tests' settling).
    pub(crate) checks: Cell<u32>,
    /// The Open backup answer awaited (the newest click wins).
    pub(crate) open_wait: Cell<u64>,
    /// The Save-as-into-the-source look awaited (the newest pick wins).
    pub(crate) ask_wait: Cell<u64>,
    /// About's install check (`about`): its number (an answer for another one does nothing),
    /// while it runs where its answer comes from, whether one has answered, its rows (kept here:
    /// the window comes and goes) and the poll for its answer.
    check_seq: Cell<u64>,
    check_rx: RefCell<Option<Receiver<(u64, crate::check::Rows)>>>,
    checked: Cell<bool>,
    check_rows: Rc<slint::VecModel<crate::CheckRow>>,
    check_timer: slint::Timer,
    /// This PC's id when portable (`portable::machine_id`): a job saved on another PC waits for a
    /// run by hand here (`Job::from_another_pc`). None when installed.
    here: Option<String>,
    /// The read-only toast was shown.
    told_read_only: Cell<bool>,
}

pub(crate) fn key_of(path: &Path) -> String {
    crate::exclude::fold(&crate::scan::root_of(path).to_string_lossy())
}

/// How a job stands, for its card, the status card and the tray.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Standing {
    /// 0 not yet, 1 ok, 2 running, 3 warn, 4 error, 5 paused.
    pub state: i32,
    pub line: String,
    pub next: String,
    pub progress: f32,
    pub held: bool,
}

impl App {
    pub fn new(env: Env) -> Rc<App> {
        let (tx, rx) = channel();
        let prefs = if env.place.read_only() { prefs::Store::memory_only(env.config.join("prefs.json")) } else { prefs::Store::new(env.config.join("prefs.json")) };
        prefs.set_waker(env.wake.clone());
        let file = env.config.join("jobs.json");
        let store = match &env.place {
            crate::portable::Mode::Installed => Jobs::new(file),
            m => Jobs::portable(file, m.dir().and_then(crate::portable::drive_of), m.read_only()),
        };
        let here = if env.place.portable() { crate::portable::machine_id() } else { None };
        Rc::new_cyclic(|me| App {
            env,
            me: me.clone(),
            prefs,
            store,
            jobs: RefCell::default(),
            states: RefCell::default(),
            blind: RefCell::default(),
            blind_changes: RefCell::default(),
            blind_told: RefCell::default(),
            quick_looks: Cell::new(false),
            recent: RefCell::default(),
            active: RefCell::default(),
            queue: RefCell::default(),
            waiting: RefCell::default(),
            again: RefCell::default(),
            tx,
            rx,
            view: RefCell::default(),
            last_tick: Cell::new(None),
            form: RefCell::default(),
            detail: RefCell::default(),
            confirm: RefCell::default(),
            toasts: RefCell::default(),
            toast_seq: Cell::new(0),
            toast_time: RefCell::default(),
            note: RefCell::default(),
            note_timer: RefCell::default(),
            pending: RefCell::default(),
            list_problem: RefCell::default(),
            seq: Cell::new(0),
            checks: Cell::new(0),
            open_wait: Cell::new(0),
            ask_wait: Cell::new(0),
            check_seq: Cell::new(0),
            check_rx: RefCell::default(),
            checked: Cell::new(false),
            check_rows: Rc::new(slint::VecModel::from(about::rows_of(&crate::check::Rows::idle()))),
            check_timer: slint::Timer::default(),
            here,
            told_read_only: Cell::new(false),
        })
    }

    /// How this copy holds its lock files: plain ones beside a portable exe.
    pub(crate) fn locks(&self) -> crate::instance::Locks {
        if self.env.place.portable() { crate::instance::Locks::Plain } else { crate::instance::Locks::Profile }
    }

    /// This PC's id when portable (None when installed).
    pub(crate) fn here(&self) -> Option<&str> {
        self.here.as_deref()
    }

    /// The PC a job whose folders are chosen now is saved on: this one when portable, none when
    /// installed.
    pub(crate) fn saved_on(&self) -> String {
        self.here.clone().unwrap_or_default()
    }

    /// The read-only toast, once, when the window first opens.
    pub(crate) fn tell_read_only(&self) {
        if self.env.place.read_only() && !self.told_read_only.replace(true) {
            self.toast(READ_ONLY, ToastKind::Info);
        }
    }

    /// The chip's tip: where a portable copy keeps its files, and what Windows still records.
    pub(crate) fn portable_tip(&self) -> String {
        let data = self.env.place.dir().map(|d| d.join(crate::portable::DATA).display().to_string()).unwrap_or_default();
        match &self.env.place {
            crate::portable::Mode::Portable { .. } => format!("Settings and jobs are kept in {data}. A portable copy never starts with Windows: its jobs run on their schedule while it is open. {PORTABLE_TRACE}"),
            crate::portable::Mode::ReadOnly { .. } => format!("{data} cannot be written: settings and jobs are kept until VibeBackup closes, and backups don't run from here. {PORTABLE_TRACE}"),
            crate::portable::Mode::Installed => String::new(),
        }
    }

    pub(crate) fn next_seq(&self) -> u64 {
        self.seq.set(self.seq.get() + 1);
        self.seq.get()
    }

    pub(crate) fn now(&self) -> i64 {
        (self.env.clock)()
    }

    pub(crate) fn zone(&self) -> &dyn Zone {
        &*self.env.zone
    }

    pub(crate) fn data_dir(&self, id: &str) -> PathBuf {
        job::job_dir(&self.env.local, id)
    }

    /// Load everything and plan the first runs (catching up what was missed while the app was
    /// not running, a minute from now).
    pub fn boot(&self) {
        self.load_jobs(false);
        // A portable copy never writes the Run key, nor points it at itself.
        if !self.env.place.portable() && self.env.autostart.enabled() {
            self.env.autostart.repair();
        }
        self.reread_soon(REREADS);
        self.tick();
    }

    /// Something could not be read at start (a share's hiccup, a scanner holding the file):
    /// look again in 100 ms, from a worker's wake-up, never a sleep on the UI thread.
    fn reread_soon(&self, left: u32) {
        let more = left > 0 && (self.store.unreadable() || !self.blind.borrow().is_empty());
        self.quick_looks.set(more);
        if !more {
            return;
        }
        let (tx, wake) = (self.tx.clone(), self.env.wake.clone());
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if tx.send(Msg::Reread { left: left - 1 }).is_ok() {
                wake();
            }
        });
    }

    /// One of `reread_soon`'s looks. The job list's trouble is told when the last one fails.
    fn reread(&self, left: u32) {
        if self.store.unreadable() {
            self.load_jobs(left == 0);
            if !self.store.unreadable() {
                // As at start-up: what was missed meanwhile runs a minute from now.
                self.last_tick.set(None);
            }
        }
        self.reread_blind();
        self.reread_soon(left);
    }

    /// Blind jobs: their files again.
    fn reread_blind(&self) {
        let blind: Vec<Job> = self.jobs.borrow().iter().filter(|j| self.blind.borrow().contains_key(&j.id)).cloned().collect();
        for j in &blind {
            self.load_job_files(j);
        }
    }

    /// Read the job list and each job's state and recent runs, once. A damaged list (kept aside)
    /// is told at once, in the tray too: at a login start the window may never open; so is one
    /// that cannot be read right now when `tell` (at start, after the quick looks again). An
    /// unreadable one is tried again at every beat.
    fn load_jobs(&self, tell: bool) {
        let (jobs, warn) = match self.store.load() {
            Ok(x) => x,
            Err(e) => {
                if tell && self.list_problem.borrow().is_none() {
                    self.list_trouble(format!("VibeBackup could not read its job list ({}). Backups are off until it can.", crate::copy::describe(&e)));
                }
                return;
            }
        };
        let old = self.list_problem.borrow_mut().take();
        if let Some(old) = old {
            self.pending.borrow_mut().retain(|p| *p != old);
            self.toasts.borrow_mut().retain(|(_, t, _)| *t != old);
        }
        if let Some(w) = warn {
            self.list_trouble(w);
        }
        *self.jobs.borrow_mut() = jobs.clone();
        for j in &jobs {
            self.load_job_files(j);
        }
    }

    /// A job's state.json and history, as prefs.json is read: one that is there but cannot be
    /// read now leaves the job "blind" (its state unknown: it does not run, nothing is written
    /// over the file, and both are read again at every beat); a damaged state.json is kept
    /// aside and said. The user's changes made while blind go onto the state as read, and are
    /// saved.
    fn load_job_files(&self, j: &Job) {
        let dir = self.data_dir(&j.id);
        // A read-only copy changes nothing on disk: a damaged state.json stays where it is.
        let read_only = self.env.place.read_only();
        let (state, history) = (job::read_state_as(&dir, !read_only), crate::history::try_load(&dir));
        let why = match (&state, &history) {
            (job::Loaded::Unreadable(e), _) => Some(format!("state.json: {}", crate::copy::describe(e))),
            (_, Err(e)) => Some(format!("runs.jsonl: {}", crate::copy::describe(e))),
            _ => None,
        };
        if let Some(why) = why {
            self.blind.borrow_mut().insert(j.id.clone(), why);
            return;
        }
        self.blind.borrow_mut().remove(&j.id);
        self.blind_told.borrow_mut().remove(&j.id);
        let mut st = match state {
            job::Loaded::Ok(s) => s,
            job::Loaded::Garbled(s) => {
                let kept = if read_only { "." } else { "; it was kept as state.json.broken." };
                self.pending.borrow_mut().push(format!("The saved state of {} could not be read{kept} Its schedule starts over, and a pause or a \"Run anyway\" is forgotten.", j.name));
                s
            }
            job::Loaded::Unreadable(_) => unreachable!(),
        };
        let changes = self.blind_changes.borrow_mut().remove(&j.id).unwrap_or_default();
        if !changes.is_empty() {
            for f in &changes {
                f(&mut st);
            }
            if !self.env.place.read_only() {
                let _ = job::save_state(&dir, &st);
            }
        }
        self.states.borrow_mut().insert(j.id.clone(), st);
        let mut h = history.unwrap_or_default();
        let keep = h.len().saturating_sub(RECENT);
        h.drain(..keep);
        self.recent.borrow_mut().insert(j.id.clone(), h);
    }

    fn list_trouble(&self, w: String) {
        self.env.shell.notify("VibeBackup could not read its job list", &format::shown(&w), 2);
        self.pending.borrow_mut().push(w.clone());
        *self.list_problem.borrow_mut() = Some(w);
    }

    pub(crate) fn job(&self, id: &str) -> Option<Job> {
        self.jobs.borrow().iter().find(|j| j.id == id).cloned()
    }

    pub(crate) fn job_at(&self, i: i32) -> Option<Job> {
        self.jobs.borrow().get(i.max(0) as usize).cloned().filter(|_| i >= 0)
    }

    pub(crate) fn state(&self, id: &str) -> JobState {
        self.states.borrow().get(id).cloned().unwrap_or_default()
    }

    /// A user's change (or a run's result) to a job's state: in memory and saved. A state file
    /// that could not be read is never written over: the change is kept and put onto the file
    /// as read once it can be read, so it must be a setter, never a toggle.
    pub(crate) fn set_state(&self, id: &str, f: impl Fn(&mut JobState) + 'static) {
        let blind = self.blind.borrow().contains_key(id);
        {
            let mut states = self.states.borrow_mut();
            let st = states.entry(id.to_string()).or_default();
            f(st);
            // A read-only copy keeps its job states in memory only.
            if !blind && !self.env.place.read_only() {
                let _ = job::save_state(&self.data_dir(id), st);
            }
        }
        if blind {
            self.blind_changes.borrow_mut().entry(id.to_string()).or_default().push(Rc::new(f));
        }
    }

    /// The scheduler's own bookkeeping of the next run: for a blind job in memory only, never
    /// kept for later (the state as read plans afresh).
    fn plan_next(&self, id: &str, next: Option<i64>) {
        if self.blind.borrow().contains_key(id) {
            self.states.borrow_mut().entry(id.to_string()).or_default().next = next;
        } else {
            self.set_state(id, move |s| s.next = next);
        }
    }

    /// A blind job's run came due and was skipped: one balloon per blind spell (the
    /// tray may be all the user sees).
    fn tell_blind(&self, j: &Job, why: &str) {
        if self.blind_told.borrow_mut().insert(j.id.clone()) {
            let text = format!("Its saved state could not be read ({why}). It runs once the file can be read; trying again every 30 seconds.");
            self.env.shell.notify(&format::shown(&format!("{} was not backed up", j.name)), &format::shown(&text), 1);
        }
    }

    pub(crate) fn save_jobs(&self) -> Result<(), String> {
        self.store.save(&self.jobs.borrow()).map_err(|e| format!("Could not save the job list: {}", crate::copy::describe(&e)))
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.active.borrow().contains_key(id)
    }

    pub fn running_count(&self) -> usize {
        self.active.borrow().len()
    }

    // ---------- the schedule ----------

    /// The scheduler's beat (every 30 s): start what is due. A gap since the last beat means
    /// the PC slept: what was due in it runs once, a minute from now.
    pub fn tick(&self) {
        if self.store.unreadable() {
            self.load_jobs(!self.quick_looks.get());
            if !self.store.unreadable() {
                // As at start-up: what was missed meanwhile runs a minute from now.
                self.last_tick.set(None);
            }
        }
        self.reread_blind();
        let now = self.now();
        let slept = self.last_tick.get().is_none_or(|l| now - l > schedule::WAKE_GAP);
        self.last_tick.set(Some(now));
        let jobs = self.jobs.borrow().clone();
        for j in &jobs {
            let st = self.state(&j.id);
            if st.paused {
                continue;
            }
            let mut next = st.next;
            if next.is_none() && j.schedule != Schedule::Manual {
                // Never planned (a lost state file): soon.
                next = Some(now + schedule::CATCH_UP_DELAY);
            }
            if slept && let Some(n) = next {
                next = Some(schedule::catch_up(n, now));
            }
            if let Some(n) = next {
                next = Some(schedule::cap(j.schedule, self.zone(), n, now));
            }
            if next != st.next {
                self.plan_next(&j.id, next);
            }
            // Nothing runs from a folder that cannot be written, and a job saved on another PC
            // waits for a run by hand here.
            if self.env.place.read_only() || j.from_another_pc(self.here()) {
                continue;
            }
            if next.is_some_and(|n| n <= now) && !self.is_running(&j.id) {
                let blind = self.blind.borrow().get(&j.id).cloned();
                match blind {
                    Some(why) => self.tell_blind(j, &why),
                    None => self.start(&j.id),
                }
            }
        }
        self.refresh();
    }

    // ---------- runs ----------

    /// Run a job now (a click, or the schedule). Waits for a free slot: two at a time, one per
    /// destination drive.
    pub fn start(&self, id: &str) {
        if self.is_running(id) || self.queue.borrow().iter().any(|q| q == id) || self.blind.borrow().contains_key(id) {
            return;
        }
        let Some(j) = self.job(id) else { return };
        if self.env.place.read_only() {
            return self.say(format!("{} was not started: this copy's folder cannot be written, so backups don't run from here.", j.name));
        }
        let volume = key_of(&j.dest);
        let free = {
            let a = self.active.borrow();
            a.len() < PARALLEL && !a.values().any(|x| x.volume == volume)
        };
        if !free {
            self.queue.borrow_mut().push(id.to_string());
            self.refresh();
            return;
        }
        // Held while the run writes: a restore of this job (here or in another process) and
        // another process's run of it never write at the same time. Not taken: not
        // started; a due run is tried again at the next beat.
        let lock = match crate::instance::lock_run(&self.data_dir(id), self.locks()) {
            Ok(l) => l,
            Err(e) => {
                self.say(if crate::instance::busy(&e) {
                    format!("{} is busy right now (a restore of it, or its lock is in use elsewhere), so it was not started here.", j.name)
                } else {
                    format!("{} was not started: its run lock could not be taken ({}).", j.name, crate::copy::describe(&e))
                });
                return;
            }
        };
        let allow = self.state(id).allow;
        if allow.is_some() {
            self.set_state(id, |s| s.allow = None);
        }
        let mut ctl = Control::default();
        if let Some(h) = self.env.step_hook.clone() {
            ctl.before_step = Some(Box::new(move |rel: &str| h(rel)));
        }
        let ctl = Arc::new(ctl);
        self.active.borrow_mut().insert(id.to_string(), Active { ctl: ctl.clone(), volume, dest: j.dest.clone(), since: self.state(id).since });
        let (tx, wake, zone, data, start) = (self.tx.clone(), self.env.wake.clone(), self.env.zone.clone(), self.data_dir(id), self.now());
        let jid = id.to_string();
        std::thread::spawn(move || {
            let req = run::Request { job: &j, allow, zone: &*zone, start, data: &data };
            let out = run::run(&req, &ctl);
            drop(lock);
            let _ = tx.send(Msg::Ran { job: jid, out });
            wake();
        });
        self.refresh();
    }

    pub fn cancel(&self, id: &str) {
        self.queue.borrow_mut().retain(|q| q != id);
        if let Some(a) = self.active.borrow().get(id) {
            a.ctl.cancel();
        }
        self.refresh();
    }

    pub fn cancel_all(&self) {
        self.queue.borrow_mut().clear();
        for a in self.active.borrow().values() {
            a.ctl.cancel();
        }
        self.refresh();
    }

    /// "Back up now": every job that is not paused (a job saved on another PC waits for its own
    /// Run here).
    pub fn run_all(&self) {
        let ids: Vec<String> = self.jobs.borrow().iter().filter(|j| !j.from_another_pc(self.here())).map(|j| j.id.clone()).collect();
        for id in ids {
            if !self.state(&id).paused {
                self.start(&id);
            }
        }
    }

    /// A job's own Run, pressed: a job saved on another PC becomes this PC's (it runs on its
    /// schedule from now on), then it runs.
    pub fn run_now(&self, id: &str) {
        self.adopt(id);
        self.start(id);
    }

    /// A job a portable copy saved on another PC becomes this PC's, and is saved so.
    fn adopt(&self, id: &str) {
        let Some(here) = self.here.clone() else { return };
        let mine = self.job(id).is_some_and(|j| j.from_another_pc(Some(&here)));
        if !mine {
            return;
        }
        if let Some(j) = self.jobs.borrow_mut().iter_mut().find(|j| j.id == id) {
            j.machine = here;
        }
        let _ = self.save_jobs();
    }

    /// Pause stops the schedule (and a run in progress, between files); resume picks it up,
    /// catching up a run that came due meanwhile a minute from now.
    pub fn toggle_pause(&self, id: &str) {
        let now = self.now();
        let paused = !self.state(id).paused;
        self.set_state(id, move |s| {
            s.paused = paused;
            if !paused && let Some(n) = s.next {
                s.next = Some(schedule::catch_up(n, now));
            }
        });
        if paused {
            self.cancel(id);
        }
        self.refresh();
    }

    pub fn set_all_paused(&self, paused: bool) {
        let ids: Vec<String> = self.jobs.borrow().iter().map(|j| j.id.clone()).collect();
        for id in ids {
            if self.state(&id).paused != paused {
                self.toggle_pause(&id);
            }
        }
    }

    /// "Run anyway" after a safety stop: this one run may go past the limit as far as the stop
    /// on screen said. Only a held job's last stop can be answered.
    pub fn run_anyway(&self, id: &str) {
        let Some(r) = self.last(id).filter(|r| r.result == Outcome::Held) else { return };
        let allow = job::Allowance { remove: r.would_remove, replace: r.would_replace };
        self.set_state(id, move |s| s.allow = Some(allow));
        self.run_now(id);
    }

    /// Take in what the workers sent, start queued runs, and show the result.
    pub fn poll(&self) {
        let mut changed = false;
        // prefs.json went bad while the app ran: the save that just kept it aside is said.
        if self.prefs.take_went_bad() {
            self.toast("prefs.json could not be read when the settings were saved; it was kept as prefs.json.broken, and this window's settings were saved in its place.", ToastKind::Error);
            changed = true;
        }
        while let Ok(m) = self.rx.try_recv() {
            changed = true;
            match m {
                Msg::Ran { job, out } => self.ran(&job, out),
                Msg::Dry { seq, result, free } => self.dry_done(seq, result, free),
                Msg::Probed { seq, probe } => {
                    self.checks.set(self.checks.get().saturating_sub(1));
                    self.probed(seq, probe);
                }
                Msg::Opened { seq, path, there } => {
                    self.checks.set(self.checks.get().saturating_sub(1));
                    self.opened(seq, &path, there);
                }
                Msg::Found { seq, found } => self.found(seq, found),
                Msg::Picked { what, path } => self.picked(what, path),
                Msg::SaveTarget { seq, version, target, when, exists } => {
                    self.checks.set(self.checks.get().saturating_sub(1));
                    self.save_target_looked(seq, version, target, when, exists);
                }
                Msg::Done { result } => match result {
                    Ok(t) => {
                        self.say(t.clone());
                        self.toast(t, ToastKind::Ok);
                        self.search_again();
                    }
                    Err(e) => self.toast(e, ToastKind::Error),
                },
                Msg::Reread { left } => self.reread(left),
            }
        }
        // Free slots go to the queue, oldest first.
        let queued: Vec<String> = std::mem::take(&mut *self.queue.borrow_mut());
        for id in queued {
            self.start(&id);
        }
        if changed || self.running_count() > 0 {
            self.refresh();
        }
    }

    fn ran(&self, id: &str, out: run::Output) {
        let (started, since) = self.active.borrow_mut().remove(id).map(|a| (a.dest, a.since)).unzip();
        let again = self.again.borrow_mut().remove(id);
        let Some(j) = self.job(id) else {
            // Removed while it ran: its history goes now.
            let _ = crate::job::remove_job_dir(&self.env.local, id);
            return;
        };
        let now = self.now();
        match &out.waiting {
            Some(w) => {
                self.waiting.borrow_mut().insert(id.to_string(), w.clone());
                self.set_state(id, move |s| s.next = Some(now + schedule::WAIT_RETRY));
            }
            None => {
                self.waiting.borrow_mut().remove(id);
            }
        }
        if out.claimed {
            // The yes was for the folder this run claimed. One given since for another folder
            // (the job's Into changed while it ran) is still to be used by the next run.
            let same = |d: &Path| started.as_deref().is_none_or(|s| crate::exclude::fold(&s.to_string_lossy()) == crate::exclude::fold(&d.to_string_lossy()));
            if let Some(jj) = self.jobs.borrow_mut().iter_mut().find(|x| x.id == id && same(&x.dest)) {
                jj.adopt = false;
            }
            let _ = self.save_jobs();
        }
        let Some(rec) = out.record else {
            if again {
                self.set_state(id, move |s| s.next = Some(now + schedule::CATCH_UP_DELAY));
            }
            self.refresh();
            return;
        };
        // The folders were changed before this run started, yet by the clock after it: the clock was
        // ahead then and has been put right. The run was of the new folders, so it counts, here and
        // for the command line, which reads the same state. (Changed again since: it does not.)
        let start = rec.start;
        if let Some(t) = since.flatten()
            && t > start
            && self.state(id).since == Some(t)
        {
            self.set_state(id, move |s| s.since = Some(start));
        }
        {
            let mut r = self.recent.borrow_mut();
            let v = r.entry(id.to_string()).or_default();
            v.push(rec.clone());
            let keep = v.len().saturating_sub(RECENT);
            v.drain(..keep);
        }
        if out.waiting.is_none() {
            let next = match rec.result {
                Outcome::Failed => schedule::after_failure(j.schedule, self.zone(), now),
                _ => schedule::after_run(j.schedule, self.zone(), rec.start, now),
            };
            self.set_state(id, move |s| s.next = next);
        }
        if again {
            self.set_state(id, move |s| s.next = Some(now + schedule::CATCH_UP_DELAY));
        }
        // One notification per problem, never for success.
        let problem = match rec.result {
            Outcome::Failed if out.waiting.is_none() => Some(format!("failed: {}", rec.message)),
            Outcome::Held => Some("held".to_string()),
            _ => None,
        };
        let st = self.state(id);
        match problem {
            Some(p) if st.notified.as_deref() != Some(p.as_str()) => {
                let title = if rec.result == Outcome::Held { format!("{} stopped before changing anything", j.name) } else { format!("{} was not backed up", j.name) };
                self.env.shell.notify(&format::shown(&title), &format::shown(&rec.message), 2);
                self.set_state(id, move |s| s.notified = Some(p.clone()));
            }
            Some(_) => {}
            None if matches!(rec.result, Outcome::Ok | Outcome::Warnings) => self.set_state(id, |s| s.notified = None),
            None => {}
        }
        self.detail_ran(id);
    }

    /// Stop everything and leave: runs are cancelled (they stop between files and clean up)
    /// and waited for a few seconds.
    pub fn quit(&self) {
        self.cancel_all();
        let t0 = std::time::Instant::now();
        while self.running_count() > 0 && t0.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(20));
            while let Ok(m) = self.rx.try_recv() {
                if let Msg::Ran { job, out } = m {
                    self.ran(&job, out);
                }
            }
        }
        self.close_window();
        self.prefs.drain();
        self.env.shell.quit();
    }

    // ---------- how things stand ----------

    pub(crate) fn live(&self, id: &str) -> Option<Live> {
        self.active.borrow().get(id).map(|a| a.ctl.snapshot())
    }

    fn last(&self, id: &str) -> Option<Record> {
        self.recent.borrow().get(id).and_then(|v| v.last().cloned())
    }

    /// The job's folders were changed in its Settings and no run has started since: its last
    /// run, if any, was of the old folders.
    fn moved(&self, id: &str) -> bool {
        self.state(id).since.is_some_and(|t| self.last(id).is_none_or(|r| r.start < t))
    }

    pub(crate) fn ticks(&self, id: &str) -> Vec<i32> {
        let r = self.recent.borrow();
        let Some(v) = r.get(id) else { return Vec::new() };
        v[v.len().saturating_sub(24)..].iter().map(|r| outcome_state(r.result)).collect()
    }

    fn next_text(&self, j: &Job, st: &JobState) -> String {
        let now = self.now();
        if st.paused {
            return "Paused".into();
        }
        if self.is_running(&j.id) {
            return String::new();
        }
        if self.queue.borrow().iter().any(|q| q == &j.id) {
            return "Waiting for its turn".into();
        }
        // Nothing runs from a folder that cannot be written, by hand either.
        if self.env.place.read_only() {
            return "Doesn't run from here".into();
        }
        if j.from_another_pc(self.here()) {
            return if j.machine.is_empty() { NO_PC_SAVED } else { FROM_ANOTHER_PC }.into();
        }
        if self.waiting.borrow().contains_key(&j.id) {
            return match st.next {
                Some(n) => format!("Looking again {}", format::at(self.zone(), n, now)),
                None => String::new(),
            };
        }
        match (j.schedule, st.next) {
            (Schedule::Manual, None) => "Manual only".into(),
            (_, Some(n)) if n <= now + 30 => "Next: now".into(),
            (_, Some(n)) => format!("Next {}", format::at(self.zone(), n, now)),
            (_, None) => String::new(),
        }
    }

    pub(crate) fn standing(&self, j: &Job) -> Standing {
        let st = self.state(&j.id);
        let next = self.next_text(j, &st);
        let now = self.now();
        if let Some(l) = self.live(&j.id) {
            let (line, progress) = live_line(&l);
            return Standing { state: 2, line, next, progress, held: false };
        }
        // Its state is unknown: said, never "not backed up yet".
        if let Some(why) = self.blind.borrow().get(&j.id) {
            return Standing { state: 3, line: format!("Could not read its saved state ({why}); trying again"), next: String::new(), progress: -2.0, held: false };
        }
        // A run that started before the job's folders were changed says nothing about them.
        let moved = self.moved(&j.id);
        let last = self.last(&j.id).filter(|_| !moved);
        let held = last.as_ref().is_some_and(|r| r.result == Outcome::Held);
        // A paused job is paused, whatever it was waiting for.
        if !st.paused
            && let Some(w) = self.waiting.borrow().get(&j.id)
        {
            return Standing { state: 3, line: format!("Waiting for {}", w.display()), next, progress: -2.0, held: false };
        }
        let (mut state, line) = match &last {
            None if moved => (0, NOT_SINCE_MOVED.to_string()),
            None => (0, "Not backed up yet".to_string()),
            Some(r) => {
                let ago = format::ago(self.zone(), r.end, now);
                match r.result {
                    Outcome::Ok => (1, format!("Backed up {ago}")),
                    Outcome::Warnings if r.failed == 0 => (3, format!("Backed up {ago}; {}", r.message)),
                    Outcome::Warnings => (3, format!("Backed up {ago}; {} failed", format::files(r.failed))),
                    Outcome::Failed => (4, r.message.clone()),
                    Outcome::Held => (4, format!("Stopped: it would {}", run::held_what(r.would_remove, r.would_replace))),
                    Outcome::Cancelled => (3, format!("Cancelled {ago}")),
                }
            }
        };
        if st.paused {
            state = 5;
        }
        Standing { state, line, next, progress: -2.0, held }
    }

    /// The status card: one sentence for "is everything backed up?", the next run, the tray.
    pub(crate) fn overall(&self) -> (i32, String, String) {
        let jobs = self.jobs.borrow().clone();
        let now = self.now();
        if let Some(p) = self.list_problem.borrow().clone() {
            let sub = if self.store.unreadable() { "Trying again every 30 seconds." } else { "Add a backup to start." };
            return (4, p, sub.into());
        }
        if jobs.is_empty() {
            return (0, "Nothing is backed up yet.".into(), "Add a backup to start.".into());
        }
        let all: Vec<(Job, Standing)> = jobs.into_iter().map(|j| {
            let s = self.standing(&j);
            (j, s)
        }).collect();
        // The next scheduled run, for the second line (for a job waiting for its drive, the next
        // look for it: that is not a backup). A job that only runs by hand here (`tick`) is not
        // about to run, whatever its schedule says.
        let by_hand = |j: &Job| self.env.place.read_only() || j.from_another_pc(self.here());
        let next = all
            .iter()
            .filter_map(|(j, _)| {
                let st = self.state(&j.id);
                let waits = self.waiting.borrow().get(&j.id).cloned();
                if st.paused || self.is_running(&j.id) || by_hand(j) { None } else { st.next.map(|n| (n, j.name.clone(), waits)) }
            })
            .min();
        let sub = match next {
            Some((n, name, Some(w))) => format!("Looking for {} again {} · {name}", w.display(), format::at(self.zone(), n, now)),
            Some((n, name, None)) if n <= now + 30 => format!("Next backup now · {name}"),
            Some((n, name, None)) => format!("Next backup {} · {name}", format::at(self.zone(), n, now)),
            None if self.running_count() > 0 => String::new(),
            None if self.env.place.read_only() => "Backups don't run from here".into(),
            None if all.iter().any(|(j, _)| by_hand(j) && j.schedule != Schedule::Manual && !self.state(&j.id).paused) => "Waiting for a run by hand".into(),
            None => "No backups scheduled".into(),
        };
        let running: Vec<&(Job, Standing)> = all.iter().filter(|(_, s)| s.state == 2).collect();
        if !running.is_empty() {
            let head = if running.len() == 1 {
                format!("Backing up {}: {}", running[0].0.name, running[0].1.line)
            } else {
                format!("Backing up {} and {}: {}", running[0].0.name, running[1].0.name, running[0].1.line)
            };
            return (2, head, sub);
        }
        let bad: Vec<&(Job, Standing)> = all.iter().filter(|(_, s)| s.state == 4).collect();
        if bad.len() > 1 {
            return (4, format!("{} backups need attention.", bad.len()), sub);
        }
        if let Some((j, _)) = bad.first() {
            let r = self.last(&j.id).unwrap_or_default();
            let head = if r.result == Outcome::Held {
                format!("{} stopped before changing anything: its run would {}.", j.name, run::held_what(r.would_remove, r.would_replace))
            } else {
                format!("{} failed: {}", j.name, r.message)
            };
            return (4, head, sub);
        }
        let warn: Vec<&(Job, Standing)> = all.iter().filter(|(_, s)| s.state == 3).collect();
        if let Some((j, s)) = warn.first() {
            let head = if let Some(w) = self.waiting.borrow().get(&j.id) {
                format!("{} could not reach {}: waiting.", j.name, w.display())
            } else if let Some(r) = self.last(&j.id).filter(|r| r.result == Outcome::Warnings && r.failed == 0) {
                format!("{} was backed up {}, but: {}", j.name, format::ago(self.zone(), r.end, now), r.message)
            } else if let Some(r) = self.last(&j.id).filter(|r| r.result == Outcome::Warnings) {
                format!("{} was backed up {}, but {} could not be copied.", j.name, format::ago(self.zone(), r.end, now), format::files(r.failed))
            } else {
                format!("{}: {}.", j.name, s.line)
            };
            return (3, if warn.len() > 1 { format!("{head} And {} more.", warn.len() - 1) } else { head }, sub);
        }
        let paused: Vec<&(Job, Standing)> = all.iter().filter(|(_, s)| s.state == 5).collect();
        if paused.len() == all.len() {
            return (5, if all.len() == 1 { format!("{} is paused.", all[0].0.name) } else { "All backups are paused.".into() }, sub);
        }
        if let Some((j, _)) = all.iter().find(|(_, s)| s.state == 0) {
            let what = if self.moved(&j.id) { "has not been backed up since its folders were changed." } else { "has not been backed up yet." };
            return (0, format!("{} {what}", j.name), sub);
        }
        // All good: as old as the least recent backup.
        let oldest = all.iter().filter(|(_, s)| s.state == 1).filter_map(|(j, _)| self.last(&j.id).map(|r| r.end)).min();
        let mut head = match oldest {
            Some(t) => format!("All good. Everything was backed up {}.", format::ago(self.zone(), t, now)),
            None => "All good.".into(),
        };
        if !paused.is_empty() {
            head = format!("{head} {} paused.", if paused.len() == 1 { paused[0].0.name.clone() } else { format!("{} backups", paused.len()) });
        }
        (1, head, sub)
    }

    pub(crate) fn tray_state(state: i32) -> TrayState {
        match state {
            1 => TrayState::Ok,
            2 => TrayState::Running,
            3 => TrayState::Warn,
            4 => TrayState::Error,
            5 => TrayState::Paused,
            _ => TrayState::Idle,
        }
    }

    /// Everything on screen and in the tray, from the state above.
    pub fn refresh(&self) {
        let (state, head, _) = self.overall();
        let mut tip = format::shown(&format!("VibeBackup: {head}"));
        if tip.chars().count() > 120 {
            tip = tip.chars().take(119).collect::<String>() + "…";
        }
        self.env.shell.tray(Self::tray_state(state), &tip);
        self.refresh_view();
    }

    // ---------- the tray ----------

    pub fn on_tray(&self, ev: crate::tray::Event) {
        use crate::tray::Event;
        match ev {
            Event::Open | Event::Balloon => {
                self.open_window();
            }
            Event::Quit => self.quit(),
            Event::Menu => {
                let any = !self.jobs.borrow().is_empty();
                let all_paused = any && self.jobs.borrow().iter().all(|j| self.state(&j.id).paused);
                let entries = vec![
                    (1, "Open VibeBackup".to_string(), true, false),
                    (0, String::new(), true, false),
                    (2, "Back up now".to_string(), any && !all_paused, false),
                    (3, if all_paused { "Resume all".to_string() } else { "Pause all".to_string() }, any, false),
                    (0, String::new(), true, false),
                    (4, "Quit".to_string(), true, false),
                ];
                match self.env.shell.menu(&entries) {
                    Some(1) => {
                        self.open_window();
                    }
                    Some(2) => self.run_all(),
                    Some(3) => self.set_all_paused(!all_paused),
                    Some(4) => self.quit(),
                    _ => {}
                }
            }
        }
    }

    // ---------- toasts ----------

    pub fn toast(&self, text: impl Into<String>, kind: ToastKind) {
        let id = self.toast_seq.get() + 1;
        self.toast_seq.set(id);
        let text = text.into();
        {
            let mut t = self.toasts.borrow_mut();
            t.retain(|(_, x, _)| *x != text);
            t.push((id, text, kind));
            let n = t.len();
            if n > 3 {
                t.drain(..n - 3);
            }
        }
        // Good news goes by itself; a problem stays until it is dismissed.
        if kind != ToastKind::Error {
            self.arm_toast(id);
        }
        self.refresh_view();
    }

    /// A good-news toast's clock (the family rule): it goes after its time, but not while a
    /// dialog is open (it may not have been read); when the last dialog closes it gets its full
    /// time again (`dialogs_closed`). Only the newest arming of a toast counts.
    fn arm_toast(&self, id: i32) {
        let seq = {
            let mut t = self.toast_time.borrow_mut();
            let g = t.entry(id).or_insert(0);
            *g += 1;
            *g
        };
        let me = self.me.clone();
        slint::Timer::single_shot(std::time::Duration::from_secs(TOAST_SECS), move || {
            let Some(app) = me.upgrade() else { return };
            let current = app.toast_time.borrow().get(&id) == Some(&seq);
            let dialog = app.view.borrow().as_ref().is_some_and(|v| v.ui.get_dialog_open());
            if current && !dialog {
                app.dismiss_toast(id);
            }
        });
    }

    pub(crate) fn dialogs_closed(&self) {
        let ids: Vec<i32> = self.toast_time.borrow().keys().copied().collect();
        for id in ids {
            self.arm_toast(id);
        }
    }

    /// A line in the status bar that goes after a while.
    pub(crate) fn say(&self, text: impl Into<String>) {
        *self.note.borrow_mut() = text.into();
        let me = self.me.clone();
        let t = slint::Timer::default();
        t.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(10), move || {
            if let Some(app) = me.upgrade() {
                app.note.borrow_mut().clear();
                app.refresh_view();
            }
        });
        *self.note_timer.borrow_mut() = Some(t);
        self.refresh_view();
    }

    pub(crate) fn dismiss_toast(&self, id: i32) {
        self.toasts.borrow_mut().retain(|(i, _, _)| *i != id);
        self.toast_time.borrow_mut().remove(&id);
        self.refresh_view();
    }

    pub(crate) fn take_pending(&self) -> Vec<String> {
        std::mem::take(&mut *self.pending.borrow_mut())
    }

    pub(crate) fn sender(&self) -> (Sender<Msg>, Arc<dyn Fn() + Send + Sync>) {
        (self.tx.clone(), self.env.wake.clone())
    }

    // ---------- for tests ----------

    /// Wait (really) until no run is active, taking in their results. Tests only: the app
    /// itself never blocks the UI thread on a run.
    pub fn settle(&self) {
        let t0 = std::time::Instant::now();
        loop {
            self.poll();
            if self.running_count() == 0 && self.queue.borrow().is_empty() {
                // One more for messages sent at the very end (dry runs, searches).
                std::thread::sleep(std::time::Duration::from_millis(5));
                self.poll();
                return;
            }
            assert!(t0.elapsed().as_secs() < 30, "runs did not finish");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Wait (really) until the window's looks at folders have answered. Tests only.
    pub fn settle_checks(&self) {
        let t0 = std::time::Instant::now();
        loop {
            self.poll();
            if self.checks.get() == 0 {
                return;
            }
            assert!(t0.elapsed().as_secs() < 30, "folder checks did not answer");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Wait for a message from a worker that is not a run (dry run, search, restore).
    pub fn settle_for(&self, ms: u64) {
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_millis() < ms as u128 {
            self.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    pub fn live_of(&self, id: &str) -> Option<Live> {
        self.live(id)
    }

    pub fn cancel_handle(&self, id: &str) -> Option<Arc<Control>> {
        self.active.borrow().get(id).map(|a| a.ctl.clone())
    }

    pub fn jobs_now(&self) -> Vec<Job> {
        self.jobs.borrow().clone()
    }

    pub fn blind_now(&self, id: &str) -> bool {
        self.blind.borrow().contains_key(id)
    }

    pub fn state_of(&self, id: &str) -> JobState {
        self.state(id)
    }

    pub fn history_of(&self, id: &str) -> Vec<Record> {
        self.recent.borrow().get(id).cloned().unwrap_or_default()
    }
}

pub(crate) fn outcome_state(o: Outcome) -> i32 {
    match o {
        Outcome::Ok => 1,
        Outcome::Warnings | Outcome::Cancelled => 3,
        Outcome::Failed | Outcome::Held => 4,
    }
}

/// A running job's line and progress (0..1, or -1 while the size is not known yet).
pub(crate) fn live_line(l: &Live) -> (String, f32) {
    match l.phase {
        Phase::Starting => ("Starting".into(), -1.0),
        Phase::Comparing => (format!("comparing, {} files so far", count(l.scanned)), -1.0),
        Phase::Copying if l.files_total == 0 => ("nothing new to copy".into(), -1.0),
        Phase::Copying => {
            let p = if l.bytes_total > 0 { l.bytes_done as f32 / l.bytes_total as f32 } else { l.files_done as f32 / l.files_total as f32 };
            (
                format!("{} of {} files, {} of {}", count(l.files_done), count(l.files_total), format::bytes(l.bytes_done), format::bytes(l.bytes_total)),
                p.clamp(0.0, 1.0),
            )
        }
        Phase::Removing => ("moving removed files to old versions".into(), -1.0),
        Phase::Tidying => ("tidying old versions".into(), -1.0),
    }
}
