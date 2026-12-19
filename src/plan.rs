//! The plan: what a run will do, worked out before it writes anything. Pure: two listings in
//! (anything that lists a folder, `Lister`), a plan out, and the safety limit's verdict on it.
//!
//! Both trees are walked together, one folder at a time, and only the differences are kept:
//! an incremental run over 100 000 unchanged files holds a few folders' listings and an empty
//! plan, never every path twice.

use crate::exclude::{Exclusions, fold};
use std::collections::HashMap;

/// FILETIME ticks per second, and the tolerance for "same time": FAT, exFAT and many NAS keep
/// modified times in 2 s steps.
const TICKS: u64 = 10_000_000;
pub const TIME_TOLERANCE: u64 = 2 * TICKS;
/// Our own folder at the destination's root (marker, versions); never compared or removed.
pub const STORE_DIR: &str = ".vibebackup";
/// A copy on its way into place: `<name>.<token>.vbtmp`, the token six hex digits of its job
/// (`temp_token`). Only a leftover with this job's token is an interrupted run's; a user's
/// `x.vbtmp` is just a file.
pub const TEMP_SUFFIX: &str = ".vbtmp";

/// The job's six hex digits in its temp names (FNV-1a of its id: the same in every run).
pub fn temp_token(job_id: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in job_id.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{:06x}", h & 0xff_ffff)
}

/// `name` on its way into place: `name.<token>.vbtmp`.
pub fn temp_name(name: &str, token: &str) -> String {
    format!("{name}.{token}{TEMP_SUFFIX}")
}

/// A temp name of this job's (letter case ignored).
pub fn is_our_temp(name: &str, token: &str) -> bool {
    fold(name).ends_with(&fold(&format!(".{token}{TEMP_SUFFIX}")))
}

/// A temp name of any job's (`.<6 hex>.vbtmp`): old versions' search leaves them out.
pub fn is_any_temp(name: &str) -> bool {
    let f = fold(name);
    let Some(stem) = f.strip_suffix(&fold(TEMP_SUFFIX)) else { return false };
    let b = stem.as_bytes();
    b.len() > 7 && b[b.len() - 7] == b'.' && b[b.len() - 6..].iter().all(u8::is_ascii_hexdigit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A symbolic link, junction or mount point: never followed, never copied.
    Link,
    /// A cloud file whose data is not on this PC (OneDrive "online only"): reading it would
    /// download it, so it is skipped.
    Placeholder,
    /// A name that is not valid Unicode (NTFS allows it; a copy by name cannot reach it), or one
    /// holding a character no Windows name may hold (`not_a_name`).
    BadName,
}

/// A name from a listing that holds `\`, `/`, `:` or NUL. Windows never makes one, but a server
/// may hand it out; joined into a path it would reach another folder (`\`, `/`) or another file's
/// data stream (`:`), so it is listed as a bad name and never copied.
pub fn not_a_name(name: &str) -> bool {
    name.contains(['\\', '/', ':', '\0'])
}

/// One entry as a lister read it (valid Unicode), as the plan takes it: a name that is not a
/// name (`not_a_name`) is a bad name; a folder has no size.
pub fn listed(name: String, kind: Kind, size: u64, mtime: u64) -> Item {
    if not_a_name(&name) {
        return Item { name, kind: Kind::BadName, size: 0, mtime: 0 };
    }
    Item { name, kind, size: if kind == Kind::Dir { 0 } else { size }, mtime }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Last write time, FILETIME ticks.
    pub mtime: u64,
}

/// Lists one folder of a tree, by its path from the tree's root ("" is the root, `a\b` below).
pub trait Lister {
    fn list(&self, rel: &str) -> std::io::Result<Vec<Item>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    New,
    Changed,
    /// The destination has a folder where the source now has a file (mirror only): the folder
    /// and the `files` in it go to versions first.
    ReplacesDir { files: u64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// A leftover temp copy with this job's token: moved to old versions (never deleted outright).
    CleanTemp { rel: String },
    /// The source renamed `Readme` to `README`: so does the destination.
    Rename { from: String, to: String },
    MkDir { rel: String },
    Copy { rel: String, size: u64, mtime: u64, change: Change },
    /// A destination entry the source no longer has (mirror): moved to versions. `conflict`: it
    /// is in the way of a new folder of the same name and goes first. `mtime`: a file's time as
    /// the compare saw it (the run checks it is still that file before it moves it).
    Remove { rel: String, dir: bool, files: u64, bytes: u64, mtime: u64, conflict: bool },
    /// An older build's leftover (`legacy_temps`, Mirror only): a removal like any other (old
    /// versions, counted, listed), said to be one.
    Leftover { rel: String, bytes: u64, mtime: u64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Mirror,
    Copy,
}

pub struct Options<'a> {
    pub mode: Mode,
    pub exclusions: &'a Exclusions,
    /// Also call times exactly an hour apart the same (FAT after a DST change). Off by default.
    pub hour_tolerance: bool,
    /// The job's temp token (`temp_token`): only leftovers with it are this job's.
    pub token: &'a str,
    /// This is the run that adopts the destination (the marker written by this job in
    /// this run, or an older build's marker proving it this job's): in Mirror mode an old
    /// build's untokenized `<name>.vbtmp` beside a file `<name>` is its leftover.
    /// Copy mode never takes one for a leftover.
    pub legacy_temps: bool,
    /// "Use this folder anyway" is taking the destination over: list in `Plan::theirs` what in
    /// it is not the source's.
    pub list_theirs: bool,
}

/// An old build's leftover (before the job token): `<name>.vbtmp` with no token,
/// where `<name>` is a file in the same folder (either side). `files_here`: the folder's file
/// names, folded.
fn is_legacy_temp(name: &str, files_here: &std::collections::HashSet<String>) -> bool {
    let f = fold(name);
    let Some(stem) = f.strip_suffix(&fold(TEMP_SUFFIX)) else { return false };
    !stem.is_empty() && !is_any_temp(name) && files_here.contains(stem)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub ops: Vec<Op>,
    pub new_files: u64,
    pub changed_files: u64,
    pub copy_bytes: u64,
    /// Files removed from the destination (to versions), those inside removed folders included.
    pub removed_files: u64,
    pub removed_dirs: u64,
    pub new_dirs: u64,
    pub renames: u64,
    pub source_files: u64,
    pub source_bytes: u64,
    pub dest_files: u64,
    /// Links and online-only files left out on purpose (path from the source).
    pub skipped: Vec<String>,
    /// What cannot be backed up as things stand: unreadable folders, names that clash.
    pub problems: Vec<(String, String)>,
    /// With `Options::list_theirs`: every destination entry that is not a file matching the
    /// source's (path from the destination's root, a folder standing for all in it). What the
    /// source lacks or excludes, what is of another kind or a link on either side, and folders
    /// that could not be compared. Not walked into: the source has no say there.
    pub theirs: Vec<String>,
}

impl Plan {
    pub fn files_to_copy(&self) -> u64 {
        self.new_files + self.changed_files
    }

    /// Files this run would take away from the backup: replaced or removed.
    pub fn doomed(&self) -> u64 {
        self.changed_files + self.removed_files
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

pub fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() { name.to_string() } else { format!("{rel}\\{name}") }
}

/// Same file, as far as a backup can tell: same size and modified time, within 2 s (and,
/// with the option on, within 2 s of exactly one hour apart).
pub fn same(a_size: u64, a_time: u64, b_size: u64, b_time: u64, hour_tolerance: bool) -> bool {
    if a_size != b_size {
        return false;
    }
    let d = a_time.abs_diff(b_time);
    d <= TIME_TOLERANCE || (hour_tolerance && d.abs_diff(3600 * TICKS) <= TIME_TOLERANCE)
}

fn is_store(rel: &str, name: &str) -> bool {
    rel.is_empty() && fold(name) == fold(STORE_DIR)
}

/// A drive's own folders: never copied, never versioned or removed, whatever the exclusions say
/// (a destination that is a drive root has them too).
fn is_system(name: &str) -> bool {
    let f = fold(name);
    f == "$RECYCLE.BIN" || f == "SYSTEM VOLUME INFORMATION"
}

/// Files and bytes in a destination folder that is about to go (counted for the safety limit
/// and the history). Links inside are not followed. A folder in it that cannot be read is
/// unknown, not empty: Err(its path and why), and the caller leaves the whole folder alone.
fn count_tree(dst: &dyn Lister, rel: &str) -> Result<(u64, u64), (String, String)> {
    let (mut files, mut bytes) = (0, 0);
    let mut stack = vec![rel.to_string()];
    while let Some(dir) = stack.pop() {
        let items = dst.list(&dir).map_err(|e| (dir.clone(), crate::copy::describe(&e)))?;
        for it in items {
            match it.kind {
                Kind::File | Kind::Placeholder => {
                    files += 1;
                    bytes += it.size;
                }
                Kind::Dir => stack.push(join(&dir, &it.name)),
                Kind::Link | Kind::BadName => {}
            }
        }
    }
    Ok((files, bytes))
}

/// How the problem of a folder in the backup that could not be listed begins. For the job's own
/// folder (rel "") it tells the run and the command line that the fault is the backup's side.
pub const BACKUP_UNREAD: &str = "Could not read this folder in the backup";

/// The problem a folder in the backup that cannot be counted gives: it stays as it is.
fn uncounted(inner: &str, why: &str) -> String {
    format!("Could not read {inner} in the backup ({why}); this folder was left as it is.")
}

/// Work out the run. `dst_exists`: false when the destination folder is not there yet (a first
/// run into a fresh folder): everything is new and the destination is not listed at all.
pub fn plan(src: &dyn Lister, dst: &dyn Lister, dst_exists: bool, opt: &Options) -> Plan {
    let mirror = opt.mode == Mode::Mirror;
    let mut p = Plan::default();
    // A destination entry that is not a file matching the source's (`Options::list_theirs`).
    let theirs_too = |p: &mut Plan, path: String| {
        if opt.list_theirs && !path.is_empty() {
            p.theirs.push(path);
        }
    };
    // (folder, does the destination have it yet)
    let mut stack: Vec<(String, bool)> = vec![(String::new(), dst_exists)];
    while let Some((rel, dst_here)) = stack.pop() {
        let mut src_items = match src.list(&rel) {
            Ok(v) => v,
            Err(e) => {
                // Nothing below an unreadable folder is compared, so nothing there is removed.
                p.problems.push((rel.clone(), format!("Could not read this folder: {}", crate::copy::describe(&e))));
                if dst_here {
                    theirs_too(&mut p, rel);
                }
                continue;
            }
        };
        let dst_items = if dst_here {
            match dst.list(&rel) {
                Ok(v) => v,
                Err(e) => {
                    p.problems.push((rel.clone(), format!("{BACKUP_UNREAD}: {}", crate::copy::describe(&e))));
                    theirs_too(&mut p, rel);
                    continue;
                }
            }
        } else {
            Vec::new()
        };

        // The folder's files on either side, for an old build's leftovers beside them.
        let files_here: std::collections::HashSet<String> = if opt.legacy_temps && mirror {
            src_items.iter().chain(&dst_items).filter(|i| i.kind == Kind::File).map(|i| fold(&i.name)).collect()
        } else {
            Default::default()
        };
        // The destination by folded name; what is left in it at the end, the source lacks.
        let mut theirs: HashMap<String, Item> = HashMap::with_capacity(dst_items.len());
        for d in dst_items {
            if is_store(&rel, &d.name) || is_system(&d.name) {
                continue;
            }
            theirs.insert(fold(&d.name), d);
        }

        src_items.sort_by_cached_key(|i| fold(&i.name));
        let mut children: Vec<(String, bool)> = Vec::new();
        let mut last_key: Option<String> = None;
        for s in src_items {
            let key = fold(&s.name);
            let path = join(&rel, &s.name);
            if is_store(&rel, &s.name) || is_system(&s.name) || opt.exclusions.excludes(&path, &s.name) {
                continue;
            }
            // VibeBackup's own temp in the source (`name.<6 hex>.vbtmp`: a restore or Save as killed
            // mid-copy) is never backed up.
            if s.kind == Kind::File && is_any_temp(&s.name) {
                continue;
            }
            if last_key.as_deref() == Some(key.as_str()) {
                // A case-sensitive folder holding both `a.txt` and `A.txt`: Windows can keep one.
                p.problems.push((path, "Another entry in this folder has the same name in different letter case; only the first is backed up.".into()));
                continue;
            }
            last_key = Some(key.clone());
            let d = theirs.remove(&key);
            if let Some(d) = &d
                && (d.kind != s.kind || !matches!(d.kind, Kind::File | Kind::Dir))
            {
                theirs_too(&mut p, join(&rel, &d.name));
            }
            match s.kind {
                Kind::BadName if not_a_name(&s.name) => {
                    p.problems.push((path, "This name holds a character Windows does not allow in a name (such as : or \\), so it is not backed up. Rename it where it is kept to back it up.".into()));
                    continue;
                }
                Kind::BadName => {
                    p.problems.push((path, "This name is not valid Unicode; nothing can copy it by name. Rename it to back it up.".into()));
                    continue;
                }
                Kind::Link | Kind::Placeholder => {
                    // Skipped; whatever the destination has under that name stays as it is.
                    p.skipped.push(path);
                    if s.kind == Kind::Placeholder {
                        p.source_files += 1;
                    }
                    continue;
                }
                Kind::File => {
                    p.source_files += 1;
                    p.source_bytes += s.size;
                }
                Kind::Dir => {}
            }
            let Some(d) = d else {
                if s.kind == Kind::Dir {
                    p.new_dirs += 1;
                    p.ops.push(Op::MkDir { rel: path.clone() });
                    children.push((path, false));
                } else {
                    p.new_files += 1;
                    p.copy_bytes += s.size;
                    p.ops.push(Op::Copy { rel: path, size: s.size, mtime: s.mtime, change: Change::New });
                }
                continue;
            };
            if matches!(d.kind, Kind::Link | Kind::Placeholder | Kind::BadName) {
                if d.kind == Kind::Placeholder {
                    p.dest_files += 1;
                }
                p.problems.push((path, "The backup has a link or an online-only file here; it was left as it is.".into()));
                continue;
            }
            if d.kind == Kind::File {
                p.dest_files += 1;
            }
            if d.name != s.name && d.kind == s.kind {
                p.renames += 1;
                p.ops.push(Op::Rename { from: join(&rel, &d.name), to: path.clone() });
            }
            match (s.kind, d.kind) {
                (Kind::File, Kind::File) => {
                    if !same(s.size, s.mtime, d.size, d.mtime, opt.hour_tolerance) {
                        p.changed_files += 1;
                        p.copy_bytes += s.size;
                        p.ops.push(Op::Copy { rel: path, size: s.size, mtime: s.mtime, change: Change::Changed });
                    }
                }
                (Kind::Dir, Kind::Dir) => children.push((path, true)),
                (Kind::File, Kind::Dir) => {
                    if mirror {
                        let files = match count_tree(dst, &join(&rel, &d.name)) {
                            Ok((files, _)) => files,
                            Err((inner, why)) => {
                                p.problems.push((path, uncounted(&inner, &why)));
                                continue;
                            }
                        };
                        p.dest_files += files;
                        p.removed_files += files;
                        p.removed_dirs += 1;
                        p.new_files += 1;
                        p.copy_bytes += s.size;
                        p.ops.push(Op::Copy { rel: path, size: s.size, mtime: s.mtime, change: Change::ReplacesDir { files } });
                    } else {
                        p.problems.push((path, "The backup has a folder of this name; Copy mode never removes it to make room for the file.".into()));
                    }
                }
                (Kind::Dir, Kind::File) => {
                    if mirror {
                        p.removed_files += 1;
                        p.ops.push(Op::Remove { rel: join(&rel, &d.name), dir: false, files: 1, bytes: d.size, mtime: d.mtime, conflict: true });
                        p.new_dirs += 1;
                        p.ops.push(Op::MkDir { rel: path.clone() });
                        children.push((path, false));
                    } else {
                        p.problems.push((path, "The backup has a file of this name; Copy mode never removes it to make room for the folder.".into()));
                    }
                }
                _ => unreachable!(),
            }
        }

        // What only the destination has: our leftovers go, the rest goes to versions (mirror)
        // or stays (copy). Excluded names, links and online-only files are never touched.
        let mut rest: Vec<Item> = theirs.into_values().collect();
        rest.sort_by_cached_key(|i| fold(&i.name));
        for d in rest {
            let path = join(&rel, &d.name);
            if d.kind == Kind::File && is_our_temp(&d.name, opt.token) {
                p.ops.push(Op::CleanTemp { rel: path });
                continue;
            }
            theirs_too(&mut p, path.clone());
            if opt.exclusions.excludes(&path, &d.name) || matches!(d.kind, Kind::Link | Kind::BadName) {
                continue;
            }
            match d.kind {
                Kind::File | Kind::Placeholder => {
                    p.dest_files += 1;
                    if mirror && d.kind == Kind::File {
                        p.removed_files += 1;
                        p.ops.push(if opt.legacy_temps && is_legacy_temp(&d.name, &files_here) {
                            Op::Leftover { rel: path, bytes: d.size, mtime: d.mtime }
                        } else {
                            Op::Remove { rel: path, dir: false, files: 1, bytes: d.size, mtime: d.mtime, conflict: false }
                        });
                    }
                }
                Kind::Dir => match count_tree(dst, &path) {
                    Ok((files, bytes)) => {
                        p.dest_files += files;
                        if mirror {
                            p.removed_files += files;
                            p.removed_dirs += 1;
                            p.ops.push(Op::Remove { rel: path, dir: true, files, bytes, mtime: 0, conflict: false });
                        }
                    }
                    // Not known what is in it: never moved (Copy mode removes nothing anyway).
                    Err((inner, why)) => {
                        if mirror {
                            p.problems.push((path, uncounted(&inner, &why)));
                        }
                    }
                },
                Kind::Link | Kind::BadName => {}
            }
        }

        // Depth first, in name order (the stack pops the last pushed first).
        children.reverse();
        stack.extend(children);
    }
    p
}

/// The safety limit: a run that would remove or replace more than `max_files` files, or more
/// than `max_percent` of the destination's files, stops before it touches anything. 0 and 0:
/// never stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Safety {
    pub max_files: u64,
    pub max_percent: u64,
}

impl Default for Safety {
    fn default() -> Self {
        Safety { max_files: 500, max_percent: 25 }
    }
}

/// Below this many files the percentage does not count: in a backup of 12 files, editing 4 is
/// a third of it and a normal afternoon.
pub const PERCENT_FLOOR: u64 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Go,
    Stop { remove: u64, replace: u64 },
}

pub fn check(p: &Plan, s: Safety) -> Verdict {
    if s.max_files == 0 && s.max_percent == 0 {
        return Verdict::Go;
    }
    let n = p.doomed();
    let over_count = s.max_files > 0 && n > s.max_files;
    let over_share = s.max_percent > 0 && n > PERCENT_FLOOR && n * 100 > s.max_percent * p.dest_files;
    // A source that is suddenly empty (an unmounted share, a wiped folder) empties the backup:
    // always worth a question, however small.
    let emptied = p.source_files == 0 && p.removed_files > 0;
    if over_count || over_share || emptied {
        Verdict::Stop { remove: p.removed_files, replace: p.changed_files }
    } else {
        Verdict::Go
    }
}
