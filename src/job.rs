//! A job: what is backed up where, how and when. The model, its checks before it is saved, its
//! files (`jobs.json` in %APPDATA%, `state.json` per job in %LOCALAPPDATA%), and the marker it
//! leaves in its destination so it never mirrors into a folder that is not its own.

use crate::exclude::fold;
use crate::plan::{Mode, STORE_DIR, Safety};
use crate::schedule::Schedule;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How long old versions are kept, in the form's order (0: forever).
pub const KEEP_CHOICES: [u32; 5] = [7, 30, 90, 365, 0];

/// The safety limit's choices, in the form's order.
pub const SAFETY_CHOICES: [Safety; 3] = [Safety { max_files: 500, max_percent: 25 }, Safety { max_files: 5000, max_percent: 50 }, Safety { max_files: 0, max_percent: 0 }];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub source: PathBuf,
    pub dest: PathBuf,
    pub mode: Mode,
    pub schedule: Schedule,
    pub exclusions: Vec<String>,
    /// Days old versions are kept; 0 keeps them forever.
    pub keep_days: u32,
    pub safety: Safety,
    /// Times exactly an hour apart count as the same (FAT drives after a DST change).
    pub hour_tolerance: bool,
    pub created: i64,
    /// The user said "use it anyway" for a destination that has files but no marker of this
    /// job: the next run claims it (writes the marker) instead of refusing.
    pub adopt: bool,
    /// The PC a portable copy saved the job on (Windows' MachineGuid, `portable::machine_id`);
    /// empty for an installed copy's job. On another PC (and in a portable copy when it is empty,
    /// `from_another_pc`) the job does not run on its schedule
    /// until it is run once by hand there, which makes it that PC's: a folder such as
    /// `C:\Users\...` is another folder there, and a mirror would carry its removals into the
    /// backup.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub machine: String,
}

impl Default for Job {
    fn default() -> Self {
        Job {
            id: String::new(),
            name: String::new(),
            source: PathBuf::new(),
            dest: PathBuf::new(),
            mode: Mode::Mirror,
            schedule: Schedule::default(),
            exclusions: crate::exclude::DEFAULTS.iter().map(|s| s.to_string()).collect(),
            keep_days: 30,
            safety: Safety::default(),
            hour_tolerance: false,
            created: 0,
            adopt: false,
            machine: String::new(),
        }
    }
}

impl Job {
    /// The job as jobs.json keeps it: a folder on the portable copy's own drive as `?:\...`
    /// (`portable::keep_root`), every other one as typed.
    pub fn kept(&self, drive: Option<char>) -> Job {
        let keep = |p: &Path| match p.to_str() {
            Some(s) => PathBuf::from(crate::portable::keep_root(s, drive)),
            None => p.to_path_buf(),
        };
        Job { source: keep(&self.source), dest: keep(&self.dest), ..self.clone() }
    }

    /// The job as read from jobs.json: a folder kept as `?:\...` on the drive the copy is on now
    /// (left as kept when the copy has no drive letter: it is then not found, and said so).
    pub fn resolved(mut self, drive: Option<char>) -> Job {
        for root in [&mut self.source, &mut self.dest] {
            if let Some(path) = root.to_str().and_then(|k| crate::portable::resolve_root(k, drive)) {
                *root = path;
            }
        }
        self
    }

    /// Not saved by a portable copy on this PC, `here` (this PC's id; None: unknown, or an
    /// installed copy, which never asks). A job with no PC recorded counts as another PC's: a job
    /// list copied from an installed copy onto a stick names folders of the PC it came from.
    pub fn from_another_pc(&self, here: Option<&str>) -> bool {
        here.is_some_and(|h| h != self.machine)
    }
}

/// A short random id (job folders and markers are named by it).
pub fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_i64(crate::time::now());
    h.write_u32(std::process::id());
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    format!("{:012x}", h.finish() & 0xffff_ffff_ffff)
}

/// An id of the app's own alphabet: 1 to 64 ASCII letters, digits, `-` and `_` (`new_id`
/// makes 12 hex digits), and not a name Windows keeps for a device (`CON`, `NUL`, `COM1`, ...).
/// Such an id is one plain folder name: no `.` (so never `.` or `..`), no separator, colon or
/// drive, so the job's data folder (`job_dir`, which a delete removes whole) is always one folder
/// inside the app's `jobs` folder. The one rule for ids: every id read
/// back goes through it (`Jobs::load`), and so does every delete (`remove_job_dir`).
pub fn id_ok(id: &str) -> bool {
    let b = id.as_bytes();
    let device = ["CON", "PRN", "AUX", "NUL"].iter().any(|d| b.eq_ignore_ascii_case(d.as_bytes()))
        || (b.len() == 4 && ["COM", "LPT"].iter().any(|p| b[..3].eq_ignore_ascii_case(p.as_bytes())) && b[3].is_ascii_digit());
    (1..=64).contains(&b.len()) && b.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') && !device
}

/// Remove a job's data folder (`job_dir`) whole, and nothing else: an id that is not one of the
/// app's (`id_ok`) removes nothing, so a delete never leaves the job's own folder.
pub fn remove_job_dir(local_data: &Path, id: &str) -> std::io::Result<()> {
    if !id_ok(id) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a job id of this app's"));
    }
    std::fs::remove_dir_all(job_dir(local_data, id))
}

/// The name a job gets from its source folder: `C:\Users\ted\Projects` -> "Projects", a drive
/// root -> "Drive D".
pub fn default_name(source: &Path) -> String {
    match source.file_name().and_then(|n| n.to_str()) {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => {
            let s = source.to_string_lossy();
            match s.chars().next() {
                Some(c) if s.len() <= 3 && c.is_ascii_alphabetic() => format!("Drive {}", c.to_ascii_uppercase()),
                _ => s.trim_end_matches('\\').rsplit('\\').next().unwrap_or("Backup").to_string(),
            }
        }
    }
}

/// `inner` is `outer` or somewhere below it (letter case ignored, whole names only).
pub fn within(inner: &Path, outer: &Path) -> bool {
    let (i, o) = (fold(&inner.to_string_lossy()), fold(&outer.to_string_lossy()));
    let o = o.trim_end_matches('\\');
    i == o || i.starts_with(&format!("{o}\\"))
}

// ---------- the marker ----------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub job: String,
    pub source: String,
    pub created: i64,
    /// A run of this build has taken the folder over: an older build's untokenized
    /// `x.vbtmp` is a leftover only in the run that adopts the destination, never after.
    /// Markers of older builds lack it.
    #[serde(default)]
    pub adopted: bool,
}

pub fn marker_path(dest: &Path) -> PathBuf {
    dest.join(STORE_DIR).join("job.json")
}

#[derive(Clone, Debug, PartialEq)]
pub enum DestState {
    /// The drive or share is not there (unplugged, offline).
    Unreachable,
    /// The folder does not exist yet (it is made at the first run).
    Missing,
    Empty,
    /// This job's own.
    Ours,
    /// Another job's (or another PC's) destination.
    Foreign(Marker),
    /// Has files, and no marker.
    NotEmpty,
    /// There, but cannot be listed.
    Unreadable(String),
}

pub fn dest_state(dest: &Path, job_id: &str) -> DestState {
    use crate::scan::{long, reachable};
    if !reachable(dest) {
        return DestState::Unreachable;
    }
    let l = long(dest);
    let entries = match std::fs::read_dir(&l) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return DestState::Missing,
        Err(e) => {
            if std::fs::metadata(&l).map(|m| !m.is_dir()).unwrap_or(false) {
                return DestState::Unreadable("This is a file, not a folder.".into());
            }
            return DestState::Unreadable(crate::copy::describe(&e));
        }
    };
    match read_marker_text(dest) {
        Ok(t) => {
            return match serde_json::from_str::<Marker>(&t) {
                Ok(m) if m.job == job_id => DestState::Ours,
                Ok(m) => DestState::Foreign(m),
                Err(_) => DestState::NotEmpty,
            };
        }
        // No marker; or one that is not even text, or too big to be ours: as good as none.
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData) => {}
        // There but not readable now (held open, access denied): unknown, never "not ours".
        Err(e) => return DestState::Unreadable(format!("its marker ({}) could not be read: {}.", marker_path(dest).display(), crate::copy::describe(&e))),
    }
    // Only a drive's own housekeeping in it: as good as empty.
    let housekeeping = |n: &str| {
        let f = fold(n);
        f == fold("System Volume Information") || f == fold("$RECYCLE.BIN")
    };
    let mut any = false;
    for e in entries {
        // A listing that fails half-way is unknown, never "empty".
        let e = match e {
            Ok(e) => e,
            Err(e) => return DestState::Unreadable(crate::copy::describe(&e)),
        };
        let n = e.file_name().to_string_lossy().to_string();
        if !housekeeping(&n) {
            any = true;
            break;
        }
    }
    if any { DestState::NotEmpty } else { DestState::Empty }
}

/// The most a marker can be (ours are about 150 bytes): a bigger one is not ours, and is never
/// read whole (it is on a backup drive or a share).
const MARKER_MAX: u64 = 16 * 1024;

/// The marker's text, at most `MARKER_MAX` bytes; a bigger one, or one that is not UTF-8, is
/// `InvalidData` (as good as none).
fn read_marker_text(dest: &Path) -> std::io::Result<String> {
    marker_text(std::fs::File::open(crate::scan::long(&marker_path(dest)))?)
}

/// `read_marker_text` of what `r` gives: at most `MARKER_MAX + 1` bytes are ever read from it.
fn marker_text(r: impl std::io::Read) -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    r.take(MARKER_MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MARKER_MAX {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "too big to be a marker of ours"));
    }
    String::from_utf8(bytes).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "not text"))
}

/// The source as the marker names it: its folder's name only ("Projects", "Drive D"), never its
/// whole path, which on a share every account that can read the share would see.
fn source_name(source: &Path) -> String {
    default_name(source)
}

pub fn write_marker(dest: &Path, job: &Job, now: i64) -> std::io::Result<()> {
    put_marker(dest, &Marker { job: job.id.clone(), source: source_name(&job.source), created: now, adopted: true })
}

/// The marker as it is, None when there is none that reads (`dest_state` tells why).
pub fn read_marker(dest: &Path) -> Option<Marker> {
    serde_json::from_str(&read_marker_text(dest).ok()?).ok()
}

/// An older build's marker (proven this job's) gets `adopted`, its other fields kept (its
/// source down to the folder's name, as markers have it now).
pub fn mark_adopted(dest: &Path, m: &Marker) -> std::io::Result<()> {
    put_marker(dest, &Marker { adopted: true, source: source_name(Path::new(&m.source)), ..m.clone() })
}

fn put_marker(dest: &Path, m: &Marker) -> std::io::Result<()> {
    let p = crate::scan::long(&marker_path(dest));
    std::fs::create_dir_all(p.parent().unwrap())?;
    crate::prefs::write_atomic(&p, &serde_json::to_vec_pretty(m).unwrap())?;
    // The store is ours, not the user's: hidden, so Explorer views of the backup look like the source.
    hide(&crate::scan::long(&dest.join(STORE_DIR)));
    Ok(())
}

fn hide(p: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, SetFileAttributesW};
    let w = crate::host::wide_path(p);
    unsafe {
        let a = GetFileAttributesW(w.as_ptr());
        if a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_HIDDEN == 0 {
            SetFileAttributesW(w.as_ptr(), a | FILE_ATTRIBUTE_HIDDEN);
        }
    }
}

/// Free bytes for this user on the volume of `path` (or of the nearest folder above it that exists).
pub fn free_space(path: &Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut p = Some(path);
    while let Some(q) = p {
        if q.exists() {
            let w = crate::host::wide_path(q);
            let mut free = 0u64;
            let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
            return if ok != 0 { Some(free) } else { None };
        }
        p = q.parent();
    }
    None
}

// ---------- checks before saving ----------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Check {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// The destination needs a "use it anyway" first (it has files and is not this job's).
    pub confirm: Option<String>,
}

impl Check {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// What the disk says about a job's two folders. Looking can take the SMB timeout (~20 s) on a
/// share that does not answer, so the window asks on a worker and `check` itself never looks.
#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    pub source_found: bool,
    pub dest: DestState,
    /// The two folders are one, or one is inside the other, by another way to it (a junction,
    /// a subst or mapped drive, a share of a local folder), which `within` cannot see from the
    /// spellings.
    pub overlap: Option<Overlap>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overlap {
    Same,
    DestInSource,
    SourceInDest,
    /// A folder on the way could not be read: whether they overlap is not known, so the job is
    /// refused as if they did.
    Unknown,
}

impl Overlap {
    pub fn error(self) -> &'static str {
        match self {
            Overlap::Same => "The backup and the folder it backs up are the same folder (one path is a link to the other).",
            Overlap::DestInSource => "The backup is inside the folder it backs up (by a link or another path to it): it would back itself up.",
            Overlap::SourceInDest => "The folder to back up is inside the destination (by a link or another path to it): a mirror would treat it as old files.",
            Overlap::Unknown => "Could not check whether the backup and the folder it backs up overlap: a folder on the way to one of them could not be read.",
        }
    }
}

pub fn probe(job: &Job) -> Probe {
    let source_found = crate::scan::long(&job.source).is_dir();
    let dest = dest_state(&job.dest, &job.id);
    let overlap = if source_found && dest != DestState::Unreachable { overlap(&job.source, &job.dest) } else { None };
    Probe { source_found, dest, overlap }
}

/// Are the two folders one, or one inside the other, however they are spelled? Compared by
/// identity (`copy::identity`: volume serial, file id, volume GUID name), never by name: each
/// path is resolved first (junctions, links, subst drives), then the folders above it are
/// matched against the other. A destination not made yet is judged by the nearest folder above
/// it that exists. Touches the disk: call it on a worker.
pub fn overlap(source: &Path, dest: &Path) -> Option<Overlap> {
    use crate::scan::long;
    let ident = |p: &Path| crate::copy::identity(&long(p)).ok();
    // An identity that cannot be read is unknown, never "no overlap".
    let Some(src) = ident(source) else { return Some(Overlap::Unknown) };
    // The destination, or the nearest folder above it that is there.
    let a = dest.ancestors().find(|a| std::fs::symlink_metadata(long(a)).is_ok())?;
    let (there, exists) = (a.to_path_buf(), a == dest);
    let Some(dst) = ident(&there) else { return Some(Overlap::Unknown) };
    if exists && src.same(&dst) {
        return Some(Overlap::Same);
    }
    // Inside: some folder above the resolved path (the path itself too, for a destination that
    // is not there yet) is the other. None: a folder on the way could not be told.
    let inside = |inner: &Path, outer: &crate::copy::Identity, skip: usize| -> Option<bool> {
        let real = std::fs::canonicalize(long(inner)).unwrap_or_else(|_| long(inner));
        for a in real.ancestors().skip(skip) {
            if ident(a)?.same(outer) {
                return Some(true);
            }
        }
        Some(false)
    };
    match inside(&there, &src, if exists { 1 } else { 0 }) {
        Some(true) => return Some(Overlap::DestInSource),
        None => return Some(Overlap::Unknown),
        Some(false) => {}
    }
    if !exists {
        return None;
    }
    match inside(source, &dst, 1) {
        Some(true) => Some(Overlap::SourceInDest),
        None => Some(Overlap::Unknown),
        Some(false) => None,
    }
}

/// Everything that can be told before the first run. `confirmed`: the user already said "use
/// it anyway" to the destination question. `probe`: the folders as found on disk, None while
/// that is not known yet (nothing about them is said then; the caller treats the job as not
/// ready). Never touches the disk itself.
pub fn check(job: &Job, others: &[Job], confirmed: bool, probe: Option<&Probe>) -> Check {
    let mut c = Check::default();
    let src = &job.source;
    let dst = &job.dest;
    if src.as_os_str().is_empty() {
        c.errors.push("Choose the folder to back up.".into());
    } else if probe.is_some_and(|p| !p.source_found) {
        c.errors.push(format!("Cannot find the folder {}.", src.display()));
    }
    if dst.as_os_str().is_empty() {
        c.errors.push("Choose where the backup goes.".into());
    }
    if !c.errors.is_empty() {
        return c;
    }
    if within(dst, src) && within(src, dst) {
        c.errors.push("The backup cannot go into the folder it backs up.".into());
        return c;
    }
    if within(dst, src) {
        c.errors.push("The backup cannot go inside the folder it backs up: it would back itself up.".into());
        return c;
    }
    if within(src, dst) {
        c.errors.push("The folder to back up is inside the destination: a mirror would treat it as old files.".into());
        return c;
    }
    let name = job.name.trim();
    if name.is_empty() {
        c.errors.push("Give the job a name.".into());
    }
    for o in others.iter().filter(|o| o.id != job.id) {
        if within(dst, &o.dest) || within(&o.dest, dst) {
            c.errors.push(format!("{} already backs up into {}. Each job needs a folder of its own.", o.name, o.dest.display()));
            return c;
        }
        if !name.is_empty() && fold(o.name.trim()) == fold(name) {
            c.errors.push(format!("Another job is called {name}."));
        }
    }
    let Some(p) = probe else { return c };
    if let Some(o) = p.overlap {
        c.errors.push(o.error().into());
        return c;
    }
    match p.dest.clone() {
        DestState::Unreachable => c.warnings.push(format!("{} is not connected right now; the job waits for it.", crate::scan::root_of(dst).display())),
        DestState::Missing | DestState::Empty | DestState::Ours => {}
        DestState::Unreadable(why) => c.errors.push(format!("Cannot use {}: {why}", dst.display())),
        DestState::Foreign(m) if !confirmed => {
            c.confirm = Some(format!("This folder is another backup's destination (of {}). If you use it anyway, the files already in it stay as they are: this backup never removes or replaces them.", m.source))
        }
        DestState::NotEmpty if !confirmed => {
            c.confirm = Some("This folder is not empty and is not a VibeBackup destination. If you use it anyway, the files already in it stay as they are: the backup never removes or replaces them.".into())
        }
        DestState::Foreign(_) | DestState::NotEmpty => {}
    }
    c
}

// ---------- files ----------

/// jobs.json: the list, whole or not at all. A file that cannot be understood is kept aside
/// (jobs.json.broken) rather than silently replaced by an empty list; one that is there but
/// cannot be read right now (another program holds it) is never saved over.
pub struct Jobs {
    path: PathBuf,
    /// The last load could not read the file: saving now would replace the user's list.
    unreadable: std::cell::Cell<bool>,
    /// A portable copy's drive: a folder read as `?:\...` is on it (`Job::resolved`).
    drive: Option<char>,
    /// The drive whose folders are saved as `?:\...` (`Job::kept`): a stick's own. None for a
    /// portable copy on a fixed disk, which saves every folder as typed.
    keep: Option<char>,
    /// A portable copy that cannot write its folder: the list is read, never written, and a
    /// damaged one is left where it is.
    memory_only: bool,
}

impl Jobs {
    pub fn new(path: PathBuf) -> Jobs {
        Jobs::portable(path, None, false)
    }

    /// A portable copy's list (`drive`: the exe's drive letter; `memory_only`: its folder cannot
    /// be written).
    pub fn portable(path: PathBuf, drive: Option<char>, memory_only: bool) -> Jobs {
        Jobs { path, unreadable: Default::default(), drive, keep: drive, memory_only }
    }

    /// For a portable copy that is not on a removable disk: every folder is saved with its real
    /// drive letter. A fixed disk keeps its letter, and a copy moved to another drive must not
    /// take a folder of the same name there for the job's. A folder already saved as `?:\...`
    /// is still read on the copy's drive.
    pub fn typed_roots(mut self) -> Jobs {
        self.keep = None;
        self
    }

    pub fn is_memory_only(&self) -> bool {
        self.memory_only
    }

    /// The jobs, and a line for the user when the file was damaged (kept aside). An error: the
    /// file is there but could not be read (one read, no waiting: the app looks again from its
    /// worker wake-ups and beats); until a load succeeds, `save` refuses.
    pub fn load(&self) -> std::io::Result<(Vec<Job>, Option<String>)> {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.unreadable.set(false);
                return Ok((Vec::new(), None));
            }
            Err(e) => {
                self.unreadable.set(true);
                return Err(e);
            }
        };
        self.unreadable.set(false);
        // Not UTF-8 is damage like bad JSON: kept aside, not dropped.
        match std::str::from_utf8(&bytes).ok().and_then(|t| serde_json::from_str::<Vec<Job>>(t).ok()) {
            Some(v) => Ok((v.into_iter().map(|j| Self::tidy(j).resolved(self.drive)).collect(), None)),
            None if self.memory_only => Ok((Vec::new(), Some(format!("The job list ({}) could not be read, and this copy cannot write its folder: no jobs are shown.", self.path.display())))),
            None => {
                let keep = self.path.with_extension("json.broken");
                let _ = std::fs::rename(&self.path, &keep);
                Ok((Vec::new(), Some(format!("The job list could not be read; it was kept as {}.", keep.display()))))
            }
        }
    }

    pub fn unreadable(&self) -> bool {
        self.unreadable.get()
    }

    fn tidy(mut j: Job) -> Job {
        j.schedule = j.schedule.sane();
        // Empty, or not one of ours (a hand edit, a tamper): it names the job's data folder,
        // which a delete removes, so it gets a new one.
        if !id_ok(&j.id) {
            j.id = new_id();
        }
        j
    }

    pub fn save(&self, jobs: &[Job]) -> std::io::Result<()> {
        if self.unreadable.get() {
            return Err(std::io::Error::other("the job list on disk could not be read, so nothing is saved over it"));
        }
        if self.memory_only {
            return Ok(());
        }
        let kept: Vec<Job> = jobs.iter().map(|j| j.kept(self.keep)).collect();
        crate::prefs::write_atomic(&self.path, &serde_json::to_vec_pretty(&kept).unwrap())
    }
}

/// What the app remembers about a job between runs and restarts (its results are in the
/// history; this is the schedule's side).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobState {
    /// When it runs next (Unix seconds); None: manual, or not planned yet.
    pub next: Option<i64>,
    pub paused: bool,
    /// "Run anyway" was pressed after a safety stop: the next run may go past the limit, once,
    /// as far as the stop it answered and no further (a run that would now remove or replace
    /// more is held again, with its own numbers).
    pub allow: Option<Allowance>,
    /// The last problem a notification was shown for: one per problem, not one per retry.
    pub notified: Option<String>,
    /// When the job's source or destination was last changed in its Settings (Unix seconds). A
    /// run that started before then was a backup of the old folders: until a later one ends, the
    /// job is not said to be backed up.
    pub since: Option<i64>,
}

/// What one "Run anyway" said yes to: the held run's removals and replacements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allowance {
    pub remove: u64,
    pub replace: u64,
}

impl Allowance {
    /// Does this yes cover a run that would remove `remove` and replace `replace`?
    pub fn covers(&self, remove: u64, replace: u64) -> bool {
        remove <= self.remove && replace <= self.replace
    }
}

pub fn job_dir(local_data: &Path, id: &str) -> PathBuf {
    local_data.join("jobs").join(id)
}

/// A job's state.json as read: like prefs.json, a file that is there but cannot be read now
/// is never taken for "no state" (it may say the job is paused), and a damaged one is kept
/// aside as state.json.broken, never written over.
#[derive(Debug)]
pub enum Loaded {
    Ok(JobState),
    /// Damaged: kept aside (`state.json.broken`), defaults until the next save.
    Garbled(JobState),
    /// There but unreadable now (held open, access denied): read again later.
    Unreadable(std::io::Error),
}

pub fn read_state(dir: &Path) -> Loaded {
    read_state_as(dir, true)
}

/// `read_state`; with `aside` false a damaged file is left where it is (a copy that must not
/// write its folder: the defaults are used all the same).
pub fn read_state_as(dir: &Path, aside: bool) -> Loaded {
    let path = dir.join("state.json");
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Ok(JobState::default()),
        Err(e) => return Loaded::Unreadable(e),
    };
    match serde_json::from_slice::<JobState>(&bytes) {
        Ok(s) => Loaded::Ok(s),
        Err(_) => {
            if aside {
                let _ = std::fs::rename(&path, crate::prefs::broken_path(&path));
            }
            Loaded::Garbled(JobState::default())
        }
    }
}

pub fn load_state(dir: &Path) -> JobState {
    match read_state(dir) {
        Loaded::Ok(s) | Loaded::Garbled(s) => s,
        Loaded::Unreadable(_) => JobState::default(),
    }
}

pub fn save_state(dir: &Path, s: &JobState) -> std::io::Result<()> {
    crate::prefs::write_atomic(&dir.join("state.json"), &serde_json::to_vec_pretty(s).unwrap())
}
