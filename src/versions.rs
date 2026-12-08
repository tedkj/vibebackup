//! Old versions: whatever a run would overwrite or remove is first moved (a rename on the same
//! volume: instant) to `<destination>\.vibebackup\versions\<run id>\<path>`. Pruned by age after
//! each run; searched by file name; restored into the backup or saved anywhere.

use crate::copy;
use crate::exclude::fold;
use crate::plan::{STORE_DIR, TEMP_SUFFIX};
use crate::scan::long;
use std::path::{Path, PathBuf};

pub fn store(dest: &Path) -> PathBuf {
    dest.join(STORE_DIR).join("versions")
}

pub fn run_dir(dest: &Path, run_id: &str) -> PathBuf {
    store(dest).join(run_id)
}

/// The store folder (`.vibebackup`, or `versions` in it) that is a link or a junction, if one
/// is (IN-VibeBackup-1). The store is the app's own: one planted as a link (with a marker that
/// carries the job's id) would have prune delete run-named folders wherever it points, and runs
/// and restores set files aside there. Such a store is refused: nothing goes through it.
pub fn linked_store(dest: &Path) -> Option<PathBuf> {
    [dest.join(STORE_DIR), store(dest)].into_iter().find(|p| std::fs::symlink_metadata(long(p)).is_ok_and(|m| m.file_type().is_symlink()))
}

/// The refusal a run or a restore gives for `linked_store`.
pub fn linked_error(link: &Path) -> String {
    format!("{} is a link to another place, not a folder of this backup's, so nothing is put in or removed through it", link.display())
}

/// Move `rel` from the backup into the run's versions (a folder moves whole). If an earlier
/// step of the same run already put something at that path, the newcomer gets ` (2)`.
pub fn set_aside(dest: &Path, run_id: &str, rel: &str) -> std::io::Result<PathBuf> {
    let from = long(&dest.join(rel));
    // Nothing there: fail before making any folder (a destination that vanished must not be
    // made again as an empty skeleton).
    std::fs::symlink_metadata(&from)?;
    let mut to = long(&run_dir(dest, run_id).join(rel));
    let mut n = 2;
    while std::fs::symlink_metadata(&to).is_ok() {
        to = long(&run_dir(dest, run_id).join(format!("{rel} ({n})")));
        n += 1;
    }
    copy::move_into(&from, &to)?;
    Ok(to)
}

/// Claiming a destination that already has old versions (another job's, after "Use this folder
/// anyway"): its store moves whole to `.vibebackup\versions.<owner>` (` (2)` and on when that is
/// taken), where this job's search and prune never go. Delete only what you provably own.
pub fn keep_others(dest: &Path, owner: &str) -> std::io::Result<()> {
    let from = long(&store(dest));
    if std::fs::symlink_metadata(&from).is_err() {
        return Ok(());
    }
    let base = dest.join(STORE_DIR);
    // The owner is text from the destination (another job's marker): only its letters, digits,
    // `-` and `_` name the folder, so it is always one name in the store (IN-VibeBackup-4).
    let owner: String = owner.chars().take(64).map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let owner = if owner.is_empty() { "unknown" } else { owner.as_str() };
    let mut n = 1;
    loop {
        let name = if n == 1 { format!("versions.{owner}") } else { format!("versions.{owner} ({n})") };
        match copy::rename(&from, &long(&base.join(name))) {
            Err(e) if matches!(e.raw_os_error(), Some(80) | Some(183)) => n += 1,
            r => return r,
        }
    }
}

/// A run id nothing has used yet: now, or the first second after it that has no versions folder
/// and no file list in the job's `data` folder. Run ids are local wall times, so the hour a
/// fall-back night repeats would otherwise give two runs one id (and one versions folder).
pub fn fresh_run_id(dest: &Path, data: &Path, zone: &dyn crate::time::Zone, now: i64) -> String {
    let mut t = now;
    loop {
        let id = crate::time::run_id(zone, t);
        let taken = std::fs::symlink_metadata(long(&run_dir(dest, &id))).is_ok() || crate::history::list_file(data, &id).exists();
        if !taken || t > now + 3600 {
            return id;
        }
        t += 1;
    }
}

/// Version folders older than `keep_days` (by their name, the run's local start) are deleted;
/// 0 keeps everything. `stop` is asked before each folder (a cancel or Quit ends it early).
/// Returns how many went.
pub fn prune(dest: &Path, keep_days: u32, today: i64, stop: &dyn Fn() -> bool) -> usize {
    if keep_days == 0 || linked_store(dest).is_some() {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(long(&store(dest))) else { return 0 };
    let mut gone = 0;
    for e in rd.flatten() {
        if stop() {
            break;
        }
        // Only real folders (a link named like a run is not one of ours).
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if let Some(l) = crate::time::parse_run_id(&name)
            && l.days < today - keep_days as i64
            && copy::remove_tree(&e.path()).is_ok()
        {
            gone += 1;
        }
    }
    gone
}

#[derive(Clone, Debug, PartialEq)]
pub struct Version {
    /// The run that set it aside (its id: `YYYY-MM-DD_HHMMSS`, local time).
    pub run: String,
    pub size: u64,
    pub mtime: u64,
    /// Where it is now (long form).
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// Its path in the backup (and the source).
    pub rel: String,
    /// Newest first.
    pub versions: Vec<Version>,
}

/// Every version of every file whose name contains `query` (letter case ignored; empty: all),
/// newest first, at most `limit` files.
pub fn search(dest: &Path, query: &str, limit: usize) -> Vec<Hit> {
    look(dest, query, limit).hits
}

/// A search's answer: the hits, and what could not be read (None: everything was).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub hits: Vec<Hit>,
    pub unread: Option<String>,
}

/// `search`, saying what it could not read: a backup that does not answer is unknown, never
/// "no old versions"; a folder of them that cannot be read makes the answer partial. Only a
/// store that is not there in a backup that answers means none.
pub fn look(dest: &Path, query: &str, limit: usize) -> Found {
    let q = fold(query.trim());
    let mut by_rel: std::collections::HashMap<String, Hit> = std::collections::HashMap::new();
    if let Some(link) = linked_store(dest) {
        return Found { hits: Vec::new(), unread: Some(format!("The old versions were not read: {}.", linked_error(&link))) };
    }
    let rd = match std::fs::read_dir(long(&store(dest))) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && long(dest).is_dir() => return Found::default(),
        // (Without the path: the job's page shows it, and a path does not wrap.)
        Err(e) => return Found { hits: Vec::new(), unread: Some(format!("Could not read the old versions in this backup: {}.", copy::describe(&e))) },
    };
    let mut unread = 0usize;
    let mut runs: Vec<String> = Vec::new();
    for e in rd {
        match e {
            // Only real folders, as `prune` (RIN2-3): a link named like a run is not one of ours,
            // and whatever it points at is not this backup's old versions.
            Ok(e) if e.file_type().is_ok_and(|t| t.is_dir()) => runs.push(e.file_name().to_string_lossy().to_string()),
            Ok(_) => {}
            Err(_) => unread += 1,
        }
    }
    runs.retain(|n| crate::time::parse_run_id(n).is_some());
    runs.sort();
    for run in runs.iter().rev() {
        let base = long(&run_dir(dest, run));
        let mut stack = vec![String::new()];
        while let Some(rel) = stack.pop() {
            let rd = match std::fs::read_dir(if rel.is_empty() { base.clone() } else { base.join(&rel) }) {
                Ok(rd) => rd,
                Err(_) => {
                    unread += 1;
                    continue;
                }
            };
            for e in rd {
                let Ok(e) = e else {
                    unread += 1;
                    break;
                };
                // A name that is not valid Unicode, or an entry whose type or size cannot be read,
                // is left out without counting as unread, so the answer can miss it and still not
                // say it is partial. Links are left out on purpose: they are never followed.
                let Ok(name) = e.file_name().into_string() else { continue };
                let child = crate::plan::join(&rel, &name);
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    stack.push(child);
                    continue;
                }
                if crate::plan::is_any_temp(&name) || (!q.is_empty() && !fold(&name).contains(&q)) {
                    continue;
                }
                use std::os::windows::fs::MetadataExt;
                let Ok(md) = e.metadata() else { continue };
                let v = Version { run: run.clone(), size: md.file_size(), mtime: md.last_write_time(), path: base.join(&child) };
                by_rel.entry(fold(&child)).or_insert_with(|| Hit { rel: child.clone(), versions: Vec::new() }).versions.push(v);
            }
        }
    }
    let mut hits: Vec<Hit> = by_rel.into_values().collect();
    // Newest set-aside first, then by path.
    hits.sort_by(|a, b| b.versions[0].run.cmp(&a.versions[0].run).then_with(|| a.rel.cmp(&b.rel)));
    hits.truncate(limit);
    let unread = (unread > 0).then(|| {
        if unread == 1 { "1 folder of old versions could not be read: the list may be short.".to_string() } else { format!("{unread} folders of old versions could not be read: the list may be short.") }
    });
    Found { hits, unread }
}

/// Put an old version back at its place in the backup. The version is copied to the job's temp
/// name first; only then is the file there now set aside (into a versions folder named
/// `run_id`) and the copy renamed into place, so a restore never loses anything, and a failure
/// at any step leaves the backup's live copy where it was. The version stays in the store.
/// `token`: the job's (`plan::temp_token`), so a restore cut short leaves a temp its next run
/// recognises; a leftover of the job's own at that name is ours (a crashed run or restore) and
/// goes to old versions first (R2-BACKUP-1: the copy makes the temp new and would fail on it).
pub fn restore(dest: &Path, version: &Path, rel: &str, run_id: &str, token: &str) -> std::io::Result<()> {
    if let Some(link) = linked_store(dest) {
        return Err(std::io::Error::other(linked_error(&link)));
    }
    if !in_store(dest, version) {
        return Err(std::io::Error::other(format!("{} is not an old version in this backup's own folders, so it is not put back", version.display())));
    }
    let tmp_rel = crate::plan::temp_name(rel, token);
    let tmp = long(&dest.join(&tmp_rel));
    if std::fs::symlink_metadata(&tmp).is_ok() {
        set_aside(dest, run_id, &tmp_rel)?;
    }
    if let Some(p) = tmp.parent() {
        std::fs::create_dir_all(p)?;
    }
    let none = std::sync::atomic::AtomicI32::new(0);
    if let Err(e) = copy::copy_file(version, &tmp, &none, &|_| {}) {
        let _ = copy::remove_file(&tmp);
        return Err(e);
    }
    into_place(dest, run_id, rel, &tmp).map(|_| ()).map_err(|(e, _)| {
        let _ = copy::remove_file(&tmp);
        e
    })
}

/// `version` lies in `dest`'s store, below a run folder, and every step from the store down to
/// it (the run folder, each folder, the file) is a real one, never a link or a junction
/// (RIN2-3): a restore copies only this backup's own old versions into it, never a file from
/// wherever a planted link points.
fn in_store(dest: &Path, version: &Path) -> bool {
    let base = long(&store(dest));
    let Ok(rest) = long(version).strip_prefix(&base).map(Path::to_path_buf) else { return false };
    let mut at = base;
    let mut steps = 0;
    for c in rest.components() {
        let std::path::Component::Normal(name) = c else { return false };
        at.push(name);
        steps += 1;
        if !std::fs::symlink_metadata(&at).is_ok_and(|m| !m.file_type().is_symlink()) {
            return false;
        }
    }
    steps >= 2
}

/// Put the finished copy `tmp` in place at `rel`: whatever is there now is set aside into the
/// run's old versions first. If the rename then fails, what was set aside is put back, so the
/// backup never ends up without a live copy of a file whose old one was moved away
/// (R2-BACKUP-1). Ok(true): something was set aside. The error says which step failed (for the
/// run's file list); `tmp` is left to the caller on failure.
pub fn into_place(dest: &Path, run_id: &str, rel: &str, tmp: &Path) -> Result<bool, (std::io::Error, &'static str)> {
    let fin = long(&dest.join(rel));
    let aside = match std::fs::symlink_metadata(&fin) {
        Ok(_) => Some(set_aside(dest, run_id, rel).map_err(|e| (e, "Could not move the old copy to old versions"))?),
        Err(_) => None,
    };
    if let Err(e) = copy::rename(tmp, &fin) {
        if let Some(a) = &aside {
            let _ = copy::rename(a, &fin);
        }
        return Err((e, "Could not put the copy in place"));
    }
    Ok(aside.is_some())
}

/// A copy of an old version at `target` (anywhere; an existing file there is replaced, the
/// save dialog asked about that). Its temp beside the target carries a token of its own.
pub fn save_as(version: &Path, target: &Path) -> std::io::Result<()> {
    put(version, &long(target), &own_token(), true)
}

/// A token for a Save as's temp name: this process and this moment.
fn own_token() -> String {
    crate::plan::temp_token(&format!("{}-{:?}", std::process::id(), std::time::SystemTime::now()))
}

/// A Save as into the job's source (FS2). The file there now may hold changes made since the
/// last run, which no backup has: the version is copied to a temp name of ours beside it first;
/// only then is the file there renamed beside it (`name (before restore).ext`, the first free
/// one, never replacing anything) and the copy renamed into its place without replacing anything
/// either. So a restore cut short while it copies (a big file, a quit, a crash) leaves the file
/// there under its own name; only the two renames lie between. Ok(Some(new name)): the file that
/// was there and where it is now. A folder of that name is refused. If the copy cannot be put
/// there, the file is renamed back and the temp removed. A file another program holds so that it
/// cannot be renamed (Word, an Outlook PST) is refused before the copy (`movable`), and again by
/// the rename should it become busy meanwhile.
pub fn save_into_source(version: &Path, target: &Path) -> Result<Option<PathBuf>, NotSaved> {
    let t = long(target);
    let folder = || std::io::Error::other("a folder of that name is there");
    match std::fs::symlink_metadata(&t) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
        Ok(m) if m.is_dir() => return Err(folder().into()),
        Ok(_) => movable(&t)?,
    }
    let tmp = copy_beside(version, &t, &own_token())?;
    let drop_tmp = |e: std::io::Error| {
        let _ = copy::remove_file(&tmp);
        NotSaved::from(e)
    };
    let aside = match std::fs::symlink_metadata(&t) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(drop_tmp(e)),
        Ok(m) if m.is_dir() => return Err(drop_tmp(folder())),
        Ok(_) => Some(rename_beside(&t, "before restore").map_err(drop_tmp)?),
    };
    match copy::rename(&tmp, &t) {
        Ok(()) => Ok(aside),
        Err(e) => {
            let left = aside.filter(|a| copy::rename(a, &t).is_err());
            Err(NotSaved { moved_to: left, ..drop_tmp(e) })
        }
    }
}

/// Why a Save as into the source did not happen; `moved_to`: where the file that was there is now
/// when it could not be renamed back (its "(before restore)" name), None when it is where it was.
#[derive(Debug)]
pub struct NotSaved {
    pub error: std::io::Error,
    pub moved_to: Option<PathBuf>,
}

impl From<std::io::Error> for NotSaved {
    fn from(error: std::io::Error) -> NotSaved {
        NotSaved { error, moved_to: None }
    }
}

/// The file at `t` can be renamed now: opened for DELETE with the sharing a rename needs, then
/// closed again; another program holding it without delete sharing answers at once, with the
/// error the rename would give.
fn movable(t: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    // DELETE; share read, write and delete; open the name itself, never a link's target.
    std::fs::OpenOptions::new().access_mode(0x0001_0000).share_mode(0x7).custom_flags(0x0020_0000).open(t).map(drop)
}

/// Rename `t` to `stem (tag).ext` beside it, or `stem (tag 2).ext` and on when that is taken;
/// never over anything. Where it went.
fn rename_beside(t: &Path, tag: &str) -> std::io::Result<PathBuf> {
    let stem = t.file_stem().unwrap_or_default();
    for n in 1..1000 {
        let mut name = stem.to_os_string();
        name.push(if n == 1 { format!(" ({tag})") } else { format!(" ({tag} {n})") });
        if let Some(ext) = t.extension() {
            name.push(".");
            name.push(ext);
        }
        let to = t.with_file_name(name);
        match copy::rename(t, &to) {
            Err(e) if matches!(e.raw_os_error(), Some(80) | Some(183)) => continue,
            r => return r.map(|_| to),
        }
    }
    Err(std::io::Error::other("every name for the file there now is taken"))
}

/// Copy to a temp name of ours beside `target` (made new: whatever has that name is never
/// replaced or deleted), then into place: over what is there with `replace`, else only if
/// nothing is.
fn put(from: &Path, target: &Path, token: &str, replace: bool) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};
    let tmp = copy_beside(from, target, token)?;
    if !replace {
        return copy::rename(&tmp, target).inspect_err(|_| {
            let _ = copy::remove_file(&tmp);
        });
    }
    let (t, d) = (crate::host::wide_path(&tmp), crate::host::wide_path(target));
    // SAFETY (inside `go`): two NUL-ended wide paths alive for each call.
    let go = || if unsafe { MoveFileExW(t.as_ptr(), d.as_ptr(), MOVEFILE_REPLACE_EXISTING) } == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) };
    // A read-only file in the way: its flag cleared and the replace tried once more, still in one
    // step (the old file is never deleted first, so a failure keeps it); the flag goes back if
    // that fails too.
    let r = match go() {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && read_only(target) => {
            set_read_only(target, false);
            go().inspect_err(|_| set_read_only(target, true))
        }
        r => r,
    };
    if r.is_err() {
        let _ = copy::remove_file(&tmp);
    }
    r
}

fn read_only(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.permissions().readonly()).unwrap_or(false)
}

fn set_read_only(p: &Path, on: bool) {
    if let Ok(m) = std::fs::symlink_metadata(p) {
        let mut perm = m.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(on);
        let _ = std::fs::set_permissions(p, perm);
    }
}

/// How old (by its creation time) a temp of ours beside a file must be before a later restore or
/// Save as of that file takes it for a leftover: a day. A copy still being made is minutes old.
const STALE_TEMP: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// A restore or Save as killed mid-copy leaves `name.<6 hex>.vbtmp` beside the file for good: the
/// next one of the same file removes such a temp of ours made more than a day ago (its creation
/// time: a copy carries the version's modified time). Only files of exactly that pattern for this
/// very name; links, folders and anything newer are left alone.
fn clear_stale_temps(target: &Path) {
    let (Some(dir), Some(base)) = (target.parent(), target.file_name().and_then(|n| n.to_str())) else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let want = crate::exclude::fold(base);
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(n) = name.to_str() else { continue };
        // The stem by byte count, only where that count falls on a character boundary of `n`.
        if !crate::plan::is_any_temp(n) || n.len() != base.len() + 13 || n.get(..base.len()).is_none_or(|stem| crate::exclude::fold(stem) != want) {
            continue;
        }
        let stale = e.metadata().ok().filter(|m| m.is_file() && !m.file_type().is_symlink()).and_then(|m| m.created().ok()).and_then(|c| c.elapsed().ok()).is_some_and(|age| age > STALE_TEMP);
        if stale {
            let _ = copy::remove_file(&e.path());
        }
    }
}

/// `from` copied whole to a temp name of ours beside `target` (made new: whatever has that name is
/// never replaced or deleted); the temp's path.
fn copy_beside(from: &Path, target: &Path, token: &str) -> std::io::Result<PathBuf> {
    if let Some(p) = target.parent() {
        std::fs::create_dir_all(p)?;
    }
    clear_stale_temps(target);
    // The name as Windows has it (never through a lossy string).
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{token}{TEMP_SUFFIX}"));
    let tmp = target.with_file_name(name);
    let none = std::sync::atomic::AtomicI32::new(0);
    copy::copy_file(from, &tmp, &none, &|_| {})?;
    Ok(tmp)
}
