//! The window: made when it opens, wired to the app, filled from the app's state, and dropped
//! whole when it closes (a hidden window would keep its renderer's buffers and the fonts' data).

use super::{App, Confirm};
use crate::{AppWindow, Form, JobRow, ToastItem, ToastKind};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::rc::Rc;
use std::time::Duration;

/// Each card's strip of runs and the model shown for it, by job id.
type Ticks = std::collections::HashMap<String, (Vec<i32>, ModelRc<i32>)>;

pub struct View {
    pub ui: AppWindow,
    jobs: Rc<VecModel<JobRow>>,
    toasts: Rc<VecModel<ToastItem>>,
    pub(crate) runs: Rc<VecModel<crate::RunRow>>,
    pub(crate) files: Rc<VecModel<crate::FileLine>>,
    pub(crate) hits: Rc<VecModel<crate::HitRow>>,
    pub(crate) versions: Rc<VecModel<crate::VersionRow>>,
    /// Live progress while something runs (workers do not wake the UI for every file).
    progress: Timer,
    /// Each card's strip of runs, kept while it does not change (a new model per refresh
    /// would redraw every card).
    ticks: std::cell::RefCell<Ticks>,
}

/// Makes `model` hold `want`, touching only the rows that differ: a row whose key is in both
/// keeps its place in the model (its data is set only if it changed), so Slint keeps the item
/// built for it. Replacing the whole model (or setting rows by position) rebuilds or renames
/// items, and a screen reader then reads a toast that stayed out again.
pub(crate) fn sync_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, want: &[T], same: impl Fn(&T, &T) -> bool) {
    for i in (0..model.row_count()).rev() {
        if let Some(row) = model.row_data(i)
            && !want.iter().any(|w| same(w, &row))
        {
            model.remove(i);
        }
    }
    for (i, w) in want.iter().enumerate() {
        match model.row_data(i) {
            Some(row) if same(w, &row) => {
                if row != *w {
                    model.set_row_data(i, w.clone());
                }
            }
            _ => model.insert(i, w.clone()),
        }
    }
    while model.row_count() > want.len() {
        model.remove(model.row_count() - 1);
    }
}

/// Replace a model's rows, touching only those that changed (a list keeps its scroll and
/// redraws only what moved).
pub(crate) fn sync<T: Clone + PartialEq + 'static>(m: &VecModel<T>, rows: Vec<T>) {
    if m.row_count() != rows.len() {
        m.set_vec(rows);
        return;
    }
    for (i, r) in rows.into_iter().enumerate() {
        if m.row_data(i).as_ref() != Some(&r) {
            m.set_row_data(i, r);
        }
    }
}

/// The window's Win32 handle, for `host::fit_to_work_area`.
fn hwnd_of(w: &slint::winit_030::winit::window::Window) -> Option<isize> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

macro_rules! on {
    ($app:expr, $ui:expr, $setter:ident, |$a:ident $(, $arg:ident)*| $body:expr) => {{
        let me = $app.me.clone();
        $ui.$setter(move |$($arg),*| {
            if let Some($a) = me.upgrade() {
                $body
            }
        });
    }};
}

impl App {
    /// Open the window (or bring it forward). Returns it (the tests drive it).
    pub fn open_window(&self) -> AppWindow {
        if let Some(v) = self.view.borrow().as_ref() {
            let _ = v.ui.show();
            raise(&v.ui);
            return v.ui.clone_strong();
        }
        let ui = crate::window(self.prefs.clone()).expect("the window");
        let view = View {
            ui: ui.clone_strong(),
            jobs: Rc::new(VecModel::default()),
            toasts: Rc::new(VecModel::default()),
            runs: Rc::new(VecModel::default()),
            files: Rc::new(VecModel::default()),
            hits: Rc::new(VecModel::default()),
            versions: Rc::new(VecModel::default()),
            progress: Timer::default(),
            ticks: Default::default(),
        };
        ui.set_jobs(ModelRc::from(view.jobs.clone()));
        ui.set_toasts(ModelRc::from(view.toasts.clone()));
        ui.set_runs(ModelRc::from(view.runs.clone()));
        ui.set_files(ModelRc::from(view.files.clone()));
        ui.set_hits(ModelRc::from(view.hits.clone()));
        ui.set_versions(ModelRc::from(view.versions.clone()));
        self.show_about(&ui);
        self.wire(&ui);
        {
            let me = self.me.clone();
            ui.window().on_close_requested(move || {
                if let Some(app) = me.upgrade() {
                    app.close_requested();
                }
                slint::CloseRequestResponse::HideWindow
            });
        }
        // The window opens at its preferred size; on a small or highly scaled screen that runs
        // past the taskbar, so the first window event once it is on screen fits it into the
        // monitor's work area, once per window (a start minimized waits until the
        // window is restored).
        {
            use crate::host;
            use slint::winit_030::{EventResult, WinitWindowAccessor};
            let fitted = std::cell::Cell::new(false);
            ui.window().on_winit_window_event(move |window, _event| {
                if !fitted.get() && window.with_winit_window(hwnd_of).flatten().and_then(host::fit_to_work_area).is_some() {
                    fitted.set(true);
                }
                EventResult::Propagate
            });
        }
        *self.view.borrow_mut() = Some(view);
        *self.detail.borrow_mut() = Default::default();
        self.refresh_view();
        for p in self.take_pending() {
            self.toast(p, ToastKind::Error);
        }
        self.tell_read_only();
        if self.prefs.take_broken() {
            self.toast("prefs.json could not be read: the settings are back to their defaults, and the old file will be kept as prefs.json.broken", ToastKind::Error);
        }
        let _ = ui.show();
        ui
    }

    /// The window goes; the app stays in the tray. The first time, the tray says so.
    fn close_requested(&self) {
        let me = self.me.clone();
        // Not inside the window's own callback: dropped once it has returned.
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(app) = me.upgrade() {
                app.close_window();
            }
        });
        if !self.prefs.load().told_tray {
            self.prefs.change(std::sync::Arc::new(|p: &mut crate::Prefs| p.told_tray = true));
            self.env.shell.notify("VibeBackup keeps running", "Backups keep to their schedule from the tray. Right-click the icon there to quit.", 0);
        }
    }

    pub fn close_window(&self) {
        let v = self.view.borrow_mut().take();
        if let Some(v) = v {
            let _ = v.ui.hide();
            drop(v);
        }
        self.reset_form();
        *self.confirm.borrow_mut() = None;
    }

    pub fn window_open(&self) -> bool {
        self.view.borrow().is_some()
    }

    /// The owner for Windows' own dialogs: the window's HWND.
    pub(crate) fn owner(&self) -> Option<isize> {
        use slint::winit_030::WinitWindowAccessor;
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let v = self.view.borrow();
        let ui = &v.as_ref()?.ui;
        ui.window()
            .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
                RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
                _ => None,
            })
            .flatten()
    }

    fn wire(&self, ui: &AppWindow) {
        on!(self, ui, on_run_all, |a| a.run_all());
        on!(self, ui, on_cancel_all, |a| a.cancel_all());
        on!(self, ui, on_add_job, |a| a.new_job());
        on!(self, ui, on_open_job, |a, i| {
            if let Some(j) = a.job_at(i) {
                a.open_detail(&j.id, 0)
            }
        });
        on!(self, ui, on_run_job, |a, i| {
            if let Some(j) = a.job_at(i) {
                a.run_now(&j.id)
            }
        });
        on!(self, ui, on_cancel_job, |a, i| {
            if let Some(j) = a.job_at(i) {
                a.cancel(&j.id)
            }
        });
        on!(self, ui, on_pause_job, |a, i| {
            if let Some(j) = a.job_at(i) {
                a.toggle_pause(&j.id)
            }
        });
        on!(self, ui, on_run_anyway, |a, i| {
            if let Some(j) = a.job_at(i) {
                a.run_anyway(&j.id)
            }
        });
        on!(self, ui, on_job_menu, |a, i, entry| a.job_menu(i, entry));
        on!(self, ui, on_back, |a| a.close_detail());
        on!(self, ui, on_detail_run, |a| {
            if let Some(id) = a.detail_job() {
                a.run_now(&id)
            }
        });
        on!(self, ui, on_detail_cancel, |a| {
            if let Some(id) = a.detail_job() {
                a.cancel(&id)
            }
        });
        on!(self, ui, on_open_backup, |a| {
            if let Some(id) = a.detail_job() {
                a.open_backup(&id)
            }
        });
        on!(self, ui, on_tab_picked, |a, i| a.pick_tab(i));
        on!(self, ui, on_run_picked, |a, i| a.pick_run(i));
        on!(self, ui, on_query_edited, |a, t| a.query_edited(t.to_string()));
        on!(self, ui, on_hit_picked, |a, i| a.pick_hit(i));
        on!(self, ui, on_restore, |a, i| a.restore(i));
        on!(self, ui, on_save_as, |a, i| a.save_as(i));
        on!(self, ui, on_reveal, |a, i| a.reveal_version(i));
        on!(self, ui, on_settings_save, |a| a.form_save());
        on!(self, ui, on_settings_revert, |a| a.settings_revert());
        on!(self, ui, on_remove_job, |a| {
            if let Some(id) = a.detail_job() {
                a.ask_remove(&id)
            }
        });
        on!(self, ui, on_job_dialog_save, |a| a.form_save());
        on!(self, ui, on_job_dialog_cancel, |a| a.close_form());
        on!(self, ui, on_confirm_accepted, |a| a.confirm_answer(true));
        on!(self, ui, on_confirm_cancelled, |a| a.confirm_answer(false));
        on!(self, ui, on_toast_dismissed, |a, id| a.dismiss_toast(id));
        on!(self, ui, on_dialogs_closed, |a| a.dialogs_closed());
        on!(self, ui, on_toast_action, |a, id| a.dismiss_toast(id));
        on!(self, ui, on_check_install, |a| a.check_install());
        on!(self, ui, on_open_site, |a| (a.env.about.open_url)(crate::check::SITE));
        on!(self, ui, on_app_menu, |a, i| {
            if i == 0 {
                a.toggle_autostart()
            }
        });
        let f = ui.global::<Form>();
        on!(self, f, on_changed, |a| a.form_changed());
        on!(self, f, on_browse, |a, which| a.form_browse(which));
        on!(self, f, on_chip_add, |a, t| a.chip_add(t.to_string()));
        on!(self, f, on_chip_remove, |a, i| a.chip_remove(i));
        on!(self, f, on_developer, |a| a.chip_developer());
        on!(self, f, on_dry_run, |a| a.dry_run());
        {
            let me = self.me.clone();
            f.on_field_escaped(move |which| me.upgrade().is_some_and(|a| a.field_escaped(which)));
        }
    }

    fn job_menu(&self, i: i32, entry: i32) {
        let Some(j) = self.job_at(i) else { return };
        match entry {
            0 => self.open_detail(&j.id, 2),
            1 => self.open_backup(&j.id),
            2 => self.open_detail(&j.id, 1),
            3 => self.open_detail(&j.id, 0),
            5 => self.ask_remove(&j.id),
            _ => {}
        }
    }

    /// Is it there? asked on a worker (a NAS that is off takes ~20 s to say no); Explorer opens
    /// when the answer comes, the newest click's only.
    pub(crate) fn open_backup(&self, id: &str) {
        let Some(j) = self.job(id) else { return };
        let seq = self.next_seq();
        self.open_wait.set(seq);
        self.checks.set(self.checks.get() + 1);
        let (tx, wake) = self.sender();
        std::thread::spawn(move || {
            let there = crate::scan::long(&j.dest).is_dir();
            let _ = tx.send(super::Msg::Opened { seq, path: j.dest, there });
            wake();
        });
    }

    pub(crate) fn opened(&self, seq: u64, path: &std::path::Path, there: bool) {
        if self.open_wait.get() != seq {
            return;
        }
        if !there {
            self.toast(format!("{} is not there right now.", path.display()), ToastKind::Error);
        } else if let Err(e) = self.env.shell.reveal(path, false) {
            self.toast(e, ToastKind::Error);
        }
    }

    fn toggle_autostart(&self) {
        let on = !self.env.autostart.enabled();
        match self.env.autostart.set(on, &crate::autostart::Autostart::command()) {
            Ok(()) => self.say(if on { "VibeBackup starts with Windows, in the tray." } else { "VibeBackup no longer starts with Windows." }),
            Err(e) => self.toast(e, ToastKind::Error),
        }
        self.refresh_view();
    }

    pub(crate) fn ask(&self, c: Confirm, title: &str, body: String, ok: &str, danger: bool) {
        let guard = self.view.borrow();
        let Some(v) = guard.as_ref() else { return };
        v.ui.set_confirm_title(crate::format::shown(title).into());
        v.ui.set_confirm_body(crate::format::shown(&body).into());
        v.ui.set_confirm_ok(ok.into());
        v.ui.set_confirm_danger(danger);
        v.ui.set_confirm_open(true);
        drop(guard);
        *self.confirm.borrow_mut() = Some(c);
    }

    fn confirm_answer(&self, yes: bool) {
        let c = self.confirm.borrow_mut().take();
        if let Some(v) = self.view.borrow().as_ref() {
            v.ui.set_confirm_open(false);
        }
        match (c, yes) {
            (Some(Confirm::RemoveJob(id)), true) => self.remove_job(&id),
            (Some(Confirm::SaveToSource { version, target, when }), true) => self.write_into_source(version, target, when),
            _ => {}
        }
    }

    fn ask_remove(&self, id: &str) {
        let Some(j) = self.job(id) else { return };
        let body = format!(
            "The backup in {} stays where it is, old versions included; only the job and its history go. {}",
            j.dest.display(),
            if self.is_running(id) { "Its running backup is stopped first." } else { "" }
        );
        self.ask(Confirm::RemoveJob(id.to_string()), &format!("Remove {}?", j.name), body.trim_end().to_string(), "Remove", true);
    }

    fn remove_job(&self, id: &str) {
        let running = self.is_running(id);
        let name = self.job(id).map(|j| j.name).unwrap_or_default();
        let before = self.jobs.borrow().clone();
        self.jobs.borrow_mut().retain(|j| j.id != id);
        // Not saved, the job is still in jobs.json and comes back at the next start: it stays,
        // with its run, state (paused, next run) and history, until a remove can be saved.
        if let Err(e) = self.save_jobs() {
            *self.jobs.borrow_mut() = before;
            return self.toast(e, ToastKind::Error);
        }
        self.cancel(id);
        self.states.borrow_mut().remove(id);
        self.blind.borrow_mut().remove(id);
        self.blind_changes.borrow_mut().remove(id);
        self.blind_told.borrow_mut().remove(id);
        self.recent.borrow_mut().remove(id);
        self.waiting.borrow_mut().remove(id);
        // A read-only copy forgets the job until it closes: its history stays with the saved list.
        if !running && !self.env.place.read_only() {
            let _ = crate::job::remove_job_dir(&self.env.local, id);
        }
        if self.detail_job().as_deref() == Some(id) {
            self.close_detail();
        }
        self.say(format!("Removed {name}. Its backup folder is untouched."));
        self.refresh();
    }

    /// Push everything into the window, if there is one.
    pub(crate) fn refresh_view(&self) {
        let guard = self.view.borrow();
        let Some(v) = guard.as_ref() else { return };
        let ui = &v.ui;
        let jobs = self.jobs.borrow().clone();
        let rows: Vec<JobRow> = jobs
            .iter()
            .map(|j| {
                let mut r = self.row(j);
                let t = self.ticks(&j.id);
                let mut cache = v.ticks.borrow_mut();
                let e = cache.entry(j.id.clone()).or_insert_with(|| (Vec::new(), ModelRc::new(VecModel::from(Vec::new()))));
                if e.0 != t {
                    *e = (t.clone(), ModelRc::new(VecModel::from(t)));
                }
                r.ticks = e.1.clone();
                r
            })
            .collect();
        sync(&v.jobs, rows);
        let (state, head, sub) = self.overall();
        ui.set_status_state(state);
        ui.set_status_headline(crate::format::shown(&head).into());
        ui.set_status_sub(crate::format::shown(&sub).into());
        ui.set_status_running(self.running_count() > 0);
        ui.set_status_can_run(jobs.iter().any(|j| !self.is_running(&j.id) && !self.state(&j.id).paused));
        ui.set_autostart_on(self.env.autostart.enabled());
        let note = crate::format::shown(&self.note.borrow());
        ui.set_status_left(if self.env.place.portable() && !note.is_empty() { format!("Portable · {note}") } else { note }.into());
        ui.set_status_right(match jobs.len() {
            0 => SharedString::new(),
            1 => "1 backup".into(),
            n => format!("{n} backups").into(),
        });
        let toasts: Vec<ToastItem> = self.toasts.borrow().iter().map(|(id, t, k)| ToastItem { id: *id, text: crate::format::shown(t).into(), kind: *k, action: SharedString::new() }).collect();
        sync_rows(&v.toasts, &toasts, |a, b| a.id == b.id);
        // Progress needs a beat only while something runs.
        if self.running_count() > 0 && !v.progress.running() {
            let me = self.me.clone();
            v.progress.start(TimerMode::Repeated, Duration::from_millis(250), move || {
                if let Some(app) = me.upgrade() {
                    app.poll();
                }
            });
        } else if self.running_count() == 0 && v.progress.running() {
            v.progress.stop();
        }
        drop(guard);
        self.refresh_detail_row();
    }

    pub(crate) fn row(&self, j: &crate::job::Job) -> JobRow {
        let s = self.standing(j);
        let st = self.state(&j.id);
        JobRow {
            id: j.id.as_str().into(),
            name: crate::format::shown(&j.name).into(),
            source: crate::format::shown(&j.source.to_string_lossy()).into(),
            dest: crate::format::shown(&j.dest.to_string_lossy()).into(),
            state: s.state,
            line: crate::format::shown(&s.line).into(),
            next: crate::format::shown(&s.next).into(),
            ticks: ModelRc::default(),
            progress: s.progress,
            held: s.held && !self.is_running(&j.id),
            paused: st.paused,
            running: self.is_running(&j.id),
        }
    }
}

/// Bring a window that exists to the front (a second start, the tray icon).
fn raise(ui: &AppWindow) {
    use slint::winit_030::WinitWindowAccessor;
    ui.window().with_winit_window(|w| {
        w.set_minimized(false);
        w.focus_window();
    });
}
