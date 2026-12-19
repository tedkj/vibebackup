//! One job, close up: its history (runs, newest first; a run's file list) and its old versions
//! (search on a worker, restore, save as, show in Explorer).

use super::{App, Confirm, Msg, Pick, outcome_state};
use crate::format;
use crate::history::{self, Record};
use crate::versions::{self, Hit};
use crate::{FileLine, HitRow, RunRow, ToastKind, VersionRow};
use slint::{SharedString, Timer};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Default)]
pub(crate) struct DetailState {
    pub job: Option<String>,
    pub tab: i32,
    /// Its whole history, newest first.
    pub runs: Vec<Record>,
    pub run_index: i32,
    pub query: String,
    pub hits: Vec<Hit>,
    pub hit_index: i32,
    pub search_seq: u64,
    pub searching: bool,
    pub debounce: Option<Timer>,
}

/// File-list lines shown per run (the rest are counted).
const LIST_LINES: usize = 500;
/// Old-version hits shown per search.
const HITS: usize = 300;

fn run_row(r: &Record) -> RunRow {
    RunRow {
        id: r.id.as_str().into(),
        when: format::run_when(&r.id).into(),
        state: outcome_state(r.result),
        summary: format::shown(&crate::run::summary(r)).into(),
        duration: format::duration(r.end - r.start).into(),
        message: if r.result == history::Outcome::Ok { SharedString::new() } else { format::shown(&r.message).into() },
    }
}

impl App {
    pub(crate) fn detail_job(&self) -> Option<String> {
        self.detail.borrow().job.clone()
    }

    pub(crate) fn open_detail(&self, id: &str, tab: i32) {
        if self.job(id).is_none() {
            return;
        }
        {
            let mut d = self.detail.borrow_mut();
            d.job = Some(id.to_string());
            d.tab = -1;
            d.query.clear();
            d.hits.clear();
            d.hit_index = -1;
            d.search_seq += 1;
        }
        self.load_runs(id);
        if let Some(v) = self.view.borrow().as_ref() {
            v.ui.set_page(1);
            v.ui.set_query(SharedString::new());
        }
        self.pick_tab(tab);
        self.refresh_detail_row();
    }

    pub(crate) fn close_detail(&self) {
        let editing = self.form.borrow().editing.is_some();
        if editing {
            self.reset_form();
        }
        {
            let mut d = self.detail.borrow_mut();
            d.job = None;
            d.search_seq += 1;
            d.debounce = None;
        }
        if let Some(v) = self.view.borrow().as_ref() {
            v.ui.set_page(0);
        }
        self.refresh_view();
    }

    fn load_runs(&self, id: &str) {
        // A history that cannot be read now is said, never shown as "No runs yet".
        let mut runs = match history::try_load(&self.data_dir(id)) {
            Ok(r) => r,
            Err(e) => {
                self.toast(format!("Could not read the history: {}.", crate::copy::describe(&e)), ToastKind::Error);
                Vec::new()
            }
        };
        runs.reverse();
        let index = if runs.is_empty() { -1 } else { 0 };
        {
            let mut d = self.detail.borrow_mut();
            d.runs = runs;
            d.run_index = index;
        }
        self.push_runs();
        self.pick_run(index);
    }

    fn push_runs(&self) {
        let v = self.view.borrow();
        let Some(v) = v.as_ref() else { return };
        let d = self.detail.borrow();
        super::view::sync(&v.runs, d.runs.iter().map(run_row).collect());
    }

    pub(crate) fn pick_tab(&self, tab: i32) {
        let Some(id) = self.detail_job() else { return };
        let was = self.detail.borrow().tab;
        self.detail.borrow_mut().tab = tab;
        if let Some(v) = self.view.borrow().as_ref() {
            v.ui.set_tab(tab);
        }
        // Leaving Settings drops what was typed there; coming to it fills it from the job.
        if was == 2 && tab != 2 {
            self.reset_form();
        }
        match tab {
            1 if was != 1 => self.search_again(),
            2 if was != 2 => {
                if let Some(j) = self.job(&id) {
                    self.fill_form(&j, Some(id.clone()));
                    self.form_changed();
                }
            }
            _ => {}
        }
    }

    pub(crate) fn pick_run(&self, i: i32) {
        let Some(id) = self.detail_job() else { return };
        let d = self.detail.borrow();
        let r = if i >= 0 { d.runs.get(i as usize).cloned() } else { None };
        drop(d);
        self.detail.borrow_mut().run_index = if r.is_some() { i } else { -1 };
        let v = self.view.borrow();
        let Some(v) = v.as_ref() else { return };
        v.ui.set_run_index(if r.is_some() { i } else { -1 });
        let Some(r) = r else {
            v.files.set_vec(Vec::new());
            return;
        };
        v.ui.set_run(run_row(&r));
        let (lines, total) = history::read_list(&self.data_dir(&id), &r.id, LIST_LINES);
        let mut rows: Vec<FileLine> = lines
            .iter()
            .map(|l| FileLine {
                kind: l.kind.word().into(),
                path: format::shown(&l.path).into(),
                note: if l.kind == history::Kind::Removed && l.note == "folder" {
                    format!("folder, {}", format::bytes(l.bytes)).into()
                } else if l.kind == history::Kind::Renamed {
                    format!("was {}", format::shown(&l.note)).into()
                } else if l.note.is_empty() && l.bytes > 0 {
                    format::bytes(l.bytes).into()
                } else {
                    format::shown(&l.note).into()
                },
                bad: l.kind == history::Kind::Failed,
            })
            .collect();
        // Failures beyond the list (an old run's) come from the history line itself.
        if total == 0 {
            rows = r.failures.iter().map(|f| FileLine { kind: "failed".into(), path: format::shown(&f.path).into(), note: format::shown(&f.reason).into(), bad: true }).collect();
        }
        let note = if total > lines.len() {
            format!("files · {} of {}", format::count(lines.len() as u64), format::count(total as u64))
        } else if total == 0 && rows.is_empty() {
            "files".to_string()
        } else {
            format!("files · {}", format::count(rows.len() as u64))
        };
        v.ui.set_files_note(note.into());
        super::view::sync(&v.files, rows);
    }

    /// A run of the job on screen finished: its history again (the new run on top).
    pub(crate) fn detail_ran(&self, id: &str) {
        if self.detail_job().as_deref() != Some(id) {
            return;
        }
        let keep_first = self.detail.borrow().run_index <= 0;
        let Ok(mut runs) = history::try_load(&self.data_dir(id)) else { return };
        runs.reverse();
        self.detail.borrow_mut().runs = runs;
        self.push_runs();
        if keep_first {
            self.pick_run(0);
        }
        if self.detail.borrow().tab == 1 {
            self.search_again();
        }
    }

    pub(crate) fn refresh_detail_row(&self) {
        let Some(id) = self.detail_job() else { return };
        let Some(j) = self.job(&id) else { return };
        let row = self.row(&j);
        if let Some(v) = self.view.borrow().as_ref() {
            v.ui.set_detail(row);
            let d = self.detail.borrow();
            v.ui.set_searching(d.searching);
        }
    }

    // ---------- old versions ----------

    pub(crate) fn query_edited(&self, q: String) {
        self.detail.borrow_mut().query = q;
        // Typing: search when it pauses.
        let me = self.me.clone();
        let t = Timer::default();
        t.start(slint::TimerMode::SingleShot, Duration::from_millis(250), move || {
            if let Some(app) = me.upgrade() {
                app.search_again();
            }
        });
        self.detail.borrow_mut().debounce = Some(t);
    }

    pub(crate) fn search_again(&self) {
        let Some(id) = self.detail_job() else { return };
        let Some(j) = self.job(&id) else { return };
        let (seq, q) = {
            let mut d = self.detail.borrow_mut();
            d.search_seq += 1;
            d.searching = true;
            (d.search_seq, d.query.clone())
        };
        self.refresh_detail_row();
        let (tx, wake) = self.sender();
        std::thread::spawn(move || {
            let found = versions::look(&j.dest, &q, HITS);
            let _ = tx.send(Msg::Found { seq, found });
            wake();
        });
    }

    pub(crate) fn found(&self, seq: u64, found: versions::Found) {
        if self.detail.borrow().search_seq != seq {
            return;
        }
        let versions::Found { hits, unread } = found;
        let keep = {
            let d = self.detail.borrow();
            d.hits.get(d.hit_index.max(0) as usize).filter(|_| d.hit_index >= 0).map(|h| h.rel.clone())
        };
        let index = keep.and_then(|k| hits.iter().position(|h| h.rel == k)).map(|i| i as i32).unwrap_or(if hits.is_empty() { -1 } else { 0 });
        {
            let mut d = self.detail.borrow_mut();
            d.searching = false;
            d.hits = hits;
        }
        let v = self.view.borrow();
        if let Some(v) = v.as_ref() {
            let d = self.detail.borrow();
            let rows: Vec<HitRow> = d
                .hits
                .iter()
                .map(|h| {
                    let (dir, name) = match h.rel.rfind('\\') {
                        Some(i) => (&h.rel[..i], &h.rel[i + 1..]),
                        None => ("", h.rel.as_str()),
                    };
                    let n = h.versions.len();
                    HitRow {
                        name: format::shown(name).into(),
                        dir: if dir.is_empty() { "(top folder)".into() } else { format::shown(dir).into() },
                        detail: format!("{} · {}", if n == 1 { "1 version".to_string() } else { format!("{n} versions") }, format::run_when(&h.versions[0].run)).into(),
                    }
                })
                .collect();
            let mut note = match rows.len() {
                0 => String::new(),
                n if n >= HITS => format!("the newest {n} files"),
                1 => "1 file".into(),
                n => format!("{n} files"),
            };
            // Unknown is its own answer: never "no old versions" for a backup that did not answer.
            if unread.is_some() && !note.is_empty() {
                note += " (partial)";
            }
            v.ui.set_hits_note(note.into());
            v.ui.set_hits_problem(unread.unwrap_or_default().into());
            super::view::sync(&v.hits, rows);
        }
        drop(v);
        self.pick_hit(index);
        self.refresh_detail_row();
    }

    pub(crate) fn pick_hit(&self, i: i32) {
        let d = self.detail.borrow();
        let hit = if i >= 0 { d.hits.get(i as usize).cloned() } else { None };
        drop(d);
        self.detail.borrow_mut().hit_index = if hit.is_some() { i } else { -1 };
        let v = self.view.borrow();
        let Some(v) = v.as_ref() else { return };
        v.ui.set_hit_index(if hit.is_some() { i } else { -1 });
        let rows: Vec<VersionRow> = hit
            .as_ref()
            .map(|h| h.versions.iter().map(|x| VersionRow { when: format::run_when_secs(&x.run).into(), size: format::bytes(x.size).into() }).collect())
            .unwrap_or_default();
        v.ui.set_hit_path(format::shown(&hit.map(|h| h.rel).unwrap_or_default()).into());
        super::view::sync(&v.versions, rows);
    }

    /// The version `i` of the picked file, with its job.
    fn version(&self, i: i32) -> Option<(crate::job::Job, String, versions::Version)> {
        let id = self.detail_job()?;
        let j = self.job(&id)?;
        let d = self.detail.borrow();
        let h = d.hits.get(d.hit_index.max(0) as usize).filter(|_| d.hit_index >= 0)?;
        let v = h.versions.get(i.max(0) as usize).filter(|_| i >= 0)?.clone();
        Some((j, h.rel.clone(), v))
    }

    /// Put it back into the backup (the file there now becomes an old version too).
    pub(crate) fn restore(&self, i: i32) {
        let Some((j, rel, v)) = self.version(i) else { return };
        // A run and a restore of one file would share its temp name.
        if self.is_running(&j.id) {
            self.toast(format!("{} is backing up right now. Wait until the run ends, then restore.", j.name), ToastKind::Info);
            return;
        }
        let (zone, now, data) = (self.env.zone.clone(), self.now(), self.data_dir(&j.id));
        // The job's run lock, held until the restore is done: no run of the job in another
        // process, and no other restore of it, writes into the backup meanwhile. A read-only
        // copy takes none, as it takes no app lock: the lock is a file in its own folder, which
        // it never writes (and no backup runs from it).
        let lock = match if self.env.place.read_only() { Ok(None) } else { crate::instance::lock_run(&data, self.locks()).map(Some) } {
            Ok(l) => l,
            Err(e) if crate::instance::busy(&e) => {
                self.toast(format!("{} is busy right now (another restore of it, or its lock is in use elsewhere). Wait until it ends, then restore.", j.name), ToastKind::Info);
                return;
            }
            Err(e) => {
                self.toast(format!("Could not restore {rel}: the job's run lock could not be taken ({}).", crate::copy::describe(&e)), ToastKind::Error);
                return;
            }
        };
        let when = format::run_when(&v.run);
        let (tx, wake) = self.sender();
        let hook = self.env.step_hook.clone();
        std::thread::spawn(move || {
            if let Some(h) = &hook {
                h(&format!("restore {rel}"));
            }
            let id = versions::fresh_run_id(&j.dest, &data, &*zone, now);
            let result = versions::restore(&j.dest, &v.path, &rel, &id, &crate::plan::temp_token(&j.id))
                .map(|_| format!("Restored {rel} from {when} into the backup."))
                .map_err(|e| format!("Could not restore {rel}: {}.", crate::copy::describe(&e)));
            drop(lock);
            let _ = tx.send(Msg::Done { result });
            wake();
        });
    }

    /// Save a copy anywhere; the dialog starts where the file lives in the source.
    pub(crate) fn save_as(&self, i: i32) {
        let Some((j, rel, v)) = self.version(i) else { return };
        let target = j.source.join(&rel);
        // (Not on a share: the dialog would wait out its timeout before it showed.)
        let start = crate::dialogs::local_start(target.parent().map(|p| p.to_path_buf()));
        let name = target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let when = format::run_when(&v.run);
        let (tx, wake) = self.sender();
        let _ = rel;
        let what = Pick::SaveAs { job: j.id.clone(), version: v.path.clone(), when };
        self.env.shell.save_file(
            self.owner(),
            "Save the old version as",
            start,
            &name,
            Box::new(move |path| {
                let _ = tx.send(Msg::Picked { what, path });
                wake();
            }),
        );
    }

    /// Into the source folder: only after a yes (it replaces what you are working on). Whether
    /// a file is there now is asked on a worker (the source may be a share that does not
    /// answer); the question comes with the answer, the newest pick's only.
    pub(crate) fn save_as_picked(&self, job: &str, version: PathBuf, target: PathBuf, when: String) {
        let Some(j) = self.job(job) else { return };
        if crate::job::within(&target, &j.source) {
            let seq = self.next_seq();
            self.ask_wait.set(seq);
            self.checks.set(self.checks.get() + 1);
            let (tx, wake) = self.sender();
            std::thread::spawn(move || {
                let exists = std::fs::symlink_metadata(crate::scan::long(&target)).is_ok();
                let _ = tx.send(Msg::SaveTarget { seq, version, target, when, exists });
                wake();
            });
        } else {
            self.write_copy(version, target, when);
        }
    }

    /// The look at a Save as target in the source came back: ask.
    pub(crate) fn save_target_looked(&self, seq: u64, version: PathBuf, target: PathBuf, when: String, exists: bool) {
        if self.ask_wait.get() != seq {
            return;
        }
        // No promise about the backup here. The file there now may hold changes made since
        // the last run, which no backup has: it is kept beside the restored one, never replaced.
        let body = format!(
            "This puts the version of {when} at {}{}",
            target.display(),
            if exists { ". The file there now is kept beside it, with \"(before restore)\" added to its name." } else { ", in your source folder." }
        );
        self.ask(Confirm::SaveToSource { version, target, when }, "Restore into the source folder?", body, "Restore", false);
    }

    /// The yes to a Save as into the source: once the version is copied beside it, the file
    /// there now is renamed beside it (`versions::save_into_source`), so its unsaved-to-backup
    /// changes are never lost.
    pub(crate) fn write_into_source(&self, version: PathBuf, target: PathBuf, when: String) {
        let (tx, wake) = self.sender();
        std::thread::spawn(move || {
            let name = target.display().to_string();
            let result = match versions::save_into_source(&version, &target) {
                Ok(None) => Ok(format!("Saved the version of {when} as {name}.")),
                Ok(Some(aside)) => Ok(format!("Saved the version of {when} as {name}. The file that was there is now {}.", crate::host::plain(&aside).display())),
                Err(versions::NotSaved { error, moved_to: None }) => Err(format!("Could not save {name}: {}. The file there was left as it is.", crate::copy::describe(&error))),
                Err(versions::NotSaved { error, moved_to: Some(at) }) => Err(format!("Could not save {name}: {}. The file that was there is now {}.", crate::copy::describe(&error), crate::host::plain(&at).display())),
            };
            let _ = tx.send(Msg::Done { result });
            wake();
        });
    }

    pub(crate) fn write_copy(&self, version: PathBuf, target: PathBuf, when: String) {
        let (tx, wake) = self.sender();
        std::thread::spawn(move || {
            let name = target.display().to_string();
            let result = versions::save_as(&version, &target).map(|_| format!("Saved the version of {when} as {name}.")).map_err(|e| format!("Could not save {name}: {}.", crate::copy::describe(&e)));
            let _ = tx.send(Msg::Done { result });
            wake();
        });
    }

    pub(crate) fn reveal_version(&self, i: i32) {
        let Some((_, _, v)) = self.version(i) else { return };
        // Explorer wants the plain path, not the \\?\ one (cut from its exact units).
        if let Err(e) = self.env.shell.reveal(&crate::host::plain(&v.path), true) {
            self.toast(e, ToastKind::Error);
        }
    }
}
