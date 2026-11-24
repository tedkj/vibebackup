//! One run of a job, start to finish, on a worker thread: check that both ends are there and the
//! destination is this job's, plan, ask the safety limit, then do it (renames, new folders,
//! copies, removals into versions), tidy old versions, and write the history line.
//!
//! Each changed file is copied to `<name>.vbtmp` first; only when that copy is whole does the
//! old one move to versions and the new one take its place. A failed or cancelled copy leaves
//! the backup's file exactly as it was.

use crate::copy::{self, describe, is_cancelled, is_disk_full, is_locked};
use crate::exclude::Exclusions;
use crate::format::count;
use crate::history::{self, Kind as LineKind, ListWriter, Outcome, Record};
use crate::job::{self as jobs, DestState, Job, dest_state, write_marker};
use crate::plan::{self, Change, Item, Lister, Op, Options, Plan, Verdict};
use crate::scan::{FsLister, long, reachable, root_of};
use crate::time::Zone;
use crate::versions;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Starting,
    Comparing,
    Copying,
    Removing,
    Tidying,
}

/// What the window shows of a run in progress (read by the UI thread every few hundred ms).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    pub phase: Phase,
    /// Entries compared so far (while comparing).
    pub scanned: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

/// Test hooks: called before each step (with its path), from inside a copy's progress, and
/// before the tidy-up (with "").
pub type Hook = Box<dyn Fn(&str) + Send + Sync>;

/// Shared between the run and the app: cancel, and the live numbers.
#[derive(Default)]
pub struct Control {
    /// Nonzero: stop (between files, and mid-file). Shared so a hook (or a test) can pull it.
    pub cancel: std::sync::Arc<AtomicI32>,
    pub live: Mutex<Live>,
    pub before_step: Option<Hook>,
    pub during_copy: Option<Hook>,
    pub before_tidy: Option<Hook>,
}

impl Control {
    pub fn cancel(&self) {
        self.cancel.store(1, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) != 0
    }

    pub fn snapshot(&self) -> Live {
        self.live.lock().unwrap().clone()
    }

    fn set(&self, f: impl FnOnce(&mut Live)) {
        f(&mut self.live.lock().unwrap());
    }
}

pub struct Request<'a> {
    pub job: &'a Job,
    /// "Run anyway" after a safety stop: this run may go past the limit as far as that stop's
    /// numbers, no further.
    pub allow: Option<crate::job::Allowance>,
    pub zone: &'a dyn Zone,
    /// The run's start (Unix seconds); its id and versions folder are named by it.
    pub start: i64,
    /// The job's local data folder (history, file lists).
    pub data: &'a Path,
}

#[derive(Debug, Default)]
pub struct Output {
    /// None: the run did not start (an end is not there): see `waiting`.
    pub record: Option<Record>,
    /// The drive, share or folder the run is waiting for.
    pub waiting: Option<PathBuf>,
    /// The run wrote this job's marker into a folder the user had said yes to.
    pub claimed: bool,
}

/// Lists like `FsLister`, counting what it sees, and gives up once the run is cancelled.
struct Counting<'a> {
    inner: FsLister,
    ctl: &'a Control,
}

impl Lister for Counting<'_> {
    fn list(&self, rel: &str) -> std::io::Result<Vec<Item>> {
        if self.ctl.cancelled() {
            return Err(std::io::Error::from_raw_os_error(copy::ERROR_REQUEST_ABORTED));
        }
        let v = self.inner.list(rel)?;
        self.ctl.set(|l| l.scanned += v.len() as u64);
        Ok(v)
    }
}

/// Plan only (the job form's dry run): what the first or next run would do.
pub fn dry_run(job: &Job, ctl: &Control) -> Result<Plan, String> {
    if !long(&job.source).is_dir() {
        return Err(format!("Cannot find the folder {}.", job.source.display()));
    }
    let ex = Exclusions::new(&job.exclusions);
    let token = plan::temp_token(&job.id);
    let dst_exists = reachable(&job.dest) && long(&job.dest).is_dir();
    // As the run would take it: the run that adopts the destination (R3-BK-1).
    let state = dest_state(&job.dest, &job.id);
    let adopts = match &state {
        DestState::Ours => jobs::read_marker(&job.dest).is_some_and(|m| !m.adopted),
        DestState::Missing | DestState::Empty => true,
        DestState::Foreign(_) | DestState::NotEmpty => job.adopt,
        _ => false,
    };
    // What was in a folder taken over stays (FS3), in the dry run too.
    let adopting = job.adopt && matches!(state, DestState::Foreign(_) | DestState::NotEmpty);
    let opt = Options { mode: job.mode, exclusions: &ex, hour_tolerance: job.hour_tolerance, token: &token, legacy_temps: dst_exists && adopts, list_theirs: adopting };
    let src = Counting { inner: FsLister::new(&job.source), ctl };
    let dst = Counting { inner: FsLister::new(&job.dest), ctl };
    let mut p = plan::plan(&src, &dst, dst_exists, &opt);
    if ctl.cancelled() {
        return Err("Cancelled".into());
    }
    if let Some((_, why)) = p.problems.iter().find(|(rel, _)| rel.is_empty()) {
        return Err(why.clone());
    }
    if dst_exists {
        let mut kept = read_kept(&job.dest).map_err(|e| format!("Cannot read {}: {}.", kept_path(&job.dest).display(), describe(&e)))?;
        if adopting {
            kept.extend(was_there(&p));
        }
        spare(&mut p, &kept);
    }
    Ok(p)
}

/// What a held run would have done: "remove 3 412 files from the backup".
pub fn held_what(remove: u64, replace: u64) -> String {
    match (remove, replace) {
        (r, 0) => format!("remove {} from the backup", files(r)),
        (0, c) => format!("replace {} in the backup", files(c)),
        (r, c) => format!("remove {} and replace {} in the backup", count(r), files(c)),
    }
}

pub fn held_message(remove: u64, replace: u64) -> String {
    format!("This run would {}. If that is what you meant, run it once anyway.", held_what(remove, replace))
}

use crate::format::files;

pub fn run(req: &Request, ctl: &Control) -> Output {
    let job = req.job;
    let mut out = Output::default();
    let mut rec = Record { start: req.start, ..Record::default() };
    // The end is the start plus what the run took (on the caller's clock, not the wall's).
    let t0 = std::time::Instant::now();
    let finish = |mut rec: Record, out: &mut Output| {
        rec.end = rec.start + t0.elapsed().as_secs() as i64;
        // The history is how a job stands after a restart: a run whose line could not be
        // written half-failed, and is a warning, not green.
        if let Err(e) = history::append(req.data, &rec) {
            if rec.result == Outcome::Ok {
                rec.result = Outcome::Warnings;
            }
            let note = format!("Its line in the history could not be written ({}).", describe(&e));
            rec.message = if rec.message.is_empty() { note } else { format!("{} {note}", rec.message) };
        }
        out.record = Some(rec);
    };
    let fail = |mut rec: Record, msg: String, out: &mut Output| {
        rec.result = Outcome::Failed;
        rec.message = msg;
        finish(rec, out);
    };

    // ---- both ends there, and the destination ours ----
    for end in [&job.source, &job.dest] {
        if !reachable(end) {
            out.waiting = Some(root_of(end));
            return out;
        }
    }
    // Both ends answer now, so looking for a free id costs nothing on a dead host.
    let id = versions::fresh_run_id(&job.dest, req.data, req.zone, req.start);
    rec.id = id.clone();
    if !long(&job.source).is_dir() {
        fail(rec, missing_source(job), &mut out);
        return out;
    }
    // Looked at again right before anything is written (a junction or a drive letter may point
    // elsewhere since the form looked).
    if let Some(o) = crate::job::overlap(&job.source, &job.dest) {
        if let Some(root) = wait_instead(o, [&job.source, &job.dest], &crate::scan::opens) {
            out.waiting = Some(root);
            return out;
        }
        fail(rec, format!("{} Nothing was changed.", o.error()), &mut out);
        return out;
    }
    // The store is the app's own: one that is a link (planted beside a marker with this job's
    // id) is never written, set aside into or pruned through (IN-VibeBackup-1).
    if let Some(link) = versions::linked_store(&job.dest) {
        fail(rec, format!("Cannot use {}: {}. Nothing was changed.", job.dest.display(), versions::linked_error(&link)), &mut out);
        return out;
    }
    let state = dest_state(&job.dest, &job.id);
    // "Use this folder anyway" on a folder that has files (FS3): what is in it is not this job's.
    let adopting = job.adopt && matches!(state, DestState::Foreign(_) | DestState::NotEmpty);
    let claim = match state {
        DestState::Unreachable => {
            out.waiting = Some(root_of(&job.dest));
            return out;
        }
        DestState::Ours => false,
        DestState::Missing => {
            if let Err(e) = std::fs::create_dir_all(long(&job.dest)) {
                fail(rec, format!("Cannot make the folder {}: {}.", job.dest.display(), describe(&e)), &mut out);
                return out;
            }
            true
        }
        DestState::Empty => true,
        DestState::Foreign(_) | DestState::NotEmpty if job.adopt => {
            // Old versions already in it are another job's (or nobody's we know): set aside
            // whole, never pruned by this job's rule.
            let owner = match &state {
                DestState::Foreign(m) => m.job.clone(),
                _ => "unknown".into(),
            };
            if let Err(e) = versions::keep_others(&job.dest, &owner) {
                fail(rec, format!("Cannot set aside the old versions already in {}: {}. Nothing was changed.", job.dest.display(), describe(&e)), &mut out);
                return out;
            }
            true
        }
        DestState::Foreign(m) => {
            fail(rec, format!("{} is another backup's destination (of {}). Nothing was changed.", job.dest.display(), m.source), &mut out);
            return out;
        }
        DestState::NotEmpty => {
            fail(
                rec,
                format!("{} has files that are not from this backup (its marker is missing). Is the right drive connected? Nothing was changed.", job.dest.display()),
                &mut out,
            );
            return out;
        }
        DestState::Unreadable(why) => {
            fail(rec, format!("Cannot use {}: {why}", job.dest.display()), &mut out);
            return out;
        }
    };
    // The run that adopts the destination (R3-BK-1) writes the marker, or finds an older build's
    // marker proving it this job's (and marks it adopted): both once the plan is made and what
    // was already there is on record (FS3). Only in this run is an older build's untokenized
    // `x.vbtmp` a leftover (Mirror mode; a removal, listed).
    let older = if claim { None } else { jobs::read_marker(&job.dest).filter(|m| !m.adopted) };

    // ---- the plan, and the safety limit ----
    ctl.set(|l| l.phase = Phase::Comparing);
    let ex = Exclusions::new(&job.exclusions);
    let token = plan::temp_token(&job.id);
    let opt = Options { mode: job.mode, exclusions: &ex, hour_tolerance: job.hour_tolerance, token: &token, legacy_temps: claim || older.is_some(), list_theirs: adopting };
    let mut p = {
        let src = Counting { inner: FsLister::new(&job.source), ctl };
        let dst = Counting { inner: FsLister::new(&job.dest), ctl };
        plan::plan(&src, &dst, true, &opt)
    };
    if ctl.cancelled() {
        rec.result = Outcome::Cancelled;
        rec.message = "Cancelled while comparing; nothing was changed.".into();
        finish(rec, &mut out);
        return out;
    }
    if let Some((_, why)) = p.problems.iter().find(|(rel, _)| rel.is_empty()) {
        fail(rec, format!("{} ({})", why, job.source.display()), &mut out);
        return out;
    }
    // FS3: what the folder held before this job took it over is never removed, replaced or
    // renamed. Put on record before the marker: a run cut short after it never forgets it.
    let kept = match kept_for(&job.dest, &p, adopting) {
        Ok(k) => k,
        Err(why) => {
            fail(rec, why, &mut out);
            return out;
        }
    };
    let marked = if claim { write_marker(&job.dest, job, req.start) } else { older.as_ref().map_or(Ok(()), |m| jobs::mark_adopted(&job.dest, m)) };
    if let Err(e) = marked {
        fail(rec, format!("Cannot write to {}: {}.", job.dest.display(), describe(&e)), &mut out);
        return out;
    }
    out.claimed = adopting;
    let spared = spare(&mut p, &kept);
    // A "Run anyway" answers the stop it was asked about, not whatever this run would do.
    if let Verdict::Stop { remove, replace } = plan::check(&p, job.safety)
        && !req.allow.is_some_and(|a| a.covers(remove, replace))
    {
        rec.result = Outcome::Held;
        rec.would_remove = remove;
        rec.would_replace = replace;
        rec.message = held_message(remove, replace);
        finish(rec, &mut out);
        return out;
    }

    // ---- do it ----
    let mut list = ListWriter::create(req.data, &id);
    for (rel, why) in &p.problems {
        rec.fail(rel, why.clone());
        list.add(LineKind::Failed, rel, 0, why);
    }
    rec.skipped = p.skipped.len() as u64;
    for s in &p.skipped {
        list.add(LineKind::Skipped, s, 0, "link or online-only");
    }
    for s in &spared {
        list.add(LineKind::Skipped, s, 0, KEPT_NOTE);
    }
    ctl.set(|l| {
        l.phase = Phase::Copying;
        l.files_total = p.files_to_copy();
        l.bytes_total = p.copy_bytes;
    });
    let mut x = Exec { req, ctl, dest: &job.dest, id: &id, rec: &mut rec, list: &mut list, bytes_base: 0, copies_done: 0, stop: None };
    // Removals that only tidy up go last: a cancelled run has removed as little as possible.
    for op in p.ops.iter().filter(|o| !tidy_only(o)) {
        if x.stopped() {
            break;
        }
        x.step(op);
    }
    if !x.stopped() {
        x.ctl.set(|l| l.phase = Phase::Removing);
    }
    for op in p.ops.iter().filter(|o| tidy_only(o)) {
        if x.stopped() {
            break;
        }
        x.step(op);
    }
    let stop = x.stop.take();
    drop(x);
    list.finish();

    rec.copied = rec.new + rec.changed;
    match stop {
        Some(Stop::Cancelled) => {
            rec.result = Outcome::Cancelled;
            rec.message = format!("Cancelled after {} of {}.", count(rec.copied), files(p.files_to_copy()));
        }
        Some(Stop::Lost) => {
            rec.result = Outcome::Failed;
            rec.message = format!("Lost {} during the run; it is tried again when it is back.", job.dest.display());
            out.waiting = Some(job.dest.clone());
        }
        Some(Stop::SourceLost) => {
            rec.result = Outcome::Failed;
            // Only a drive or share that went is waited for. A source folder gone from a drive
            // that is there is a failure (moved or deleted), worded as the next run's check words
            // it: one problem, one balloon.
            if reachable(&job.source) {
                rec.message = missing_source(job);
            } else {
                rec.message = format!("Lost {} during the run; it is tried again when it is back.", job.source.display());
                out.waiting = Some(root_of(&job.source));
            }
        }
        Some(Stop::Full(ref why)) => {
            rec.result = Outcome::Failed;
            rec.message = format!("{}: {why}. Free some space, or keep old versions for a shorter time.", root_of(&job.dest).display());
        }
        None => {
            rec.result = if rec.failed > 0 { Outcome::Warnings } else { Outcome::Ok };
            if rec.failed > 0 {
                rec.message = format!("{} could not be backed up.", if rec.failed == 1 { "1 file".to_string() } else { format!("{} files", count(rec.failed)) });
            }
        }
    }

    // The history line first: tidying is housekeeping, and a Quit during a long prune over SMB
    // must not lose the run's line.
    finish(rec, &mut out);

    // ---- tidy ----
    if tidies(&stop) {
        ctl.set(|l| l.phase = Phase::Tidying);
        if let Some(h) = &ctl.before_tidy {
            h("");
        }
        let today = req.zone.local(req.start).days;
        // A cancel (or Quit) stops it too, between folders; the next run prunes the rest.
        versions::prune(&job.dest, job.keep_days, today, &|| ctl.cancelled());
        history::prune_lists(req.data, job.keep_days, today);
    }
    out
}

// ---- what a folder held before this job took it over (FS3) ----

/// Why such a file is left where it is (the run's file list).
pub const KEPT_NOTE: &str = "it was in this folder before this backup used it; left as it is";
/// Why a source file of the same name is not backed up.
pub const KEPT_CLASH: &str = "A file or folder of this name was in the backup folder before this backup used it. It is left as it is, so this one is not backed up.";

/// `.vibebackup\kept.txt`: one path a line, from the folder's root, of what was in the folder
/// before "Use this folder anyway" (a folder stands for all in it). Files that matched the
/// source then are not on it: their contents are the source's. Everything else is, whether that
/// run would have touched it or not: a later switch to Mirror, a file of that name new in the
/// source, or an exclusion taken out must not reach it either (APA3).
pub fn kept_path(dest: &Path) -> PathBuf {
    dest.join(plan::STORE_DIR).join("kept.txt")
}

/// The record as it is: none when there is no file; an error when it is there but cannot be read
/// (never taken as empty).
pub fn read_kept(dest: &Path) -> std::io::Result<Vec<String>> {
    match std::fs::read(long(&kept_path(dest))) {
        Ok(b) => String::from_utf8(b).map(|t| t.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "it is not text")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn write_kept(dest: &Path, rels: &[String]) -> std::io::Result<()> {
    let mut body = rels.join("\n");
    body.push('\n');
    crate::prefs::write_atomic(&long(&kept_path(dest)), body.as_bytes())
}

/// On an adopting run (`Options::list_theirs`), what was there: everything `p` would remove,
/// replace or rename in the backup, and everything else in it that is not a file matching the
/// source's (`Plan::theirs`).
fn was_there(p: &Plan) -> Vec<String> {
    p.ops
        .iter()
        .filter_map(|o| match o {
            Op::Remove { rel, .. } | Op::Leftover { rel, .. } => Some(rel.clone()),
            Op::Copy { rel, change: Change::Changed | Change::ReplacesDir { .. }, .. } => Some(rel.clone()),
            Op::Rename { from, .. } => Some(from.clone()),
            _ => None,
        })
        .chain(p.theirs.iter().cloned())
        .collect()
}

/// The record this run goes by. Adopting: the old one (another job's, say) plus everything that
/// was there and is not a file matching the source's (`was_there`), written before anything else. Otherwise the old one, less what is gone
/// from the backup since (a name the user freed). Err: the run's message (nothing was changed).
fn kept_for(dest: &Path, p: &Plan, adopting: bool) -> Result<Vec<String>, String> {
    let mut kept = read_kept(dest).map_err(|e| format!("Cannot read {}, the list of files that were in this folder before this backup: {}. Nothing was changed.", kept_path(dest).display(), describe(&e)))?;
    let before = kept.len();
    if adopting {
        kept.extend(was_there(p));
    } else {
        kept.retain(|r| !matches!(std::fs::symlink_metadata(long(&dest.join(r))), Err(e) if e.kind() == std::io::ErrorKind::NotFound));
    }
    let mut seen = std::collections::HashSet::new();
    kept.retain(|r| seen.insert(crate::exclude::fold(r)));
    if kept.len() != before || adopting {
        let r = if kept.is_empty() { std::fs::remove_file(long(&kept_path(dest))).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) } else { write_kept(dest, &kept) };
        // Adopting, the record must be there before anything is touched; a shorter one is only
        // tidier, and the longer one still stands if it cannot be written.
        if let Err(e) = r
            && adopting
        {
            return Err(format!("Cannot write the list of files already in {}: {}. Nothing was changed.", dest.display(), describe(&e)));
        }
    }
    Ok(kept)
}

/// `rel`, or a folder it is in, is on the record.
fn on_record(kept: &std::collections::HashSet<String>, rel: &str) -> bool {
    let f = crate::exclude::fold(rel);
    kept.contains(&f) || f.char_indices().any(|(i, c)| c == '\\' && kept.contains(&f[..i]))
}

/// Take out of `p` every step that would remove, replace or rename something on the record (or
/// in a folder on it), with its counts. A removal is left out (returned, for the file list); a
/// copy that would replace one becomes a problem: that file is not backed up, and says why.
/// Public for the command line's dry run (src/cli.rs), which lists both trees without following
/// a link and reads `kept.txt` through its own guard, then spares as `dry_run` does.
pub fn spare(p: &mut Plan, kept: &[String]) -> Vec<String> {
    if kept.is_empty() {
        return Vec::new();
    }
    let set: std::collections::HashSet<String> = kept.iter().map(|r| crate::exclude::fold(r)).collect();
    let mut spared = Vec::new();
    let mut problems = Vec::new();
    let ops = std::mem::take(&mut p.ops);
    for o in ops {
        let touched = match &o {
            Op::Remove { rel, .. } | Op::Leftover { rel, .. } => Some(rel),
            Op::Copy { rel, change: Change::Changed | Change::ReplacesDir { .. }, .. } => Some(rel),
            Op::Rename { from, .. } => Some(from),
            _ => None,
        };
        if !touched.is_some_and(|t| on_record(&set, t)) {
            p.ops.push(o);
            continue;
        }
        match &o {
            Op::Remove { rel, dir, files, conflict, .. } => {
                p.removed_files -= *files;
                if *dir {
                    p.removed_dirs -= 1;
                }
                if *conflict {
                    problems.push((rel.clone(), KEPT_CLASH.to_string()));
                } else {
                    spared.push(rel.clone());
                }
            }
            Op::Leftover { rel, .. } => {
                p.removed_files -= 1;
                spared.push(rel.clone());
            }
            Op::Copy { rel, size, change, .. } => {
                p.copy_bytes -= *size;
                match change {
                    Change::ReplacesDir { files } => {
                        p.new_files -= 1;
                        p.removed_files -= *files;
                        p.removed_dirs -= 1;
                    }
                    _ => p.changed_files -= 1,
                }
                problems.push((rel.clone(), KEPT_CLASH.to_string()));
            }
            Op::Rename { .. } => p.renames -= 1,
            _ => {}
        }
    }
    p.problems.extend(problems);
    spared
}

/// R3-BK-4: an overlap that could not be told while an end's drive or share does not open (it
/// answered a look a moment ago: a share's hiccup) is a wait for that end, as for an unplugged
/// drive. Anything else the check says fails the run.
fn wait_instead(o: crate::job::Overlap, ends: [&Path; 2], opens: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    if o != crate::job::Overlap::Unknown {
        return None;
    }
    ends.into_iter().find(|e| !opens(e)).map(root_of)
}

/// A removal that only tidies up (not in the way of anything): done last.
fn tidy_only(o: &Op) -> bool {
    matches!(o, Op::Remove { conflict: false, .. } | Op::Leftover { .. })
}

#[derive(Debug, PartialEq)]
enum Stop {
    Cancelled,
    /// The destination folder went away (unplugged, the share dropped).
    Lost,
    /// The source folder went away during the run.
    SourceLost,
    Full(String),
}

fn missing_source(job: &Job) -> String {
    format!("Cannot find the folder {} (moved or deleted?).", job.source.display())
}

/// Whether a run that ended so still prunes old versions. After a full disk above all: each
/// later run stops at its first write, so without it a full destination never recovers. Not
/// when the destination is gone (a cancel is heard by the prune itself).
fn tidies(stop: &Option<Stop>) -> bool {
    !matches!(stop, Some(Stop::Lost))
}

struct Exec<'a> {
    req: &'a Request<'a>,
    ctl: &'a Control,
    dest: &'a Path,
    id: &'a str,
    rec: &'a mut Record,
    list: &'a mut ListWriter,
    /// Bytes of the files finished so far (the live count adds the current file's).
    bytes_base: u64,
    copies_done: u64,
    stop: Option<Stop>,
}

impl Exec<'_> {
    fn stopped(&mut self) -> bool {
        if self.stop.is_none() && self.ctl.cancelled() {
            self.stop = Some(Stop::Cancelled);
        }
        self.stop.is_some()
    }

    fn at(&self, rel: &str) -> PathBuf {
        long(&self.dest.join(rel))
    }

    fn source_there(&self) -> bool {
        long(&self.req.job.source).is_dir()
    }

    /// A step failed: note it, and stop the run if the reason is one every later step shares.
    fn failed(&mut self, rel: &str, e: &std::io::Error, what: &str) {
        if is_cancelled(e) {
            self.stop = Some(Stop::Cancelled);
            return;
        }
        if !long(self.dest).is_dir() {
            self.stop = Some(Stop::Lost);
            return;
        }
        // A source that went (a drive pulled gives "not ready" or "network name gone", not
        // "not found") is one stop, not one failure per remaining file.
        if !self.source_there() {
            self.stop = Some(Stop::SourceLost);
            return;
        }
        let why = describe(e);
        if is_disk_full(e) {
            self.stop = Some(Stop::Full(why.clone()));
        }
        let reason = if is_locked(e) { format!("{why}; tried again at the next run") } else if what.is_empty() { why } else { format!("{what}: {why}") };
        self.list.add(LineKind::Failed, rel, 0, &reason);
        self.rec.fail(rel, reason);
    }

    fn step(&mut self, op: &Op) {
        let rel = match op {
            Op::CleanTemp { rel } | Op::MkDir { rel } | Op::Copy { rel, .. } | Op::Remove { rel, .. } | Op::Leftover { rel, .. } => rel,
            Op::Rename { to, .. } => to,
        };
        if let Some(h) = &self.ctl.before_step {
            h(rel);
        }
        match op {
            // Ours by its token, and still never deleted outright: it goes with the run's old
            // versions (pruned with them).
            Op::CleanTemp { rel } => {
                let _ = versions::set_aside(self.dest, self.id, rel);
            }
            Op::Rename { from, to } => match copy::rename(&self.at(from), &self.at(to)) {
                Ok(()) => self.list.add(LineKind::Renamed, to, 0, from),
                Err(e) => self.failed(to, &e, "Could not rename it in the backup"),
            },
            Op::MkDir { rel } => match std::fs::create_dir(self.at(rel)) {
                Ok(()) => copy::copy_dir_attributes(&long(&self.req.job.source.join(rel)), &self.at(rel)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => self.failed(rel, &e, "Could not make the folder"),
            },
            Op::Remove { rel, dir, files, bytes, mtime, conflict } => match self.still_to_remove(rel, *dir, *bytes, *mtime, *conflict) {
                Ok(true) => self.remove(rel, *files, *bytes, if *dir { "folder" } else { "" }),
                Ok(false) => {}
                Err((e, what)) => self.failed(rel, &e, what),
            },
            Op::Leftover { rel, bytes, mtime } => match self.still_to_remove(rel, false, *bytes, *mtime, false) {
                Ok(true) => self.remove(rel, 1, *bytes, "an unfinished copy left by an older VibeBackup"),
                Ok(false) => {}
                Err((e, what)) => self.failed(rel, &e, what),
            },
            Op::Copy { rel, size, change, .. } => {
                match self.copy_one(rel, *change) {
                    Ok(true) => {
                        self.rec.bytes += size;
                        if *change == Change::Changed {
                            self.rec.changed += 1;
                        } else {
                            self.rec.new += 1;
                        }
                        self.list.add(if *change == Change::Changed { LineKind::Changed } else { LineKind::New }, rel, *size, "");
                    }
                    // Gone from the source in the meantime: that file, or the whole source?
                    Ok(false) => {
                        if !self.source_there() {
                            self.stop = Some(Stop::SourceLost);
                        }
                    }
                    Err((e, what)) => self.failed(rel, &e, what),
                }
                self.bytes_base += size;
                self.copies_done += 1;
                let (done, base) = (self.copies_done, self.bytes_base);
                self.ctl.set(|l| {
                    l.files_done = done.min(l.files_total);
                    l.bytes_done = base.min(l.bytes_total);
                });
            }
        }
    }

    /// What was compared is a plan, not a fact: right before a removal, the backup's entry must
    /// still be the one the compare saw (same kind; a file's size and time), and the source must
    /// still lack it (unless the entry is in the way of a new folder). Ok(false): leave it; the
    /// next run compares again.
    fn still_to_remove(&mut self, rel: &str, dir: bool, size: u64, mtime: u64, conflict: bool) -> Result<bool, (std::io::Error, &'static str)> {
        use std::os::windows::fs::MetadataExt;
        match std::fs::symlink_metadata(self.at(rel)) {
            // Already gone from the backup: `remove` tells that from the backup itself going.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(e) => return Err((e, "Could not look at it in the backup; left as it is")),
            Ok(m) => {
                let same = if dir { m.is_dir() && !m.file_type().is_symlink() } else { m.is_file() && m.file_size() == size && m.last_write_time() == mtime };
                if !same {
                    self.list.add(LineKind::Skipped, rel, 0, "changed in the backup since the compare; looked at again at the next run");
                    return Ok(false);
                }
            }
        }
        if !conflict {
            match std::fs::symlink_metadata(long(&self.req.job.source.join(rel))) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err((e, "Could not look at it in the source; left in the backup")),
                Ok(_) => {
                    self.list.add(LineKind::Skipped, rel, 0, "back in the source since the compare; left in the backup");
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn remove(&mut self, rel: &str, files: u64, bytes: u64, note: &str) {
        match versions::set_aside(self.dest, self.id, rel) {
            Ok(_) => {
                self.rec.removed += files;
                self.rec.versioned += files;
                self.list.add(LineKind::Removed, rel, bytes, note);
            }
            // Already gone from the backup; but if the backup itself went, that is a stop.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && long(self.dest).is_dir() => {}
            Err(e) => self.failed(rel, &e, "Could not move it to old versions"),
        }
    }

    /// Copy one file into place. Ok(false): the source file was gone by then.
    fn copy_one(&mut self, rel: &str, change: Change) -> Result<bool, (std::io::Error, &'static str)> {
        let src = long(&self.req.job.source.join(rel));
        let tmp_rel = plan::temp_name(rel, &plan::temp_token(&self.req.job.id));
        let tmp = self.at(&tmp_rel);
        // Something already there (a crash's leftover, or a file that happens to have the name)
        // goes to old versions, never away.
        if std::fs::symlink_metadata(&tmp).is_ok()
            && let Err(e) = versions::set_aside(self.dest, self.id, &tmp_rel)
        {
            return Err((e, "Could not move an old temp copy to old versions"));
        }
        let ctl = self.ctl;
        let base = self.bytes_base;
        let mut attempt = 0;
        let stamp = loop {
            let before = match copy::stat(&src) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err((e, "")),
            };
            let hooked = std::sync::atomic::AtomicBool::new(false);
            let progress = |n: u64| {
                ctl.set(|l| l.bytes_done = (base + n).min(l.bytes_total.max(base + n)));
                if let Some(h) = &ctl.during_copy
                    && !hooked.swap(true, Ordering::Relaxed)
                {
                    h(rel);
                }
            };
            if let Err(e) = copy::copy_file(&src, &tmp, &ctl.cancel, &progress) {
                let _ = copy::remove_file(&tmp);
                if e.kind() == std::io::ErrorKind::NotFound && !src.exists() {
                    return Ok(false);
                }
                return Err((e, ""));
            }
            let after = copy::stat(&src).unwrap_or((u64::MAX, 0));
            if after == before {
                break after.1;
            }
            // Written to while it was copied: the copy may be torn. Once more, then give up and
            // leave the backup's copy as it was.
            let _ = copy::remove_file(&tmp);
            attempt += 1;
            if attempt == 2 {
                return Err((std::io::Error::other("it kept changing while it was copied; tried again at the next run"), "Not copied"));
            }
        };
        let fail = |e: std::io::Error, what: &'static str| {
            let _ = copy::remove_file(&tmp);
            Err((e, what))
        };
        if let Err(e) = copy::set_mtime(&tmp, stamp) {
            return fail(e, "Could not set its time");
        }
        // The old copy (or a folder in the way) goes to versions now, not before: if the new
        // copy had failed, it would still be in place; if the rename fails, it is put back.
        match versions::into_place(self.dest, self.id, rel, &tmp) {
            Ok(aside) => {
                if aside {
                    self.rec.versioned += match change {
                        Change::ReplacesDir { files } => files,
                        _ => 1,
                    };
                    if let Change::ReplacesDir { files } = change {
                        self.rec.removed += files;
                    }
                }
                // X15WFS-6: said once in the run's summary (`summary`); the copy is not changed.
                if copy::encrypted(&self.at(rel)) {
                    self.rec.encrypted += 1;
                }
                Ok(true)
            }
            Err((e, what)) => fail(e, what),
        }
    }
}

/// The counters a job's card and the history use, in one line: "1 204 copied, 3 removed".
pub fn summary(r: &Record) -> String {
    let mut parts: Vec<String> = Vec::new();
    match r.result {
        Outcome::Held => return format!("Stopped: would remove {} and replace {}", count(r.would_remove), count(r.would_replace)),
        Outcome::Failed if r.copied == 0 && r.removed == 0 => return r.message.clone(),
        _ => {}
    }
    if r.copied == 0 && r.removed == 0 && r.failed == 0 {
        parts.push("Nothing changed".into());
    }
    if r.copied > 0 {
        parts.push(format!("{} copied", count(r.copied)));
    }
    if r.removed > 0 {
        parts.push(format!("{} removed", count(r.removed)));
    }
    if r.failed > 0 {
        parts.push(format!("{} failed", count(r.failed)));
    }
    if r.skipped > 0 {
        parts.push(format!("{} skipped", count(r.skipped)));
    }
    let line = parts.join(", ");
    // X15WFS-6: files Windows keeps encrypted stay encrypted in the backup, said once.
    match r.encrypted {
        0 => line,
        1 => format!("{line}. 1 file copied is encrypted by Windows: it stays encrypted in the backup, so only this Windows account can open it."),
        n => format!("{line}. {} files copied are encrypted by Windows: they stay encrypted in the backup, so only this Windows account can open them.", count(n)),
    }
}
