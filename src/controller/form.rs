//! The job form (New backup dialog, a job's Settings tab): read, check, dry run, save.

use super::{App, Msg, Pick};
use crate::exclude::{self, fold};
use crate::job::{self, Job, KEEP_CHOICES, SAFETY_CHOICES};
use crate::plan::{Mode, Plan};
use crate::schedule::{self, INTERVALS, Schedule};
use crate::{Chip, ChipLine, Form, Note, ToastKind};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct FormState {
    /// Which job the form edits; None: a new one (the dialog).
    pub editing: Option<String>,
    pub open: bool,
    pub exclusions: Vec<String>,
    /// The name the form filled in from the source (replaced when the source changes, unless
    /// the user typed their own).
    pub auto_name: String,
    /// The destination the confirm question was about (a new one asks again).
    pub confirm_for: String,
    pub dry_seq: u64,
    pub dry: Option<Note>,
    /// What the form showed when it opened (Settings: is anything changed?).
    pub original: Option<Job>,
    /// The dialog counts by itself once both folders are good (after typing pauses).
    pub dry_timer: Option<slint::Timer>,
    pub dry_ctl: Option<std::sync::Arc<crate::run::Control>>,
    /// The folders as last looked at (on a worker: a share that does not answer takes ~20 s)
    /// and which source, destination and job that was for; the look awaited (newest wins).
    pub probe_key: String,
    pub probe: Option<job::Probe>,
    pub probe_wait: u64,
}

/// What a look at the folders depends on.
fn probe_key(j: &Job) -> String {
    format!("{}\n{}\n{}", fold(&j.source.to_string_lossy()), fold(&j.dest.to_string_lossy()), j.id)
}

/// Chips are packed into lines this wide (the form's chip column).
const CHIP_ROOM: f32 = 430.0;

fn chip_width(t: &str) -> f32 {
    t.chars().count() as f32 * 7.03 + 31.0
}

pub(crate) fn pack(items: &[String]) -> Vec<ChipLine> {
    let mut lines: Vec<Vec<Chip>> = vec![];
    let mut used = CHIP_ROOM + 1.0;
    for (i, t) in items.iter().enumerate() {
        let w = chip_width(t);
        if used + 4.0 + w > CHIP_ROOM {
            lines.push(vec![]);
            used = -4.0;
        }
        used += 4.0 + w;
        lines.last_mut().unwrap().push(Chip { text: t.into(), index: i as i32 });
    }
    lines.into_iter().map(|c| ChipLine { chips: ModelRc::new(VecModel::from(c)) }).collect()
}

fn schedule_index(s: Schedule) -> (i32, String) {
    match s {
        Schedule::Every { minutes } => (INTERVALS.iter().position(|&m| m == minutes).unwrap_or(2) as i32, "03:00".into()),
        Schedule::Daily { minute } => (5, schedule::hhmm(minute)),
        Schedule::Manual => (6, "03:00".into()),
    }
}

impl App {
    fn with_form<R>(&self, f: impl FnOnce(&Form) -> R) -> Option<R> {
        let v = self.view.borrow();
        let v = v.as_ref()?;
        Some(f(&v.ui.global::<Form>()))
    }

    /// The New backup dialog, with the defaults.
    pub(crate) fn new_job(&self) {
        // A portable copy never asks: it never starts with Windows.
        let first = !self.env.place.portable() && self.jobs.borrow().is_empty() && !self.prefs.load().autostart_asked;
        self.fill_form(&Job::default(), None);
        self.with_form(|f| {
            f.set_show_autostart(first);
            f.set_autostart(true);
        });
        if let Some(v) = self.view.borrow().as_ref() {
            v.ui.set_job_dialog_open(true);
        }
        self.form.borrow_mut().open = true;
        self.form_changed();
    }

    pub(crate) fn fill_form(&self, j: &Job, editing: Option<String>) {
        let (sched, time) = schedule_index(j.schedule);
        {
            let mut st = self.form.borrow_mut();
            // The same folders (a Save or Revert in Settings): keep their look, done or under
            // way; on a NAS that is off a new one would take the SMB timeout again.
            let same = st.probe_key == probe_key(j);
            let (probe_key, probe, probe_wait) = if same { (st.probe_key.clone(), st.probe.clone(), st.probe_wait) } else { (String::new(), None, 0) };
            // A dry run of the form this one replaces stops.
            if let Some(c) = st.dry_ctl.take() {
                c.cancel();
            }
            *st = super::form::FormState {
                editing: editing.clone(),
                open: true,
                exclusions: j.exclusions.clone(),
                auto_name: if editing.is_some() { String::new() } else { j.name.clone() },
                confirm_for: j.dest.to_string_lossy().into(),
                dry_seq: st.dry_seq + 1,
                dry: None,
                original: editing.as_ref().map(|_| j.clone()),
                dry_timer: None,
                dry_ctl: None,
                probe_key,
                probe,
                probe_wait,
            };
        }
        self.with_form(|f| {
            f.set_source(j.source.to_string_lossy().as_ref().into());
            f.set_dest(j.dest.to_string_lossy().as_ref().into());
            f.set_name(j.name.as_str().into());
            f.set_mode(if j.mode == Mode::Copy { 1 } else { 0 });
            f.set_schedule(sched);
            f.set_time(time.into());
            f.set_keep(KEEP_CHOICES.iter().position(|&k| k == j.keep_days).unwrap_or(1) as i32);
            f.set_safety(SAFETY_CHOICES.iter().position(|&s| s == j.safety).unwrap_or(0) as i32);
            f.set_hour_tolerance(j.hour_tolerance);
            f.set_confirmed(j.adopt);
            f.set_show_autostart(false);
            f.set_dry_busy(false);
        });
    }

    pub(crate) fn close_form(&self) {
        self.stop_dry();
        self.form.borrow_mut().open = false;
        self.form.borrow_mut().dry_seq += 1;
        if let Some(v) = self.view.borrow().as_ref() {
            v.ui.set_job_dialog_open(false);
        }
    }

    /// The job the form describes, or what is wrong with its fields.
    fn form_job(&self) -> Result<(Job, bool), Vec<String>> {
        let st = self.form.borrow();
        let base = match &st.editing {
            Some(id) => self.job(id).unwrap_or_default(),
            None => Job::default(),
        };
        let exclusions = st.exclusions.clone();
        drop(st);
        self.with_form(|f| {
            let mut errors = Vec::new();
            let mut j = base.clone();
            let src = f.get_source().to_string();
            let dst = f.get_dest().to_string();
            match crate::scan::normalize(&src) {
                Ok(p) => j.source = p,
                Err(e) if src.trim().is_empty() => {
                    j.source = PathBuf::new();
                    let _ = e;
                }
                Err(e) => errors.push(format!("Back up: {e}")),
            }
            match crate::scan::normalize(&dst) {
                Ok(p) => j.dest = p,
                Err(e) if dst.trim().is_empty() => {
                    j.dest = PathBuf::new();
                    let _ = e;
                }
                Err(e) => errors.push(format!("Into: {e}")),
            }
            j.name = f.get_name().trim().to_string();
            j.mode = if f.get_mode() == 1 { Mode::Copy } else { Mode::Mirror };
            j.schedule = match f.get_schedule() {
                i @ 0..=4 => Schedule::Every { minutes: INTERVALS[i as usize] },
                5 => match schedule::parse_hhmm(&f.get_time()) {
                    Some(m) => Schedule::Daily { minute: m },
                    None => {
                        errors.push("Type the time of day as HH:MM (like 03:00).".into());
                        Schedule::Daily { minute: 180 }
                    }
                },
                _ => Schedule::Manual,
            };
            j.keep_days = KEEP_CHOICES[f.get_keep().clamp(0, KEEP_CHOICES.len() as i32 - 1) as usize];
            j.safety = SAFETY_CHOICES[f.get_safety().clamp(0, SAFETY_CHOICES.len() as i32 - 1) as usize];
            j.hour_tolerance = f.get_hour_tolerance();
            j.exclusions = exclusions;
            if errors.is_empty() { Ok((j, f.get_confirmed())) } else { Err(errors) }
        })
        .unwrap_or_else(|| Err(vec!["The window is closed.".into()]))
    }

    /// Any edit: fill in the name, check what can be checked, say what is wrong.
    pub(crate) fn form_changed(&self) {
        // The name follows the source until the user types one of their own.
        let src = self.with_form(|f| (f.get_source().to_string(), f.get_name().to_string()));
        if let Some((src, name)) = src {
            let auto = self.form.borrow().auto_name.clone();
            if (name.trim().is_empty() || name == auto) && self.form.borrow().editing.is_none() {
                let n = crate::scan::normalize(&src).map(|p| job::default_name(&p)).unwrap_or_default();
                if n != name {
                    self.with_form(|f| f.set_name(n.as_str().into()));
                }
                self.form.borrow_mut().auto_name = n;
            }
        }
        // A new destination asks its question again.
        let dest = self.with_form(|f| f.get_dest().to_string()).unwrap_or_default();
        if fold(&dest) != fold(&self.form.borrow().confirm_for) {
            self.form.borrow_mut().confirm_for = dest;
            self.with_form(|f| f.set_confirmed(false));
        }
        // What was counted is stale now; the dialog counts again when typing pauses.
        self.stop_dry();
        self.form.borrow_mut().dry = None;
        self.form_check();
        self.arm_dry();
    }

    /// The New backup dialog counts by itself once both folders check out (looked at, no
    /// errors) and typing pauses.
    fn arm_dry(&self) {
        {
            let st = self.form.borrow();
            if st.editing.is_some() || !st.open || st.dry.is_some() {
                return;
            }
        }
        let ready = self.form_job().ok().is_some_and(|(j, c)| {
            !j.source.as_os_str().is_empty()
                && !j.dest.as_os_str().is_empty()
                && self.probe_for(&j).is_some_and(|p| job::check(&j, &self.jobs.borrow(), c, Some(&p)).errors.is_empty())
        });
        if ready {
            let me = self.me.clone();
            let t = slint::Timer::default();
            t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(600), move || {
                if let Some(app) = me.upgrade() {
                    app.dry_run();
                }
            });
            self.form.borrow_mut().dry_timer = Some(t);
        }
    }

    /// The form's folders as looked at, if that look was for these folders.
    fn probe_for(&self, j: &Job) -> Option<job::Probe> {
        let st = self.form.borrow();
        if st.probe_key == probe_key(j) { st.probe.clone() } else { None }
    }

    /// Look at the folders on a worker, unless that look is already done or under way. Only the
    /// newest look counts.
    fn look(&self, j: &Job) {
        let key = probe_key(j);
        if self.form.borrow().probe_key == key {
            return;
        }
        let seq = self.next_seq();
        {
            let mut st = self.form.borrow_mut();
            st.probe_key = key;
            st.probe = None;
            st.probe_wait = seq;
        }
        let (tx, wake) = self.sender();
        let j = j.clone();
        self.checks.set(self.checks.get() + 1);
        std::thread::spawn(move || {
            let probe = job::probe(&j);
            let _ = tx.send(Msg::Probed { seq, probe });
            wake();
        });
    }

    pub(crate) fn probed(&self, seq: u64, probe: job::Probe) {
        if self.form.borrow().probe_wait != seq {
            return; // the folders changed since, or the form closed
        }
        self.form.borrow_mut().probe = Some(probe);
        self.form_check();
        self.arm_dry();
    }

    /// The form back to empty (the window closed, Settings left, the detail closed): a dry run
    /// still counting is cancelled, and its number goes on from where it was, so an old count can
    /// never match the next form's and stand as its preview.
    pub(crate) fn reset_form(&self) {
        self.stop_dry();
        let dry_seq = self.form.borrow().dry_seq;
        *self.form.borrow_mut() = FormState { dry_seq, ..Default::default() };
    }

    /// Tests: the dry run's number and, while one is under way, its control.
    pub fn dry_probe(&self) -> (u64, Option<std::sync::Arc<crate::run::Control>>) {
        let st = self.form.borrow();
        (st.dry_seq, st.dry_ctl.clone())
    }

    fn stop_dry(&self) {
        let mut st = self.form.borrow_mut();
        st.dry_timer = None;
        if let Some(c) = st.dry_ctl.take() {
            c.cancel();
        }
        st.dry_seq += 1;
        drop(st);
        self.with_form(|f| f.set_dry_busy(false));
    }

    fn form_check(&self) {
        let mut notes: Vec<Note> = Vec::new();
        let mut confirm = String::new();
        let mut can_save = false;
        let dirty = match self.form_job() {
            Err(errors) => {
                notes.extend(errors.into_iter().map(|t| Note { text: crate::format::shown(&t).into(), kind: 2 }));
                // Something was typed that is not right yet: there is something to revert.
                self.form.borrow().original.is_some()
            }
            Ok((j, confirmed)) => {
                let others = self.jobs.borrow().clone();
                let filled = !j.source.as_os_str().is_empty() && !j.dest.as_os_str().is_empty();
                let probe = if filled { self.probe_for(&j) } else { None };
                if filled && probe.is_none() {
                    self.look(&j);
                }
                let c = if filled { job::check(&j, &others, confirmed, probe.as_ref()) } else { job::Check::default() };
                notes.extend(c.errors.iter().map(|t| Note { text: crate::format::shown(t).into(), kind: 2 }));
                notes.extend(c.warnings.iter().map(|t| Note { text: crate::format::shown(t).into(), kind: 1 }));
                if filled && probe.is_none() && c.ok() {
                    notes.push(Note { text: "Checking the folders…".into(), kind: 0 });
                }
                // The question stays on screen once answered (so "yes" can be taken back).
                let ask = if filled { job::check(&j, &others, false, probe.as_ref()).confirm } else { None };
                if let Some(q) = ask {
                    confirm = q;
                }
                can_save = filled && probe.is_some() && c.ok() && c.confirm.is_none();
                let st = self.form.borrow();
                match &st.original {
                    Some(o) => {
                        let mut a = o.clone();
                        a.adopt = false;
                        let mut b = j.clone();
                        b.adopt = false;
                        a != b || (!confirm.is_empty() && confirmed)
                    }
                    None => true,
                }
            }
        };
        if let Some(d) = self.form.borrow().dry.clone() {
            notes.push(d);
        }
        let ex = self.form.borrow().exclusions.clone();
        let has_dev = exclude::DEVELOPER.iter().all(|d| ex.iter().any(|e| fold(e) == fold(d)));
        self.with_form(|f| {
            f.set_notes(ModelRc::new(VecModel::from(notes)));
            f.set_confirm(crate::format::shown(&confirm).into());
            f.set_can_save(can_save);
            f.set_dirty(dirty);
            f.set_chips(ModelRc::new(VecModel::from(pack(&ex))));
            f.set_has_dev(has_dev);
        });
    }

    pub(crate) fn form_browse(&self, which: i32) {
        let current = self.with_form(|f| if which == 0 { f.get_source() } else { f.get_dest() }.to_string()).unwrap_or_default();
        // Only a folder on a drive of this PC: a share that does not answer would hold the picker.
        let start = crate::dialogs::local_start(crate::scan::normalize(&current).ok());
        let (tx, wake) = self.sender();
        let what = if which == 0 { Pick::Source } else { Pick::Dest };
        let title = if which == 0 { "The folder to back up" } else { "Where the backup goes" };
        self.env.shell.pick_folder(
            self.owner(),
            title,
            start,
            Box::new(move |path| {
                let _ = tx.send(Msg::Picked { what, path });
                wake();
            }),
        );
    }

    pub(crate) fn picked(&self, what: Pick, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        match what {
            Pick::Source | Pick::Dest => {
                let s: SharedString = path.to_string_lossy().as_ref().into();
                self.with_form(|f| if matches!(what, Pick::Source) { f.set_source(s) } else { f.set_dest(s) });
                self.form_changed();
            }
            Pick::SaveAs { job, version, when } => self.save_as_picked(&job, version, path, when),
        }
    }

    pub(crate) fn chip_add(&self, t: String) {
        match exclude::valid_pattern(&t) {
            Ok(p) => {
                let mut st = self.form.borrow_mut();
                if !st.exclusions.iter().any(|e| fold(e) == fold(&p)) {
                    st.exclusions.push(p);
                }
                drop(st);
                self.with_form(|f| f.set_chip_seq(f.get_chip_seq() + 1));
            }
            Err(e) => {
                if !t.trim().is_empty() {
                    self.toast(e, ToastKind::Error);
                }
            }
        }
        self.form_changed();
    }

    pub(crate) fn chip_remove(&self, i: i32) {
        {
            let mut st = self.form.borrow_mut();
            if i >= 0 && (i as usize) < st.exclusions.len() {
                st.exclusions.remove(i as usize);
            }
        }
        self.form_changed();
    }

    pub(crate) fn chip_developer(&self) {
        {
            let mut st = self.form.borrow_mut();
            for d in exclude::DEVELOPER {
                if !st.exclusions.iter().any(|e| fold(e) == fold(d)) {
                    st.exclusions.push(d.to_string());
                }
            }
        }
        self.form_changed();
    }

    /// What the next run would do, counted on a worker (nothing is written).
    pub(crate) fn dry_run(&self) {
        let job = match self.form_job() {
            Ok((j, _)) if !j.source.as_os_str().is_empty() => j,
            _ => {
                self.form.borrow_mut().dry = Some(Note { text: "Choose the folder to back up first.".into(), kind: 2 });
                self.form_check();
                return;
            }
        };
        let seq = {
            let mut st = self.form.borrow_mut();
            st.dry_seq += 1;
            st.dry = Some(Note { text: "Counting…".into(), kind: 0 });
            st.dry_seq
        };
        self.with_form(|f| f.set_dry_busy(true));
        self.form_check();
        let (tx, wake) = self.sender();
        let ctl = std::sync::Arc::new(crate::run::Control::default());
        if let Some(old) = self.form.borrow_mut().dry_ctl.replace(ctl.clone()) {
            old.cancel();
        }
        std::thread::spawn(move || {
            let result = crate::run::dry_run(&job, &ctl);
            // Here too, not on the UI thread: it walks up the destination's path.
            let free = if result.is_ok() { job::free_space(&job.dest) } else { None };
            let _ = tx.send(Msg::Dry { seq, result, free });
            wake();
        });
    }

    pub(crate) fn dry_done(&self, seq: u64, result: Result<Plan, String>, free: Option<u64>) {
        if self.form.borrow().dry_seq != seq {
            return; // a newer one is on its way, or the form closed
        }
        let dest = self.form_job().ok().map(|(j, _)| j);
        let note = match result {
            Err(e) => Note { text: e.into(), kind: 2 },
            Ok(p) => {
                use crate::format::{bytes, count, files};
                let first = p.dest_files == 0 && p.removed_files == 0;
                let mut t = if p.files_to_copy() == 0 && p.doomed() == 0 {
                    format!("The backup is up to date ({} in the source, {}).", files(p.source_files), bytes(p.source_bytes))
                } else if first {
                    format!("First run will copy {}, {}.", files(p.files_to_copy()), bytes(p.copy_bytes))
                } else {
                    let mut s = format!("Next run will copy {} ({})", files(p.files_to_copy()), bytes(p.copy_bytes));
                    if p.removed_files > 0 {
                        s += &format!(" and move {} to old versions", count(p.removed_files));
                    }
                    s + "."
                };
                if !p.skipped.is_empty() {
                    t += &format!(" {} skipped (links, online-only files).", count(p.skipped.len() as u64));
                }
                let mut kind = 3;
                // Partial says partial: what could not be read or compared is not in the count.
                if let Some((rel, why)) = p.problems.first() {
                    let n = p.problems.len() as u64;
                    t += &format!(
                        " {} could not be read or compared and {} not counted ({}{}: {}).",
                        if n == 1 { "1 item".to_string() } else { format!("{} items", count(n)) },
                        if n == 1 { "is" } else { "are" },
                        if n > 1 { "first " } else { "" },
                        rel,
                        why.trim_end_matches('.')
                    );
                    kind = 1;
                }
                if let Some(j) = &dest {
                    if let crate::plan::Verdict::Stop { remove, replace } = crate::plan::check(&p, j.safety) {
                        t += &format!(" It would stop at the safety limit ({}): run it once anyway from its card.", crate::run::held_what(remove, replace));
                        kind = 1;
                    }
                    if let Some(free) = free
                        && free < p.copy_bytes
                    {
                        t += &format!(" It needs {}; {} has {} free.", bytes(p.copy_bytes), crate::scan::root_of(&j.dest).display(), bytes(free));
                        kind = 1;
                    }
                }
                Note { text: crate::format::shown(&t).into(), kind }
            }
        };
        self.form.borrow_mut().dry = Some(note);
        self.with_form(|f| f.set_dry_busy(false));
        self.form_check();
    }

    /// Save: a new job (its first run starts at once, unless it is manual) or the edited one.
    pub(crate) fn form_save(&self) {
        let (mut j, confirmed) = match self.form_job() {
            Ok(x) => x,
            Err(_) => return self.form_check(),
        };
        let others = self.jobs.borrow().clone();
        // Not before the folders have been looked at (Save is disabled until then anyway).
        let Some(probe) = self.probe_for(&j) else { return self.form_check() };
        let c = job::check(&j, &others, confirmed, Some(&probe));
        if !c.ok() || c.confirm.is_some() {
            return self.form_check();
        }
        let needed = job::check(&j, &others, false, Some(&probe)).confirm.is_some();
        j.adopt = needed && confirmed;
        let editing = self.form.borrow().editing.clone();
        // A job whose folders are chosen here is saved with this PC when portable; an edit that
        // keeps them keeps the job's PC (one from another PC waits for its Run here).
        let base = editing.as_deref().and_then(|id| self.job(id));
        // A yes saved earlier on this visit that a run has used up since: the form still has its
        // tick and its old look at the folder. It is not saved again, and the folder is looked at
        // anew. (A yes given on this visit to the job's own folder is a new one.)
        let had_yes = self.form.borrow().original.as_ref().is_some_and(|o| o.adopt);
        if had_yes && base.as_ref().is_some_and(|b| !b.adopt && fold(&b.dest.to_string_lossy()) == fold(&j.dest.to_string_lossy())) {
            j.adopt = false;
            self.form.borrow_mut().probe_key.clear();
        }
        if base.is_none_or(|b| b.source != j.source || b.dest != j.dest) {
            j.machine = self.saved_on();
        }
        let now = self.now();
        match editing {
            None => {
                j.id = job::new_id();
                j.created = now;
                self.jobs.borrow_mut().push(j.clone());
                if let Err(e) = self.save_jobs() {
                    self.jobs.borrow_mut().retain(|x| x.id != j.id);
                    return self.toast(e, ToastKind::Error);
                }
                // A damaged list was kept aside; with a new one saved, that is behind us.
                self.list_problem.borrow_mut().take();
                let first = self.with_form(|f| (f.get_show_autostart(), f.get_autostart())).unwrap_or((false, false));
                if first.0 {
                    self.prefs.change(std::sync::Arc::new(|p: &mut crate::Prefs| p.autostart_asked = true));
                    if first.1
                        && let Err(e) = self.env.autostart.set(true, &crate::autostart::Autostart::command())
                    {
                        self.toast(e, ToastKind::Error);
                    }
                }
                self.set_state(&j.id, |s| s.next = None);
                self.close_form();
                self.say(format!("Added {}.", j.name));
                if j.schedule != Schedule::Manual {
                    self.start(&j.id);
                }
            }
            Some(id) => {
                let old = self.job(&id);
                if let Some(slot) = self.jobs.borrow_mut().iter_mut().find(|x| x.id == id) {
                    *slot = j.clone();
                }
                if let Err(e) = self.save_jobs() {
                    if let Some(o) = old
                        && let Some(slot) = self.jobs.borrow_mut().iter_mut().find(|x| x.id == id)
                    {
                        *slot = o;
                    }
                    return self.toast(e, ToastKind::Error);
                }
                // A new schedule counts from the last run (or now), catching up if overdue.
                if old.as_ref().map(|o| o.schedule) != Some(j.schedule) {
                    let from = self.recent.borrow().get(&id).and_then(|v| v.last().map(|r| r.start)).unwrap_or(now);
                    let next = schedule::next_after(j.schedule, self.zone(), from).map(|n| schedule::catch_up(n, now));
                    self.set_state(&id, move |s| s.next = next);
                }
                if old.as_ref().map(|o| fold(&o.dest.to_string_lossy())) != Some(fold(&j.dest.to_string_lossy())) {
                    self.waiting.borrow_mut().remove(&id);
                }
                // Other folders: the runs so far say nothing about them. The job is no longer said
                // to be backed up, and, as for a new job, its first run with them starts at once
                // (unless it is manual or paused; after the run in progress, if there is one). It is
                // also due from now on, so one that cannot start now, or that a quit leaves behind,
                // is tried again at the next beat and after a restart.
                let folders = |x: &Job| (fold(&x.source.to_string_lossy()), fold(&x.dest.to_string_lossy()));
                let moved = old.as_ref().map(folders) != Some(folders(&j));
                if moved {
                    let scheduled = j.schedule != Schedule::Manual;
                    self.set_state(&id, move |s| {
                        s.since = Some(now);
                        if scheduled {
                            s.next = Some(now);
                        }
                    });
                }
                self.say(format!("Saved {}.", j.name));
                self.fill_form(&j, Some(id.clone()));
                self.form_check();
                if moved && j.schedule != Schedule::Manual && !self.state(&id).paused {
                    if self.is_running(&id) {
                        self.again.borrow_mut().insert(id);
                    } else {
                        self.start(&id);
                    }
                }
            }
        }
        self.refresh();
    }

    /// Escape in a field of the job's Settings: its saved text back, and the Escape goes no
    /// further (true). A field that already has it, and every field of the New backup dialog
    /// (nothing saved to put back), let it on up (false).
    pub(crate) fn field_escaped(&self, which: i32) -> bool {
        let Some(saved) = self.form.borrow().original.clone() else { return false };
        let Some(put_back) = self.with_form(|f| {
            let (now, was) = match which {
                0 => (f.get_source().to_string(), saved.source.to_string_lossy().into_owned()),
                1 => (f.get_dest().to_string(), saved.dest.to_string_lossy().into_owned()),
                2 => (f.get_name().to_string(), saved.name.clone()),
                3 => (f.get_time().to_string(), schedule_index(saved.schedule).1),
                _ => return false,
            };
            if now == was {
                return false;
            }
            let was: SharedString = was.as_str().into();
            match which {
                0 => f.set_source(was),
                1 => f.set_dest(was),
                2 => f.set_name(was),
                _ => f.set_time(was),
            }
            true
        }) else {
            return false;
        };
        if put_back {
            self.form_changed();
        }
        put_back
    }

    pub(crate) fn settings_revert(&self) {
        let id = self.form.borrow().editing.clone();
        if let Some(j) = id.as_deref().and_then(|i| self.job(i)) {
            self.fill_form(&j, Some(j.id.clone()));
            self.form_check();
        }
    }
}
