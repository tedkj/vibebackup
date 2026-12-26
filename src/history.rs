//! What each run did: one JSON line per run in `runs.jsonl` (the job's history and the source of
//! truth for how it stands: a restart never turns a failed run green), and the run's file list
//! in `runs\<run id>.tsv`.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    #[default]
    Ok,
    /// Done, but some files could not be copied (in use, access denied...).
    Warnings,
    Failed,
    /// Stopped by the safety limit before it touched anything.
    Held,
    Cancelled,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Failure {
    pub path: String,
    pub reason: String,
}

/// The first this many failures are kept per run (the count is always exact).
pub const MAX_FAILURES: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub id: String,
    pub start: i64,
    pub end: i64,
    pub result: Outcome,
    /// One sentence for a failed or held run ("This run would remove 3 412 files...").
    pub message: String,
    pub copied: u64,
    pub new: u64,
    pub changed: u64,
    pub removed: u64,
    pub versioned: u64,
    pub failed: u64,
    pub skipped: u64,
    /// Of the files copied, those Windows keeps encrypted (EFS) that are encrypted in the
    /// backup too, so only this Windows account can open them there.
    pub encrypted: u64,
    pub bytes: u64,
    /// A held run: what it would have removed and replaced.
    pub would_remove: u64,
    pub would_replace: u64,
    pub failures: Vec<Failure>,
}

impl Record {
    pub fn fail(&mut self, path: &str, reason: String) {
        self.failed += 1;
        let kept = self.failures.len();
        if kept < MAX_FAILURES {
            // Grow normally until doubling would reserve slots the list can never use.
            if kept == self.failures.capacity() && kept > MAX_FAILURES / 2 {
                self.failures.reserve_exact(MAX_FAILURES - kept);
            }
            self.failures.push(Failure { path: path.to_string(), reason });
        }
    }
}

pub fn runs_file(dir: &Path) -> PathBuf {
    dir.join("runs.jsonl")
}

/// When the history passes this size it is cut back to its newest KEEP_RUNS lines, and of those
/// to as many of the newest as fit in KEEP_BYTES.
const TRIM_AT: u64 = 4 << 20;
const KEEP_RUNS: usize = 5000;
/// Half of TRIM_AT: a job whose every run records many failures writes long lines, and a cut by
/// lines alone would leave its file past TRIM_AT (read and written whole again at every run, and
/// in time larger than the command line reads). Half leaves room before the next cut.
const KEEP_BYTES: usize = (TRIM_AT / 2) as usize;

/// A history past TRIM_AT, cut back: its newest lines, at most KEEP_RUNS of them and at most
/// KEEP_BYTES in all (the newest line always stays).
fn cut_back(b: &[u8]) -> Vec<u8> {
    let t = String::from_utf8_lossy(b);
    let lines: Vec<&str> = t.lines().collect();
    let mut from = lines.len().saturating_sub(KEEP_RUNS);
    let mut size: usize = lines[from..].iter().map(|l| l.len() + 1).sum();
    while size > KEEP_BYTES && from + 1 < lines.len() {
        size -= lines[from].len() + 1;
        from += 1;
    }
    (lines[from..].join("\n") + "\n").into_bytes()
}

/// Whether a history of this many lines and bytes can have been cut back: a cut leaves KEEP_RUNS
/// lines, or close to KEEP_BYTES (less than one dropped line under it), and runs only add to
/// that. A smaller history still holds the job's first record.
pub fn may_be_cut(lines: usize, bytes: usize) -> bool {
    lines >= KEEP_RUNS || bytes >= KEEP_BYTES / 2
}

/// Whether the history does not end in a newline: its last line was torn by a crash or a power
/// loss mid-write (cut short, or zeros where the text was). The next record then starts on a line
/// of its own, or it would join the torn line and be lost with it.
fn torn_end(f: &mut std::fs::File) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    if f.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut last = [0u8];
    f.seek(SeekFrom::End(-1))?;
    f.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

pub fn append(dir: &Path, r: &Record) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = runs_file(dir);
    let mut line = serde_json::to_vec(r).unwrap();
    line.push(b'\n');
    let mut f = std::fs::OpenOptions::new().create(true).read(true).append(true).open(&path)?;
    if torn_end(&mut f)? {
        line.insert(0, b'\n');
    }
    f.write_all(&line)?;
    drop(f);
    if std::fs::metadata(&path).map(|m| m.len() > TRIM_AT).unwrap_or(false) {
        crate::prefs::write_atomic(&path, &cut_back(&std::fs::read(&path)?))?;
    }
    Ok(())
}

/// The history file's bytes with `r` appended, exactly as `append` leaves the file (cut back by
/// `cut_back` once it passes `TRIM_AT`), for a caller that writes the file
/// itself (VibeBackup-cli.exe, by handle, under the job's run lock). The tray uses `append`.
pub fn with_record(old: &[u8], r: &Record) -> Vec<u8> {
    let mut b = old.to_vec();
    // A last line torn by a crash stays one damaged line of its own (see `torn_end`).
    if b.last().is_some_and(|&c| c != b'\n') {
        b.push(b'\n');
    }
    b.extend(serde_json::to_vec(r).unwrap());
    b.push(b'\n');
    if b.len() as u64 > TRIM_AT {
        return cut_back(&b);
    }
    b
}

/// The runs, oldest first. A damaged line (a crash mid-write) is skipped, not fatal.
pub fn load(dir: &Path) -> Vec<Record> {
    try_load(dir).unwrap_or_default()
}

/// `load`, telling "no history yet" (Ok, empty) from a file that is there but cannot be read
/// now (Err): unknown, never "not backed up yet". Bytes that are not text count as damage
/// (their lines are skipped), not as unreadable.
pub fn try_load(dir: &Path) -> std::io::Result<Vec<Record>> {
    let b = match std::fs::read(runs_file(dir)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(String::from_utf8_lossy(&b).lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

// ---------- the per-run file list ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    New,
    Changed,
    Removed,
    Renamed,
    Failed,
    Skipped,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::New => "new",
            Kind::Changed => "changed",
            Kind::Removed => "removed",
            Kind::Renamed => "renamed",
            Kind::Failed => "failed",
            Kind::Skipped => "skipped",
        }
    }

    fn from_word(w: &str) -> Option<Kind> {
        Some(match w {
            "new" => Kind::New,
            "changed" => Kind::Changed,
            "removed" => Kind::Removed,
            "renamed" => Kind::Renamed,
            "failed" => Kind::Failed,
            "skipped" => Kind::Skipped,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub kind: Kind,
    pub path: String,
    pub bytes: u64,
    pub note: String,
}

pub fn list_file(dir: &Path, run_id: &str) -> PathBuf {
    dir.join("runs").join(format!("{run_id}.tsv"))
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

/// Streams a run's file list to disk as the run goes (nothing of it is held in memory).
pub struct ListWriter {
    out: Option<std::io::BufWriter<std::fs::File>>,
}

impl ListWriter {
    pub fn create(dir: &Path, run_id: &str) -> ListWriter {
        let path = list_file(dir, run_id);
        let out = path.parent().and_then(|p| std::fs::create_dir_all(p).ok()).and_then(|_| std::fs::File::create(&path).ok()).map(std::io::BufWriter::new);
        ListWriter { out }
    }

    /// A file list written into a file the caller made (VibeBackup-cli.exe makes it by handle in
    /// the job's held data folder); None: no list is written, as when `create` cannot make one.
    pub fn on(file: Option<std::fs::File>) -> ListWriter {
        ListWriter { out: file.map(std::io::BufWriter::new) }
    }

    pub fn add(&mut self, kind: Kind, path: &str, bytes: u64, note: &str) {
        if let Some(o) = self.out.as_mut() {
            let _ = writeln!(o, "{}\t{}\t{}\t{}", kind.word(), clean(path), bytes, clean(note));
        }
    }

    pub fn finish(mut self) {
        if let Some(mut o) = self.out.take() {
            let _ = o.flush();
        }
    }
}

/// A run's file list, at most `limit` lines (failures first, then in the order they happened).
pub fn read_list(dir: &Path, run_id: &str, limit: usize) -> (Vec<Line>, usize) {
    let Ok(t) = std::fs::read_to_string(list_file(dir, run_id)) else { return (Vec::new(), 0) };
    let mut all: Vec<Line> = t
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(4, '\t');
            let kind = Kind::from_word(p.next()?)?;
            let path = p.next()?.to_string();
            let bytes = p.next()?.parse().ok()?;
            Some(Line { kind, path, bytes, note: p.next().unwrap_or("").to_string() })
        })
        .collect();
    let total = all.len();
    all.sort_by_key(|l| l.kind != Kind::Failed);
    all.truncate(limit);
    (all, total)
}

/// File lists older than `days` (by their run id's date) go; at least two weeks are kept, and
/// 0 (versions kept forever) keeps them forever too.
pub fn prune_lists(dir: &Path, days: u32, now_local_days: i64) {
    if days == 0 {
        return;
    }
    let keep = (days.max(14)) as i64;
    let Ok(rd) = std::fs::read_dir(dir.join("runs")) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(id) = name.strip_suffix(".tsv") else { continue };
        if let Some(l) = crate::time::parse_run_id(id)
            && l.days < now_local_days - keep
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
}
