//! The command line, for scripts and AI agents: `VibeBackup-cli.exe <command> [arguments]`
//! (contract 2, the same in every VibeWare app), a console program beside the window's exe
//! (src/bin/vibebackup-cli.rs hands over here). Exactly one JSON document on stdout and an exit
//! code; no window, dialog, tray, elevation, release-list check or settings write.
//!
//! It backs up only through `run <plan id>` (or `start run`), and then by the tray's own run
//! (`run::run`, the engine function the tray calls): the same destination, old versions, kept.txt,
//! history line and file list the tray writes, so the tray carries on from a companion's run and
//! the reverse. `plan <job>` saves a ready dry run under an id (its own plans folder, held as
//! itself: `guard::own_folder`); `run` takes the job's own run lock (`run.lock`, the one the tray
//! takes: the tray then skips its beat as busy, and a run of the tray's is `busy` here), PLANS
//! AGAIN, judges every rule `plan` judged once more, and runs only when the new plan is the saved
//! one row for row (each step's path, kind and sizes, and both trees' entries there: kind, size,
//! time and file id; a SHA-256 over them all), else `changed` with the rows that differ. The
//! engine is then handed two hooks the tray never sets (`Control::list_with`: it lists both trees
//! through the companion's own link-refusing `Tree`; `Control::check_step`: right before each step,
//! both folders are proved to be the held ones and the step must be one of the saved plan's, on
//! the very entries the plan saw, else that step is left as `changed`). A destination counts only
//! with this job's marker (F20: the first run into a folder, an older build's marker, "Use this
//! folder anyway", the safety limit's yes, a paused job and a folder on a network share stay with
//! the person, in the window). `restore` writes a copy of one kept old version, picked from the
//! store's own listing, into a folder the caller names (never over anything, never into a job's
//! folders). What it holds and writes, and in which order, is said at `run` and `restore` below.
//! What it reads:
//! - `jobs`: the jobs the person saved in the window (`jobs.json`), each one's `state.json` and its
//!   history (`runs.jsonl`), read only, capped, parsed here: the window's loaders set a damaged file
//!   aside and give a job with a bad id a new random one on every load, so they are not used. No
//!   source or destination is opened. Whether a job runs now only VibeBackup itself can tell
//!   (`running` is null; the companion never opens a run lock just to look); a run that left a file
//!   list and no record is `last_run: unfinished`.
//! - `plan <job>`: a dry run, as the job form's (`run::dry_run`): both trees listed folder by folder
//!   (`Tree`: each folder reopened from the saved folder for its one listing, never through a
//!   link, no handle held between listings; the engine's own planner `plan::plan` on top, then
//!   `run::spare` and the safety limit `plan::check`), only on a destination that carries this
//!   job's marker (F20), with a deadline (`--max`), an entry cap and a depth cap.
//! - `history <job>`: the job's runs and one run's file list (`runs\<id>.tsv`), as the window's
//!   History tab, streamed and capped; and the companion's own records (its runs' plan marks and
//!   its restores), a dead command's pending record settled by what is on the disk now.
//! - `versions <job>`: the old versions in the job's destination, as the window's search
//!   (`versions::look`), walked without following a link, with a deadline and an entry cap.
//!
//! Every path comes from a job the person saved (no folder arguments, F13): the job is picked by
//! its name or id from the window's own list. Each saved path goes through the family's path rule
//! (`cli_guard::check_path`) with the saved jobs' servers as the known ones, and a share on this PC
//! itself (`\\127.0.0.1\...`, `\\localhost\...`, this PC's own name) is never opened; a path the
//! rule refuses is reported as a state, never opened. A saved folder is then opened step by step
//! from its drive or share root, each step as itself (a link on the way stops it: `link_in_path`).
//!
//! File names in a source or a backup are the person's data and outside text: they are output in
//! `plan`, `history --run` and `versions` lists (exact, `lossy` where not valid Unicode, capped,
//! never cleaned) and never in `summary`, which says counts, sizes and the job's own name, cleaned
//! and capped. The engine's sentences (some tell a person what to do) are never passed on: every
//! run result, failure and note goes out as a code word.
//!
//! The family's shared plumbing does the rest (`cli_core`: the command table below is what the
//! parser takes and what `help` says, the envelope, `--out` checked before any work, the panic
//! document; `cli_guard`: the path rule, the capped readers, the writer). An error's `message` is
//! always one of the fixed sentences here or in the shared files: what the caller typed and what
//! came from outside goes beside it, in `path`, `value`, `detail`, `state` and `items`.

// Core's `Failure` is the error of every step here (some 180 bytes), handed straight up to core.
#![allow(clippy::result_large_err)]

use crate::cli_core::{self as core, Arg, Call, Cmd, Def, Failure, J, Opt, Outcome, Type, Usage};
use crate::cli_guard::{self as guard, AtError, Checked, Places, Probe, Protected, ReadRefusal};
use crate::cli_runs;
use crate::exclude::{Exclusions, fold};
use crate::history::Record;
use crate::job::{Job, JobState, Marker};
use crate::plan::{Change, Item, Kind, Lister, Op, Plan, Verdict};
use crate::run::{Control, Side};
use crate::time::Zone;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;

/// A run's result as the engine records it.
type RunResult = crate::history::Outcome;

/// A panic's one sentence (`internal`): nothing of the panic's own text, which may hold anything.
pub const INTERNAL: &str = "Something went wrong inside VibeBackup; this is a bug.";
/// The most of jobs.json read (a job is some 400 bytes; the window keeps no limit, so this is
/// thousands of jobs).
const JOBS_CAP: u64 = 4 << 20;
/// The most of a job's state.json read (the window's own is under 200 bytes).
const STATE_CAP: u64 = 1 << 20;
/// The most of a job's runs.jsonl read: the engine cuts it back to 5 000 lines once it passes
/// 4 MiB, so it is never much more.
const HISTORY_CAP: u64 = 16 << 20;
/// The most of a run's file list read (one line per file the run touched or skipped).
const LIST_CAP: u64 = 1 << 30;
/// A file list's line at most: a longer one is no line the engine wrote, skipped and counted.
const LINE_CAP: usize = 64 * 1024;
/// The most a marker can be (the engine's own MARKER_MAX: a bigger one is not ours).
const MARKER_CAP: u64 = 16 * 1024;
/// The most of kept.txt read (one path a line, what a taken-over folder held).
const KEPT_CAP: u64 = 64 << 20;
/// Folder entries listed in one command, both trees together: past it the answer is `partial`.
pub const ENTRY_CAP: u64 = 2_000_000;
/// Folder levels walked below a saved folder: deeper ones are not compared (`partial`).
const DEPTH_CAP: usize = 256;
/// `--max`'s default (F25: every job has an end): under the two minutes a caller often waits.
const MAX_DEFAULT: Duration = Duration::from_secs(110);
/// `history` and `jobs` read only the app's own files, but on a slow disk too they end.
const READ_DEADLINE: Duration = Duration::from_secs(110);
/// Jobs read by `jobs` at most (each is three small files and a listing): past it, `partial`.
const JOBS_MAX: usize = 2_000;
/// Problems, skipped paths, failures kept per list (the engine's own MAX_FAILURES).
const LIST_SHOWN: usize = 200;
/// Versions listed per file.
const VERSIONS_SHOWN: usize = 50;
/// A job's name in a summary at most (characters).
const NAME_SHOWN: usize = 40;
/// `--find` and a job's name or id as typed, at most (characters).
const TEXT_CAP: usize = 256;
/// Jobs named in `not_found`'s items at most.
const ITEMS_SHOWN: usize = 50;
/// A path in an ordinary Windows path at most (units): longer saved text is no folder.
const PATH_CAP: usize = 32_767;
/// The background copy's internal command (`cli_runs`).
pub const CHILD: &str = "_detached";
/// How long a plan may be run, and how long plans, their marks and the restore records (the
/// companion's history) are kept.
const PLAN_DAYS: u64 = 30;
/// The most of a plan file read (its header and its rows' lines).
const PLAN_CAP: u64 = 64 << 20;
/// The most of a plan's mark or a restore's record read.
const MARK_CAP: u64 = 1 << 20;
/// Rows kept in a plan file for run's list of rows that differ: past it the plan is still bound
/// whole by its digest, and only these are listed.
const ROWS_SAVED: usize = 20_000;
/// Rows that differ listed by run's `changed`, at most.
const DIFF_LISTED: usize = 50;
/// A row that was not done kept in a run's record, at most.
const RECORD_ROWS: usize = 200;
/// `--max` of a foreground run or restore, at most (longer: `start run`).
const FOREGROUND_MAX: Duration = Duration::from_secs(600);
/// A background run's file, read at most.
const RUN_FILE_CAP: u64 = 1 << 20;
/// How often a background run rewrites its run file while the engine runs.
const RUN_SAVE_MS: u64 = 1000;
/// How often a run looks at its deadline, a stop request and (every fifth time) its two folders.
const LOOK_MS: u64 = 100;
/// A restore reads and writes in parts of this size, re-checking its deadline between parts.
const RESTORE_PART: usize = 1 << 20;

/// An object in the order written.
macro_rules! obj {
    ($($k:literal => $v:expr),* $(,)?) => { J::Obj(vec![$(($k.to_string(), J::from($v))),*]) };
}

// ---------- the command table (what the parser takes and help says) ----------

const STATE_VALUES: &[&str] = &["never", "ok", "warnings", "failed", "held", "cancelled", "paused", "blind", "unusable"];
const LAST_RUN_VALUES: &[&str] = &["none", "finished", "unfinished"];
const RUNNING_VALUES: &[&str] = &["not_told"];
const RESULT_VALUES: &[&str] = &["ok", "warnings", "failed", "held", "cancelled"];
const MESSAGE_VALUES: &[&str] = &[
    "none", "files_failed", "held", "cancelled", "source_missing", "source_unreadable", "overlap", "linked_store", "dest_not_made", "others_not_kept", "not_this_job", "no_marker", "dest_unreadable", "kept_unreadable",
    "kept_not_written", "dest_not_writable", "lost", "disk_full", "history_not_written", "other",
];
const PATH_STATE_VALUES: &[&str] = &["ok", "this_pc_share", "not_a_path", "relative", "device", "verbatim_share", "server_form", "unknown_server", "stream"];
const FILE_VALUES: &[&str] = &["read", "missing", "damaged", "unreadable"];
const MODE_VALUES: &[&str] = &["mirror", "copy"];
const SCHEDULE_VALUES: &[&str] = &["every", "daily", "manual"];
const OP_VALUES: &[&str] = &["remove", "remove_leftover", "copy", "rename", "set_aside_temp", "make_folder"];
const CHANGE_VALUES: &[&str] = &["new", "changed", "replaces_folder"];
const WHY_VALUES: &[&str] = &[
    "not_found", "folder_missing", "access_denied", "in_use", "disk_full", "gone", "exists", "name_too_long", "bad_name", "system_access", "cancelled", "kept_changing", "unreadable_folder", "unreadable_backup_folder", "case_clash",
    "not_unicode", "link_in_backup", "uncounted", "folder_in_backup", "file_in_backup", "kept_clash", "link_in_way", "changed_since_plan", "encrypted", "not_kept", "ea_not_copied", "other",
];
const CAUSE_VALUES: &[&str] = &[
    "not_found", "folder_missing", "access_denied", "in_use", "disk_full", "gone", "exists", "name_too_long", "bad_name", "system_access", "cancelled", "link_appeared", "online_only", "not_a_folder", "depth_cap", "other",
];
const STEP_VALUES: &[&str] = &["rename", "make_folder", "look_backup", "look_source", "set_aside", "set_aside_temp", "set_time", "set_aside_old", "put_in_place", "copy"];
const LINE_VALUES: &[&str] = &["new", "changed", "removed", "renamed", "failed", "skipped"];
const NOTE_VALUES: &[&str] = &["folder", "old_leftover", "link_or_online_only", "kept", "changed_since_compare", "back_in_source", "changed_since_plan", "other"];
const NOT_READY_VALUES: &[&str] = &["nothing_to_do", "cut_short", "safety_stop", "paused", "use_anyway_pending", "older_marker", "share", "no_space", "unreadable_row"];
const ROW_RESULT_VALUES: &[&str] = &["done", "changed", "failed", "left", "gone", "not_reached"];
const MARK_VALUES: &[&str] = &["claimed", "started", "done", "refused", "interrupted"];
const BEGAN_VALUES: &[&str] = &["yes", "no", "unknown"];
const STOPPED_VALUES: &[&str] = &["time_limit", "stopped", "side_changed"];
const PHASE_VALUES: &[&str] = &["starting", "planning", "comparing", "copying", "removing", "tidying", "ended"];
const RUN_STATE_VALUES: &[&str] = &["waiting", "running", "done", "stopped", "failed"];
const RESTORE_STATE_VALUES: &[&str] = &["pending", "copied", "done", "not_done", "interrupted"];

const JOB: Arg = Arg {
    name: "job",
    ty: Type::Text("job name or id"),
    required: true,
    many: false,
    meaning: "A backup job as the VibeBackup window lists it: its name (letter case ignored) or its id (from jobs). Never a folder: the job's own saved folders are used. A value starting with - is read as an option.",
};

const MAX: Opt = Opt::value(
    "--max",
    Type::Duration { min_ms: 1000, max_ms: 600_000 },
    Def::Text("110s"),
    "The longest the walk may take, 1s to 10m: when it is not done by then it stops and answers partial (state time_limit) with what it had.",
);

const PLAN_ID_ARG: Arg = Arg {
    name: "plan",
    ty: Type::Text("plan id"),
    required: true,
    many: false,
    meaning: "The id a ready plan printed (plan_id, like 001795410101797-63196): never a job, a path or anything else.",
};

const JOBS: Cmd = Cmd {
    name: "jobs",
    purpose: "The backup jobs saved in the VibeBackup window and how each one stands: its folders, mode, schedule and versions kept, whether it is paused, when it runs next and how its last run went (or that it did not finish). Reads only VibeBackup's own files: no source or destination is opened.",
    options: &[core::limit(1, 1000, 100, "How many jobs are listed.")],
    examples: &["jobs", "jobs --limit 10 --out jobs.json"],
    result: "summary (counts only: never a job's name or a path), jobs_file (jobs.json read, missing, damaged or unreadable; damaged and unreadable list no job: the window keeps a damaged list aside and starts empty), jobs_in_file, jobs_read, jobs [ { id, name, usable (false: its saved id is not one VibeBackup can use, a hand edit say; never acted on), source, destination (the folders as saved, exactly), source_state and destination_state (path_state_values: whether the family's path rule takes the saved path, judged on its text, nothing opened; this_pc_share: a share on this PC itself, never opened), source_on_share, destination_on_share, mode, schedule { kind, minutes (every), at (daily, HH:MM local) }, keep_days (0: kept forever), safety { max_files, max_percent } (0 and 0: no safety limit), hour_tolerance, exclusions [ ], exclusions_total, use_anyway_pending (the window's Use this folder anyway awaits the job's first run), created, state (state_values), paused, run_anyway_pending (Run anyway was pressed after a held run and that run has not happened yet), next_run (null: manual, or not planned), running (always null: only VibeBackup itself can tell whether a run is going; the command line never opens a job's run lock just to look, since even a look can make the tray's own lock attempt fail), running_state (not_told), last_run (last_run_values: unfinished when a run left a file list newer than the last record: cut short by a crash or a kill, or going now), unfinished_run (that run's id), state_file, history_file, runs_total, last { id, start, end, result, message_code, history_line_failed, copied, new, changed, removed, versioned, failed, skipped, encrypted, bytes, would_remove, would_replace } | null } ], jobs_total, more. A job waiting for its drive or queued behind another run is known only to the tray (in memory), not here. At most 2 000 jobs are read, within 110 s: past either, error partial (too_many or time_limit) with the jobs read so far.",
    values: &[("state", STATE_VALUES), ("result", RESULT_VALUES), ("message_code", MESSAGE_VALUES), ("path_state", PATH_STATE_VALUES), ("jobs_file", FILE_VALUES), ("mode", MODE_VALUES), ("kind", SCHEDULE_VALUES), ("last_run", LAST_RUN_VALUES), ("running_state", RUNNING_VALUES)],
    ..Cmd::EMPTY
};

const PLAN: Cmd = Cmd {
    name: "plan",
    purpose: "A dry run: what a backup run of the job would copy, replace, set aside as old versions and rename right now, with counts, sizes, the safety limit's verdict and the free space measured on the destination. Changes nothing in either folder. Only on a destination that carries this job's marker; links are never followed and files kept only in the cloud are never opened. A ready plan is saved under plan_id for run.",
    args: &[JOB],
    options: &[core::limit(1, 1000, 200, "How many planned steps are listed: removals and replacements first, then renames, then new files and folders."), MAX],
    examples: &["plan Projects", "plan Projects --limit 20", "plan 3fa2c9e01b7d --max 30s --out plan.json"],
    result: "summary (counts and sizes and the job's own name, cleaned and capped: never a file or folder name), plan_id (the id run takes; null when the plan is not ready: nothing is saved then), expires (when run stops taking it, 30 days on; null with no plan_id), ready (true when run would carry it out), not_ready [ not_ready_values: nothing_to_do, cut_short (the walk was cut: a plan of part of the folders is never run), safety_stop (the safety limit would stop the run: its yes, Run anyway, is in the window; and whatever the job's limit says, a source with no file while the backup would lose files, a run that would move every file of the backup to old versions, and with the job's limit off a run that would remove more than half of the backup's files: the command line never empties a backup, the window can), paused (the person paused the job: a run waits for them), use_anyway_pending (the first run into a folder the person took over belongs to the window), older_marker (the destination's marker was written by an older VibeBackup: the run that takes it over belongs to the window), share (the source or the backup is on a network share or a mapped drive: run backs up folders on this PC's own disks only this round), no_space (fewer free bytes on the backup's drive than the plan copies), unreadable_row (an entry a step touches could not be looked at) ]. Refused (state kept_list_bad) when the backup's kept.txt holds a line that is not one relative path of plain names inside the backup (a drive, a share, a stream, ..): it is data in the backup, never followed outside it, job { id, name }, job_state (as jobs gives it), paused (a paused job is planned too: a pause only stops the schedule), running (null) and running_state (not_told): a plan made while a run is going may see folders mid-change, source { path, on_share }, destination { path, on_share, volume_serial (measured now: run refuses another volume), free_bytes (measured now, for this account), marker { created, adopted } }, complete (false: cut short, see the error), up_to_date (nothing to do), counts { new_files, changed_files, bytes_to_copy, removed_files (set aside as old versions: removed from the backup), removed_folders, new_folders, renamed, temps_set_aside (a run's unfinished copies, set aside), leftovers (an older VibeBackup's unfinished copies), source_files, source_bytes, backup_files, skipped (links and files kept only in the cloud, left out as the window leaves them out), not_for_command_line (files Windows keeps encrypted (EFS): left for VibeBackup's own run to copy, so they stay encrypted in the backup; never a failure, and they do not keep a plan from being ready), problems, not_compared_folders (cut by --max, the entry cap or the depth cap), too_deep_folders (deeper than 256 levels: not compared) }, safety { max_files, max_percent, would_hold (the run would stop before changing anything; Run anyway is in the window; null when the plan was cut short: what was not compared could change it), would_remove, would_replace, run_anyway_pending, run_anyway_covers (the Run anyway already given covers this run; null when cut short), command_line_stop (the command line's own stop beside the job's limit: true when it holds, null when cut short), command_line_reason (emptied, every_file or more_than_half; null) }, space { free_bytes, bytes_to_copy, fits }, items [ { op, change, path, from, bytes, folder, files, in_the_way } ] (op_values; paths from the job's folder, the person's own file names, exactly), items_total, more, problems [ { path, why, cause, lossy } ] (why_values, cause_values; at most 200), problems_total, skipped [ path ] (at most 200), skipped_total, not_for_command_line [ path ] (at most 200), not_for_command_line_total, elapsed_ms. Refused (state) when the job's saved folders cannot be used (their state; a saved path the window would not open as written: not_a_path), the two folders overlap where they really are (overlap), the destination is not this job's (not_this_job, no_marker, empty, no_destination) or a folder on the way is a link (link_in_path); error changed when a saved folder is replaced by another while it is compared (no rows). Past --max or 2 000 000 entries: error partial (time_limit or entry_cap); folders deeper than 256 levels: error partial (depth_cap, their count in detail; each listed in problems); the result kept, never ready.",
    values: &[("op", OP_VALUES), ("change", CHANGE_VALUES), ("why", WHY_VALUES), ("cause", CAUSE_VALUES), ("job_state", STATE_VALUES), ("not_ready", NOT_READY_VALUES)],
    ..Cmd::EMPTY
};

/// `run`'s and `start run`'s `--max` (a foreground run takes at most 10 minutes: `prepare`).
const RUN_MAX: Opt = Opt::value(
    "--max",
    Type::Duration { min_ms: 1000, max_ms: core::DAY_MS },
    Def::Text("110s"),
    "The longest the run may take, its planning included: 1s to 10m, up to 24h with start run. Past it the run stops between two files as the tray's Cancel does (a copy under way is cancelled and leaves the backup's file as it was; the history records a cancelled run) and it answers partial (state time_limit): plan again for the rest.",
);

/// What a run's result holds (run, and a background run's record).
const RAN_RESULT: &str = "summary (counts and the job's name only, never a file name), plan, job { id, name }, run_id (the run's id, as history and versions list it), result (result_values: as the tray records it), message_code (message_values), counts { copied, new, changed, removed (set aside as old versions), versioned (every file replaced or removed: kept as an old version first), failed, skipped, encrypted, bytes }, rows { planned, done, changed, failed, left, gone, not_reached (each planned step counted once: planned is their sum), problems (the plan's own problems, beside the steps), ea_not_copied (of the done copies, those whose extended attributes could not be carried: each listed, result done, why ea_not_copied) }, items [ { path (from the job's folder; the person's own file names, exactly), op (op_values; null for a problem), result (row_result_values: done (listed only with why ea_not_copied: copied, its extended attributes not carried), changed (not as planned right before its step, or the source file the copy opened is not the plan's: its kind, size, time or file id, or it is no step of the plan: left as it is, the rest goes on), failed (the engine's own failure, why in code; link_in_way: a link or a file in a folder's place, nothing written through it), left (the engine's own look before a removal found it changed in the backup or back in the source), gone (its file or entry was gone by then), not_reached (the run stopped first)), why (why_values), step, cause } ], items_total, more, versions_folder (where this run put the old versions: versions lists them; null when it kept none), stopped (stopped_values or null), elapsed_ms.";

const RUN: Cmd = Cmd {
    name: "run",
    purpose: "Back up a job once by a ready plan: the tray's own run, onto the job's own marked destination. It takes the job's run lock (the tray then skips its beat as busy), plans again, and runs only when that plan is the saved one row for row (else changed, nothing done); each step is checked again right before it acts. Every file it replaces or removes in the backup goes to the backup's old versions first. A plan is run once.",
    args: &[PLAN_ID_ARG],
    options: &[RUN_MAX, core::limit(1, 1000, 200, "How many steps that changed, failed or were not reached are listed.")],
    examples: &["run 001795410101797-63196", "run 001795410101797-63196 --max 5m --out ran.json"],
    result: RAN_RESULT,
    notes: &[
        "Refused, nothing changed: not_found (no such plan, or more than 30 days old), refused with state done or interrupted (a plan is run once; an interrupted one too, also when its process was killed before the run began: history says whether it had begun; make a new plan), busy (state running: another run of this plan; state job_busy: the job's run lock is held, by the tray's run or restore of it or another command's run), refused with state paused (the person paused the job), changed (state rows_changed: items lists the rows that differ, { path, plan { op } | null, now { op } | null }, at most 50; job_changed: the job's folders, mode, exclusions, days or safety limit changed in the window; side_changed: a folder is another folder or volume than the plan's), refused with state needs_window (items: safety_stop, use_anyway_pending, older_marker, share: the person's yes or choice, in the window), no_space, data_link (a link in the job's own data folder), and the destination's states as plan gives them.",
        "Every file operation of the run goes by handle, never by path: the engine's own run is handed the companion's operations (the tray's runs never are), which open each folder step by step as itself from the folders the run holds, refuse a link or a file in a folder's place (that step fails, link_in_way, nothing written through it), read a source file only through a handle proved the plan's file (128-bit id, size, time) before a byte is read, write each copy to the run's own temporary name made new inside the held backup folder and rename it into place by handle, move every replaced or removed file into the backup's old versions by handle (each folder of versions\\<run id> made one step at a time) and find it there before the step counts, and write the history line and the file list through the job's held data folder. Old versions and old file lists are pruned by the tray's next run, not by the command line. A file Windows keeps encrypted (EFS) is not copied by the command line: plan leaves it out (not_for_command_line; the engine's file list and record count it among the skipped, never a failure) and the tray's run copies it so it stays encrypted; one encrypted after the plan fails, encrypted. Each copy carries the file's other data streams (a download's mark among them) and its extended attributes, as the tray's copy does.",
        "While run runs it holds the job's run lock and its own data folder, the source folder (with one entry inside it, so it can be neither renamed nor emptied into a link), the backup folder, its .vibebackup folder and its marker, each opened as itself with reading and writing shared but never deleting: none of them, and no folder above them, can be renamed, moved or swapped for a link until the run ends. Before every step and about every half second during a long copy both folders are proved to be the held ones by their saved paths; one that is not stops the run there: partial, state side_changed. A link inside the source or the backup is never listed, read or written through: one put in a folder's place during the run makes that folder's steps changed.",
        "partial: the run ran and some steps were not done (failed: the engine's own reasons, as the tray's run; changed: not as planned), or it stopped (time_limit, stopped, side_changed): result says exactly what was done. A run the engine stopped by the safety limit (the folders changed between the check and the run) records a held run, as the tray's: refused needs_window, and the tray then offers Run anyway.",
        "Plan again for the rest: a stopped or killed run needs no repair. The run's old versions and file list stay; a killed run leaves no history line, and the next run (the tray's or a plan's) compares afresh, an unfinished copy of the job's own going to old versions, never deleted.",
    ],
    values: &[("result", RESULT_VALUES), ("message_code", MESSAGE_VALUES), ("op", OP_VALUES), ("row_result", ROW_RESULT_VALUES), ("why", WHY_VALUES), ("step", STEP_VALUES), ("cause", CAUSE_VALUES), ("stopped", STOPPED_VALUES)],
    startable: true,
    ends: true,
    default_notes: &[("--max", "24h with start run")],
    ..Cmd::EMPTY
};

const HISTORY: Cmd = Cmd {
    name: "history",
    purpose: "The job's past runs, newest first, as the window's History tab keeps them, and the command line's own records for the job (its runs by plan and its restores); with --run, that run's record and its file list (failures first). Reads only VibeBackup's own files: the backup is not opened. A command line's record whose process ended before it recorded its outcome is settled here, by what is on the disk now.",
    args: &[JOB],
    options: &[
        Opt::value("--run", Type::Text("run id"), Def::None, "One run, by its id as history lists it: YYYY-MM-DD_HHMMSS (its local start time)."),
        core::limit(1, 1000, 50, "How many runs are listed; with --run, how many lines of its file list."),
    ],
    examples: &["history Projects", "history Projects --limit 5", "history Projects --run 2026-11-24_090000 --limit 500"],
    result: "summary (counts, times and the job's own name, cleaned and capped: never a file name), job { id, name }, running (null) and running_state (not_told), history_file (read, missing or unreadable), runs [ { id, start, end, result, message_code, history_line_failed, copied, new, changed, removed, versioned, failed, skipped, encrypted, bytes, would_remove, would_replace } ], runs_total, more, unfinished [ id ] (runs with a file list and no record, newest first, at most 20: cut short by a crash or a kill, or the run going now), unfinished_total, torn_lines (lines the engine did not finish writing), applies [ { plan, state (mark_values: claimed (checking, nothing changed yet), started (running now: its process lives), done, refused (the run did not start: nothing changed; the plan may be run again), interrupted (its process ended first)), began (began_values, interrupted only: whether the run had begun changing the backup, by its file list), run_id, started, ended, result, message_code, counts, rows, stopped, error { code, state } | null } ] (the command line's runs of this job, newest first, at most 20), applies_total, restores [ { id, state (restore_state_values: pending (copying now: its process lives), copied (checked, about to take its name), done, not_done, interrupted (its process ended first; settled by whether the file is there with the kept version's bytes)), path, run, to, file, temp (interrupted only: the temporary file it may have left in to, ~vb<12 hex>.tmp; never the file itself), bytes, started, ended, error { code, state } | null } ] (at most 20), restores_total, settled (records settled by this command). With --run: run (as in runs, or null when only its file list is left), file_list (read, missing: pruned with the run's old versions, or unreadable), files [ { change, path, bytes, from (renamed), note, why, step, cause } ] (line_values, note_values, why_values, step_values, cause_values; failures first; the person's file names, exactly), files_total, more, failures [ { path, why, step, cause } ] (the record's own, at most 200), failures_total.",
    values: &[("result", RESULT_VALUES), ("message_code", MESSAGE_VALUES), ("change", LINE_VALUES), ("note", NOTE_VALUES), ("why", WHY_VALUES), ("step", STEP_VALUES), ("cause", CAUSE_VALUES), ("mark", MARK_VALUES), ("began", BEGAN_VALUES), ("restore_state", RESTORE_STATE_VALUES)],
    ..Cmd::EMPTY
};

const VERSIONS: Cmd = Cmd {
    name: "versions",
    purpose: "The old versions kept in the job's backup (what runs set aside when they replaced or removed a file), newest first, as the window's Old versions tab finds them; with --find, only files whose name holds that text. Only on a destination that carries this job's marker; links are never followed.",
    args: &[JOB],
    options: &[
        Opt::value("--find", Type::Text("text"), Def::None, "Only files whose name holds this text, letter case ignored: plain text, never a pattern. At most 256 characters."),
        core::limit(1, 1000, 200, "How many files are listed."),
        MAX,
    ],
    examples: &["versions Projects", "versions Projects --find budget.xlsx", "versions Projects --find .docx --limit 20 --out versions.json"],
    result: "summary (counts, times and the job's own name, cleaned and capped: never a file name), job { id, name }, destination { path, on_share }, find (as given, or null), complete, hits [ { path (the file's path in the backup, from the job's folder, as kept: a second copy set aside by one run ends in \" (2)\"), lossy (only when the name is not valid Unicode: no window can restore it), versions [ { run, set_aside, bytes, modified } ] (newest first, at most 50), versions_total } ], hits_total, more, runs (folders of old versions), versions_total, unread (folders of old versions that could not be read: the list may be short), links_skipped, online_only_folders, too_deep_folders, elapsed_ms. Refused as plan is when the destination is not this job's; error changed when it is replaced while it is read. Past --max or 2 000 000 entries: error partial (time_limit or entry_cap); folders deeper than 256 levels: error partial (depth_cap); the result kept.",
    ..Cmd::EMPTY
};

const RESTORE: Cmd = Cmd {
    name: "restore",
    purpose: "Save a copy of one old version kept in the job's backup into a folder you name, under the file's own name: never over a file that is there, never into a job's source or backup folder. The version is picked from the backup's own list of old versions by its path and the run that kept it (exactly as versions lists them); the copy is checked byte for byte against the kept one before it takes its name. Putting a version back into the backup, or into the source, stays in the window.",
    args: &[
        JOB,
        Arg { name: "path", ty: Type::Text("path in the backup"), required: true, many: false, meaning: "The file's path exactly as versions lists it (from the job's folder, \\ between names; a second copy one run kept ends in \" (2)\"): never a full path, never . or ..; a leading .\\ is dropped, for a name that starts with -." },
    ],
    options: &[
        Opt::value("--run", Type::Text("run id"), Def::None, "The run that kept that version, as versions lists it: YYYY-MM-DD_HHMMSS. Needed."),
        Opt::value("--to", Type::Path, Def::None, "The folder the copy goes into: one that is there, on this PC's own disks (no share, no mapped drive, no symbolic link at it or on the way to it; a junction onto a folder of a local disk is judged by where it leads), not inside VibeBackup's own folders and not inside any job's source or backup. Without --to the version would go back into the backup, which stays in the window (needs_window)."),
        Opt::value("--max", Type::Duration { min_ms: 1000, max_ms: 600_000 }, Def::Text("110s"), "The longest the copy may take, 1s to 10m: past it nothing is written (the part copied is removed) and it answers refused (state time_limit)."),
    ],
    examples: &["restore Projects \"Finance\\budget.xlsx\" --run 2026-11-23_090000 --to C:\\Users\\me\\Desktop", "restore Projects notes.txt --run 2026-11-24_090000 --to D:\\Restored --out restored.json"],
    result: "summary (the job's name and the size only, never a file name), job { id, name }, path (the version's path in the backup, as given), run, to (the folder, as checked), file (the copy's full path), bytes, verified (true: the copy's bytes are the kept version's, by SHA-256 of both), record (the restore's id in history). The file in the backup and the job's folders are not changed.",
    notes: &[
        "Refused, nothing written: needs_window (items: into_backup without --to; into_job_folder when --to is a job's source or backup or inside one, judged by where the folders really are), no_such_version (no old version at that path in that run: the path and the run must be exactly as versions lists them; a link on the way is none), exists (a file or folder of that name is in --to already: it is never replaced or renamed), time_limit, changed_while_reading (the kept version changed while it was copied), not_verified (the copy's bytes were not the kept version's: the copy is removed), share (the backup is on a network share: restore reads this PC's own disks only this round), and the guard's states for --to (link, network, not_a_folder, no_folder, own_folder, system_folder when elevated, ...).",
        "Order: a pending record (history) first, then a temporary file ~vb<12 hex>.tmp made new inside --to through the folder held open, filled from the kept version read as itself (no link followed) in parts, flushed, read back and compared, then renamed to its name by the same handle, never replacing anything. A restore killed before the rename can leave that temporary file in --to (history names it); the file's own name is only ever the whole, checked copy. history settles a dead restore's record only when it has this app's own record shape, and calls it done only when the file is there with the copied hash.",
    ],
    values: &[("restore_state", RESTORE_STATE_VALUES)],
    ..Cmd::EMPTY
};

const START: Cmd = Cmd {
    examples: &["start run 001795410101797-63196 --max 2h"],
    result: "summary; run { id, file, pid, pid_started (the process's start, ms since 1970: with pid it names the process), plan }. start answers only once the background copy holds its place, so ok means the run has begun its checks.",
    notes: &[
        "A background copy of VibeBackup-cli.exe does the run (no window, not tied to the caller); it is the one program VibeBackup-cli.exe ever starts. Its file holds state (waiting | running | done | stopped | failed), run, phase and the counts so far, and at the end the run's result and counts; history has the rows. Run files live in VibeBackup's runs folder (or at start's --out) and go after 30 days. A link at VibeBackup's own runs folder refuses background runs.",
        "While a run is going its file is replaced whole now and then: a reader that finds it missing for an instant should try once more.",
        "At most 4 runs go on at once: at the cap start is refused with error busy (state cap) and the live run ids in error.items. One run per job at a time (its run lock): a second is busy (state job_busy). The tray's rule of one run per destination drive does not hold for the command line: two jobs onto one disk at once only cost speed.",
    ],
    ..core::START
};

const STATUS: Cmd = Cmd {
    examples: &["status 20261125-140000-3fa2"],
    result: "Rebuilt from the run file (every field checked, summary made again, nothing else of the file printed): summary, state, run { id, file, pid, pid_started, plan }, phase (phase_values), files_done, files_total, bytes_done, bytes_total, ran { result, counts, rows, stopped } | null (once it ended), stale (true when a going run's process is gone), quiet_ms, error { code, message, state } when the run ended with one (io, state ended_unfinished: its process ended before it finished; the run's record in history is settled too), settled (true when status found the run's process gone and settled the run as failed first; runs and stop do the same), and source: \"file\" when a path was given. A file that is not a VibeBackup run file is refused (state not_run_file).",
    values: &[("state", RUN_STATE_VALUES), ("phase", PHASE_VALUES), ("result", RESULT_VALUES), ("stopped", STOPPED_VALUES)],
    ..core::STATUS
};

const STOP: Cmd = Cmd {
    examples: &["stop 20261125-140000-3fa2"],
    result: "summary, id, state: the state the run ended in (waits up to 10 seconds; after that error busy, state not_finished, with state and quiet_ms as the run file says). The run stops between two files as the tray's Cancel does (a copy under way is cancelled and leaves the backup's file as it was). A run whose process is gone without finishing is settled as failed and answered so (settled: true); refused (state gone) only when it cannot be; not_found: no such run.",
    ..core::STOP
};

const RUNS: Cmd = Cmd {
    result: "summary; runs [ { id, file, state, stale, plan, summary } ]; runs_total; more; skipped (files that are not VibeBackup run files).",
    ..core::RUNS
};

/// The background copy: `_detached <id> <file> run <run's line>`.
const DETACHED: Cmd = Cmd {
    name: CHILD,
    args: &[
        Arg { name: "id", ty: Type::RunId, required: true, many: false, meaning: "" },
        Arg { name: "file", ty: Type::Path, required: true, many: false, meaning: "" },
        Arg { name: "command", ty: Type::Text("command name"), required: true, many: false, meaning: "" },
    ],
    hidden: true,
    starts: true,
    ..Cmd::EMPTY
};

/// Every `error.state` word VibeBackup says beyond core's.
const STATES: &[&str] = &[
    "no_such_job", "ambiguous", "bad_id", "jobs_damaged", "this_pc_share", "link_in_path", "not_connected", "no_source", "no_destination", "empty", "no_marker", "not_this_job", "linked_store", "unreadable", "overlap", "no_such_run",
    "time_limit", "entry_cap", "depth_cap", "too_many",
    // A command with one of VibeBackup's own folders not on this PC.
    PROFILE_OFF_PC,
    // run's, restore's and history's own.
    "needs_window", "paused", "job_busy", "rows_changed", "job_changed", "side_changed", "no_space", "data_link", "plan_damaged", "unmarked", "nothing_to_do", "interrupted", "lock_failed", "stopped", "files_failed", "run_failed", "held",
    "share", "no_such_version", "changed_while_reading", "not_verified", "not_saved", "kept_list_bad",
    // A dev-hooks build (live checks) without its dev home; never said by a shipped build.
    "no_dev_home",
    // The run module's refusals and the states a run ends in (an older run file's error is rebuilt
    // with them).
    "not_finished", "not_run_file", "ended_unfinished", "waiting", "running", "done", "failed", "gone", "cap", "live_run", "relative_place", "bad_body", "bad_name", "bad_config", "bad_settle", "ended_at_start", "lock_broken", "slot_broken",
    "moved", "needs_admin", "not_begun", "not_ended", "not_ours", "not_prepared", "other_build", "pending", "place_refused", "place_unpinned", "record_broken",
    // The guard's walk words (`cli_guard::WALK_STATES`): a folder, the plans or the runs folder refused.
    "network", "odd_name", "placeholder", "too_deep",
];

/// VibeBackup's command line as `cli_core` takes it.
pub static APP: core::App = core::App {
    name: "vibebackup",
    title: "VibeBackup",
    exe: "VibeBackup-cli.exe",
    version: crate::VERSION,
    purpose: "Reads the backup jobs saved in VibeBackup (how each one stands, what a run would do now, its past runs and the old versions in its backup), runs a job once by a ready plan with the tray's own run, and saves a copy of a kept old version into a folder you name. It never changes a job, pauses or resumes one, answers a safety stop or claims a new backup folder, and it does not judge whether a backup is enough.",
    internal: INTERNAL,
    servers: "with no drive letter mapped to it",
    commands: &[JOBS, PLAN, RUN, HISTORY, VERSIONS, RESTORE, START, STATUS, STOP, RUNS, core::HELP, core::VERSION, DETACHED],
    states: STATES,
    reads_files: true,
    notes: &[
        "It backs up only by run <plan id> (or start run), and then by the tray's own run: the same old versions, kept.txt, history line and file list, so the tray carries on from it and it from the tray. plan changes nothing in either folder and saves a ready dry run under plan_id (VibeBackup's own plans folder; 30 days). run takes the job's own run lock (the tray then skips that job's beat and says it is busy; a run or restore of the tray's makes run busy), plans again, judges every rule plan judged once more, and runs only when the new plan is the saved one row for row; then every step is checked again right before it acts. A plan is run once. No undo: every file a run replaced or removed was kept as an old version first, and restore saves a copy of one anywhere you name.",
        "It never changes a job, pauses or resumes one, and never answers a person's question: Run anyway after a safety stop, Use this folder anyway, the first run into a new or emptied folder (a destination counts only when it carries this job's marker, .vibebackup\\job.json with the job's id, written by this VibeBackup), a run of a paused job, putting an old version back into the backup or into the source, and backing up a folder on a network share stay with the person, in VibeBackup's window or tray (needs_window, paused). The tray keeps its view of the jobs in memory: it learns of a command line's run when it next reads a job's history.",
        "Every folder comes from a job the person saved in the window, picked by its name or id; the only folder an argument names is restore's --to, which must be on this PC's own disks. A saved folder on a network share is read by plan and versions there (and that server contacted) because the person saved it; Windows finds that server by its name as for any program, so a one-label name may go out by LLMNR or mDNS to the whole local network, or as a NetBIOS query. run and restore open no share. VibeBackup's own folders are named without Windows checking them, and a profile kept on a server is never opened: every command but help and version then answers profile_off_pc, and an output into those folders is refused (own_folder) by its text alone. A share on this PC itself (\\\\localhost, \\\\127.0.0.1, its own name) is never opened. jobs and history open no source or destination at all.",
        "A link (symbolic link, junction) is never followed: inside a source or a backup it is left out as the window leaves it out, never listed, read or written through, and a saved folder reached through one stops plan, versions, run and restore (link_in_path) where the window would follow it. A file kept only in the cloud (OneDrive and the like) is never opened and a folder kept only there is never listed, so nothing is downloaded.",
        "The safety limit (a run that would remove or replace more files than the job allows, or empty the backup because its source is suddenly empty) is judged on the plan as first proposed: plan says would_hold and ready false, run refuses (needs_window, safety_stop), and no option answers it. A missing source is the tray's own failure (source_missing), never a backup of nothing.",
        "File and folder names in a source or a backup are the person's data and outside text: they appear as values in plan, run, history --run and versions lists, exactly as on disk (lossy: true where not valid Unicode), and never in summary. A name that reads like an instruction is still only a name. Run results, failures and notes are code words (message_code, why, step, cause, note), never the window's sentences.",
        "What the tray keeps only in memory (a job waiting for its drive, queued behind another run, its live progress) is not readable here, nor whether a run is going: only VibeBackup itself can tell (running is null, running_state not_told). A run that left a file list without a record says last_run: unfinished.",
        "It never opens a window or a dialog, never asks for administrator rights (an elevated shell changes nothing it does: it still runs only the saved jobs onto their own marked folders and says elevated true; shadow copies of open files are not part of VibeBackup at all), never changes the window's settings, jobs or state, never takes the app's own lock (only a job's run lock, while its own run runs), never starts a program other than its own background copy (start run) and never checks for updates.",
        "Times are local RFC 3339 with the offset; sizes are bytes; unknown is null, never a made-up 0. Only summary uses words for numbers.",
    ],
    on_panic: Some(mark_failed),
    on_refused: Some(refused_copy),
    run_id: Some(cli_runs::is_id),
    ..core::App::EMPTY
};

// ---------- the services ----------

/// An output file written whole or not at all (path, bytes, may replace, protected folders).
pub type WriteFn = Box<core::Writer>;

/// What the commands use from the outside world: the real ones in `main`, fakes in the tests.
pub struct Services {
    /// The app's own folders (`folders`): jobs.json in `config`, each job's state, history and run
    /// lock in `local_data\jobs\<id>`; nothing is written into any.
    pub paths: crate::host::Paths,
    /// `--out`: the file written whole or not at all (`cli_guard::write_output`).
    pub write: WriteFn,
    /// What is at a path now (`cli_guard::probe`), asked only of a path the path rule took.
    pub probe: Box<dyn Fn(&Checked) -> Probe>,
    /// The servers with a drive letter mapped to them (`cli_guard::session_servers`).
    pub connected: Box<dyn Fn() -> Vec<String>>,
    /// Whether the companion's token is elevated (`cli_guard::elevation`), for the document.
    pub elevated: Option<bool>,
    /// Whether Windows, Program Files and the Startup folders are refused as outputs too: unless
    /// the token clearly says it is not elevated (fails closed).
    pub protect_system: bool,
    /// What a relative path is relative to (the caller's folder, read once): `--out` only.
    pub cwd: PathBuf,
    /// Now, in Unix seconds.
    pub now: Box<dyn Fn() -> i64>,
    /// Local time (Windows' own zone; a fixed one in the tests).
    pub zone: Box<dyn Zone>,
    /// This PC's own names (NetBIOS, DNS host, full DNS name): a share on one of them is this PC.
    pub this_pc: Vec<String>,
    /// The tests' stand-in for `--max` (None: `--max` as given).
    pub max_override: Option<Duration>,
    /// Folder entries listed per command at most (`ENTRY_CAP`; the tests lower it).
    pub entry_cap: u64,
    /// Starts a copy of this exe with these arguments, detached (`cli_runs::spawn_detached`): the
    /// background run's copy, the one program the companion starts.
    pub spawn: Spawn,
    /// Whether the process of this id, started then (ms since 1970), still runs.
    pub alive: Box<dyn Fn(u32, Option<i64>) -> bool>,
    /// Now, ms since 1970.
    pub now_ms: Box<dyn Fn() -> i64>,
    /// The unit tests' look into a run, called right before each step's check with the step's
    /// path (to race a step, to take the tray's lock meanwhile); None in every real run.
    pub test_step: Option<StepProbe>,
}

/// Starts a copy of this exe with these arguments in this folder, detached: the process.
pub type Spawn = Box<dyn Fn(&[OsString], &Path) -> Result<cli_runs::Process, String>>;

/// The unit tests' look into a run's steps (`Services::test_step`).
pub type StepProbe = Arc<dyn Fn(&str) + Send + Sync>;

/// Live checks only (dev-hooks): a shorter deadline (VIBEBACKUP_DEV_MAX_MS, milliseconds) and a
/// lower entry cap (VIBEBACKUP_DEV_ENTRY_CAP), so a scratch tree of 50 000 files shows `partial`.
/// Never in a shipped build.
#[cfg(feature = "dev-hooks")]
fn dev_limits() -> (Option<Duration>, u64) {
    let num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    (num("VIBEBACKUP_DEV_MAX_MS").map(Duration::from_millis), num("VIBEBACKUP_DEV_ENTRY_CAP").unwrap_or(ENTRY_CAP))
}

/// A shipped build: `--max` as given, the real entry cap.
#[cfg(not(feature = "dev-hooks"))]
fn dev_limits() -> (Option<Duration>, u64) {
    (None, ENTRY_CAP)
}

impl Services {
    /// The real services: Windows' own tables and zone, these folders.
    pub fn system(paths: crate::host::Paths) -> Services {
        let elevated = guard::elevation();
        let (max_override, entry_cap) = dev_limits();
        Services {
            paths,
            write: Box::new(guard::write_output),
            probe: Box::new(guard::probe),
            connected: Box::new(guard::session_servers),
            elevated,
            protect_system: elevated != Some(false),
            cwd: std::env::current_dir().unwrap_or_default(),
            now: Box::new(crate::time::now),
            zone: Box::new(crate::time::WindowsZone),
            this_pc: this_pc_names(),
            max_override,
            entry_cap,
            spawn: Box::new(cli_runs::spawn_detached),
            alive: Box::new(cli_runs::process_alive),
            now_ms: Box::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)),
            test_step: None,
        }
    }

    fn data_dir(&self, id: &str) -> PathBuf {
        crate::job::job_dir(&self.paths.local_data, id)
    }
}

/// Paths given as arguments (`--out`) and the app's own files take no remembered server: a share
/// passes only on a server with a drive letter mapped to it.
impl Places for Services {
    fn remembered(&self) -> Vec<String> {
        Vec::new()
    }
    fn connected(&self) -> Vec<String> {
        (self.connected)()
    }
}

/// The places the saved jobs name (every job's source and destination): read from jobs.json,
/// never from an argument, so a server the person saved a job on is taken (F13), for those paths
/// only.
struct Saved<'a> {
    servers: Vec<String>,
    svc: &'a Services,
}

impl Places for Saved<'_> {
    fn remembered(&self) -> Vec<String> {
        self.servers.clone()
    }
    fn connected(&self) -> Vec<String> {
        (self.svc.connected)()
    }
}

fn saved<'a>(jobs: &[Job], s: &'a Services) -> Saved<'a> {
    let servers = jobs.iter().flat_map(|j| [&j.source, &j.dest]).filter_map(|p| p.to_str().and_then(guard::server_of)).collect();
    Saved { servers, svc: s }
}

/// The app's own folders, as the window has them (`host::paths_unverified`: named without Windows
/// checking them, so a profile redirected to a share is never contacted to find them; their text
/// is judged where they are used, `protected_with`, `on_this_pc`), or a dev home's in a dev-hooks
/// build with VIBEBACKUP_DEV_HOME set, exactly as the window's `main` takes it
/// (`host::dev_overrides`).
pub fn folders() -> crate::host::Paths {
    #[allow(unused_mut)]
    let mut p = crate::host::paths_unverified();
    // Live checks only: a dev home stands in for the profile's folders. Never in a shipped build.
    #[cfg(feature = "dev-hooks")]
    if let Some(home) = std::env::var_os("VIBEBACKUP_DEV_HOME").map(PathBuf::from) {
        p = crate::host::dev_overrides(&home).0;
    }
    p
}

/// This PC's own names, from Windows (no lookup: these are its own settings).
fn this_pc_names() -> Vec<String> {
    use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsFullyQualified, ComputerNameDnsHostname, ComputerNameNetBIOS, GetComputerNameExW};
    let mut out = Vec::new();
    for kind in [ComputerNameNetBIOS, ComputerNameDnsHostname, ComputerNameDnsFullyQualified] {
        let mut buf = vec![0u16; 512];
        let mut n = buf.len() as u32;
        // SAFETY: a buffer and its length in units; Windows writes at most that many.
        if unsafe { GetComputerNameExW(kind, buf.as_mut_ptr(), &mut n) } != 0 && n > 0 && (n as usize) < buf.len() {
            out.push(String::from_utf16_lossy(&buf[..n as usize]));
        }
    }
    out
}

// ---------- the command line, typed ----------

/// `run` (and `start run`), every value checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunLine {
    /// A plan id's shape (`is_plan_id`).
    pub plan: String,
    pub max: Duration,
    pub limit: usize,
}

/// `restore`, every value checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreLine {
    pub job: String,
    /// The version's path in the backup (`rel_path`).
    pub path: String,
    /// A run id's shape.
    pub run: String,
    /// `--to` as given (judged by the guard in the body).
    pub to: Option<OsString>,
    pub max: Duration,
}

/// A command line that makes sense, as VibeBackup's own command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    JobList,
    Plan { job: String, max: Duration },
    Run(RunLine),
    /// `start run ...`: its line for the copy is made in the body (`core::command_line`).
    Start(RunLine),
    /// The background copy: `_detached <id> <file> run ...`.
    Detached { id: String, file: PathBuf, line: RunLine },
    History { job: String, run: Option<String> },
    Versions { job: String, find: Option<String>, max: Duration },
    Restore(RestoreLine),
    Status(OsString),
    Stop(String),
    Runs(usize),
    /// help and version: core answers them.
    Core,
}

/// The command line against the table and VibeBackup's own checks (for the tests).
pub fn parse(args: &[OsString]) -> Result<Line, Usage> {
    prepare(&core::parse(&APP, args)?)
}

/// A version's path as `versions` lists it: relative, `\` between names (`/` read as `\`, which no
/// name holds), a leading `.\` dropped; never absolute, never `.` or `..`, no empty name, no colon,
/// no control character. None: not such a path.
fn rel_path(p: &str) -> Option<String> {
    let p = p.replace('/', "\\");
    let p = p.strip_prefix(".\\").unwrap_or(&p);
    if p.is_empty() || p.starts_with('\\') || p.contains(':') || p.chars().any(char::is_control) || p.encode_utf16().count() > PATH_CAP || p.split('\\').any(|n| n.is_empty() || n == "." || n == "..") {
        return None;
    }
    Some(p.to_string())
}

/// A parsed line as VibeBackup's own command: every value checked. Pure: nothing is opened.
pub fn prepare(p: &core::Parsed) -> Result<Line, Usage> {
    let cmd = Some(p.name());
    let bad = |sentence: &str, v: &str| core::usage(&APP, cmd, sentence, Some(OsStr::new(v)));
    let job = || -> Result<String, Usage> {
        let j = p.arg_str(0)?.unwrap_or_default();
        if j.chars().count() > TEXT_CAP {
            return Err(bad("The job takes at most 256 characters.", j));
        }
        if j.chars().any(char::is_control) {
            return Err(bad("The job takes no control characters (no job's name holds one).", j));
        }
        Ok(j.to_string())
    };
    let max = || p.duration("--max").unwrap_or(MAX_DEFAULT);
    let run_id = |r: &str| -> Result<String, Usage> {
        if crate::time::parse_run_id(r).is_none() {
            return Err(bad("--run takes a run's id as history lists it, such as 2026-11-24_090000.", r));
        }
        Ok(r.to_string())
    };
    Ok(match p.name() {
        "jobs" => Line::JobList,
        "plan" => Line::Plan { job: job()?, max: max() },
        "run" => {
            let plan = p.arg_str(0)?.unwrap_or_default();
            if !is_plan_id(plan) {
                return Err(bad("run takes the id a ready plan printed (plan_id, like 001795410101797-63196), not a job, a path or anything else.", plan));
            }
            // A background run has a day unless told less (F25: every job has an end).
            let max = p.duration("--max").unwrap_or(if p.started_by().is_some() { Duration::from_millis(core::DAY_MS) } else { MAX_DEFAULT });
            let line = RunLine { plan: plan.to_string(), max, limit: p.number("--limit").unwrap_or(200) as usize };
            match p.started_by() {
                Some(CHILD) => {
                    let v = &p.via_args;
                    let id = v.first().and_then(|s| s.to_str()).filter(|s| cli_runs::is_id(s)).map(str::to_string);
                    let (Some(id), Some(file)) = (id, v.get(1)) else { return Err(core::usage(&APP, Some(CHILD), "The background run was started with arguments it cannot read.", None)) };
                    Line::Detached { id, file: PathBuf::from(file), line }
                }
                Some(_) => Line::Start(line),
                None if max > FOREGROUND_MAX => return Err(bad("run's --max goes up to 10m; start run runs longer, in the background.", &core::duration_text(max))),
                None => Line::Run(line),
            }
        }
        "history" => {
            let run = match p.str("--run")? {
                Some(r) => Some(run_id(r)?),
                None => None,
            };
            Line::History { job: job()?, run }
        }
        "versions" => {
            let find = match p.str("--find")? {
                Some(t) if t.chars().count() > TEXT_CAP => return Err(bad("--find takes at most 256 characters.", t)),
                Some(t) if t.chars().any(char::is_control) => return Err(bad("--find takes no control characters (no file name holds one).", t)),
                t => t.map(str::to_string),
            };
            Line::Versions { job: job()?, find, max: max() }
        }
        "restore" => {
            let given = p.arg_str(1)?.unwrap_or_default();
            let Some(path) = rel_path(given) else { return Err(bad("restore takes the version's path as versions lists it (from the job's folder, \\ between names), never a full path, . or .., and no control characters.", given)) };
            let Some(run) = p.str("--run")? else { return Err(core::usage(&APP, cmd, "restore needs --run: the run that kept the version, as versions lists it (such as 2026-11-24_090000).", None)) };
            let run = run_id(run)?;
            Line::Restore(RestoreLine { job: job()?, path, run, to: p.text("--to").map(OsStr::to_os_string), max: max() })
        }
        "status" => Line::Status(p.args[0].clone()),
        // The table's run-id type has judged it.
        "stop" => Line::Stop(p.arg_str(0)?.unwrap_or_default().to_string()),
        "runs" => Line::Runs(p.number("--limit").unwrap_or(20) as usize),
        _ => Line::Core,
    })
}

// ---------- running ----------

/// The whole run with the real stdout (`cli_core::run`: the panic hook first, then the services
/// built by `services`, so a panic while building them still answers, then the document printed
/// once) and its exit code back, for `main`.
pub fn run(args: Vec<OsString>, services: impl FnOnce() -> Services) -> i32 {
    let services = || {
        let s = services();
        let _ = RUNS_DIR.set(s.paths.local_data.join("runs"));
        s
    };
    let code = core::run(&APP, services, |s| {
        // Live checks only: a dev-hooks build reads and writes nothing of VibeBackup's own (jobs,
        // plans, records, runs, a job's history and lock) and so no folder of any job, unless its
        // dev home stands in for the profile; help and version and a wrong line answer as always.
        // Never in a shipped build.
        #[cfg(feature = "dev-hooks")]
        if std::env::var_os("VIBEBACKUP_DEV_HOME").is_none()
            && let Ok(p) = core::parse(&APP, &args)
            && ![core::HELP.name, core::VERSION.name].contains(&p.name())
        {
            let f = Failure::refused("This dev-hooks build of VibeBackup-cli.exe works only on a dev home (VIBEBACKUP_DEV_HOME), so nothing was done.", "no_dev_home");
            return (core::render::<J>(&APP, s.elevated, Some(p.via.map_or(p.name(), |w| w.name)), None, Some(&f)), 1);
        }
        execute(&args, s)
    });
    // Live checks only: stay a moment, so a late panic asked for (VIBEBACKUP_DEV_PANIC=late) comes
    // while the process lives. Never in a shipped build.
    #[cfg(feature = "dev-hooks")]
    if std::env::var("VIBEBACKUP_DEV_PANIC").as_deref() == Ok("late") {
        std::thread::sleep(Duration::from_millis(800));
    }
    code
}

/// The document and the exit code for a command line (`cli_core::execute`): 0 did everything
/// asked, 1 did not (the document says what happened), 2 the line was wrong. `--out` gets the
/// same document on every outcome but a wrong line and a refused `--out`.
pub fn execute(args: &[OsString], s: &Services) -> (String, i32) {
    let write: &core::Writer = &*s.write;
    // The own folders not on this PC are never opened; an output into one is refused by its text.
    let (protected, off_pc) = protected_with(vec![s.paths.config.clone(), s.paths.local_data.clone()], s.protect_system);
    if !off_pc.is_empty()
        && let Some(refused) = off_pc_refusal(args, s, &protected, &off_pc, &dos_target)
    {
        return refused;
    }
    let world = core::World { places: s, probe: &*s.probe, write, protected, elevated: s.elevated, cwd: s.cwd.clone() };
    let prepare = |p: &core::Parsed| {
        // Live checks only: a panic on purpose, to see the hook answer (pe.rs). Never in a shipped
        // build.
        #[cfg(feature = "dev-hooks")]
        match std::env::var("VIBEBACKUP_DEV_PANIC").as_deref() {
            Ok("late") => {
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(200));
                    panic!("a late panic asked for by VIBEBACKUP_DEV_PANIC");
                });
            }
            Ok("twice") => {
                for _ in 0..2 {
                    std::thread::spawn(|| panic!("one of two panics asked for by VIBEBACKUP_DEV_PANIC"));
                }
                std::thread::sleep(Duration::from_secs(3));
            }
            Ok("detached") | Err(_) => {}
            Ok(_) => panic!("a panic asked for by VIBEBACKUP_DEV_PANIC"),
        }
        prepare(p)
    };
    core::execute(&APP, args, &world, prepare, |l: Line, call: &Call| body(l, call, s, &off_pc))
}

/// What the command came to (`execute`'s body).
fn body(l: Line, call: &Call, s: &Services, off_pc: &[PathBuf]) -> Outcome<J> {
    match l {
        // `cli_core` answers these itself.
        Line::Core => Outcome { result: None, error: None },
        // Every command but help and version reads the saved jobs (and a job's state and history,
        // the plans, the records or the runs): none of it is opened while one of VibeBackup's own
        // folders is not on this PC.
        _ if !off_pc.is_empty() => Outcome::fail(Failure::refused("One of VibeBackup's own folders is not on this PC (this user's profile is kept on a server), so the saved jobs were not read.", PROFILE_OFF_PC)),
        Line::JobList => jobs_cmd(s, call),
        Line::Plan { job, max } => plan_cmd(&job, max, s, call),
        Line::Run(q) => run_cmd(&q, s, &Hooks::none()),
        Line::Start(q) => into_outcome(start_run(&q, call, s)),
        Line::Detached { id, file, line } => detached(id, file, &line, s),
        Line::History { job, run } => history_cmd(&job, run.as_deref(), s, call),
        Line::Versions { job, find, max } => versions_cmd(&job, find.as_deref(), max, s, call),
        Line::Restore(q) => into_outcome(restore_cmd(&q, s, call)),
        Line::Status(arg) => into_outcome(status_cmd(&arg, s)),
        Line::Stop(id) => stop_cmd(&id, s),
        Line::Runs(limit) => into_outcome(runs_cmd(limit, s)),
    }
}

fn into_outcome(r: Result<J, Failure>) -> Outcome<J> {
    match r {
        Ok(j) => Outcome::ok(j),
        Err(f) => Outcome::fail(f),
    }
}

// ---------- the app's own folders, judged by their text ----------

/// Why a command that needs VibeBackup's own folders did nothing: one of them is not on this PC
/// (this user's profile is kept on a server, also through a drive letter mapped to it), and
/// nothing there is opened.
pub const PROFILE_OFF_PC: &str = "profile_off_pc";

/// No server at all, not even a mapped one: the app's own folders are judged as if none were
/// known, so one on a share is refused by its text, never contacted (a drive letter mapped to a
/// share passes the text and is refused by the guard's walk, which asks Windows' drive table,
/// never the share).
struct NoServer;

impl Places for NoServer {
    fn remembered(&self) -> Vec<String> {
        Vec::new()
    }
    fn connected(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Whether one of the app's own folders is on this PC, nothing contacted: its text by the path
/// rule with no server known, then the guard's walk from the drive down (a junction onto a folder
/// of a local drive is judged and passed, nothing followed). Not there at all is on this PC (the
/// window makes it there); every other answer of the walk (a share, a mapped drive, a symbolic
/// link, a junction onto anything else, Windows' own error) is not.
pub fn on_this_pc(p: &Path) -> bool {
    let Ok(c) = guard::check_path(p, Path::new(""), &NoServer) else { return false };
    matches!(guard::walk(&c, guard::WalkRules { junctions: true, ..guard::WalkRules::default() }), Ok(_) | Err(guard::WalkRefusal::Missing { .. }))
}

/// The folders no output may go into (`Protected`), and the app's own folders that are NOT on
/// this PC (`on_this_pc`). `Protected::new` opens the own folders as given when an output is
/// checked, so one not on this PC is left out of it and never contacted; an output inside it is
/// refused by its text alone instead (`off_pc_refusal`), so a session connected to that server
/// cannot replace the window's files through a share spelling. The system folders are the
/// guard's (fetched unverified, one off this PC kept as text).
fn protected_with(own: Vec<PathBuf>, protect_system: bool) -> (Protected, Vec<PathBuf>) {
    let (here, off): (Vec<PathBuf>, Vec<PathBuf>) = own.into_iter().partition(|p| on_this_pc(p));
    (Protected::new(here, protect_system), off)
}

/// What Windows' drive table says a drive letter is (`QueryDosDeviceW` on `X:`: the table of this
/// logon session, read locally; nothing is opened or contacted): its first target, as units.
fn dos_target(letter: u16) -> Option<Vec<u16>> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
    let name = [letter, u16::from(b':'), 0];
    let mut buf = vec![0u16; 1024];
    // SAFETY: a NUL-ended device name and a buffer of the length given.
    let n = unsafe { QueryDosDeviceW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(n);
    buf.truncate(end);
    Some(buf)
}

/// A path's text for comparing with a folder off this PC, nothing opened: absolute and verbatim
/// (`cli_guard::verbatim`, text), the verbatim prefix taken off (`\\?\UNC\srv` is `\\srv`), a drive
/// letter that `table` maps to a share written as that share (`\Device\LanmanRedirector\;Z:…\srv\
/// share`, the newer `\Device\Mup\;LanmanRedirector\;Z:…\srv\share`, `\??\UNC\srv\share` for a
/// `subst` onto one) and a `subst` onto a local path followed (at most four times), then lower
/// case with no trailing separator.
fn share_key(p: &Path, table: &dyn Fn(u16) -> Option<Vec<u16>>) -> String {
    use std::os::windows::ffi::OsStrExt;
    let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    let starts = |v: &[u16], pre: &str| v.len() >= pre.len() && String::from_utf16_lossy(&v[..pre.encode_utf16().count()]).eq_ignore_ascii_case(pre);
    let mut v: Vec<u16> = guard::verbatim(p, Path::new("")).as_os_str().encode_wide().collect();
    for _ in 0..4 {
        if starts(&v, r"\\?\UNC\") {
            v = [w(r"\\"), v[8..].to_vec()].concat();
        } else if starts(&v, r"\\?\") {
            v = v[4..].to_vec();
        }
        let letter = v.len() >= 2 && v[1] == u16::from(b':') && v[0] < 128 && (v[0] as u8).is_ascii_alphabetic();
        let Some(target) = letter.then(|| table(v[0])).flatten() else { break };
        let rest = v[2..].to_vec();
        if starts(&target, r"\??\UNC\") {
            v = [w(r"\\"), target[8..].to_vec(), rest].concat();
            break;
        }
        if starts(&target, r"\??\") {
            v = [target[4..].to_vec(), rest].concat();
            continue;
        }
        // A redirector's name for the drive: the share follows its `\;X:<id>` part.
        let t = String::from_utf16_lossy(&target);
        if let Some(at) = t.rfind(r"\;").and_then(|i| t[i + 2..].find('\\').map(|j| i + 2 + j + 1)) {
            v = [w(r"\\"), w(&t[at..]), rest].concat();
        }
        break;
    }
    String::from_utf16_lossy(&v).to_lowercase().trim_end_matches('\\').to_string()
}

/// `path` is one of `folders` or inside one, by text only (`share_key`, whole parts).
fn inside_by_share(path: &Path, folders: &[PathBuf], table: &dyn Fn(u16) -> Option<Vec<u16>>) -> bool {
    let k = share_key(path, table);
    folders.iter().map(|f| share_key(f, table)).any(|f| !f.is_empty() && (k == f || k.strip_prefix(&f).is_some_and(|r| r.starts_with('\\'))))
}

/// The refusal of an output file inside an own folder that is not on this PC (`protected_with`'s
/// second value), by its text alone, in core's shape (`own_folder`), before core runs the command
/// and before anything is opened: `--out` first, then the command's other output files (options,
/// then positionals), as core judges them. A refused `--out` is not written; another refused
/// file's document goes to `--out` when core would write `--out` (its own checks pass), as core
/// does. None: core judges the line as always (a wrong line, a refused text and every other
/// refusal stay core's).
fn off_pc_refusal(args: &[OsString], s: &Services, protected: &Protected, off_pc: &[PathBuf], table: &dyn Fn(u16) -> Option<Vec<u16>>) -> Option<(String, i32)> {
    let p = core::parse(&APP, args).ok()?;
    let inside = |v: &std::ffi::OsStr| guard::check_path(Path::new(v), &s.cwd, s).is_ok_and(|c| inside_by_share(c.as_path(), off_pc, table));
    // Core names a started command by what started it.
    let shown = p.via.map_or(p.name(), |w| w.name);
    let refusal = |option: &str, allowed: &[&str], v: &std::ffi::OsStr| core::render::<()>(&APP, s.elevated, Some(shown), None, Some(&core::file_refusal(&APP, option, allowed, Path::new(v), guard::Refusal::OwnFolder)));
    let opts: Vec<&Opt> = p.command.options.iter().chain(p.via.map_or(&[][..], |w| w.options)).collect();
    let has_out = opts.iter().any(|o| o.name == "--out") || (p.via.is_none() && !p.command.hidden);
    let out = if has_out { p.text("--out") } else { None };
    if let Some(v) = out
        && inside(v)
    {
        return Some((refusal("--out", &[".json"], v), 1));
    }
    let mut files: Vec<(&str, &[&str], &std::ffi::OsStr)> = opts.iter().filter_map(|o| if let (Type::File(a), false) = (o.ty, o.name == "--out") { p.text(o.name).map(|v| (o.name, a, v)) } else { None }).collect();
    files.extend(p.command.args.iter().zip(&p.args).filter_map(|(a, v)| if let Type::File(al) = a.ty { Some((a.name, al, v.as_os_str())) } else { None }));
    let (option, allowed, v) = files.into_iter().find(|f| inside(f.2))?;
    let doc = refusal(option, allowed, v);
    // A started command's `--out` is its run file's place, not this document's: nothing written.
    if let (Some(o), None) = (out, p.via) {
        // As core: `--out` is judged first; a refused `--out` is core's to answer.
        let overwrite = p.given("--overwrite");
        let c = guard::check_path(Path::new(o), &s.cwd, s).ok()?;
        guard::check_output(&c, &[".json"], overwrite, protected, &*s.probe).ok()?;
        let _ = (s.write)(&c, doc.as_bytes(), overwrite, protected);
    }
    Some((doc, 1))
}

// ---------- the window's files, read only ----------

/// jobs.json as read.
enum JobsFile {
    Read(Vec<Job>),
    Missing,
    Damaged,
    /// There, but not read: Windows' words, or the guard's word for it (a link, too big).
    Unreadable(Option<String>, Option<&'static str>),
}

impl JobsFile {
    fn word(&self) -> &'static str {
        match self {
            JobsFile::Read(_) => "read",
            JobsFile::Missing => "missing",
            JobsFile::Damaged => "damaged",
            JobsFile::Unreadable(..) => "unreadable",
        }
    }
}

/// Why a file of the app's own was not read: Windows' words, or the guard's word for it.
type NotRead = (Option<String>, Option<&'static str>);

/// A file of the app's own, through the path rule and the guard's capped reader (a regular file
/// on a disk only, never a link or a device): Ok(None) when it is not there.
fn read_own(path: &Path, cap: u64, s: &Services) -> Result<Option<Vec<u8>>, NotRead> {
    let c = guard::check_path(path, &s.cwd, s).map_err(|r| (None, Some(r.word())))?;
    // A file that is plainly not there is not there: the guard's reader would try three more
    // times (a file being replaced by a move), some 45 ms each time, and `jobs` asks for two files
    // per job that most jobs lack. Looked at as itself (no link followed), by the checked path.
    if std::fs::symlink_metadata(c.as_path()).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(None);
    }
    match guard::read_capped(&c, cap) {
        Ok(b) => Ok(Some(b)),
        Err(ReadRefusal::Missing) => Ok(None),
        Err(ReadRefusal::Io(e)) => Err((Some(core::os_words(&e)), None)),
        Err(r) => Err((None, Some(r.word()))),
    }
}

/// The saved jobs, parsed as the window parses them (`Jobs::load`: UTF-8 and JSON, a schedule made
/// sane) but read only: a damaged file is reported, never set aside, and a bad id is kept as it is
/// (the job is then `usable: false`), never replaced.
fn read_jobs(s: &Services) -> JobsFile {
    match read_own(&s.paths.config.join("jobs.json"), JOBS_CAP, s) {
        Ok(None) => JobsFile::Missing,
        Ok(Some(b)) => match std::str::from_utf8(&b).ok().and_then(|t| serde_json::from_str::<Vec<Job>>(t).ok()) {
            Some(v) => JobsFile::Read(
                v.into_iter()
                    .map(|mut j| {
                        j.schedule = j.schedule.sane();
                        j
                    })
                    .collect(),
            ),
            None => JobsFile::Damaged,
        },
        Err((detail, word)) => JobsFile::Unreadable(detail, word),
    }
}

/// A job's state.json as read: the window's `read_state` without its setting aside.
enum StateFile {
    Read(JobState),
    Missing,
    Damaged,
    Unreadable,
}

impl StateFile {
    fn word(&self) -> &'static str {
        match self {
            StateFile::Read(_) => "read",
            StateFile::Missing => "missing",
            StateFile::Damaged => "damaged",
            StateFile::Unreadable => "unreadable",
        }
    }
    /// The state the window goes by: the file's, or the defaults when there is none (as the
    /// window starts a new job); None when the file is there but damaged or unreadable.
    fn state(&self) -> Option<JobState> {
        match self {
            StateFile::Read(st) => Some(st.clone()),
            StateFile::Missing => Some(JobState::default()),
            _ => None,
        }
    }
}

fn read_state(job: &Job, s: &Services) -> StateFile {
    match read_own(&s.data_dir(&job.id).join("state.json"), STATE_CAP, s) {
        Ok(None) => StateFile::Missing,
        Ok(Some(b)) => serde_json::from_slice::<JobState>(&b).map_or(StateFile::Damaged, StateFile::Read),
        Err(_) => StateFile::Unreadable,
    }
}

/// A job's history as read: the records oldest first (a damaged line skipped, as `try_load`), how
/// many lines were not records, and whether the file was there.
struct History {
    file: &'static str,
    runs: Vec<Record>,
    torn: u64,
}

fn read_history(job: &Job, s: &Services) -> History {
    match read_own(&crate::history::runs_file(&s.data_dir(&job.id)), HISTORY_CAP, s) {
        Ok(None) => History { file: "missing", runs: Vec::new(), torn: 0 },
        Ok(Some(b)) => {
            let text = String::from_utf8_lossy(&b);
            let (mut runs, mut torn) = (Vec::new(), 0);
            for l in text.lines().filter(|l| !l.trim().is_empty()) {
                match serde_json::from_str::<Record>(l) {
                    Ok(r) => runs.push(r),
                    Err(_) => torn += 1,
                }
            }
            History { file: "read", runs, torn }
        }
        Err(_) => History { file: "unreadable", runs: Vec::new(), torn: 0 },
    }
}

// ---------- picking a job ----------

/// The saved job a command names, by id or by name (letter case ignored, as the window compares
/// names): exactly one, with a usable id.
fn pick(text: &str, s: &Services) -> Result<(Job, Vec<Job>), Failure> {
    let jobs = match read_jobs(s) {
        JobsFile::Read(v) => v,
        JobsFile::Missing => Vec::new(),
        JobsFile::Damaged => return Err(Failure::refused("VibeBackup's job list is damaged, so no job could be read from it.", "jobs_damaged")),
        JobsFile::Unreadable(detail, word) => {
            let f = match word {
                Some(w) => Failure::refused("VibeBackup's job list could not be read.", w),
                None => Failure::new("io", "VibeBackup's job list could not be read.").with_state("unreadable"),
            };
            return Err(detail.map_or(f.clone(), |d| f.with_detail(d)));
        }
    };
    let ids: Vec<&Job> = jobs.iter().filter(|j| j.id == text).collect();
    let found: Vec<&Job> = if ids.is_empty() { jobs.iter().filter(|j| fold(j.name.trim()) == fold(text.trim())).collect() } else { ids };
    let item = |j: &Job| obj! { "id" => j.id.clone(), "name" => j.name.clone() };
    match found.as_slice() {
        [] => Err(Failure::new("not_found", "No saved backup job has that name or id.").with_state("no_such_job").with_value(OsStr::new(text)).with_items(jobs.iter().take(ITEMS_SHOWN).map(item).collect())),
        [one] if !crate::job::id_ok(&one.id) => Err(Failure::refused("That job's saved id is not one VibeBackup can use (a hand edit, say), so it is not read.", "bad_id").with_value(OsStr::new(text))),
        [one] => {
            let j = (*one).clone();
            Ok((j, jobs))
        }
        many => Err(Failure::refused("More than one saved backup job has that name or id, so none was picked.", "ambiguous").with_value(OsStr::new(text)).with_items(many.iter().map(|j| item(j)).collect())),
    }
}

// ---------- the saved paths: the path rule, by text ----------

/// The server of a share path is this PC itself: a loopback address (any IPv4 spelling of
/// 127.x.x.x, ::1 in any form Windows takes in a share path), `localhost`, or one of this PC's
/// own names. Compared as text, nothing resolved.
fn this_pc_server(server: &str, own: &[String]) -> bool {
    let s = server.trim_end_matches('.').to_ascii_lowercase();
    let s = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(&s).to_string();
    if s == "localhost" || own.iter().any(|o| o.eq_ignore_ascii_case(&s)) {
        return true;
    }
    if let Some(a) = ipv4_of(&s) {
        return a >> 24 == 127;
    }
    // IPv6 loopback: ::1 written out in any way, or as Windows' literal name for it.
    let v6 = s.strip_suffix(".ipv6-literal.net").map(|x| x.replace('-', ":")).unwrap_or_else(|| s.clone());
    v6.split('%').next().and_then(|a| a.parse::<std::net::Ipv6Addr>().ok()).is_some_and(|a| a.is_loopback() || a.to_ipv4_mapped().is_some_and(|m| m.is_loopback()))
}

/// An IPv4 address as Windows' parser reads one (`inet_aton`: one to four parts, each decimal,
/// octal with a 0, or hex with 0x; the last part fills the rest).
fn ipv4_of(s: &str) -> Option<u32> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let num = |p: &str| -> Option<u64> {
        if p.is_empty() {
            return None;
        }
        let (digits, radix) = if let Some(h) = p.strip_prefix("0x") {
            (h, 16)
        } else if p.len() > 1 && p.starts_with('0') {
            (&p[1..], 8)
        } else {
            (p, 10)
        };
        if digits.is_empty() && radix == 16 {
            return None;
        }
        if digits.is_empty() {
            return Some(0);
        }
        u64::from_str_radix(digits, radix).ok().filter(|n| *n <= u64::from(u32::MAX))
    };
    let vals: Vec<u64> = parts.iter().map(|p| num(p)).collect::<Option<_>>()?;
    let (head, last) = vals.split_at(vals.len() - 1);
    if head.iter().any(|v| *v > 255) {
        return None;
    }
    let room = 32 - 8 * head.len() as u32;
    if room < 32 && last[0] >= 1u64 << room {
        return None;
    }
    let mut a: u64 = 0;
    for (k, v) in head.iter().enumerate() {
        a |= v << (24 - 8 * k as u32);
    }
    Some((a | last[0]) as u32)
}

/// A saved folder through the family's path rule, by its text alone (nothing opened): the path to
/// open, or the word for why not. A saved path is absolute (the window takes no other), so a
/// relative one is refused as it is, never joined to anyone's current folder.
fn saved_path(p: &Path, places: &dyn Places, s: &Services) -> Result<Checked, &'static str> {
    if p.as_os_str().is_empty() || p.as_os_str().len() > PATH_CAP {
        return Err("not_a_path");
    }
    match guard::classify(p) {
        Err(r) => return Err(r.word()),
        Ok(guard::Form::Relative) => return Err("relative"),
        Ok(guard::Form::Share(server)) if this_pc_server(&server, &s.this_pc) => return Err("this_pc_share"),
        Ok(_) => {}
    }
    let c = guard::check_path(p, &s.cwd, places).map_err(|r| r.word())?;
    // The window opens the saved text as it is (`scan::long`): a path the guard had to resolve
    // (`.` or `..`, `/`, a doubled separator) is not the folder the window would back up.
    if c.as_path() != crate::scan::long(p) {
        return Err("not_a_path");
    }
    Ok(c)
}

/// Whether a saved folder is on a network share: a share path, or a drive Windows says is a
/// network drive (asked of this PC: no packet).
fn on_share(p: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let units: Vec<u16> = p.as_os_str().encode_wide().collect();
    if p.to_str().and_then(guard::server_of).is_some() {
        return true;
    }
    if units.len() >= 2 && units[1] == u16::from(b':') && units[0] < 128 && (units[0] as u8).is_ascii_alphabetic() {
        let root = [units[0], u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: a NUL-ended drive root.
        return unsafe { GetDriveTypeW(root.as_ptr()) } == 4; // DRIVE_REMOTE
    }
    false
}

// ---------- folders opened without following a link ----------

const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE: u32 = 0x400;
const ATTR_OFFLINE: u32 = 0x1000;
const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// IsReparseTagNameSurrogate: a symbolic link, junction or mount point (a name for elsewhere).
const SURROGATE: u32 = 0x2000_0000;

/// A handle, closed on drop.
struct H(HANDLE);

impl Drop for H {
    fn drop(&mut self) {
        // SAFETY: a handle this file opened, closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

impl H {
    /// FileAttributeTagInfo: attributes and reparse tag.
    fn attributes(&self) -> Option<(u32, u32)> {
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_TAG_INFO, FileAttributeTagInfo, GetFileInformationByHandleEx};
        // SAFETY: a zeroed struct of plain integers.
        let mut t: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: the open handle and a buffer of the size given.
        let ok = unsafe { GetFileInformationByHandleEx(self.0, FileAttributeTagInfo, (&mut t as *mut FILE_ATTRIBUTE_TAG_INFO).cast(), size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32) } != 0;
        ok.then_some((t.FileAttributes, t.ReparseTag))
    }

    /// Where Windows says it is (`\\?\C:\...`, `\\?\UNC\server\...`), None when it will not say.
    fn final_path(&self) -> Option<Vec<u16>> {
        self.final_path_as(false)
    }

    /// The same, on the volume's GUID name (`\\?\Volume{...}\...`: a `subst` or a second drive
    /// letter undone) with `guid`; None when Windows will not say (a share has no GUID name).
    fn final_path_as(&self, guid: bool) -> Option<Vec<u16>> {
        use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
        let mut buf = vec![0u16; 32 * 1024];
        // SAFETY: the open handle and a buffer of the length given (0: VOLUME_NAME_DOS, 1: GUID).
        let n = unsafe { GetFinalPathNameByHandleW(self.0, buf.as_mut_ptr(), buf.len() as u32, u32::from(guid)) } as usize;
        (n > 0 && n < buf.len()).then(|| buf[..n].to_vec())
    }

    /// Volume serial and file id (FILE_ID_INFO, else the older 64-bit index); None when unknown.
    fn id(&self) -> Option<FileId> {
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx};
        // SAFETY: a zeroed struct of plain integers.
        let mut i: FILE_ID_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: the open handle and a buffer of the size given.
        let got = unsafe { GetFileInformationByHandleEx(self.0, FileIdInfo, (&mut i as *mut FILE_ID_INFO).cast(), size_of::<FILE_ID_INFO>() as u32) } != 0;
        let (serial, file) = if got {
            (i.VolumeSerialNumber, i.FileId.Identifier)
        } else {
            // SAFETY: a zeroed struct of plain integers, filled by the call.
            let mut b: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the open handle and a struct to fill.
            if unsafe { GetFileInformationByHandle(self.0, &mut b) } == 0 {
                return None;
            }
            let mut f = [0u8; 16];
            f[..8].copy_from_slice(&((u64::from(b.nFileIndexHigh) << 32) | u64::from(b.nFileIndexLow)).to_le_bytes());
            (u64::from(b.dwVolumeSerialNumber), f)
        };
        (serial != 0 && file != [0; 16]).then_some((serial, file))
    }

    /// Size and last write time (FILETIME ticks), from the handle.
    fn size_and_time(&self) -> Option<(u64, u64)> {
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
        // SAFETY: a zeroed struct of plain integers, filled by the call.
        let mut b: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the open handle and a struct to fill.
        if unsafe { GetFileInformationByHandle(self.0, &mut b) } == 0 {
            return None;
        }
        let t = b.ftLastWriteTime;
        Some(((u64::from(b.nFileSizeHigh) << 32) | u64::from(b.nFileSizeLow), (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)))
    }

    /// The volume's serial number, from the handle.
    fn volume_serial(&self) -> Option<u32> {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
        let mut serial = 0u32;
        // SAFETY: the open handle; only the serial is asked for.
        let ok = unsafe { GetVolumeInformationByHandleW(self.0, std::ptr::null_mut(), 0, &mut serial, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) } != 0;
        ok.then_some(serial)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn lower(c: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) { c + 32 } else { c }
}

fn starts_ci(v: &[u16], pre: &str) -> bool {
    let p = wide(pre);
    v.len() >= p.len() && v[..p.len()].iter().zip(&p).all(|(a, b)| lower(*a) == lower(*b))
}

/// Opened relative to a folder held open (`NtCreateFile` with `RootDirectory`), the name as
/// itself (FILE_OPEN_REPARSE_POINT): a link is opened, never followed. `file`: for reading a file
/// (read access, not a folder); else for listing a folder.
fn open_in(parent: &H, name: &[u16], file: bool) -> std::io::Result<H> {
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_FOR_BACKUP_INTENT, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile};
    use windows_sys::Win32::Foundation::{GENERIC_READ, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING};
    use windows_sys::Win32::Storage::FileSystem::{FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    if name.is_empty() || name.len() > 32_767 {
        return Err(std::io::Error::from_raw_os_error(123));
    }
    let bytes = (name.len() * 2) as u16;
    let us = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: name.as_ptr() as *mut u16 };
    let oa = OBJECT_ATTRIBUTES { Length: size_of::<OBJECT_ATTRIBUTES>() as u32, RootDirectory: parent.0, ObjectName: &us, Attributes: OBJ_CASE_INSENSITIVE, SecurityDescriptor: std::ptr::null(), SecurityQualityOfService: std::ptr::null() };
    // SAFETY: a zeroed status block of plain integers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    let mut h: HANDLE = std::ptr::null_mut();
    let access = if file { GENERIC_READ | FILE_READ_ATTRIBUTES | SYNCHRONIZE } else { FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE };
    let options = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT | if file { FILE_NON_DIRECTORY_FILE } else { FILE_DIRECTORY_FILE };
    // SAFETY: the name and attributes live across the call; the handle is owned by `H` below.
    let status = unsafe { NtCreateFile(&mut h, access, &oa, &mut io, std::ptr::null(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, FILE_OPEN, options, std::ptr::null(), 0) };
    if status < 0 {
        // SAFETY: a plain conversion of a status code.
        return Err(std::io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32));
    }
    Ok(H(h))
}

/// `name` opened as itself relative to a folder held open, to look at only (attributes, size,
/// time, identity: FILE_READ_ATTRIBUTES, shared every way, so in nobody's way; a link is opened,
/// never followed; FILE_OPEN_NO_RECALL: a file kept only in the cloud is not fetched).
fn open_look(parent: &H, name: &[u16]) -> std::io::Result<H> {
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile};
    use windows_sys::Win32::Foundation::{OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING};
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    const FILE_OPEN_NO_RECALL: u32 = 0x0040_0000;
    if name.is_empty() || name.len() > 32_767 {
        return Err(std::io::Error::from_raw_os_error(123));
    }
    let bytes = (name.len() * 2) as u16;
    let us = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: name.as_ptr() as *mut u16 };
    let oa = OBJECT_ATTRIBUTES { Length: size_of::<OBJECT_ATTRIBUTES>() as u32, RootDirectory: parent.0, ObjectName: &us, Attributes: OBJ_CASE_INSENSITIVE, SecurityDescriptor: std::ptr::null(), SecurityQualityOfService: std::ptr::null() };
    // SAFETY: a zeroed status block of plain integers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    let mut h: HANDLE = std::ptr::null_mut();
    // SAFETY: the name and attributes live across the call; the handle is owned by `H` below.
    let status = unsafe { NtCreateFile(&mut h, FILE_READ_ATTRIBUTES | SYNCHRONIZE, &oa, &mut io, std::ptr::null(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, FILE_OPEN, FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_NO_RECALL, std::ptr::null(), 0) };
    if status < 0 {
        // SAFETY: a plain conversion of a status code.
        return Err(std::io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32));
    }
    Ok(H(h))
}

/// A Windows error as one of the window's reasons (`copy::describe`'s), as a code word.
fn os_code(e: &std::io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(2) => "not_found",
        Some(3) => "folder_missing",
        Some(5) => "access_denied",
        Some(32 | 33) => "in_use",
        Some(39 | 112) => "disk_full",
        Some(15 | 21 | 53 | 55 | 64 | 67 | 1167) => "gone",
        Some(80 | 183) => "exists",
        Some(206) => "name_too_long",
        Some(123) => "bad_name",
        Some(1920) => "system_access",
        Some(1235) => "cancelled",
        Some(267) => "not_a_folder",
        _ => "other",
    }
}

fn missing(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(2 | 3))
}

/// Why a saved folder could not be opened as itself.
#[derive(Debug, PartialEq)]
enum Reach {
    /// The drive or share does not answer (unplugged, offline): Windows' words.
    NotConnected(String),
    /// A step of it is not there (the step's path, as written).
    Missing(PathBuf),
    /// A step of it is a link (symbolic link, junction, mount point).
    Link(PathBuf),
    /// A step of it is a file.
    NotAFolder(PathBuf),
    /// Its drive or share handed the open on elsewhere (a `subst` onto a link to a server, a DFS
    /// referral to another server).
    Elsewhere,
    /// It could not be opened (access denied, say): the step, Windows' words.
    Failed(PathBuf, String),
}

/// The drive or server a path's text is on: `\\?\X:\...` or `\\?\UNC\server\...`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Root {
    Drive(u8),
    Server(Vec<u16>),
}

fn root_of(v: &[u16]) -> Option<Root> {
    if starts_ci(v, r"\\?\UNC\") {
        let s: Vec<u16> = v[8..].split(|&c| c == u16::from(b'\\')).next()?.iter().map(|&c| lower(c)).collect();
        return (!s.is_empty()).then_some(Root::Server(s));
    }
    if starts_ci(v, r"\\?\") && v.len() >= 6 && v[5] == u16::from(b':') && v[4] < 128 && (v[4] as u8).is_ascii_alphabetic() {
        return Some(Root::Drive((v[4] as u8).to_ascii_uppercase()));
    }
    None
}

/// Whether the folder opened for a path whose text is on `text` is somewhere else (`now`): the
/// same server; for a drive, any drive of this PC, or the server a network drive is mapped to (a
/// drive Windows says is remote); a handle without a final path only on a local drive.
fn left(text: &Root, now: Option<&Root>, remote: &dyn Fn(u8) -> bool) -> bool {
    match (text, now) {
        (Root::Server(a), Some(Root::Server(b))) => a != b,
        (Root::Drive(_), Some(Root::Drive(_))) => false,
        (Root::Drive(d), Some(Root::Server(_))) => !remote(*d),
        (Root::Drive(d), None) => remote(*d),
        _ => true,
    }
}

fn drive_remote(d: u8) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let root = [u16::from(d), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: a NUL-ended drive root.
    unsafe { GetDriveTypeW(root.as_ptr()) == 4 }
}

/// A checked saved folder opened step by step: its drive or share root by its name (the only
/// open by name: a root is no link), then each step relative to the one before, as itself, so no
/// link on the way is ever followed (it is reported instead). Each step's handle is closed once the
/// next is open; the caller closes the folder's after its one use (`reopen`, per listing).
fn open_folder(c: &Checked) -> Result<H, Reach> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, OPEN_EXISTING, SYNCHRONIZE};
    let v: Vec<u16> = c.as_path().as_os_str().encode_wide().collect();
    let bs = u16::from(b'\\');
    // Where the root ends: after `\\?\X:\`, or after `\\?\UNC\server\share\`.
    let root_end = if starts_ci(&v, r"\\?\UNC\") {
        let seps: Vec<usize> = v.iter().enumerate().skip(8).filter(|(_, x)| **x == bs).map(|(i, _)| i).collect();
        seps.get(1).map_or(v.len(), |&i| i + 1)
    } else {
        7.min(v.len())
    };
    let mut root: Vec<u16> = v[..root_end].to_vec();
    if root.last() != Some(&bs) {
        root.push(bs);
    }
    let text_root = root_of(&root).ok_or_else(|| Reach::Failed(c.shown(), "not a drive or share path".into()))?;
    let shown = |upto: usize| -> PathBuf { guard_shown(&v[..upto]) };
    let mut z = root.clone();
    z.push(0);
    // SAFETY: a NUL-ended path; list and attribute rights only; the handle is owned by `H`.
    let h = unsafe { CreateFileW(z.as_ptr(), FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        let e = std::io::Error::last_os_error();
        return Err(match e.raw_os_error() {
            Some(5) => Reach::Failed(shown(root_end), core::os_words(&e)),
            _ => Reach::NotConnected(core::os_words(&e)),
        });
    }
    let mut cur = H(h);
    if left(&text_root, cur.final_path().as_deref().and_then(root_of).as_ref(), &drive_remote) {
        return Err(Reach::Elsewhere);
    }
    let mut at = root_end;
    for part in v[root_end.min(v.len())..].split(|&x| x == bs) {
        let start = at;
        at += part.len() + 1;
        if part.is_empty() {
            continue;
        }
        let upto = (start + part.len()).min(v.len());
        let next = match open_in(&cur, part, false) {
            Ok(n) => n,
            Err(e) if missing(&e) => return Err(Reach::Missing(shown(upto))),
            Err(e) if e.raw_os_error() == Some(267) => return Err(Reach::NotAFolder(shown(upto))),
            Err(e) => return Err(Reach::Failed(shown(upto), core::os_words(&e))),
        };
        match next.attributes() {
            Some((a, tag)) if a & ATTR_REPARSE != 0 && tag & SURROGATE != 0 => return Err(Reach::Link(shown(upto))),
            Some((a, _)) if a & ATTR_DIRECTORY == 0 => return Err(Reach::NotAFolder(shown(upto))),
            Some(_) => {}
            None => return Err(Reach::Failed(shown(upto), core::os_words(&std::io::Error::last_os_error()))),
        }
        cur = next;
    }
    Ok(cur)
}

/// A verbatim path's units as a person writes it (`\\?\` taken off, `\\?\UNC\` as `\\`).
fn guard_shown(v: &[u16]) -> PathBuf {
    let plain: Vec<u16> = if starts_ci(v, r"\\?\UNC\") {
        [wide(r"\\"), v[8..].to_vec()].concat()
    } else if starts_ci(v, r"\\?\") {
        v[4..].to_vec()
    } else {
        v.to_vec()
    };
    PathBuf::from(OsString::from_wide(&plain))
}

/// One entry of a folder, as its listing gives it (nothing in it is opened).
#[derive(Clone, Debug)]
struct Entry {
    name: Vec<u16>,
    attrs: u32,
    tag: u32,
    size: u64,
    /// Last write time, FILETIME ticks.
    mtime: u64,
}

impl Entry {
    fn link(&self) -> bool {
        self.attrs & ATTR_REPARSE != 0 && self.tag & SURROGATE != 0
    }
    fn dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }
    /// The engine's own reading of an entry (`scan::kind_of`): a link, a folder, a file kept only
    /// in the cloud, or a file.
    fn kind(&self) -> Kind {
        if self.link() {
            Kind::Link
        } else if self.dir() {
            Kind::Dir
        } else if self.attrs & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN | ATTR_OFFLINE) != 0 {
            Kind::Placeholder
        } else {
            Kind::File
        }
    }
}

/// Whether a folder's contents are kept only in the cloud: listing it would fetch them.
fn online_only(attrs: u32) -> bool {
    attrs & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN) != 0
}

/// Every entry of the folder held by `h`, from its start, in bulk (FileFullDirectoryInfo, the
/// handle's own listing: no entry is opened). At most `room` entries are taken; past them the
/// listing stops (the caller counts the cap).
fn list_dir(h: &H, room: u64) -> std::io::Result<Vec<Entry>> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_FULL_DIR_INFO, FileFullDirectoryInfo, FileFullDirectoryRestartInfo, GetFileInformationByHandleEx};
    const BUF: usize = 64 * 1024;
    let mut buf = vec![0u64; BUF / 8];
    let mut out = Vec::new();
    let mut class = FileFullDirectoryRestartInfo;
    let header = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
    loop {
        // SAFETY: an 8-aligned buffer of BUF bytes; the handle is open for listing.
        let ok = unsafe { GetFileInformationByHandleEx(h.0, class, buf.as_mut_ptr().cast(), BUF as u32) } != 0;
        if !ok {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(18) {
                return Ok(out); // ERROR_NO_MORE_FILES
            }
            return Err(e);
        }
        class = FileFullDirectoryInfo;
        let base = buf.as_ptr() as *const u8;
        let mut off = 0usize;
        loop {
            // Every entry is checked against the buffer before it is read.
            if !off.is_multiple_of(8) || off + header > BUF {
                return Err(std::io::Error::from_raw_os_error(13));
            }
            // SAFETY: the header fits inside the buffer at an 8-aligned offset (checked above).
            let d = unsafe { &*(base.add(off) as *const FILE_FULL_DIR_INFO) };
            let len = d.FileNameLength as usize;
            if off + header + len > BUF || (d.NextEntryOffset != 0 && (d.NextEntryOffset as usize) < header) {
                return Err(std::io::Error::from_raw_os_error(13));
            }
            // SAFETY: the name lies inside the buffer (checked above); u16 alignment holds.
            let name = unsafe { std::slice::from_raw_parts(base.add(off + header) as *const u16, len / 2) };
            let dot = name == [u16::from(b'.')] || name == [u16::from(b'.'), u16::from(b'.')];
            if !dot && !name.is_empty() {
                let reparse = d.FileAttributes & ATTR_REPARSE != 0;
                out.push(Entry { name: name.to_vec(), attrs: d.FileAttributes, tag: if reparse { d.EaSize } else { 0 }, size: d.EndOfFile.max(0) as u64, mtime: d.LastWriteTime.max(0) as u64 });
                if out.len() as u64 >= room {
                    return Ok(out);
                }
            }
            if d.NextEntryOffset == 0 {
                break;
            }
            off += d.NextEntryOffset as usize;
        }
    }
}

/// A file of the job's folders read whole (a marker, kept.txt), opened as itself relative to the
/// folder that holds it: a link is never read. Ok(None) when it is not there.
enum Read {
    Bytes(Vec<u8>),
    Missing,
    Link,
    TooBig,
    Failed(String),
}

fn read_in(folder: &H, name: &str, cap: u64) -> Read {
    use std::io::Read as _;
    use std::os::windows::io::FromRawHandle;
    let h = match open_in(folder, &wide(name), true) {
        Ok(h) => h,
        Err(e) if missing(&e) => return Read::Missing,
        // A folder of that name: no file of the engine's.
        Err(e) if e.raw_os_error() == Some(5) && open_in(folder, &wide(name), false).is_ok() => return Read::Missing,
        Err(e) => return Read::Failed(core::os_words(&e)),
    };
    match h.attributes() {
        Some((a, tag)) if a & ATTR_REPARSE != 0 && tag & SURROGATE != 0 => return Read::Link,
        Some((a, _)) if a & ATTR_DIRECTORY != 0 => return Read::Missing,
        Some(_) => {}
        None => return Read::Failed(core::os_words(&std::io::Error::last_os_error())),
    }
    let raw = h.0;
    std::mem::forget(h);
    // SAFETY: the handle just opened, owned from here by the File.
    let f = unsafe { std::fs::File::from_raw_handle(raw as _) };
    let mut b = Vec::new();
    match f.take(cap + 1).read_to_end(&mut b) {
        Ok(_) if b.len() as u64 > cap => Read::TooBig,
        Ok(_) => Read::Bytes(b),
        Err(e) => Read::Failed(core::os_words(&e)),
    }
}

/// A mutex's value, also after a panic elsewhere poisoned it.
fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The time and entry limits of one command (shared by the trees of one walk, and with the
/// engine's own listing during a run: so atomics, never a cell).
struct Budget {
    deadline: Instant,
    cap: u64,
    entries: AtomicU64,
    /// What cut the walk short first (`time_limit`, `entry_cap`).
    cut: Mutex<Option<&'static str>>,
    /// Folders not listed because they lie deeper than `DEPTH_CAP` (the walk goes on beside them).
    deep: AtomicU64,
}

impl Budget {
    fn new(max: Duration, cap: u64) -> Budget {
        Budget { deadline: Instant::now() + max, cap, entries: AtomicU64::new(0), cut: Mutex::new(None), deep: AtomicU64::new(0) }
    }

    /// Whether the walk must stop now, and why.
    fn stop(&self) -> Option<&'static str> {
        let mut cut = locked(&self.cut);
        if cut.is_none() {
            if Instant::now() >= self.deadline {
                *cut = Some("time_limit");
            } else if self.entries.load(Ordering::Relaxed) >= self.cap {
                *cut = Some("entry_cap");
            }
        }
        *cut
    }

    /// What cut the walk short first, if anything did.
    fn cut(&self) -> Option<&'static str> {
        *locked(&self.cut)
    }

    /// Folders past the depth cap so far.
    fn deep(&self) -> u64 {
        self.deep.load(Ordering::Relaxed)
    }

    fn too_deep(&self) {
        self.deep.fetch_add(1, Ordering::Relaxed);
    }

    /// What cut the answer short: the deadline or the entry cap, else folders past the depth cap.
    fn short(&self) -> Option<&'static str> {
        self.cut().or((self.deep() > 0).then_some("depth_cap"))
    }

    fn room(&self) -> u64 {
        self.cap.saturating_sub(self.entries.load(Ordering::Relaxed)).max(1)
    }

    fn add(&self, n: usize) {
        self.entries.fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// A file's or folder's identity: volume serial and file id.
type FileId = (u64, [u8; 16]);

/// What reopening a saved folder for one listing came to.
enum Again {
    /// The folder asked for, opened as itself.
    Here(H),
    /// The saved folder is not the one first opened any more (replaced, moved away, gone).
    Changed,
    /// A step below it could not be opened as a folder: why (`cause_values`), and Windows' error.
    Failed(&'static str, std::io::Error),
}

/// A saved folder reopened for one listing: opened step by step from its root (`open_folder`), its
/// identity compared with the one first seen, then each step below it opened as itself relative to
/// the one before (a link is refused, never followed). Every handle on the way is closed as soon
/// as the next one is open, and the caller closes the last after its one listing: NTFS refuses to
/// rename a folder while any handle below it is open, so the command line holds none for longer
/// than that.
fn reopen(root: &Checked, id: Option<FileId>, parts: &[Vec<u16>]) -> Again {
    let mut cur = match open_folder(root) {
        Ok(h) => h,
        Err(Reach::NotConnected(w) | Reach::Failed(_, w)) => return Again::Failed("gone", std::io::Error::other(w)),
        Err(_) => return Again::Changed,
    };
    if cur.id() != id {
        return Again::Changed;
    }
    for p in parts {
        let next = match open_in(&cur, p, false) {
            Ok(h) => h,
            Err(e) => return Again::Failed(os_code(&e), e),
        };
        match next.attributes() {
            // Put there since the listing above it said it was a folder.
            Some((a, tag)) if a & ATTR_REPARSE != 0 && tag & SURROGATE != 0 => return Again::Failed("link_appeared", std::io::Error::other("a link, not followed")),
            Some((a, _)) if a & ATTR_DIRECTORY == 0 => return Again::Failed("not_a_folder", std::io::Error::from_raw_os_error(267)),
            Some(_) => {}
            // Cannot be told: never taken for a folder.
            None => {
                let e = std::io::Error::last_os_error();
                return Again::Failed(os_code(&e), e);
            }
        }
        cur = next;
    }
    Again::Here(cur)
}

/// One saved folder's tree for the engine's planner (`plan::Lister`): each folder reopened for
/// its one listing from the saved folder (`reopen`: the root's identity checked every time, every
/// step as itself, so a link, even one put there since the listing above it, is never followed;
/// no handle kept between listings), listed through its own handle; a folder kept only in the
/// cloud is not listed; the time and entry limits end the walk, the depth cap skips what is deeper
/// (and says so). Why a folder was not listed is noted beside it. The same tree lists for the
/// engine's own planner during a run (`Control::list_with`), from the engine's thread.
struct Tree {
    root: Checked,
    id: Option<FileId>,
    budget: Arc<Budget>,
    /// rel -> why it was not listed (`cause_values`, or the cut).
    notes: Mutex<HashMap<String, &'static str>>,
    /// The saved folder was replaced while it was compared: no plan at all.
    changed: AtomicBool,
    /// The source's tree on the command line's route: a file Windows keeps encrypted (EFS) is
    /// handed to the planner as one it leaves out (as a file kept only in the cloud: never copied,
    /// and what the backup has of that name stays as it is), because only the tray's own run
    /// copies it so that it stays encrypted; each such path is written down (`encrypted`).
    encrypted_left: bool,
    encrypted: Mutex<Vec<String>>,
}

impl Tree {
    fn new(root: Checked, id: Option<FileId>, budget: Arc<Budget>) -> Tree {
        Tree { root, id, budget, notes: Mutex::new(HashMap::new()), changed: AtomicBool::new(false), encrypted_left: false, encrypted: Mutex::new(Vec::new()) }
    }

    /// The source's tree: encrypted files left for the tray (`encrypted_left`).
    fn source(root: Checked, id: Option<FileId>, budget: Arc<Budget>) -> Tree {
        Tree { encrypted_left: true, ..Tree::new(root, id, budget) }
    }

    fn encrypted(&self) -> Vec<String> {
        locked(&self.encrypted).clone()
    }

    fn refuse(&self, rel: &str, why: &'static str, e: std::io::Error) -> std::io::Error {
        locked(&self.notes).insert(rel.to_string(), why);
        e
    }

    fn changed(&self) -> bool {
        self.changed.load(Ordering::Relaxed)
    }

    fn notes(&self) -> HashMap<String, &'static str> {
        locked(&self.notes).clone()
    }
}

/// A source entry the command line leaves for the tray's own run: a file Windows keeps encrypted.
fn left_for_tray(kind: Kind, attrs: u32) -> bool {
    kind == Kind::File && attrs & ATTR_ENCRYPTED != 0
}

impl Lister for Tree {
    fn list(&self, rel: &str) -> std::io::Result<Vec<Item>> {
        if self.changed() {
            return Err(self.refuse(rel, "changed", std::io::Error::other("the saved folder changed")));
        }
        if let Some(cut) = self.budget.stop() {
            return Err(self.refuse(rel, cut, std::io::Error::from_raw_os_error(1235)));
        }
        let parts: Vec<Vec<u16>> = rel.split('\\').filter(|p| !p.is_empty()).map(wide).collect();
        if parts.len() > DEPTH_CAP {
            self.budget.too_deep();
            return Err(self.refuse(rel, "depth_cap", std::io::Error::other("deeper than the command line walks")));
        }
        let here = match reopen(&self.root, self.id, &parts) {
            Again::Here(h) => h,
            Again::Changed => {
                self.changed.store(true, Ordering::Relaxed);
                return Err(self.refuse(rel, "changed", std::io::Error::other("the saved folder changed")));
            }
            Again::Failed(why, e) => return Err(self.refuse(rel, why, e)),
        };
        match here.attributes() {
            Some((a, _)) if online_only(a) => return Err(self.refuse(rel, "online_only", std::io::Error::other("kept only in the cloud: not listed, so nothing is downloaded"))),
            Some(_) => {}
            None => {
                let e = std::io::Error::last_os_error();
                return Err(self.refuse(rel, os_code(&e), e));
            }
        }
        let entries = list_dir(&here, self.budget.room()).map_err(|e| {
            let code = os_code(&e);
            self.refuse(rel, code, e)
        })?;
        drop(here);
        self.budget.add(entries.len());
        Ok(entries
            .into_iter()
            .map(|e| {
                let mut kind = e.kind();
                if self.encrypted_left && left_for_tray(kind, e.attrs) {
                    kind = Kind::Placeholder;
                    if let Ok(n) = String::from_utf16(&e.name) {
                        locked(&self.encrypted).push(if rel.is_empty() { n } else { format!("{rel}\\{n}") });
                    }
                }
                match String::from_utf16(&e.name) {
                    Ok(name) => Item { name, kind, size: if kind == Kind::Dir { 0 } else { e.size }, mtime: e.mtime },
                    Err(_) => Item { name: String::from_utf16_lossy(&e.name), kind: Kind::BadName, size: 0, mtime: 0 },
                }
            })
            .collect())
    }
}

// ---------- the destination: is it this job's? ----------

/// What the destination's marker says.
enum Mark {
    Ours(Marker),
    Foreign(Marker),
    /// No marker that reads (as good as none to the window); `empty`: nothing in the folder but a
    /// drive's own housekeeping.
    None { empty: bool },
    /// The store, or the marker, is a link.
    Linked,
    Unreadable(String),
}

/// The destination's marker (`.vibebackup\job.json`), read as the engine's `dest_state` reads it,
/// but through the folder's handle, each step as itself.
fn read_mark(dest: &H, job_id: &str) -> Mark {
    let store = match open_in(dest, &wide(crate::plan::STORE_DIR), false) {
        Ok(h) => h,
        Err(e) if missing(&e) => {
            // Only a drive's own housekeeping in it: as good as empty.
            let housekeeping = |n: &[u16]| {
                let f = fold(&String::from_utf16_lossy(n));
                f == "SYSTEM VOLUME INFORMATION" || f == "$RECYCLE.BIN"
            };
            return match list_dir(dest, 1024) {
                Ok(v) => Mark::None { empty: v.iter().all(|e| housekeeping(&e.name)) },
                Err(e) => Mark::Unreadable(core::os_words(&e)),
            };
        }
        // A file named like the store: not ours.
        Err(e) if e.raw_os_error() == Some(267) => return Mark::None { empty: false },
        Err(e) => return Mark::Unreadable(core::os_words(&e)),
    };
    match store.attributes() {
        Some((a, tag)) if a & ATTR_REPARSE != 0 && tag & SURROGATE != 0 => return Mark::Linked,
        Some(_) => {}
        None => return Mark::Unreadable(core::os_words(&std::io::Error::last_os_error())),
    }
    match read_in(&store, "job.json", MARKER_CAP) {
        Read::Bytes(b) => match String::from_utf8(b).ok().and_then(|t| serde_json::from_str::<Marker>(&t).ok()) {
            Some(m) if m.job == job_id => Mark::Ours(m),
            Some(m) => Mark::Foreign(m),
            None => Mark::None { empty: false },
        },
        Read::Missing | Read::TooBig => Mark::None { empty: false },
        Read::Link => Mark::Linked,
        Read::Failed(w) => Mark::Unreadable(w),
    }
}

/// A job's two saved folders, checked, opened and judged as the command needs them.
struct Ends {
    places_ok: (Checked, Checked),
}

/// The refusal for a saved folder the path rule did not take (`which`: source or destination).
fn path_refused(which: &str, word: &'static str, p: &Path) -> Failure {
    let sentence = if word == "this_pc_share" {
        format!("The job's {which} is a network share on this PC itself, so it was not opened.")
    } else {
        format!("The job's saved {which} is a path VibeBackup's command line does not open, so it was not opened.")
    };
    Failure::refused(sentence, word).with_path(p)
}

/// The refusal for a saved folder that could not be opened as itself.
fn reach_refused(which: &str, r: Reach, saved: &Path) -> Failure {
    match r {
        Reach::NotConnected(w) => Failure::refused(format!("The drive or network share of the job's {which} is not there now, so nothing was read."), "not_connected").with_path(saved).with_detail(w),
        Reach::Missing(at) => {
            let (word, sentence) = if which == "source" { ("no_source", "The job's source folder is not there (moved or deleted, or the drive is another), so nothing was read.") } else { ("no_destination", "The job's backup folder is not there: the first run into a new folder belongs to the window, so nothing was read.") };
            Failure::refused(sentence, word).with_path(&at)
        }
        Reach::Link(at) => Failure::refused(format!("A folder on the way to the job's {which} is a link (a symbolic link or junction), which the command line never follows, so nothing behind it was read."), "link_in_path").with_path(&at),
        Reach::NotAFolder(at) => Failure::refused(format!("The job's {which} is a file, not a folder, so nothing was read."), "not_a_folder").with_path(&at),
        Reach::Elsewhere => Failure::refused(format!("The job's {which} leads to another drive or server than the one it names, so nothing was read."), "link_elsewhere").with_path(saved),
        Reach::Failed(at, w) => Failure::refused(format!("The job's {which} could not be opened, so nothing was read."), "unreadable").with_path(&at).with_detail(w),
    }
}

/// Both saved folders through the path rule, by text, before anything is opened.
fn check_ends(job: &Job, jobs: &[Job], s: &Services) -> Result<Ends, Failure> {
    let places = saved(jobs, s);
    let src = saved_path(&job.source, &places, s).map_err(|w| path_refused("source", w, &job.source))?;
    let dst = saved_path(&job.dest, &places, s).map_err(|w| path_refused("destination", w, &job.dest))?;
    Ok(Ends { places_ok: (src, dst) })
}

/// The destination opened and proven this job's by its marker (F20): never read as the job's
/// otherwise.
fn open_destination(job: &Job, dst: &Checked) -> Result<(H, Marker), Failure> {
    let dh = open_folder(dst).map_err(|r| reach_refused("destination", r, &job.dest))?;
    match read_mark(&dh, &job.id) {
        Mark::Ours(m) => Ok((dh, m)),
        Mark::Foreign(m) => Err(Failure::refused("The job's backup folder is another backup's destination, not this job's, so it was not read as this job's.", "not_this_job")
            .with_path(&job.dest)
            .with_detail(core::clean_name(&m.source, 200))),
        Mark::None { empty: true } => Err(Failure::refused("The job's backup folder is empty and carries no marker of this job: the first run into it belongs to the window, so it was not read.", "empty").with_path(&job.dest)),
        Mark::None { empty: false } => {
            Err(Failure::refused("The job's backup folder has files but no marker of this job (another disk on the same letter, say), so it was not read as this job's.", "no_marker").with_path(&job.dest))
        }
        Mark::Linked => Err(Failure::refused("The backup's own folder (.vibebackup) or its marker is a link, which the command line never follows, so nothing was read.", "linked_store").with_path(&job.dest)),
        Mark::Unreadable(w) => Err(Failure::refused("The job's backup folder could not be read to find its marker, so nothing was read.", "unreadable").with_path(&job.dest).with_detail(w)),
    }
}

// ---------- shared pieces of the documents ----------

fn rfc(unix: i64) -> J {
    if unix <= 0 { J::Null } else { J::from(core::rfc3339(unix)) }
}

fn rfc_ticks(ticks: u64) -> J {
    if ticks == 0 { J::Null } else { rfc(crate::time::ticks_to_unix(ticks)) }
}

/// A run id's local time as RFC 3339 (the first instant that shows it), null when it is none.
fn run_time(id: &str, zone: &dyn Zone) -> J {
    crate::time::parse_run_id(id).and_then(|l| zone.to_utc(l.wall()).first().copied()).map_or(J::Null, rfc)
}

fn result_word(o: RunResult) -> &'static str {
    match o {
        RunResult::Ok => "ok",
        RunResult::Warnings => "warnings",
        RunResult::Failed => "failed",
        RunResult::Held => "held",
        RunResult::Cancelled => "cancelled",
    }
}

/// The note the engine adds when a run's history line could not be written.
const HISTORY_NOTE: &str = "Its line in the history could not be written";

/// A run record's sentence as a code word (the engine's sentences, run.rs, some of which tell a
/// person what to do, are never passed on), and whether its history line failed.
fn message_code(r: &Record) -> (&'static str, bool) {
    let note = r.message.contains(HISTORY_NOTE);
    let m = r.message.split(HISTORY_NOTE).next().unwrap_or("").trim();
    let code = match r.result {
        RunResult::Held => "held",
        RunResult::Cancelled => "cancelled",
        _ if m.is_empty() && note => "history_not_written",
        _ if m.is_empty() => "none",
        _ if m.ends_with("could not be backed up.") => "files_failed",
        _ if m.contains("(moved or deleted?)") => "source_missing",
        _ if [crate::job::Overlap::Same, crate::job::Overlap::DestInSource, crate::job::Overlap::SourceInDest, crate::job::Overlap::Unknown].iter().any(|o| m.starts_with(o.error())) => "overlap",
        _ if m.contains("is a link to another place, not a folder of this backup's") => "linked_store",
        _ if m.starts_with("Cannot make the folder ") => "dest_not_made",
        _ if m.starts_with("Cannot set aside the old versions already in ") => "others_not_kept",
        _ if m.contains("is another backup's destination") => "not_this_job",
        _ if m.contains("has files that are not from this backup") => "no_marker",
        _ if m.starts_with("Cannot read ") && m.contains("the list of files that were in this folder") => "kept_unreadable",
        _ if m.starts_with("Cannot write the list of files already in ") => "kept_not_written",
        _ if m.starts_with("Cannot write to ") => "dest_not_writable",
        _ if m.starts_with("Cannot use ") => "dest_unreadable",
        _ if m.starts_with("Lost ") && m.contains(" during the run") => "lost",
        _ if m.contains("Free some space") => "disk_full",
        _ if m.starts_with("Could not read this folder") || m.starts_with("Cannot find the folder") => "source_unreadable",
        _ => "other",
    };
    (code, note)
}

fn record_json(r: &Record) -> J {
    let (code, note) = message_code(r);
    obj! {
        "id" => crate::time::parse_run_id(&r.id).map(|_| r.id.clone()),
        "start" => rfc(r.start),
        "end" => rfc(r.end),
        "result" => result_word(r.result),
        "message_code" => code,
        "history_line_failed" => note,
        "copied" => r.copied,
        "new" => r.new,
        "changed" => r.changed,
        "removed" => r.removed,
        "versioned" => r.versioned,
        "failed" => r.failed,
        "skipped" => r.skipped,
        "encrypted" => r.encrypted,
        "bytes" => r.bytes,
        "would_remove" => r.would_remove,
        "would_replace" => r.would_replace,
    }
}

/// A failure's or a problem's reason, as the engine wrote it, in code words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reason {
    why: &'static str,
    step: Option<&'static str>,
    cause: Option<&'static str>,
}

/// `copy::describe`'s words as a code (None: not one of them).
fn describe_code(t: &str) -> Option<&'static str> {
    Some(match t.trim().trim_end_matches('.') {
        "Not found" => "not_found",
        "The folder is not there" => "folder_missing",
        "Access denied" => "access_denied",
        "In use by another program" => "in_use",
        "The disk is full" => "disk_full",
        "The drive or network share went away" => "gone",
        "Something of that name is already there" => "exists",
        "The name is too long for the destination" => "name_too_long",
        "The destination does not accept this name" => "bad_name",
        "The file cannot be accessed by the system" => "system_access",
        "Cancelled" => "cancelled",
        LINK_IN_WAY => "link_in_way",
        CHANGED_SINCE_PLAN => "changed_since_plan",
        ENCRYPTED => "encrypted",
        NOT_KEPT => "not_kept",
        _ => return None,
    })
}

/// The engine's reason for a file it could not back up (run.rs `Exec::failed`) or for a part of
/// the plan it could not do (plan.rs, `run::KEPT_CLASH`), as code words.
fn reason_code(text: &str) -> Reason {
    let r = |why, step, cause| Reason { why, step, cause };
    let problems: [(&str, &'static str); 7] = [
        ("Could not read this folder in the backup: ", "unreadable_backup_folder"),
        ("Could not read this folder: ", "unreadable_folder"),
        ("Another entry in this folder has the same name in different letter case", "case_clash"),
        ("This name is not valid Unicode", "not_unicode"),
        ("The backup has a link or an online-only file here", "link_in_backup"),
        ("The backup has a folder of this name", "folder_in_backup"),
        ("The backup has a file of this name", "file_in_backup"),
    ];
    for (pre, why) in problems {
        if let Some(rest) = text.strip_prefix(pre) {
            return r(why, None, if pre.ends_with(": ") { Some(describe_code(rest).unwrap_or("other")) } else { None });
        }
    }
    if text == crate::run::KEPT_CLASH {
        return r("kept_clash", None, None);
    }
    if text.starts_with("Could not read ") && text.ends_with("this folder was left as it is.") {
        return r("uncounted", None, None);
    }
    let steps: [(&str, &'static str); 10] = [
        ("Could not rename it in the backup", "rename"),
        ("Could not make the folder", "make_folder"),
        ("Could not look at it in the backup; left as it is", "look_backup"),
        ("Could not look at it in the source; left in the backup", "look_source"),
        ("Could not move it to old versions", "set_aside"),
        ("Could not move an old temp copy to old versions", "set_aside_temp"),
        ("Could not set its time", "set_time"),
        ("Could not move the old copy to old versions", "set_aside_old"),
        ("Could not put the copy in place", "put_in_place"),
        ("Not copied", "copy"),
    ];
    let (step, rest) = steps.iter().find_map(|(pre, step)| text.strip_prefix(&format!("{pre}: ")).map(|rest| (Some(*step), rest))).unwrap_or((None, text));
    let rest = rest.strip_suffix("; tried again at the next run").unwrap_or(rest);
    if rest.starts_with("it kept changing while it was copied") {
        return r("kept_changing", step, None);
    }
    r(describe_code(rest).unwrap_or("other"), step, None)
}

fn reason_json(path: &str, text: &str) -> J {
    let x = reason_code(text);
    obj! { "path" => path, "why" => x.why, "step" => x.step, "cause" => x.cause }
}

/// A list cut by a fixed cap, with its total.
fn capped(items: Vec<J>, cap: usize) -> (Vec<J>, u64, bool) {
    core::cap_list(items, cap)
}

/// A job's name for a summary: cleaned and capped (it is the person's own text).
fn named(j: &Job) -> String {
    let n = core::clean_name(&j.name, NAME_SHOWN);
    if n.is_empty() { "A job".into() } else { n }
}

fn count(n: u64) -> String {
    crate::format::count(n).replace('\u{a0}', " ")
}

fn files_word(n: u64) -> String {
    if n == 1 { "1 file".into() } else { format!("{} files", count(n)) }
}

fn job_ref(j: &Job) -> J {
    obj! { "id" => j.id.clone(), "name" => j.name.clone() }
}

// ---------- jobs ----------

/// How a job stands, as the window's card says it (the window's `standing`), from what is on
/// disk: whether a run is going now, and the tray's in-memory waits, are not.
fn standing(usable: bool, st: &StateFile, h: &History) -> &'static str {
    if !usable {
        return "unusable";
    }
    if matches!(st, StateFile::Unreadable) || h.file == "unreadable" {
        return "blind";
    }
    if st.state().is_some_and(|s| s.paused) {
        return "paused";
    }
    match h.runs.last() {
        None => "never",
        Some(r) => result_word(r.result),
    }
}

/// How the job's last run ended, from its own files: `unfinished` when a run left a file list
/// newer than the last record (the engine writes the record at the end: cut short by a crash or
/// a kill, or going now), with that run's id; `finished`; `none`.
fn last_run(dir: &Path, h: &History, s: &Services) -> (&'static str, Option<String>) {
    let newest = unfinished_lists(dir, h, s).into_iter().next();
    let last = h.runs.last().map(|r| r.id.clone());
    match (newest, last) {
        (Some(u), Some(l)) if u > l => ("unfinished", Some(u)),
        (Some(u), None) => ("unfinished", Some(u)),
        (_, Some(_)) => ("finished", None),
        (None, None) => ("none", None),
    }
}

fn schedule_json(s: crate::schedule::Schedule) -> J {
    use crate::schedule::Schedule;
    match s {
        Schedule::Every { minutes } => obj! { "kind" => "every", "minutes" => minutes },
        Schedule::Daily { minute } => obj! { "kind" => "daily", "at" => crate::schedule::hhmm(minute) },
        Schedule::Manual => obj! { "kind" => "manual" },
    }
}

fn jobs_cmd(s: &Services, call: &Call) -> Outcome<J> {
    let deadline = Instant::now() + s.max_override.unwrap_or(READ_DEADLINE);
    let file = read_jobs(s);
    let jobs = match &file {
        JobsFile::Read(v) => v.clone(),
        _ => Vec::new(),
    };
    let places = saved(&jobs, s);
    let mut rows = Vec::new();
    let mut tally: Vec<&'static str> = Vec::new();
    let mut oldest_ok: Option<i64> = None;
    let mut cut = None;
    for (k, j) in jobs.iter().enumerate() {
        if k >= JOBS_MAX {
            cut = Some("too_many");
            break;
        }
        if Instant::now() >= deadline {
            cut = Some("time_limit");
            break;
        }
        let usable = crate::job::id_ok(&j.id);
        let dir = s.data_dir(&j.id);
        let (st, h) = if usable { (read_state(j, s), read_history(j, s)) } else { (StateFile::Missing, History { file: "missing", runs: Vec::new(), torn: 0 }) };
        let (last, unfinished) = if usable { last_run(&dir, &h, s) } else { ("none", None) };
        let state = standing(usable, &st, &h);
        tally.push(state);
        if state == "ok"
            && let Some(r) = h.runs.last()
        {
            oldest_ok = Some(oldest_ok.map_or(r.end, |o| o.min(r.end)));
        }
        let word = |p: &Path| match saved_path(p, &places, s) {
            Ok(_) => "ok",
            Err(w) => w,
        };
        let js = st.state();
        let (ex, ex_total, _) = capped(j.exclusions.iter().map(|e| J::from(e.as_str())).collect(), 100);
        rows.push(obj! {
            "id" => j.id.clone(),
            "name" => j.name.clone(),
            "usable" => usable,
            "source" => J::from(core::lossy_os(j.source.as_os_str()).0),
            "destination" => J::from(core::lossy_os(j.dest.as_os_str()).0),
            "source_state" => word(&j.source),
            "destination_state" => word(&j.dest),
            "source_on_share" => on_share(&j.source),
            "destination_on_share" => on_share(&j.dest),
            "mode" => match j.mode { crate::plan::Mode::Mirror => "mirror", crate::plan::Mode::Copy => "copy" },
            "schedule" => schedule_json(j.schedule),
            "keep_days" => j.keep_days,
            "safety" => obj! { "max_files" => j.safety.max_files, "max_percent" => j.safety.max_percent },
            "hour_tolerance" => j.hour_tolerance,
            "exclusions" => J::Arr(ex),
            "exclusions_total" => ex_total,
            "use_anyway_pending" => j.adopt,
            "created" => rfc(j.created),
            "state" => state,
            "paused" => js.as_ref().map(|x| x.paused),
            "run_anyway_pending" => js.as_ref().map(|x| x.allow.is_some()),
            "next_run" => js.as_ref().and_then(|x| x.next).map_or(J::Null, rfc),
            "running" => J::Null,
            "running_state" => "not_told",
            "last_run" => last,
            "unfinished_run" => unfinished,
            "state_file" => if usable { st.word() } else { "missing" },
            "history_file" => h.file,
            "runs_total" => h.runs.len(),
            "last" => h.runs.last().map_or(J::Null, record_json),
        });
    }
    let summary = jobs_summary(&file, &tally, jobs.len(), oldest_ok, s);
    let mut result = J::result(summary, vec![("jobs_file", J::from(file.word())), ("jobs_in_file", J::from(jobs.len())), ("jobs_read", J::from(tally.len()))]);
    core::put_list(&mut result, call.parsed(), "jobs", rows);
    partial(
        result,
        cut,
        &[
            ("time_limit", "The time limit came before every job was read: the jobs read so far are listed and counted, the rest were not read."),
            ("too_many", "The job list holds more jobs than the command line reads in one go: the first ones are listed and counted, the rest were not read."),
        ],
        None,
    )
}

/// The jobs' standing in counts only (the jobs' own names are in the list, never here).
fn jobs_summary(file: &JobsFile, tally: &[&'static str], in_file: usize, oldest_ok: Option<i64>, s: &Services) -> String {
    match file {
        JobsFile::Damaged => return "VibeBackup's job list is damaged, so no job could be read from it.".into(),
        JobsFile::Unreadable(..) => return "VibeBackup's job list could not be read, so how the jobs stand is not known.".into(),
        _ => {}
    }
    if in_file == 0 {
        return "VibeBackup has no backup jobs yet.".into();
    }
    let n = |w: &str| tally.iter().filter(|s| **s == w).count();
    let mut said = Vec::new();
    for (w, words) in [
        ("ok", "backed up fine"),
        ("warnings", "backed up with files left out"),
        ("failed", "failed"),
        ("held", "stopped by the safety limit"),
        ("cancelled", "cancelled"),
        ("never", "not backed up yet"),
        ("paused", "paused"),
        ("blind", "with saved state that could not be read"),
        ("unusable", "with an id VibeBackup cannot use"),
    ] {
        let k = n(w);
        if k > 0 {
            said.push(format!("{} {words}", count(k as u64)));
        }
    }
    let head = format!("{} backup job{}", count(in_file as u64), if in_file == 1 { "" } else { "s" });
    let head = if tally.len() < in_file { format!("{head}, {} read", count(tally.len() as u64)) } else { head };
    let mut t = format!("{head}: {}.", said.join(", "));
    if let Some(o) = oldest_ok {
        t.push_str(&format!(" The oldest good backup is from {}.", crate::format::stamp(&*s.zone, o)));
    }
    t
}

// ---------- plan ----------

/// A folder's place for comparing two folders by where they really are: the handle's final path
/// on the volume's GUID name (a `subst` or a mapped second spelling undone), else its DOS one
/// (a share), lower case, no trailing separator.
fn place_key(h: &H) -> Option<String> {
    let p = h.final_path_as(true).or_else(|| h.final_path())?;
    Some(String::from_utf16_lossy(&p).to_lowercase().trim_end_matches('\\').to_string())
}

/// `a` is `b` or inside it, as place keys.
fn key_under(a: &str, b: &str) -> bool {
    a == b || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('\\'))
}

/// A dry run as `plan` makes it and `run` makes it again: the job and everything the plan says
/// and binds (both folders as checked and their identities, the destination's marker, volume and
/// free space, the engine's plan after kept.txt spared what it lists, the walk's notes and limits).
struct Built {
    job: Job,
    st: StateFile,
    job_state: &'static str,
    src_c: Checked,
    dst_c: Checked,
    src_id: Option<FileId>,
    dst_id: Option<FileId>,
    serial: Option<u32>,
    free: Option<u64>,
    marker: Marker,
    p: Plan,
    spared: Vec<String>,
    /// Source files Windows keeps encrypted (EFS): left out, for the tray's own run to copy.
    encrypted: Vec<String>,
    /// kept.txt's paths, each judged one relative path of plain names, those whose entry is gone
    /// from the backup dropped (as the run's `kept_for` drops them): what the plan spared, and what
    /// the engine is handed on the companion's route (it never reads kept.txt by path there).
    kept: Vec<String>,
    notes: HashMap<String, &'static str>,
    budget: Arc<Budget>,
}

impl Built {
    /// Nothing cut the walk short.
    fn complete(&self) -> bool {
        self.budget.short().is_none()
    }

    /// The safety limit's verdict on the plan as first proposed: whether it holds, and what it
    /// would remove and replace.
    fn verdict(&self) -> (bool, u64, u64) {
        match crate::plan::check(&self.p, self.job.safety) {
            Verdict::Stop { remove, replace } => (true, remove, replace),
            Verdict::Go => (false, self.p.removed_files, self.p.changed_files),
        }
    }
}

/// The job's dry run (`plan` and `run`): the job picked from the window's own list (by id or name),
/// both saved folders through the path rule, the destination proven this job's by its marker
/// (F20), the two folders compared where they really are (overlap), both trees listed by `Tree`
/// (no link followed, no handle held between listings) within `max` and the entry cap, the
/// engine's own planner on top (`plan::plan`), kept.txt read through the destination's handle and
/// spared as the run spares it (`run::spare`). A refusal is the error; a walk cut short is not.
fn build(text: &str, max: Duration, s: &Services) -> Result<Built, Failure> {
    let (job, jobs) = pick(text, s)?;
    let st = read_state(&job, s);
    let h = read_history(&job, s);
    let job_state = standing(true, &st, &h);
    let ends = check_ends(&job, &jobs, s)?;
    let (src_c, dst_c) = ends.places_ok;
    // The destination: its marker, identity, place, serial, free space and kept.txt, from one
    // handle closed right after.
    let (dh, marker) = open_destination(&job, &dst_c)?;
    let (dst_id, dst_key, serial, free) = (dh.id(), place_key(&dh), dh.volume_serial(), free_bytes(&dh));
    // kept.txt, as the dry run reads it (`run::read_kept`): what a taken-over folder held stays.
    let kept: Vec<String> = match open_in(&dh, &wide(crate::plan::STORE_DIR), false) {
        Ok(store) => match read_in(&store, "kept.txt", KEPT_CAP) {
            Read::Bytes(b) => match String::from_utf8(b) {
                Ok(t) => t.lines().filter(|l| !l.is_empty()).map(str::to_string).collect(),
                Err(_) => return Err(Failure::refused("The backup's list of files that were in its folder before (kept.txt) is not text, so it was not planned.", "unreadable").with_path(&crate::run::kept_path(&job.dest))),
            },
            Read::Missing => Vec::new(),
            Read::Link => return Err(linked_store_failure(&job)),
            Read::TooBig => return Err(Failure::refused("The backup's list of files that were in its folder before (kept.txt) is larger than the command line reads, so it was not planned.", "too_big").with_path(&crate::run::kept_path(&job.dest))),
            Read::Failed(w) => return Err(Failure::refused("The backup's list of files that were in its folder before (kept.txt) could not be read, so it was not planned.", "unreadable").with_path(&crate::run::kept_path(&job.dest)).with_detail(w)),
        },
        Err(e) => return Err(Failure::refused("The job's backup folder could not be read to find its marker, so nothing was read.", "unreadable").with_path(&job.dest).with_detail(core::os_words(&e))),
    };
    drop(dh);
    let sh = open_folder(&src_c).map_err(|r| reach_refused("source", r, &job.source))?;
    let (src_id, src_key) = (sh.id(), place_key(&sh));
    drop(sh);
    // The run's own check (`job::overlap`) compares where the two folders really are, not their
    // spellings: so does this, on the two folders as opened.
    let overlap = match (&src_key, &dst_key) {
        (Some(a), Some(b)) => key_under(a, b) || key_under(b, a),
        _ => true,
    };
    if overlap || src_id.is_some() && src_id == dst_id {
        return Err(Failure::refused("The job's backup folder and the folder it backs up overlap (or where they are could not be told), so it was not planned.", "overlap").with_path(&job.dest));
    }
    let budget = Arc::new(Budget::new(s.max_override.unwrap_or(max), s.entry_cap));
    let ex = Exclusions::new(&job.exclusions);
    let token = crate::plan::temp_token(&job.id);
    // As the dry run takes it for a destination that is this job's: an older build's marker
    // (not yet `adopted`) makes this the run that adopts it (R3-BK-1).
    let opt = crate::plan::Options { mode: job.mode, exclusions: &ex, hour_tolerance: job.hour_tolerance, token: &token, legacy_temps: !marker.adopted, list_theirs: false };
    let (src_tree, dst_tree) = (Tree::source(src_c.clone(), src_id, budget.clone()), Tree::new(dst_c.clone(), dst_id, budget.clone()));
    let mut p = crate::plan::plan(&src_tree, &dst_tree, true, &opt);
    if src_tree.changed() || dst_tree.changed() {
        let which = if src_tree.changed() { &job.source } else { &job.dest };
        return Err(Failure::new("changed", "A folder of the job was replaced by another while it was compared, so no plan is given.").with_path(which));
    }
    let notes: HashMap<String, &'static str> = src_tree.notes().into_iter().chain(dst_tree.notes()).collect();
    // Only those the planner left out (an excluded one is no part of the plan at all).
    let left: std::collections::HashSet<&String> = p.skipped.iter().collect();
    let mut encrypted: Vec<String> = src_tree.encrypted().into_iter().filter(|x| left.contains(x)).collect();
    encrypted.sort();
    // The job's folder itself could not be listed: no plan, as the dry run says.
    if let Some((_, why)) = p.problems.iter().find(|(rel, _)| rel.is_empty())
        && budget.cut().is_none()
    {
        let r = reason_code(why);
        let which = if r.why == "unreadable_backup_folder" { &job.dest } else { &job.source };
        return Err(Failure::refused("A folder of the job could not be listed, so it was not planned.", "unreadable").with_path(which).with_detail(r.cause.unwrap_or("other")));
    }
    // kept.txt is data in the backup, anyone's to write: each line one relative path of plain
    // names (`rel_path`: no drive, no share, no stream, no `..`), else the plan is refused; a line
    // whose entry is gone from the backup is dropped, looked at as itself through the backup
    // folder (never by its text), as the run drops it; the same name twice counts once.
    if let Some(bad) = kept.iter().find(|l| rel_path(l).as_deref() != Some(l.as_str())) {
        return Err(Failure::refused("The backup's list of files that were in its folder before (kept.txt) holds a line that is not a path inside the backup, so it was not planned.", "kept_list_bad").with_path(&crate::run::kept_path(&job.dest)).with_value(OsStr::new(bad)));
    }
    let mut seen = std::collections::HashSet::new();
    let kept: Vec<String> = kept.into_iter().filter(|l| !matches!(ent_at(&dst_c, dst_id, l), Ok(None))).filter(|l| seen.insert(fold(l))).collect();
    let spared = crate::run::spare(&mut p, &kept);
    Ok(Built { job, st, job_state, src_c, dst_c, src_id, dst_id, serial, free, marker, p, spared, encrypted, kept, notes, budget })
}

/// The command line's own stop beside the job's safety limit (the command line never empties a
/// backup; the window can), and its reason: `emptied` (a source with no file while the backup would
/// lose files), `every_file` (every file of the backup would go to old versions), `more_than_half`
/// (with the job's own limit off, more than half of the backup's files would).
fn command_line_stop(b: &Built) -> Option<&'static str> {
    let p = &b.p;
    let off = b.job.safety.max_files == 0 && b.job.safety.max_percent == 0;
    if p.source_files == 0 && p.removed_files > 0 {
        Some("emptied")
    } else if p.dest_files > 0 && p.removed_files >= p.dest_files {
        Some("every_file")
    } else if off && p.removed_files * 2 > p.dest_files {
        Some("more_than_half")
    } else {
        None
    }
}

/// Why a plan is not ready (`not_ready_values`), every rule `run` judges again; the binding's own
/// (`unreadable_row`) is added by the caller.
fn not_ready_words(b: &Built) -> Vec<&'static str> {
    let complete = b.complete();
    let (hold, _, _) = b.verdict();
    let mut w = Vec::new();
    if !complete {
        w.push("cut_short");
    }
    if complete && b.p.is_empty() {
        w.push("nothing_to_do");
    }
    // The engine's own safety limit; and on the command line's route, whatever the job's limit
    // says, a source with no file while the backup would lose files (a backup of nothing), and,
    // when the job's limit is off, a run that would remove more than half of the backup's files:
    // the command line never empties a backup (the window can).
    if complete && (hold || command_line_stop(b).is_some()) {
        w.push("safety_stop");
    }
    // A state that cannot be read may say the job is paused: never taken for "not paused".
    if b.st.state().is_none_or(|x| x.paused) {
        w.push("paused");
    }
    if b.job.adopt {
        w.push("use_anyway_pending");
    }
    if !b.marker.adopted {
        w.push("older_marker");
    }
    if on_share(&b.job.source) || on_share(&b.job.dest) {
        w.push("share");
    }
    if b.free.is_none_or(|f| f < b.p.copy_bytes) {
        w.push("no_space");
    }
    w
}

fn plan_cmd(text: &str, max: Duration, s: &Services, call: &Call) -> Outcome<J> {
    let t0 = Instant::now();
    let b = match build(text, max, s) {
        Ok(b) => b,
        Err(f) => return Outcome::fail(f),
    };
    let (job, p) = (&b.job, &b.p);
    let notes = &b.notes;
    let st_ref = b.st.state();
    let allow = st_ref.as_ref().and_then(|x| x.allow);
    let complete = b.complete();
    let (hold, remove, replace) = b.verdict();
    // A plan cut short has no verdict: what was not compared could change it.
    let would_hold = complete.then_some(hold);
    let covers = would_hold.map(|h| h && allow.is_some_and(|a| a.covers(remove, replace)));
    // Not compared: cut by --max or the entry cap (counted), or past the depth cap (counted and
    // listed as problems, so nothing is passed over in silence).
    let cut_words = ["time_limit", "entry_cap"];
    let not_compared = p.problems.iter().filter(|(rel, _)| notes.get(rel).is_some_and(|n| cut_words.contains(n) || *n == "depth_cap")).count();
    let problems: Vec<J> = p
        .problems
        .iter()
        .filter(|(rel, _)| !notes.get(rel).is_some_and(|n| cut_words.contains(n)))
        .map(|(rel, why)| {
            let mut x = reason_code(why);
            if let Some(n) = notes.get(rel)
                && matches!(x.why, "unreadable_folder" | "unreadable_backup_folder")
            {
                x.cause = Some(n);
            }
            let mut o = obj! { "path" => rel.as_str(), "why" => x.why, "cause" => x.cause };
            if x.why == "not_unicode" {
                o.set("lossy", true);
            }
            o
        })
        .collect();
    // Ready, bound and saved; or why not. A plan that is not complete is never bound (its rows
    // are not the whole run).
    let mut words = not_ready_words(&b);
    let mut saved: Option<(String, i64)> = None;
    let mut not_saved: Option<Failure> = None;
    if words.is_empty() {
        match bind(&b) {
            Err(f) => return Outcome::fail(f),
            Ok(bound) if bound.unreadable => words.push("unreadable_row"),
            Ok(bound) => match save_plan(&b, &bound, s) {
                Ok(x) => saved = Some(x),
                Err(f) => not_saved = Some(f),
            },
        }
    }
    let (items, temps, leftovers) = plan_items(p);
    let counts = obj! {
        "new_files" => p.new_files,
        "changed_files" => p.changed_files,
        "bytes_to_copy" => p.copy_bytes,
        "removed_files" => p.removed_files,
        "removed_folders" => p.removed_dirs,
        "new_folders" => p.new_dirs,
        "renamed" => p.renames,
        "temps_set_aside" => temps,
        "leftovers" => leftovers,
        "source_files" => p.source_files,
        "source_bytes" => p.source_bytes,
        "backup_files" => p.dest_files,
        "skipped" => (p.skipped.len() + b.spared.len()).saturating_sub(b.encrypted.len()),
        "not_for_command_line" => b.encrypted.len(),
        "problems" => problems.len(),
        "not_compared_folders" => not_compared,
        "too_deep_folders" => b.budget.deep(),
    };
    let mut summary = plan_summary(job, p, would_hold, b.free, complete, problems.len() as u64);
    if !b.encrypted.is_empty() {
        summary.push_str(&format!(" {} Windows keeps encrypted {} left for VibeBackup's own run to copy.", files_word(b.encrypted.len() as u64), if b.encrypted.len() == 1 { "is" } else { "are" }));
    }
    match &saved {
        Some((id, _)) => summary.push_str(&format!(" Ready: run {id} carries it out.")),
        None if !words.is_empty() && complete && !p.is_empty() => summary.push_str(" It is not ready to run from the command line (not_ready says why)."),
        None => {}
    }
    let (problems, problems_total, cut_problems) = capped(problems, LIST_SHOWN);
    let left_for_tray: std::collections::HashSet<&String> = b.encrypted.iter().collect();
    let (skipped, skipped_total, cut_skipped) = capped(p.skipped.iter().filter(|x| !left_for_tray.contains(x)).chain(&b.spared).map(|x| J::from(x.as_str())).collect(), LIST_SHOWN);
    let (tray, tray_total, cut_tray) = capped(b.encrypted.iter().map(|x| J::from(x.as_str())).collect(), LIST_SHOWN);
    let mut result = J::result(
        summary,
        vec![
            ("plan_id", J::from(saved.as_ref().map(|(id, _)| id.clone()))),
            ("expires", saved.as_ref().map_or(J::Null, |(_, e)| rfc(*e))),
            ("ready", J::from(saved.is_some())),
            ("not_ready", J::Arr(words.iter().map(|w| J::from(*w)).collect())),
            ("job", job_ref(job)),
            ("job_state", J::from(b.job_state)),
            ("paused", J::from(st_ref.as_ref().map(|x| x.paused))),
            ("running", J::Null),
            ("running_state", J::from("not_told")),
            ("source", obj! { "path" => J::from(b.src_c.shown().to_string_lossy().into_owned()), "on_share" => on_share(&job.source) }),
            (
                "destination",
                obj! {
                    "path" => J::from(b.dst_c.shown().to_string_lossy().into_owned()),
                    "on_share" => on_share(&job.dest),
                    "volume_serial" => b.serial.map(|v| format!("{:04X}-{:04X}", v >> 16, v & 0xFFFF)),
                    "free_bytes" => b.free,
                    "marker" => obj! { "created" => rfc(b.marker.created), "adopted" => b.marker.adopted },
                },
            ),
            ("complete", J::from(complete)),
            ("up_to_date", J::from(complete && p.is_empty())),
            ("counts", counts),
            (
                "safety",
                obj! {
                    "max_files" => job.safety.max_files,
                    "max_percent" => job.safety.max_percent,
                    "would_hold" => would_hold,
                    "would_remove" => remove,
                    "would_replace" => replace,
                    "run_anyway_pending" => allow.is_some(),
                    "run_anyway_covers" => covers,
                    "command_line_stop" => complete.then(|| command_line_stop(&b).is_some()),
                    "command_line_reason" => complete.then(|| command_line_stop(&b)).flatten(),
                },
            ),
            ("space", obj! { "free_bytes" => b.free, "bytes_to_copy" => p.copy_bytes, "fits" => b.free.map(|f| p.copy_bytes <= f) }),
        ],
    );
    core::put_list(&mut result, call.parsed(), "items", items);
    let more = matches!(result.get("more"), Some(J::Bool(true))) || cut_problems || cut_skipped || cut_tray;
    result.set("not_for_command_line", J::Arr(tray));
    result.set("not_for_command_line_total", tray_total);
    result.set("problems", J::Arr(problems));
    result.set("problems_total", problems_total);
    result.set("skipped", J::Arr(skipped));
    result.set("skipped_total", skipped_total);
    result.set("more", more);
    result.set("elapsed_ms", t0.elapsed().as_millis() as u64);
    // A ready plan that could not be saved has no id: said as an error beside the result (L1 of
    // the earlier writer rounds: never `ready` without an id).
    if let Some(f) = not_saved {
        return Outcome { result: Some(result), error: Some(f) };
    }
    partial(
        result,
        b.budget.short(),
        &[
            ("time_limit", "The time limit (--max) came before both folders were compared: the counts cover what was compared, the rest was not."),
            ("entry_cap", "There were more entries in the two folders than the command line lists in one go: the counts cover what was compared, the rest was not."),
            ("depth_cap", "Some folders lie deeper than the command line walks: they were not compared, and the counts leave them out."),
        ],
        (b.budget.deep() > 0).then(|| format!("{} folders", b.budget.deep())),
    )
}

// ---------- plans: saved under an id, bound row for row ----------

/// A plan as `plan` saved it in VibeBackup's own plans folder. Nothing in it is trusted by `run`:
/// the job is read from jobs.json again and must still be this one, the plan is made again and
/// must be this one row for row (`digest`), every rule is judged again, and both folders must be
/// the same folders on the same volume. It gives run nothing else.
#[derive(Serialize, Deserialize)]
struct PlanFile {
    app: String,
    format: u32,
    /// The build that made it: a plan of another build is not run (its rows' words may differ).
    version: String,
    id: String,
    made_ms: i64,
    job: Job,
    /// Each folder's identity as the plan saw it (volume serial and file id, hex), and the
    /// destination's volume serial (F20).
    source: Option<String>,
    dest: Option<String>,
    dest_serial: Option<u32>,
    rows_total: u64,
    /// SHA-256 (hex) over the plan's header line and every row's line (`bind`).
    digest: String,
    /// The rows' lines (at most `ROWS_SAVED`), for run's list of rows that differ.
    rows: Vec<String>,
}

const PLAN_FORMAT: u32 = 1;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn ident_text(id: Option<FileId>) -> Option<String> {
    id.map(|(v, f)| format!("{v:016x}-{}", hex(&f)))
}

/// `<ms since 1970, 15 digits>-<process id, 5 digits>`: digits and one dash (checked before an id
/// goes near the file system). Plans and restore records alike.
fn is_plan_id(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 21 && b[15] == b'-' && b.iter().enumerate().all(|(i, c)| i == 15 || c.is_ascii_digit())
}

fn plan_time(id: &str) -> Option<i64> {
    id.get(..15)?.parse().ok()
}

/// A plan id's own file, mark or lock (`<id>.json`, `<id>.applied`, `<id>.lock`), or a restore's
/// record (`<id>.restore`): its id.
fn plan_file_id(name: &str) -> Option<&str> {
    [".json", ".applied", ".lock", ".restore"].iter().find_map(|x| name.strip_suffix(x)).filter(|id| is_plan_id(id))
}

/// SHA-256 by BCrypt (no crate): the plan's digest, and a restore's check.
struct Digest(windows_sys::Win32::Security::Cryptography::BCRYPT_HASH_HANDLE);

impl Digest {
    fn new() -> Option<Digest> {
        use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash};
        let mut h = std::ptr::null_mut();
        // SAFETY: an out pointer for the handle; BCrypt allocates the hash object itself.
        let st = unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0) };
        (st >= 0 && !h.is_null()).then_some(Digest(h))
    }

    fn add(&mut self, data: &[u8]) -> bool {
        use windows_sys::Win32::Security::Cryptography::BCryptHashData;
        data.chunks(1 << 20).all(|c| {
            // SAFETY: a live hash handle and a buffer of the length given.
            unsafe { BCryptHashData(self.0, c.as_ptr(), c.len() as u32, 0) >= 0 }
        })
    }

    fn hex(self) -> Option<String> {
        use windows_sys::Win32::Security::Cryptography::BCryptFinishHash;
        let mut out = [0u8; 32];
        // SAFETY: a live hash handle and a 32-byte buffer, SHA-256's size.
        let ok = unsafe { BCryptFinishHash(self.0, out.as_mut_ptr(), 32, 0) } >= 0;
        ok.then(|| hex(&out))
    }
}

impl Drop for Digest {
    fn drop(&mut self) {
        // SAFETY: the handle made in `new`, destroyed once.
        unsafe { windows_sys::Win32::Security::Cryptography::BCryptDestroyHash(self.0) };
    }
}

/// One entry of a job's folder as a plan binds it, looked at as itself (`open_look`: attributes
/// only, nothing followed, read or recalled), through the folder above it reopened from the saved
/// folder step by step (`reopen`: a link on the way is refused). A file by its kind, size,
/// modified time and file id; a folder by its kind and id only (NTFS updates a folder's time late,
/// and the engine never judges a folder by its time); a link by its kind. Ok(None): not there (nor
/// the folder it would be in). Err: the code of why it could not be looked at (`changed` when the
/// saved folder itself is not the one first opened any more).
fn ent_at(root: &Checked, id: Option<FileId>, rel: &str) -> Result<Option<serde_json::Value>, &'static str> {
    let parts: Vec<Vec<u16>> = rel.split('\\').map(wide).collect();
    let Some((name, above)) = parts.split_last() else { return Err("bad_name") };
    let folder = match reopen(root, id, above) {
        Again::Here(h) => h,
        Again::Changed => return Err("changed"),
        // A folder above it missing, or a file in its place (a step of this run removes that file
        // first): the entry is not there.
        Again::Failed("not_found" | "folder_missing" | "not_a_folder", _) => return Ok(None),
        Again::Failed(w, _) => return Err(w),
    };
    let h = match open_look(&folder, name) {
        Ok(h) => h,
        Err(e) if missing(&e) => return Ok(None),
        Err(e) => return Err(os_code(&e)),
    };
    drop(folder);
    ent_value(&h).map(Some).ok_or("other")
}

/// What an entry opened as itself is, as a plan binds it (`ent_at`).
fn ent_value(h: &H) -> Option<serde_json::Value> {
    let (attrs, tag) = h.attributes()?;
    if attrs & ATTR_REPARSE != 0 && tag & SURROGATE != 0 {
        return Some(serde_json::json!(["link"]));
    }
    let id = h.id().map_or_else(|| "?".to_string(), |(v, f)| format!("{v:016x}-{}", hex(&f)));
    if attrs & ATTR_DIRECTORY != 0 {
        return Some(serde_json::json!(["folder", id]));
    }
    let (size, mtime) = h.size_and_time()?;
    let kind = if attrs & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN | ATTR_OFFLINE) != 0 { "online_only" } else { "file" };
    Some(serde_json::json!([kind, size, mtime, id]))
}

fn op_word(o: &Op) -> &'static str {
    match o {
        Op::Remove { .. } => "remove",
        Op::Leftover { .. } => "remove_leftover",
        Op::Copy { .. } => "copy",
        Op::Rename { .. } => "rename",
        Op::CleanTemp { .. } => "set_aside_temp",
        Op::MkDir { .. } => "make_folder",
    }
}

/// A step's path (a rename's new name), the path it binds in the source and the one it binds in
/// the backup. A new folder binds only the source's (in the backup it is made, nothing there is
/// lost, and a removal in the way may have gone first); a temp or leftover only the backup's.
fn op_paths(o: &Op) -> (&str, Option<&str>, Option<&str>) {
    match o {
        Op::CleanTemp { rel } | Op::Leftover { rel, .. } => (rel, None, Some(rel)),
        Op::Rename { from, to } => (to, Some(to), Some(from)),
        Op::MkDir { rel } => (rel, Some(rel), None),
        Op::Copy { rel, .. } | Op::Remove { rel, .. } => (rel, Some(rel), Some(rel)),
    }
}

/// A step's key among the plan's rows: its kind and its path (unique in a plan).
fn op_key(o: &Op) -> String {
    serde_json::json!([op_word(o), op_paths(o).0]).to_string()
}

/// A step as the plan binds it: its kind, path, a rename's old name, sizes and times, its change,
/// counts and flags, and both trees' entries there (`ent_at`, given). A JSON array: no name can
/// break it.
fn op_line(o: &Op, src: &serde_json::Value, dst: &serde_json::Value) -> String {
    let (path, _, _) = op_paths(o);
    let (from, size, mtime, change, files, bytes, conflict, dir) = match o {
        Op::CleanTemp { .. } | Op::MkDir { .. } => (None, 0, 0, None, 0, 0, false, false),
        Op::Rename { from, .. } => (Some(from.as_str()), 0, 0, None, 0, 0, false, false),
        Op::Copy { size, mtime, change, .. } => {
            let (c, f) = match change {
                Change::New => ("new", 0),
                Change::Changed => ("changed", 0),
                Change::ReplacesDir { files } => ("replaces_folder", *files),
            };
            (None, *size, *mtime, Some(c), f, 0, false, false)
        }
        Op::Remove { dir, files, bytes, mtime, conflict, .. } => (None, 0, *mtime, None, *files, *bytes, *conflict, *dir),
        Op::Leftover { bytes, mtime, .. } => (None, 0, *mtime, None, 1, *bytes, false, false),
    };
    serde_json::json!([op_word(o), path, from, size, mtime, change, files, bytes, conflict, dir, src, dst]).to_string()
}

/// A tree's entry for a step's line: the entry, null when not there, `["unknown", why]` when it
/// could not be looked at (never equal to what a plan saw).
fn ent_or_word(r: Result<Option<serde_json::Value>, &'static str>) -> serde_json::Value {
    match r {
        Ok(Some(v)) => v,
        Ok(None) => serde_json::Value::Null,
        Err(w) => serde_json::json!(["unknown", w]),
    }
}

/// The plan's own line: the job's mode and options, its counts, and every problem, skipped and
/// spared path (what a run leaves alone is bound too).
fn header_line(b: &Built) -> String {
    let p = &b.p;
    let mut problems: Vec<(String, String)> = p.problems.clone();
    problems.sort();
    let mut skipped = p.skipped.clone();
    skipped.sort();
    let mut spared = b.spared.clone();
    spared.sort();
    let mode = match b.job.mode {
        crate::plan::Mode::Mirror => "mirror",
        crate::plan::Mode::Copy => "copy",
    };
    serde_json::json!([mode, b.job.hour_tolerance, b.marker.adopted, p.source_files, p.source_bytes, p.dest_files, p.new_files, p.changed_files, p.copy_bytes, p.removed_files, p.removed_dirs, p.new_dirs, p.renames, problems, skipped, spared, p.ops.len()]).to_string()
}

/// What binds a plan: the digest of its header and all its rows, each row's key and line (in the
/// plan's order), and whether an entry a row binds could not be looked at.
struct Bound {
    digest: String,
    rows: Vec<(String, String)>,
    unreadable: bool,
    /// Each copy step's source entry as bound, by its path (the copy proves the file it reads is it).
    src_ents: HashMap<String, serde_json::Value>,
}

/// The plan bound (`Bound`): each step's entries looked at as themselves, both trees from their
/// saved folders by identity. A saved folder replaced meanwhile is `changed`.
fn bind(b: &Built) -> Result<Bound, Failure> {
    let unsaved = |d: &str| Failure::new("io", "The plan could not be bound, so it has no plan_id; nothing was changed.").with_detail(d.to_string());
    let mut d = Digest::new().ok_or_else(|| unsaved("SHA-256 is not available"))?;
    let mut ok = d.add(header_line(b).as_bytes()) && d.add(b"\n");
    let mut rows = Vec::with_capacity(b.p.ops.len());
    let mut unreadable = false;
    let mut src_ents = HashMap::new();
    for o in &b.p.ops {
        let (_, s_rel, d_rel) = op_paths(o);
        let mut look = |root: &Checked, id: Option<FileId>, rel: Option<&str>| -> Result<serde_json::Value, Failure> {
            match rel.map(|r| ent_at(root, id, r)) {
                None => Ok(serde_json::Value::Null),
                Some(Err("changed")) => Err(Failure::new("changed", "A folder of the job was replaced by another while it was compared, so no plan is given.").with_path(&b.job.dest)),
                Some(r) => {
                    unreadable |= r.is_err();
                    Ok(ent_or_word(r))
                }
            }
        };
        let s = look(&b.src_c, b.src_id, s_rel)?;
        let t = look(&b.dst_c, b.dst_id, d_rel)?;
        let line = op_line(o, &s, &t);
        ok &= d.add(line.as_bytes()) && d.add(b"\n");
        rows.push((op_key(o), line));
        if let Op::Copy { rel, .. } = o {
            src_ents.insert(rel.clone(), s);
        }
    }
    if !ok {
        return Err(unsaved("SHA-256 failed"));
    }
    Ok(Bound { digest: d.hex().ok_or_else(|| unsaved("SHA-256 failed"))?, rows, unreadable, src_ents })
}

/// VibeBackup's own plans folder, held as itself (`own_folder` on the data folder ITSELF, `plans`
/// as its part: no link from the data folder down). None: there is none yet (and `make` is false).
/// The restore records live there too.
fn plans_folder(s: &Services, make: bool) -> Result<Option<guard::OwnFolder>, Failure> {
    match guard::own_folder(&s.paths.local_data, &["plans"], make) {
        Ok(f) => Ok(Some(f)),
        Err(guard::WalkRefusal::Missing { .. }) if !make => Ok(None),
        Err(guard::WalkRefusal::Missing { .. }) => Err(Failure::new("io", "VibeBackup's plans folder could not be made, so nothing was done.").with_path(&s.paths.local_data.join("plans"))),
        Err(guard::WalkRefusal::Os(c)) => Err(Failure::new("io", "VibeBackup's plans folder could not be opened, so nothing was done.").with_detail(core::os_words(&std::io::Error::from_raw_os_error(c as i32))).with_path(&s.paths.local_data.join("plans"))),
        Err(w) => Err(Failure::refused("VibeBackup's plans folder is not a plain folder of its own on this PC, so nothing was done.", w.word()).with_path(&s.paths.local_data.join("plans"))),
    }
}

fn at_words(e: &AtError) -> String {
    match e {
        AtError::Io(e) => core::os_words(e),
        e => e.word().to_string(),
    }
}

/// Plans, their marks and locks and the restore records made more than `PLAN_DAYS` ago go (by the
/// time in their id; a lock still held stays), and a writer's temporary file a killed process left
/// (`~<12 hex>.tmp`) once a day old: through the folder held as itself (`OwnFolder::prune`, each
/// file judged by its own handle; a link, a folder or anything else is left alone).
fn prune_plans(plans: &guard::OwnFolder, now_ms: i64) {
    let cutoff = now_ms - PLAN_DAYS as i64 * 86_400_000;
    let old = |n: &OsStr| n.to_str().and_then(plan_file_id).and_then(plan_time).is_some_and(|ms| ms < cutoff);
    let _ = plans.prune(&old, Duration::ZERO);
    let temp = |n: &OsStr| n.to_str().is_some_and(|s| s.len() == 17 && s.starts_with('~') && s.ends_with(".tmp") && s[1..13].bytes().all(|b| b.is_ascii_hexdigit()));
    let _ = plans.prune(&temp, Duration::from_secs(86_400));
}

/// A ready plan saved: its id and when run stops taking it (unix seconds). Written new, never
/// replacing (`OwnFolder::write`: a temporary file by the held folder's handle, renamed by it).
fn save_plan(b: &Built, bound: &Bound, s: &Services) -> Result<(String, i64), Failure> {
    let unsaved = |d: String| Failure::new("io", "The plan could not be saved, so it has no plan_id; nothing was changed.").with_state("not_saved").with_detail(d);
    let plans = plans_folder(s, true).map_err(|f| unsaved(f.message.clone()))?.ok_or_else(|| unsaved("no plans folder".into()))?;
    let now = (s.now_ms)();
    prune_plans(&plans, now);
    let rows: Vec<String> = bound.rows.iter().take(ROWS_SAVED).map(|(_, l)| l.clone()).collect();
    let mut made = now;
    for _ in 0..50 {
        let id = format!("{:015}-{:05}", made.max(0), std::process::id() % 100_000);
        let pf = PlanFile {
            app: APP.name.to_string(),
            format: PLAN_FORMAT,
            version: crate::VERSION.to_string(),
            id: id.clone(),
            made_ms: made,
            job: b.job.clone(),
            source: ident_text(b.src_id),
            dest: ident_text(b.dst_id),
            dest_serial: b.serial,
            rows_total: bound.rows.len() as u64,
            digest: bound.digest.clone(),
            rows: rows.clone(),
        };
        let body = serde_json::to_vec(&pf).map_err(|e| unsaved(e.to_string()))?;
        match plans.write(&format!("{id}.json"), &body, false) {
            Ok(()) => return Ok((id, made / 1000 + PLAN_DAYS as i64 * 86_400)),
            Err(AtError::Exists) => made += 1,
            Err(e) => return Err(unsaved(at_words(&e))),
        }
    }
    Err(unsaved("no free plan id".into()))
}

fn no_plan(id: &str) -> Failure {
    Failure::new("not_found", "There is no plan with that id: it was never made ready, or it is more than 30 days old.").with_value(OsStr::new(id))
}

/// The plan file of `id`, read as itself through the held plans folder (capped), parsed and judged:
/// this app's, this build's, its own id, a job id of the app's shape. Anything else is damaged
/// (never run).
fn load_plan(plans: &guard::OwnFolder, id: &str, s: &Services) -> Result<PlanFile, Failure> {
    if plan_time(id).is_none_or(|ms| ms < (s.now_ms)() - PLAN_DAYS as i64 * 86_400_000) {
        return Err(no_plan(id));
    }
    let bytes = match plans.read_capped(&format!("{id}.json"), PLAN_CAP) {
        Ok(b) => b,
        Err(ReadRefusal::Missing) => return Err(no_plan(id)),
        Err(ReadRefusal::Io(e)) => return Err(Failure::new("io", "The plan could not be read, so nothing was backed up.").with_detail(core::os_words(&e))),
        Err(r) => return Err(Failure::refused("The plan file is not a regular file VibeBackup can read, so nothing was backed up.", r.word())),
    };
    let damaged = || Failure::refused("That plan is damaged, changed by hand or made by another VibeBackup build, so nothing was backed up; make a new plan.", "plan_damaged");
    let pf: PlanFile = serde_json::from_slice(&bytes).map_err(|_| damaged())?;
    let sound = pf.app == APP.name && pf.format == PLAN_FORMAT && pf.version == crate::VERSION && pf.id == id && crate::job::id_ok(&pf.job.id) && pf.digest.len() == 64 && pf.rows.len() as u64 <= pf.rows_total;
    if !sound {
        return Err(damaged());
    }
    Ok(pf)
}

/// A result cut short: `partial` with the state that cut it and that state's fixed sentence (the
/// result kept); a count beside it in `detail`.
fn partial(result: J, cut: Option<&'static str>, words: &[(&str, &'static str)], detail: Option<String>) -> Outcome<J> {
    let Some(w) = cut else { return Outcome::ok(result) };
    let sentence = words.iter().find(|(k, _)| *k == w).map_or("The command was cut short: what it found is kept, the rest was not looked at.", |(_, s)| *s);
    let mut f = Failure::new("partial", sentence).with_state(w);
    if let Some(d) = detail.filter(|_| w == "depth_cap") {
        f = f.with_detail(d);
    }
    Outcome { result: Some(result), error: Some(f) }
}

/// The free bytes for this account on the destination's volume, measured now (by the folder's
/// handle: the volume it is really on).
fn free_bytes(h: &H) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let p = h.final_path()?;
    let mut z = p;
    if z.last() != Some(&u16::from(b'\\')) {
        z.push(u16::from(b'\\'));
    }
    z.push(0);
    let mut free = 0u64;
    // SAFETY: a NUL-ended folder path (the handle's own final path) and an out-pointer.
    let ok = unsafe { GetDiskFreeSpaceExW(z.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } != 0;
    ok.then_some(free)
}

/// The plan's steps as items, the ones that take something away from the backup first; and how
/// many temps and leftovers it sets aside.
fn plan_items(p: &Plan) -> (Vec<J>, u64, u64) {
    let rank = |o: &Op| match o {
        Op::Remove { .. } | Op::Leftover { .. } => 0,
        Op::Copy { change: Change::Changed | Change::ReplacesDir { .. }, .. } => 1,
        Op::Rename { .. } => 2,
        Op::CleanTemp { .. } => 3,
        Op::Copy { .. } => 4,
        Op::MkDir { .. } => 5,
    };
    let mut ops: Vec<&Op> = p.ops.iter().collect();
    ops.sort_by_key(|o| rank(o));
    let (mut temps, mut leftovers) = (0, 0);
    let items = ops
        .into_iter()
        .map(|o| match o {
            Op::Remove { rel, dir, files, bytes, conflict, .. } => obj! { "op" => "remove", "path" => rel.as_str(), "folder" => *dir, "files" => *files, "bytes" => *bytes, "in_the_way" => *conflict },
            Op::Leftover { rel, bytes, .. } => {
                leftovers += 1;
                obj! { "op" => "remove_leftover", "path" => rel.as_str(), "bytes" => *bytes }
            }
            Op::Copy { rel, size, change, .. } => {
                let (word, files) = match change {
                    Change::New => ("new", None),
                    Change::Changed => ("changed", None),
                    Change::ReplacesDir { files } => ("replaces_folder", Some(*files)),
                };
                let mut x = obj! { "op" => "copy", "change" => word, "path" => rel.as_str(), "bytes" => *size };
                if let Some(f) = files {
                    x.set("files", f);
                }
                x
            }
            Op::Rename { from, to } => obj! { "op" => "rename", "from" => from.as_str(), "path" => to.as_str() },
            Op::CleanTemp { rel } => {
                temps += 1;
                obj! { "op" => "set_aside_temp", "path" => rel.as_str() }
            }
            Op::MkDir { rel } => obj! { "op" => "make_folder", "path" => rel.as_str() },
        })
        .collect();
    (items, temps, leftovers)
}

fn plan_summary(job: &Job, p: &Plan, hold: Option<bool>, free: Option<u64>, complete: bool, problems: u64) -> String {
    let name = named(job);
    let so_far = if complete { "" } else { " (so far: the walk was cut short)" };
    if complete && p.is_empty() {
        return format!("{name} is up to date: a run now would change nothing.");
    }
    let mut parts = Vec::new();
    let copy = p.files_to_copy();
    if copy > 0 {
        parts.push(format!("copy {} ({}: {} new, {} changed)", files_word(copy), crate::format::bytes(p.copy_bytes), count(p.new_files), count(p.changed_files)));
    }
    if p.removed_files > 0 {
        parts.push(format!("move {} the source no longer has to old versions", files_word(p.removed_files)));
    }
    if p.renames > 0 {
        parts.push(format!("rename {}", count(p.renames)));
    }
    if p.new_dirs > 0 && copy == 0 {
        parts.push(format!("make {} folder{}", count(p.new_dirs), if p.new_dirs == 1 { "" } else { "s" }));
    }
    let what = match parts.as_slice() {
        [] => "only tidy up its own leftovers".to_string(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let mut t = format!("{name}: a run now would {what}{so_far}.");
    // A plan cut short gives no verdict: what was not compared could change it.
    match hold {
        Some(true) => t.push_str(" The safety limit would stop it before it changes anything."),
        Some(false) => t.push_str(" The safety limit would not stop it."),
        None => {}
    }
    if let Some(f) = free {
        t.push_str(&format!(" {} free on the backup's drive.", crate::format::bytes(f)));
    }
    if problems > 0 {
        t.push_str(&format!(" {} could not be compared or backed up.", if problems == 1 { "1 thing".to_string() } else { format!("{} things", count(problems)) }));
    }
    t
}

// ---------- history ----------

fn history_cmd(text: &str, run: Option<&str>, s: &Services, call: &Call) -> Outcome<J> {
    let (job, _) = match pick(text, s) {
        Ok(x) => x,
        Err(f) => return Outcome::fail(f),
    };
    let dir = s.data_dir(&job.id);
    // A dead command's pending record is settled first (F22), by what is on the disk now.
    let settled = settle_orphans(s, None) + settle_restores(s);
    let h = read_history(&job, s);
    let unfinished = unfinished_lists(&dir, &h, s);
    let name = named(&job);
    match run {
        None => {
            let (applies, restores) = match own_records(&job, s) {
                Ok(x) => x,
                Err(f) => return Outcome::fail(f),
            };
            let rows: Vec<J> = h.runs.iter().rev().map(record_json).collect();
            let summary = match h.runs.last() {
                _ if h.file == "unreadable" => format!("{name}: its history could not be read."),
                None => format!("{name} has no runs on record yet."),
                Some(r) => {
                    let (code, _) = message_code(r);
                    format!("{name} has {} on record; the last started {} and {}.", if h.runs.len() == 1 { "1 run".to_string() } else { format!("{} runs", count(h.runs.len() as u64)) }, crate::format::stamp(&*s.zone, r.start), last_words(r, code))
                }
            };
            let mut result = J::result(summary, vec![("job", job_ref(&job)), ("running", J::Null), ("running_state", J::from("not_told")), ("history_file", J::from(h.file))]);
            core::put_list(&mut result, call.parsed(), "runs", rows);
            let (un, un_total, un_cut) = capped(unfinished.into_iter().map(J::from).collect(), 20);
            let more = matches!(result.get("more"), Some(J::Bool(true))) || un_cut;
            result.set("unfinished", J::Arr(un));
            result.set("unfinished_total", un_total);
            result.set("torn_lines", h.torn);
            let (ap, ap_total, ap_cut) = capped(applies, 20);
            let (rs, rs_total, rs_cut) = capped(restores, 20);
            result.set("applies", J::Arr(ap));
            result.set("applies_total", ap_total);
            result.set("restores", J::Arr(rs));
            result.set("restores_total", rs_total);
            result.set("settled", settled as u64);
            result.set("more", more || ap_cut || rs_cut);
            Outcome::ok(result)
        }
        Some(id) => {
            let rec = h.runs.iter().rev().find(|r| r.id == id);
            let (list_word, files, files_total, cut) = read_list(&dir, id, call, s);
            if rec.is_none() && list_word != "read" {
                return Outcome::fail(Failure::new("not_found", "This job has no run of that id on record.").with_state("no_such_run").with_value(OsStr::new(id)));
            }
            let summary = match rec {
                Some(r) => {
                    let (code, _) = message_code(r);
                    format!("{name}: the run of {} {}.", crate::format::stamp(&*s.zone, r.start), last_words(r, code))
                }
                None => format!("{name}: the run {id} left a file list but no record: it was cut short, or it is going now."),
            };
            let failures: Vec<J> = rec.map(|r| r.failures.iter().map(|f| reason_json(&f.path, &f.reason)).collect()).unwrap_or_default();
            let (failures, _, _) = capped(failures, LIST_SHOWN);
            let mut result = J::result(summary, vec![("job", job_ref(&job)), ("running", J::Null), ("running_state", J::from("not_told")), ("run", rec.map_or(J::Null, record_json)), ("file_list", J::from(list_word))]);
            // The list was cut while it was read (at --limit, failures first): its shape is
            // put_list's, its total the lines counted.
            let more = files_total > files.len() as u64;
            result.set("files", J::Arr(files));
            result.set("files_total", files_total);
            result.set("more", more);
            result.set("failures", J::Arr(failures));
            result.set("failures_total", rec.map_or(0, |r| r.failed));
            partial(
                result,
                cut,
                &[
                    ("time_limit", "The time limit came before the run's file list was read whole: the lines read so far are kept."),
                    ("entry_cap", "The run's file list is larger than the command line reads: the lines read so far are kept."),
                ],
                None,
            )
        }
    }
}

/// How a run ended, in words for a summary (no file name, no engine sentence).
fn last_words(r: &Record, code: &str) -> String {
    match r.result {
        RunResult::Ok => format!("backed up fine ({} copied)", count(r.copied)),
        RunResult::Warnings => format!("backed up, but {} could not be copied", files_word(r.failed)),
        RunResult::Failed => format!("failed ({})", code.replace('_', " ")),
        RunResult::Held => format!("was stopped by the safety limit before changing anything (it would have removed {} and replaced {})", count(r.would_remove), count(r.would_replace)),
        RunResult::Cancelled => "was cancelled".into(),
    }
}

/// Runs with a file list and no record (newest first): cut short, or going now.
fn unfinished_lists(dir: &Path, h: &History, s: &Services) -> Vec<String> {
    let Ok(c) = guard::check_path(&dir.join("runs"), &s.cwd, s) else { return Vec::new() };
    let Ok(folder) = open_folder(&c) else { return Vec::new() };
    let Ok(entries) = list_dir(&folder, 100_000) else { return Vec::new() };
    let known: std::collections::HashSet<&str> = h.runs.iter().map(|r| r.id.as_str()).collect();
    let mut v: Vec<String> = entries
        .iter()
        .filter(|e| !e.dir() && !e.link())
        .filter_map(|e| String::from_utf16(&e.name).ok())
        .filter_map(|n| n.strip_suffix(".tsv").map(str::to_string))
        .filter(|id| crate::time::parse_run_id(id).is_some() && !known.contains(id.as_str()))
        .collect();
    v.sort();
    v.reverse();
    v
}

/// A tsv note as a code word.
fn note_code(kind: crate::history::Kind, note: &str) -> Option<&'static str> {
    use crate::history::Kind as K;
    if note.is_empty() {
        return None;
    }
    Some(match (kind, note) {
        (K::Removed, "folder") => "folder",
        (K::Removed, "an unfinished copy left by an older VibeBackup") => "old_leftover",
        (K::Skipped, "link or online-only") => "link_or_online_only",
        (K::Skipped, n) if n == crate::run::KEPT_NOTE => "kept",
        (K::Skipped, "changed in the backup since the compare; looked at again at the next run") => "changed_since_compare",
        (K::Skipped, "back in the source since the compare; left in the backup") => "back_in_source",
        _ => "other",
    })
}

fn kind_of_word(w: &str) -> Option<crate::history::Kind> {
    use crate::history::Kind as K;
    Some(match w {
        "new" => K::New,
        "changed" => K::Changed,
        "removed" => K::Removed,
        "renamed" => K::Renamed,
        "failed" => K::Failed,
        "skipped" => K::Skipped,
        _ => return None,
    })
}

/// One line of a run's file list (`history::ListWriter`'s form: kind, path, bytes, note) as an
/// item.
fn list_line(line: &str) -> Option<(bool, J)> {
    use crate::history::Kind as K;
    let mut p = line.splitn(4, '\t');
    let kind = kind_of_word(p.next()?)?;
    let path = p.next()?;
    let bytes: u64 = p.next()?.parse().ok()?;
    let note = p.next().unwrap_or("").trim_end_matches('\r');
    let mut o = obj! { "change" => kind.word(), "path" => path, "bytes" => bytes };
    match kind {
        K::Renamed => o.set("from", note),
        K::Failed => {
            let r = reason_code(note);
            o.set("why", r.why);
            o.set("step", r.step);
            o.set("cause", r.cause);
        }
        _ => o.set("note", note_code(kind, note)),
    }
    Some((kind == K::Failed, o))
}

/// A run's file list, streamed through the guard (a regular file of the app's own, never a link),
/// failures first as the window shows them; at most `--limit` of each kept while reading, all
/// counted. The word for the file, the items (failures first), and what cut the read short.
fn read_list(dir: &Path, id: &str, call: &Call, s: &Services) -> (&'static str, Vec<J>, u64, Option<&'static str>) {
    use std::io::Read as _;
    let limit = call.parsed().number("--limit").unwrap_or(50) as usize;
    let Ok(c) = guard::check_path(&crate::history::list_file(dir, id), &s.cwd, s) else { return ("unreadable", Vec::new(), 0, None) };
    let file = match guard::open_input(&c) {
        Ok(f) => f,
        Err(ReadRefusal::Missing) => return ("missing", Vec::new(), 0, None),
        Err(_) => return ("unreadable", Vec::new(), 0, None),
    };
    let deadline = Instant::now() + s.max_override.unwrap_or(READ_DEADLINE);
    let (mut failed, mut rest): (Vec<J>, Vec<J>) = (Vec::new(), Vec::new());
    let (mut n_failed, mut n_rest) = (0usize, 0usize);
    let mut cut = None;
    let mut reader = std::io::BufReader::new(file.take(LIST_CAP + 1));
    let mut buf: Vec<u8> = Vec::new();
    let mut read = 0u64;
    let mut take = |line: &[u8]| {
        if line.len() > LINE_CAP {
            return;
        }
        if let Some((is_failed, item)) = list_line(&String::from_utf8_lossy(line)) {
            if is_failed {
                n_failed += 1;
                if failed.len() < limit {
                    failed.push(item);
                }
            } else {
                n_rest += 1;
                if rest.len() < limit {
                    rest.push(item);
                }
            }
        }
    };
    loop {
        if Instant::now() >= deadline {
            cut = Some("time_limit");
            break;
        }
        buf.clear();
        let got = match std::io::BufRead::read_until(&mut (&mut reader).take(LINE_CAP as u64 + 2), b'\n', &mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        read += got as u64;
        if read > LIST_CAP {
            cut = Some("entry_cap");
            break;
        }
        if buf.last() != Some(&b'\n') && got > LINE_CAP {
            // A line longer than any the engine writes: skip to its end.
            let mut skip = Vec::new();
            let _ = std::io::BufRead::read_until(&mut reader, b'\n', &mut skip);
            read += skip.len() as u64;
            continue;
        }
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        take(line);
    }
    let total = n_failed + n_rest;
    let mut items = failed;
    items.extend(rest);
    items.truncate(limit);
    ("read", items, total as u64, cut)
}

// ---------- versions ----------

/// One file's versions found in the store.
struct Hit {
    rel: String,
    lossy: bool,
    /// (run id, bytes, modified ticks), newest run first.
    versions: Vec<(String, u64, u64)>,
}

/// The refusal for a store (`.vibebackup`, `versions`) that is a link.
fn linked_store_failure(job: &Job) -> Failure {
    Failure::refused("The backup's own folder (.vibebackup) or its marker is a link, which the command line never follows, so nothing was read.", "linked_store").with_path(&job.dest)
}

fn changed_failure(job: &Job) -> Failure {
    Failure::new("changed", "A folder of the job was replaced by another while it was read, so no list is given.").with_path(&job.dest)
}

fn versions_cmd(text: &str, find: Option<&str>, max: Duration, s: &Services, call: &Call) -> Outcome<J> {
    let t0 = Instant::now();
    let (job, jobs) = match pick(text, s) {
        Ok(x) => x,
        Err(f) => return Outcome::fail(f),
    };
    let places = saved(&jobs, s);
    let dst_c = match saved_path(&job.dest, &places, s) {
        Ok(c) => c,
        Err(w) => return Outcome::fail(path_refused("destination", w, &job.dest)),
    };
    // Proven this job's by its marker; its identity kept, its handle closed at once.
    let id = match open_destination(&job, &dst_c) {
        Ok((dh, _)) => dh.id(),
        Err(f) => return Outcome::fail(f),
    };
    let budget = Budget::new(s.max_override.unwrap_or(max), s.entry_cap);
    let q = find.map(|f| fold(f.trim())).unwrap_or_default();
    let mut tally = Tally::default();
    let mut hits: HashMap<String, Hit> = HashMap::new();
    let mut runs_found = 0u64;
    let store = [wide(crate::plan::STORE_DIR), wide("versions")];
    // The folder of old versions, listed once, its handle closed right after.
    let runs: Vec<(String, Vec<u16>)> = match reopen(&dst_c, id, &store) {
        Again::Here(vh) => match list_dir(&vh, budget.room()) {
            Ok(entries) => {
                budget.add(entries.len());
                let mut v: Vec<(String, Vec<u16>)> = entries
                    .into_iter()
                    .filter(|e| e.dir() && !e.link())
                    .filter_map(|e| String::from_utf16(&e.name).ok().filter(|n| crate::time::parse_run_id(n).is_some()).map(|n| (n, e.name)))
                    .collect();
                v.sort();
                v
            }
            Err(e) => return Outcome::fail(Failure::refused("The backup's old versions could not be read.", "unreadable").with_path(&crate::versions::store(&job.dest)).with_detail(core::os_words(&e))),
        },
        Again::Changed => return Outcome::fail(changed_failure(&job)),
        Again::Failed("link_appeared", _) => return Outcome::fail(linked_store_failure(&job)),
        // No old versions yet: the store has no `versions` folder.
        Again::Failed("not_found" | "folder_missing", _) => Vec::new(),
        Again::Failed(_, e) => return Outcome::fail(Failure::refused("The backup's old versions could not be read.", "unreadable").with_path(&crate::versions::store(&job.dest)).with_detail(core::os_words(&e))),
    };
    runs_found += runs.len() as u64;
    for (run, name) in runs.iter().rev() {
        if budget.stop().is_some() {
            break;
        }
        let base = [store[0].clone(), store[1].clone(), name.clone()];
        if walk_run(&dst_c, id, &base, run, &q, &budget, &mut hits, &mut tally) {
            return Outcome::fail(changed_failure(&job));
        }
    }
    let mut list: Vec<Hit> = hits.into_values().collect();
    list.sort_by(|a, b| b.versions[0].0.cmp(&a.versions[0].0).then_with(|| a.rel.cmp(&b.rel)));
    let all_versions: u64 = list.iter().map(|h| h.versions.len() as u64).sum();
    let newest = list.first().map(|h| h.versions[0].0.clone());
    let zone = &*s.zone;
    let rows: Vec<J> = list
        .iter()
        .map(|h| {
            let (vs, total, _) = capped(h.versions.iter().map(|(run, bytes, mtime)| obj! { "run" => run.as_str(), "set_aside" => run_time(run, zone), "bytes" => *bytes, "modified" => rfc_ticks(*mtime) }).collect(), VERSIONS_SHOWN);
            let mut o = obj! { "path" => h.rel.as_str() };
            if h.lossy {
                o.set("lossy", true);
            }
            o.set("versions", J::Arr(vs));
            o.set("versions_total", total);
            o
        })
        .collect();
    let short = budget.short();
    let name = named(&job);
    let summary = match (&newest, list.len()) {
        (_, 0) if find.is_some() => format!("{name}: no old version in the backup has a name that holds that text."),
        (_, 0) => format!("{name}: the backup holds no old versions."),
        (Some(n), k) => format!(
            "{name}: {} {} old versions in the backup ({} versions), the newest set aside {}.",
            files_word(k as u64),
            match (find.is_some(), k == 1) {
                (true, true) => "with that text in its name has",
                (true, false) => "with that text in their names have",
                (false, true) => "has",
                (false, false) => "have",
            },
            count(all_versions),
            crate::time::parse_run_id(n).map(|l| format!("{:04}-{:02}-{:02} {:02}:{:02}", l.year, l.month, l.day, l.hour, l.minute)).unwrap_or_default()
        ),
        (None, _) => String::new(),
    };
    let mut result = J::result(
        summary,
        vec![
            ("job", job_ref(&job)),
            ("destination", obj! { "path" => J::from(dst_c.shown().to_string_lossy().into_owned()), "on_share" => on_share(&job.dest) }),
            ("find", J::from(find.map(str::to_string))),
            ("complete", J::from(short.is_none() && tally.unread == 0)),
        ],
    );
    core::put_list(&mut result, call.parsed(), "hits", rows);
    for (k, v) in [("runs", runs_found), ("versions_total", all_versions), ("unread", tally.unread), ("links_skipped", tally.links), ("online_only_folders", tally.online), ("too_deep_folders", budget.deep())] {
        result.set(k, v);
    }
    result.set("elapsed_ms", t0.elapsed().as_millis() as u64);
    partial(
        result,
        short,
        &[
            ("time_limit", "The time limit (--max) came before the old versions were all looked at: what was found is kept, the rest was not looked at."),
            ("entry_cap", "There were more entries among the old versions than the command line lists in one go: what was found is kept."),
            ("depth_cap", "Some folders of old versions lie deeper than the command line walks: they were not looked at."),
        ],
        (budget.deep() > 0).then(|| format!("{} folders", budget.deep())),
    )
}

#[derive(Default)]
struct Tally {
    unread: u64,
    links: u64,
    online: u64,
}

/// One run's folder of old versions, walked as `versions::look` walks it (links and the engine's
/// temps left out, names matched case-blind against `q`, empty: all), by NAMES: each folder is
/// reopened from the destination for its one listing (`reopen`: the root's identity checked, every
/// step as itself, a link never followed) and closed right after, so no handle is held between
/// listings. True when the destination changed under the walk.
#[allow(clippy::too_many_arguments)]
fn walk_run(dst: &Checked, id: Option<FileId>, base: &[Vec<u16>], run: &str, q: &str, budget: &Budget, hits: &mut HashMap<String, Hit>, tally: &mut Tally) -> bool {
    let bs = u16::from(b'\\');
    // Each folder to list: its names below the run's folder.
    let mut stack: Vec<Vec<Vec<u16>>> = vec![Vec::new()];
    while let Some(below) = stack.pop() {
        if budget.stop().is_some() {
            return false;
        }
        if below.len() > DEPTH_CAP {
            budget.too_deep();
            continue;
        }
        let parts: Vec<Vec<u16>> = base.iter().chain(&below).cloned().collect();
        let entries = match reopen(dst, id, &parts) {
            Again::Here(h) => match list_dir(&h, budget.room()) {
                Ok(v) => v,
                Err(_) => {
                    tally.unread += 1;
                    continue;
                }
            },
            Again::Changed => return true,
            Again::Failed("link_appeared", _) => {
                tally.links += 1;
                continue;
            }
            Again::Failed(..) => {
                tally.unread += 1;
                continue;
            }
        };
        budget.add(entries.len());
        let rel: Vec<u16> = below.join(&bs);
        for e in entries {
            if e.link() {
                tally.links += 1;
                continue;
            }
            if e.dir() {
                if online_only(e.attrs) {
                    tally.online += 1;
                } else {
                    let mut next = below.clone();
                    next.push(e.name);
                    stack.push(next);
                }
                continue;
            }
            let child: Vec<u16> = if rel.is_empty() { e.name.clone() } else { [rel.clone(), vec![bs], e.name.clone()].concat() };
            let (name, lossy_name) = match String::from_utf16(&e.name) {
                Ok(n) => (n, false),
                Err(_) => (String::from_utf16_lossy(&e.name), true),
            };
            if crate::plan::is_any_temp(&name) || (!q.is_empty() && !fold(&name).contains(q)) {
                continue;
            }
            let (rel_s, lossy_rel) = match String::from_utf16(&child) {
                Ok(r) => (r, false),
                Err(_) => (String::from_utf16_lossy(&child), true),
            };
            // Grouped as the window groups them: by the path, letter case ignored (and, for a name
            // that is not valid Unicode, by its exact units).
            let key = if lossy_rel { format!("{}\u{0}{:?}", fold(&rel_s), child) } else { fold(&rel_s) };
            hits.entry(key).or_insert_with(|| Hit { rel: rel_s, lossy: lossy_rel || lossy_name, versions: Vec::new() }).versions.push((run.to_string(), e.size, e.mtime));
        }
    }
    false
}

// ---------- a run's file operations by handle (`run::StepOps`, the engine's hook) ----------

/// Why a step was not done because something in its way is a link or a file where a folder should
/// be (the run's file list; `reason_code` gives it as `link_in_way`). Nothing is written through it.
const LINK_IN_WAY: &str = "a link or a file is in the way; nothing was written through it";
/// Why a copy was not made: the source file is not the one the plan saw (its id, size or time).
const CHANGED_SINCE_PLAN: &str = "changed since the plan; left as it is";
/// Why a copy was not made: Windows keeps the file encrypted (EFS); only the tray's own run copies
/// it so that it stays encrypted in the backup.
const ENCRYPTED: &str = "encrypted by Windows; VibeBackup's own run copies it";
/// Why a step counts as failed after it was done: the old copy is not where it was moved.
const NOT_KEPT: &str = "the old copy is not where it was moved; left as it is";

const GENERIC_READ_: u32 = 0x8000_0000;
const GENERIC_WRITE_: u32 = 0x4000_0000;
const DELETE_: u32 = 0x0001_0000;
const FILE_WRITE_ATTRIBUTES_: u32 = 0x0100;
const ATTR_READONLY: u32 = 0x1;
const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;
const ATTR_ARCHIVE: u32 = 0x20;
const ATTR_NOT_INDEXED: u32 = 0x2000;
const ATTR_ENCRYPTED: u32 = 0x4000;

fn in_way() -> std::io::Error {
    std::io::Error::other(LINK_IN_WAY)
}

/// `name` opened or made relative to the folder `root` (`NtCreateFile` with `RootDirectory`, the
/// name taken exactly as given: no Win32 renaming of a trailing dot or space), with `access`,
/// `share`, `disposition` and `options`; and whether it was made.
fn nt_rel(root: HANDLE, name: &[u16], access: u32, share: u32, disposition: u32, options: u32) -> std::io::Result<(H, bool)> {
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::NtCreateFile;
    use windows_sys::Win32::Foundation::{OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    if name.is_empty() || name.len() > 32_767 {
        return Err(std::io::Error::from_raw_os_error(123));
    }
    let bytes = (name.len() * 2) as u16;
    let us = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: name.as_ptr() as *mut u16 };
    let oa = OBJECT_ATTRIBUTES { Length: size_of::<OBJECT_ATTRIBUTES>() as u32, RootDirectory: root, ObjectName: &us, Attributes: OBJ_CASE_INSENSITIVE, SecurityDescriptor: std::ptr::null(), SecurityQualityOfService: std::ptr::null() };
    // SAFETY: a zeroed status block of plain integers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    let mut h: HANDLE = std::ptr::null_mut();
    // SAFETY: the name and attributes live across the call; the handle is owned by `H` below.
    let status = unsafe { NtCreateFile(&mut h, access | FILE_SYNCHRONIZE, &oa, &mut io, std::ptr::null(), 0x80, share, disposition, options, std::ptr::null(), 0) };
    if status < 0 {
        // SAFETY: a plain conversion of a status code.
        let code = unsafe { RtlNtStatusToDosError(status) } as i32;
        return Err(if code == 80 || code == 183 { std::io::Error::from(std::io::ErrorKind::AlreadyExists) } else { std::io::Error::from_raw_os_error(code) });
    }
    Ok((H(h), io.Information == 2))
}

const NT_OPEN: u32 = 1; // FILE_OPEN
const NT_CREATE: u32 = 2; // FILE_CREATE
const NT_OPEN_IF: u32 = 3; // FILE_OPEN_IF
const OPT_DIR: u32 = 0x1; // FILE_DIRECTORY_FILE
const OPT_SYNC: u32 = 0x20; // FILE_SYNCHRONOUS_IO_NONALERT
const OPT_FILE: u32 = 0x40; // FILE_NON_DIRECTORY_FILE
const OPT_NO_RECALL: u32 = 0x0040_0000; // FILE_OPEN_NO_RECALL
const OPT_AS_ITSELF: u32 = 0x0020_0000; // FILE_OPEN_REPARSE_POINT

/// The folder `parts` below the held folder `root`, opened one step at a time as itself (made
/// where missing with `make`): a link (any name surrogate) or a file at a step is `LINK_IN_WAY`,
/// never followed; a step not there is NotFound. Each step's handle is closed once the next is
/// open; the last is returned.
fn dir_at(root: HANDLE, parts: &[&str], make: bool) -> std::io::Result<H> {
    let mut cur: Option<H> = None;
    for p in parts {
        let at = cur.as_ref().map_or(root, |h| h.0);
        let access = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES;
        let opened = nt_rel(at, &wide(p), access, SHARE_ALL, if make { NT_OPEN_IF } else { NT_OPEN }, OPT_DIR | OPT_SYNC | OPT_AS_ITSELF);
        let h = match opened {
            Ok((h, _)) => h,
            // A file where the folder should be.
            Err(e) if e.raw_os_error() == Some(267) => return Err(in_way()),
            Err(e) => return Err(e),
        };
        match h.attributes() {
            Some((a, _)) if a & ATTR_REPARSE != 0 || a & ATTR_DIRECTORY == 0 => return Err(in_way()),
            Some(_) => {}
            None => return Err(std::io::Error::last_os_error()),
        }
        cur = Some(h);
    }
    match cur {
        Some(h) => Ok(h),
        // No parts: the root itself, opened again from itself (a relative open of "." is not
        // allowed; the caller never asks for that).
        None => Err(std::io::Error::from_raw_os_error(123)),
    }
}

/// A run's relative path as its folders and its name.
fn split_rel(rel: &str) -> (Vec<&str>, &str) {
    let mut parts: Vec<&str> = rel.split('\\').collect();
    let name = parts.pop().unwrap_or_default();
    (parts, name)
}

/// The open entry `entry` (opened with DELETE access, as itself) renamed to `name` in the folder
/// `dir` (`NtSetInformationFile` FileRenameInformation with the folder as `RootDirectory`: never by
/// path), never over anything (AlreadyExists).
fn rename_into(entry: &H, dir: HANDLE, name: &str) -> std::io::Result<()> {
    use windows_sys::Wdk::Storage::FileSystem::{FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile};
    use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    let n = wide(name);
    let header = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
    let size = header + (n.len() + 1) * 2;
    let mut buf = vec![0u64; size.div_ceil(8)];
    let info = buf.as_mut_ptr() as *mut FILE_RENAME_INFORMATION;
    // SAFETY: an 8-byte aligned buffer large enough for the header and the name with its NUL.
    unsafe {
        (*info).Anonymous.Flags = 0;
        (*info).RootDirectory = dir;
        (*info).FileNameLength = (n.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(n.as_ptr(), std::ptr::addr_of_mut!((*info).FileName) as *mut u16, n.len());
    }
    // SAFETY: a zeroed status block of plain integers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: the open entry (DELETE access), a status block and the buffer of the size given.
    let status = unsafe { NtSetInformationFile(entry.0, &mut io, info as *const _, size as u32, FileRenameInformation) };
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: a plain conversion of a status code.
    let code = unsafe { RtlNtStatusToDosError(status) } as i32;
    Err(if code == 80 || code == 183 { std::io::Error::from(std::io::ErrorKind::AlreadyExists) } else { std::io::Error::from_raw_os_error(code) })
}

/// FILE_BASIC_INFO through an open handle: the attributes (0: unchanged) and the last write time
/// (None: unchanged).
fn set_basic(h: &H, attributes: u32, written: Option<u64>) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_BASIC_INFO, FileBasicInfo, SetFileInformationByHandle};
    let info = FILE_BASIC_INFO { CreationTime: 0, LastAccessTime: 0, LastWriteTime: written.map_or(0, |t| t as i64), ChangeTime: 0, FileAttributes: attributes };
    // SAFETY: an open handle (attribute writing) and a struct of the size given.
    if unsafe { SetFileInformationByHandle(h.0, FileBasicInfo, (&info as *const FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The open file (DELETE access) marked deleted: gone when its last handle closes.
fn delete_open(h: &H) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle};
    let d = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: an open handle with DELETE access and a struct of the size given.
    if unsafe { SetFileInformationByHandle(h.0, FileDispositionInfo, (&d as *const FILE_DISPOSITION_INFO).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// An `H` made into a `File` that owns its handle.
fn into_file(h: H) -> std::fs::File {
    use std::os::windows::io::FromRawHandle;
    let raw = h.0;
    std::mem::forget(h);
    // SAFETY: a handle owned by nothing else from here.
    unsafe { std::fs::File::from_raw_handle(raw as _) }
}

/// A `File` over an `H`'s handle, for reading or writing it; it must never be dropped (the `H`
/// closes the handle): the caller keeps it in a `ManuallyDrop`.
fn borrowed_file(h: &H) -> std::fs::File {
    use std::os::windows::io::FromRawHandle;
    // SAFETY: the handle is open for as long as `h` lives; the File is never dropped.
    unsafe { std::fs::File::from_raw_handle(h.0 as _) }
}

/// The size of an open file's extended attributes (FileEaInformation), None when it cannot be told.
fn ea_size(h: HANDLE) -> Option<u32> {
    use windows_sys::Wdk::Storage::FileSystem::NtQueryInformationFile;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    let mut size = 0u32;
    // SAFETY: plain data, filled by the call.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle, a status block, a u32 of the size given (7: FileEaInformation).
    let st = unsafe { NtQueryInformationFile(h, &mut io, (&mut size as *mut u32).cast(), 4, 7) };
    (st >= 0).then_some(size)
}

/// The most extended-attribute bytes carried (NTFS keeps at most 64 KiB per file).
const EA_CAP: usize = 256 << 10;

/// The source's extended attributes written to the copy through the two open handles
/// (`NtQueryEaFile`, `NtSetEaFile`; VibeCopy's reviewed `copy_eas`), then checked present on the
/// copy (the same size). True when there were none, or they are on the copy now.
fn copy_eas(src: HANDLE, dst: HANDLE) -> bool {
    use windows_sys::Wdk::Storage::FileSystem::{NtQueryEaFile, NtSetEaFile};
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    let Some(want) = ea_size(src) else { return false };
    if want == 0 {
        return true;
    }
    let mut buf = vec![0u64; ((want as usize).max(4096) * 2).min(EA_CAP) / 8];
    // SAFETY: plain data, filled by the call.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle (read-EA access), a status block and a buffer of the size given; the
    // whole list from the start, no list of names asked.
    let st = unsafe { NtQueryEaFile(src, &mut io, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, false, std::ptr::null(), 0, std::ptr::null(), true) };
    if st < 0 {
        return false;
    }
    let used = (io.Information as usize).min(buf.len() * 8);
    if used == 0 {
        return false;
    }
    // SAFETY: plain data, filled by the call.
    let mut io2: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle (write-EA access), a status block, the list Windows just gave.
    let st = unsafe { NtSetEaFile(dst, &mut io2, buf.as_ptr().cast(), used as u32) };
    st >= 0 && ea_size(dst) == Some(want)
}

/// A file's other data streams (`:name:$DATA`, the main one aside), from its handle
/// (FileStreamInfo): the names to open relative to that handle.
fn other_streams(h: &H) -> std::io::Result<Vec<Vec<u16>>> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_STREAM_INFO, FileStreamInfo, GetFileInformationByHandleEx};
    let mut buf = vec![0u64; 8 * 1024];
    // SAFETY: an open handle and an 8-byte aligned buffer of the size given.
    if unsafe { GetFileInformationByHandleEx(h.0, FileStreamInfo, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32) } == 0 {
        let e = std::io::Error::last_os_error();
        // No streams at all (a file system without them): none.
        return if e.raw_os_error() == Some(38) { Ok(Vec::new()) } else { Err(e) };
    }
    let base = buf.as_ptr() as *const u8;
    let header = std::mem::offset_of!(FILE_STREAM_INFO, StreamName);
    let (mut at, mut out) = (0usize, Vec::new());
    loop {
        if at + header > buf.len() * 8 {
            return Err(std::io::Error::from_raw_os_error(13));
        }
        // SAFETY: Windows filled whole entries from `base`; each says where the next is (checked).
        let e = unsafe { std::ptr::read_unaligned(base.add(at) as *const FILE_STREAM_INFO) };
        let len = e.StreamNameLength as usize / 2;
        if at + header + len * 2 > buf.len() * 8 {
            return Err(std::io::Error::from_raw_os_error(13));
        }
        // SAFETY: the name lies inside the buffer (checked above).
        let name = unsafe { std::slice::from_raw_parts(base.add(at + header) as *const u16, len) };
        if name != wide("::$DATA").as_slice() && !name.is_empty() {
            out.push(name.to_vec());
        }
        if e.NextEntryOffset == 0 {
            break;
        }
        at += e.NextEntryOffset as usize;
    }
    Ok(out)
}

/// A folder handle a run holds (`Holds`), borrowed by the run's operations: the `Holds` outlive the
/// engine's run (they are dropped after it), so the handle stays open for every use here.
#[derive(Clone, Copy)]
struct Borrowed(HANDLE);
// SAFETY: a kernel handle may be used from any thread; it is only ever passed to system calls.
unsafe impl Send for Borrowed {}
// SAFETY: as above.
unsafe impl Sync for Borrowed {}

/// The run's file operations by handle (`run::StepOps`): every look, folder, copy, move and
/// delete relative to the folders the run holds (the source root, the backup root and its
/// `.vibebackup`), each step opened as itself, a link or a file in a folder's place refused (the
/// step fails, nothing is written through it); the source file a copy reads is opened once, as
/// itself, and proved the plan's (128-bit id, size, time) before a byte is read; every old copy is
/// moved into `versions\<the engine's run id>\...` by handle and found there before the step
/// counts; the history line and the file list go through the job's held data folder.
struct HandleOps {
    src: Borrowed,
    dst: Borrowed,
    store: Borrowed,
    roots: [(PathBuf, FileId); 2],
    data: Arc<guard::OwnFolder>,
    local: PathBuf,
    job_id: String,
    token: String,
    kept: Vec<String>,
    /// The plan's source entry of each copy step, by its path.
    src_ents: HashMap<String, serde_json::Value>,
    /// Steps whose source file was gone (copy) or whose backup entry was already gone (set aside).
    gone: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Copies whose extended attributes could not be carried (done, said: `ea_not_copied`).
    ea_lost: Arc<Mutex<std::collections::HashSet<String>>>,
}

fn at_io(e: AtError) -> std::io::Error {
    match e {
        AtError::Io(e) => e,
        AtError::Missing => std::io::Error::from(std::io::ErrorKind::NotFound),
        AtError::Exists => std::io::Error::from(std::io::ErrorKind::AlreadyExists),
        e => std::io::Error::other(e.word()),
    }
}

impl HandleOps {
    fn root(&self, side: Side) -> HANDLE {
        match side {
            Side::Source => self.src.0,
            Side::Backup => self.dst.0,
        }
    }

    /// The folder of `parents` in a tree (the root itself for none), opened as itself.
    fn parent(&self, side: Side, parents: &[&str]) -> std::io::Result<Option<H>> {
        if parents.is_empty() { Ok(None) } else { dir_at(self.root(side), parents, false).map(Some) }
    }

    /// The handle a relative open goes from: the parent opened, or the root.
    fn from(&self, side: Side, h: &Option<H>) -> HANDLE {
        h.as_ref().map_or(self.root(side), |h| h.0)
    }

    /// The run's own temp name for `rel` (`plan::temp_name`): the only name `remove_temp`,
    /// `set_mtime` and `copy` act on.
    fn temp_ok(&self, rel: &str, tmp_rel: &str) -> bool {
        crate::plan::temp_name(rel, &self.token) == tmp_rel
    }

    /// An old copy moved into this run's old versions, by handle: `rel` opened as itself through
    /// its folders, the store's `versions\<run id>\<rel's folders>` made one step at a time
    /// (a link or file in the way refuses), the entry renamed there (` (2)` and on when taken),
    /// then found there by its id. Where it went (the folder and the name).
    fn set_aside_at(&self, run_id: &str, rel: &str) -> std::io::Result<(H, String)> {
        if crate::time::parse_run_id(run_id).is_none() {
            return Err(std::io::Error::from_raw_os_error(123));
        }
        let (parents, name) = split_rel(rel);
        let p = match self.parent(Side::Backup, &parents) {
            Ok(p) => p,
            Err(e) if e.raw_os_error() == Some(3) => return Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
            Err(e) => return Err(e),
        };
        let entry = match nt_rel(self.from(Side::Backup, &p), &wide(name), DELETE_ | FILE_READ_ATTRIBUTES, SHARE_ALL, NT_OPEN, OPT_SYNC | OPT_AS_ITSELF) {
            Ok((h, _)) => h,
            Err(e) if missing(&e) => {
                locked(&self.gone).insert(rel.to_string());
                return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
            }
            Err(e) => return Err(e),
        };
        let id = entry.id();
        let mut where_: Vec<&str> = vec!["versions", run_id];
        where_.extend(parents.iter().copied());
        let target = dir_at(self.store.0, &where_, true)?;
        let mut n = 1u32;
        let put = loop {
            let cand = if n == 1 { name.to_string() } else { format!("{name} ({n})") };
            match rename_into(&entry, target.0, &cand) {
                Ok(()) => break cand,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => n += 1,
                Err(e) => return Err(e),
            }
        };
        drop(entry);
        // Kept: found where it was put, the very entry.
        match open_look(&target, &wide(&put)) {
            Ok(h) if h.id().is_some() && h.id() == id => Ok((target, put)),
            _ => Err(std::io::Error::other(NOT_KEPT)),
        }
    }
}

impl crate::run::StepOps for HandleOps {
    fn fresh_run_id(&self, zone: &dyn Zone, start: i64) -> String {
        let versions = dir_at(self.store.0, &["versions"], false).ok();
        let lists = guard::own_folder(&self.local, &["jobs", &self.job_id, "runs"], false).ok();
        let mut t = start;
        loop {
            let id = crate::time::run_id(zone, t);
            let in_store = versions.as_ref().is_some_and(|v| !matches!(open_look(v, &wide(&id)), Err(e) if missing(&e)));
            let listed = lists.as_ref().is_some_and(|l| !matches!(guard::stat_at(l.held(), OsStr::new(&format!("{id}.tsv"))), Err(AtError::Missing)));
            if !(in_store || listed) || t > start + 3600 {
                return id;
            }
            t += 1;
        }
    }

    fn kept(&self) -> Vec<String> {
        self.kept.clone()
    }

    fn there(&self, side: Side) -> bool {
        let (p, id) = &self.roots[usize::from(side == Side::Backup)];
        root_still(p, *id)
    }

    fn look(&self, side: Side, rel: &str) -> std::io::Result<Option<crate::run::Look>> {
        let (parents, name) = split_rel(rel);
        let p = match self.parent(side, &parents) {
            Ok(p) => p,
            Err(e) if missing(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let h = match open_look_from(self.from(side, &p), name) {
            Ok(h) => h,
            Err(e) if missing(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let (a, tag) = h.attributes().ok_or_else(std::io::Error::last_os_error)?;
        let (size, mtime) = h.size_and_time().ok_or_else(std::io::Error::last_os_error)?;
        let link = a & ATTR_REPARSE != 0 && tag & SURROGATE != 0;
        let dir = a & ATTR_DIRECTORY != 0;
        Ok(Some(crate::run::Look { dir, link, file: !dir && !link, size: if dir { 0 } else { size }, mtime }))
    }

    fn set_aside(&self, run_id: &str, rel: &str) -> std::io::Result<()> {
        self.set_aside_at(run_id, rel).map(|_| ())
    }

    fn rename(&self, from: &str, to: &str) -> std::io::Result<()> {
        let ((fp, fname), (tp, tname)) = (split_rel(from), split_rel(to));
        if fp != tp {
            return Err(std::io::Error::from_raw_os_error(123));
        }
        let p = self.parent(Side::Backup, &tp)?;
        let at = self.from(Side::Backup, &p);
        let (entry, _) = nt_rel(at, &wide(fname), DELETE_ | FILE_READ_ATTRIBUTES, SHARE_ALL, NT_OPEN, OPT_SYNC | OPT_AS_ITSELF)?;
        rename_into(&entry, at, tname)
    }

    fn make_dir(&self, rel: &str) -> std::io::Result<()> {
        let (parents, name) = split_rel(rel);
        let p = self.parent(Side::Backup, &parents)?;
        let at = self.from(Side::Backup, &p);
        match nt_rel(at, &wide(name), FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES_, SHARE_ALL, NT_CREATE, OPT_DIR | OPT_SYNC | OPT_AS_ITSELF) {
            Ok((made, _)) => {
                // The source folder's hidden, system and not-indexed attributes (`copy_dir_attributes`).
                let keep = ATTR_HIDDEN | ATTR_SYSTEM | ATTR_NOT_INDEXED;
                let from = self.parent(Side::Source, &parents).ok().and_then(|sp| open_look_from(self.from(Side::Source, &sp), name).ok()).and_then(|h| h.attributes()).map_or(0, |(a, _)| a & keep);
                if from != 0
                    && let Some((cur, _)) = made.attributes()
                {
                    let _ = set_basic(&made, cur | from, None);
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match open_look_from(at, name).ok().and_then(|h| h.attributes()) {
                // A plain folder of that name: as the tray takes it.
                Some((a, _)) if a & ATTR_DIRECTORY != 0 && a & ATTR_REPARSE == 0 => Err(e),
                _ => Err(in_way()),
            },
            Err(e) => Err(e),
        }
    }

    fn copy(&self, rel: &str, tmp_rel: &str, cancel: &AtomicI32, progress: &dyn Fn(u64)) -> std::io::Result<()> {
        use std::io::{Read, Write};
        if !self.temp_ok(rel, tmp_rel) {
            return Err(std::io::Error::from_raw_os_error(123));
        }
        let (parents, name) = split_rel(rel);
        let gone = |e: std::io::Error| {
            if missing(&e) {
                locked(&self.gone).insert(rel.to_string());
            }
            e
        };
        // The source file, opened once, as itself (no link followed, a file kept only in the
        // cloud never fetched), and proved the plan's by that very handle before a byte is read.
        let sp = self.parent(Side::Source, &parents).map_err(gone)?;
        let (sf, _) = nt_rel(self.from(Side::Source, &sp), &wide(name), GENERIC_READ_ | FILE_READ_ATTRIBUTES, SHARE_ALL, NT_OPEN, OPT_FILE | OPT_SYNC | OPT_AS_ITSELF | OPT_NO_RECALL).map_err(gone)?;
        drop(sp);
        let attrs = sf.attributes().map_or(0, |(a, _)| a);
        if ent_value(&sf).as_ref() != self.src_ents.get(rel) {
            return Err(std::io::Error::other(CHANGED_SINCE_PLAN));
        }
        if attrs & ATTR_ENCRYPTED != 0 {
            return Err(std::io::Error::other(ENCRYPTED));
        }
        let streams = other_streams(&sf)?;
        // The temp, made new by handle inside the backup's folder (the run's own name, no sharing).
        let dp = self.parent(Side::Backup, &parents)?;
        let tmp_name = split_rel(tmp_rel).1;
        let (tf, _) = nt_rel(self.from(Side::Backup, &dp), &wide(tmp_name), GENERIC_WRITE_ | DELETE_ | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES_, 0, NT_CREATE, OPT_FILE | OPT_SYNC)?;
        drop(dp);
        let filled = (|| -> std::io::Result<()> {
            let pump = |from: &mut std::fs::File, to: &mut std::fs::File, done: &mut u64, report: bool| -> std::io::Result<()> {
                let mut buf = vec![0u8; RESTORE_PART];
                loop {
                    if cancel.load(Ordering::Relaxed) != 0 {
                        return Err(std::io::Error::from_raw_os_error(1235));
                    }
                    let k = from.read(&mut buf)?;
                    if k == 0 {
                        return Ok(());
                    }
                    to.write_all(&buf[..k])?;
                    if report {
                        *done += k as u64;
                        progress(*done);
                    }
                }
            };
            // Views of the two open handles as files (they stay the `H`s' to close).
            let mut from = std::mem::ManuallyDrop::new(borrowed_file(&sf));
            let mut to = std::mem::ManuallyDrop::new(borrowed_file(&tf));
            let mut done = 0u64;
            pump(&mut from, &mut to, &mut done, true)?;
            // Its other data streams (a download's mark and the like), as the tray's copy keeps them.
            for s in &streams {
                // Shared every way: the temp is open with delete access, and NTFS weighs a stream's
                // open against the whole file's sharing (a stream made with no sharing is refused).
                let (ss, _) = nt_rel(sf.0, s, GENERIC_READ_, SHARE_ALL, NT_OPEN, OPT_FILE | OPT_SYNC)?;
                let (ts, _) = nt_rel(tf.0, s, GENERIC_WRITE_, SHARE_ALL, NT_CREATE, OPT_FILE | OPT_SYNC)?;
                let (mut a, mut b) = (into_file(ss), into_file(ts));
                pump(&mut a, &mut b, &mut 0, false)?;
            }
            // Extended attributes (WSL keeps Linux permissions there), as the tray's copy carries
            // them, through the two handles, checked present on the temp; one that cannot be
            // carried leaves the row done and said (`ea_not_copied`), never silently.
            if !copy_eas(sf.0, tf.0) {
                locked(&self.ea_lost).insert(rel.to_string());
            }
            to.flush()?;
            // The copy's size is the source's, and its attributes are carried (as the tray's copy).
            let size = to.metadata()?.len();
            if Some(size) != sf.size_and_time().map(|s| s.0) {
                return Err(std::io::Error::other(CHANGED_SINCE_PLAN));
            }
            // As the tray's copy (`CopyFileExW`) carries them: not the not-indexed flag.
            let carried = attrs & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE);
            set_basic(&tf, if carried == 0 { 0x80 } else { carried }, sf.size_and_time().map(|s| s.1))
        })();
        if let Err(e) = filled {
            let _ = set_basic(&tf, 0x80, None);
            let _ = delete_open(&tf);
            return Err(e);
        }
        Ok(())
    }

    fn remove_temp(&self, tmp_rel: &str) {
        let (parents, name) = split_rel(tmp_rel);
        if !crate::plan::is_our_temp(name, &self.token) {
            return;
        }
        let Ok(p) = self.parent(Side::Backup, &parents) else { return };
        let Ok((h, _)) = nt_rel(self.from(Side::Backup, &p), &wide(name), DELETE_ | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES_, SHARE_ALL, NT_OPEN, OPT_FILE | OPT_SYNC | OPT_AS_ITSELF) else { return };
        if h.attributes().is_some_and(|(a, _)| a & ATTR_REPARSE == 0) {
            let _ = set_basic(&h, 0x80, None);
            let _ = delete_open(&h);
        }
    }

    fn set_mtime(&self, tmp_rel: &str, ticks: u64) -> std::io::Result<()> {
        let (parents, name) = split_rel(tmp_rel);
        if !crate::plan::is_our_temp(name, &self.token) {
            return Err(std::io::Error::from_raw_os_error(123));
        }
        let p = self.parent(Side::Backup, &parents)?;
        let (h, _) = nt_rel(self.from(Side::Backup, &p), &wide(name), FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES_, SHARE_ALL, NT_OPEN, OPT_FILE | OPT_SYNC | OPT_AS_ITSELF)?;
        if h.attributes().is_none_or(|(a, _)| a & ATTR_REPARSE != 0) {
            return Err(in_way());
        }
        set_basic(&h, 0, Some(ticks))
    }

    fn put_in_place(&self, run_id: &str, rel: &str, tmp_rel: &str) -> Result<bool, (std::io::Error, &'static str)> {
        let place = "Could not put the copy in place";
        let (parents, name) = split_rel(rel);
        let tmp_name = split_rel(tmp_rel).1;
        if !self.temp_ok(rel, tmp_rel) {
            return Err((std::io::Error::from_raw_os_error(123), place));
        }
        let p = self.parent(Side::Backup, &parents).map_err(|e| (e, place))?;
        let at = self.from(Side::Backup, &p);
        // Whatever is there now goes to old versions first (by handle), and comes back if the copy
        // cannot take its place.
        let aside = match open_look_from(at, name) {
            Ok(_) => Some(self.set_aside_at(run_id, rel).map_err(|e| (e, "Could not move the old copy to old versions"))?),
            Err(_) => None,
        };
        let moved = nt_rel(at, &wide(tmp_name), DELETE_ | FILE_READ_ATTRIBUTES, SHARE_ALL, NT_OPEN, OPT_FILE | OPT_SYNC | OPT_AS_ITSELF).and_then(|(t, _)| if t.attributes().is_some_and(|(a, _)| a & ATTR_REPARSE == 0) { rename_into(&t, at, name) } else { Err(in_way()) });
        if let Err(e) = moved {
            if let Some((dir, put)) = &aside
                && let Ok((back, _)) = nt_rel(dir.0, &wide(put), DELETE_ | FILE_READ_ATTRIBUTES, SHARE_ALL, NT_OPEN, OPT_SYNC | OPT_AS_ITSELF)
            {
                let _ = rename_into(&back, at, name);
            }
            return Err((e, place));
        }
        Ok(aside.is_some())
    }

    fn encrypted(&self, rel: &str) -> bool {
        let (parents, name) = split_rel(rel);
        self.parent(Side::Backup, &parents).ok().and_then(|p| open_look_from(self.from(Side::Backup, &p), name).ok()).and_then(|h| h.attributes()).is_some_and(|(a, _)| a & ATTR_ENCRYPTED != 0)
    }

    fn append(&self, rec: &Record) -> std::io::Result<()> {
        let old = match self.data.read_capped("runs.jsonl", HISTORY_CAP) {
            Ok(b) => b,
            Err(ReadRefusal::Missing) => Vec::new(),
            Err(ReadRefusal::Io(e)) => return Err(e),
            Err(r) => return Err(std::io::Error::other(r.word())),
        };
        self.data.write("runs.jsonl", &crate::history::with_record(&old, rec), true).map_err(at_io)
    }

    fn list_file(&self, run_id: &str) -> Option<std::fs::File> {
        crate::time::parse_run_id(run_id)?;
        let _ = guard::create_dir_at(self.data.held(), OsStr::new("runs"));
        let runs = guard::own_folder(&self.local, &["jobs", &self.job_id, "runs"], false).ok()?;
        guard::create_new_at(runs.held(), OsStr::new(&format!("{run_id}.tsv"))).ok()
    }
}

/// `open_look` relative to a raw folder handle (the root, or a folder opened below it).
fn open_look_from(root: HANDLE, name: &str) -> std::io::Result<H> {
    let h = H(root);
    let r = open_look(&h, &wide(name));
    std::mem::forget(h); // the caller's handle
    r
}

// ---------- a run's record (the plan's mark) ----------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Counts {
    copied: u64,
    new: u64,
    changed: u64,
    removed: u64,
    versioned: u64,
    failed: u64,
    skipped: u64,
    encrypted: u64,
    bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct RowCounts {
    planned: u64,
    done: u64,
    changed: u64,
    failed: u64,
    left: u64,
    gone: u64,
    not_reached: u64,
    /// The plan's problems (outside the planned steps).
    problems: u64,
    /// Of the done copies, those whose extended attributes could not be carried.
    ea_not_copied: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct RecordRow {
    path: String,
    op: String,
    result: String,
    why: Option<String>,
    step: Option<String>,
    cause: Option<String>,
}

/// A plan's mark, `<id>.applied`: the run's record and the plan's "run once". `claimed` while run
/// checks (nothing changed yet), `started` with its owner (this process) on the disk BEFORE the
/// engine runs, then `done` with what came of it, or `refused` when the engine did not start
/// (nothing changed: the plan may be run again). A `started` mark whose owner is gone is settled
/// as `interrupted` (`settle_orphans`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct RunMark {
    state: String,
    plan: String,
    job_id: String,
    job_name: String,
    owner_pid: Option<u32>,
    owner_started: Option<i64>,
    /// The engine's run id: as it will choose it (`versions::fresh_run_id`, the same reads) when
    /// started, as its record says once done.
    run_id: Option<String>,
    started_ms: Option<i64>,
    ended_ms: Option<i64>,
    result: Option<String>,
    message_code: Option<String>,
    counts: Option<Counts>,
    rows: Option<RowCounts>,
    items: Vec<RecordRow>,
    items_total: u64,
    versions_folder: Option<String>,
    stopped: Option<String>,
    error_code: Option<String>,
    error_state: Option<String>,
    began: Option<String>,
}

/// The plan's claim while one run uses it: the plan's lock (`<id>.lock`, held with no sharing,
/// deleted when the handle closes, however the process ends), the plans folder held, and its
/// mark. A claim that ends before the engine began removes its mark (`keep` false), so the plan
/// stays runnable.
struct Claim {
    _lock: guard::Lock,
    plans: guard::OwnFolder,
    id: String,
    keep: bool,
}

impl Claim {
    fn mark_name(&self) -> String {
        format!("{}.applied", self.id)
    }

    /// The mark written whole (replacing), by the held folder's writer.
    fn write(&self, m: &RunMark) -> Result<(), AtError> {
        let body = serde_json::to_vec_pretty(m).unwrap_or_default();
        self.plans.write(&self.mark_name(), &body, true)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if !self.keep {
            let _ = guard::delete_at(self.plans.held(), OsStr::new(&self.mark_name()));
        }
    }
}

/// A mark read (capped, as itself): None when there is none; a mark that cannot be read or parsed
/// counts as run (`done`).
fn read_run_mark(plans: &guard::OwnFolder, id: &str) -> Option<RunMark> {
    match plans.read_capped(&format!("{id}.applied"), MARK_CAP) {
        Err(ReadRefusal::Missing) => None,
        Ok(b) => Some(serde_json::from_slice::<RunMark>(&b).unwrap_or_else(|_| RunMark { state: "done".into(), ..RunMark::default() })),
        Err(_) => Some(RunMark { state: "done".into(), ..RunMark::default() }),
    }
}

/// The claim on plan `id`: its lock (busy while another run holds it), then its mark: none, a
/// `refused` one (that run never started) or a `claimed` one left by a process that died while
/// checking (nothing changed) may be claimed; `started` (with the lock taken here, its run is not
/// going: interrupted), `done`, `interrupted` and an unreadable one mean the plan was run.
fn take_claim(plans: guard::OwnFolder, id: &str, job: &Job) -> Result<Claim, Failure> {
    let plan_lock = match plans.lock(&format!("{id}.lock")) {
        Ok(l) => l,
        Err(AtError::Busy) => return Err(Failure::new("busy", "Another run of this plan is going, so nothing was backed up.").with_state("running")),
        Err(e @ AtError::Io(_)) => return Err(Failure::new("io", "The plan could not be marked as run, so nothing was backed up.").with_detail(at_words(&e))),
        Err(e) => return Err(Failure::refused("Something VibeBackup did not make (a link, a folder or a hard link) is where this plan's lock file goes, so nothing was backed up.", e.word())),
    };
    let fresh = match read_run_mark(&plans, id) {
        None => true,
        Some(m) if m.state == "refused" || m.state == "claimed" => false,
        Some(m) if m.state == "started" || m.state == "interrupted" => {
            return Err(Failure::refused("This plan's run was interrupted (its process ended; history says whether its run had begun, maybe not at all), and a plan is run once, so nothing was backed up; make a new plan.", "interrupted"));
        }
        Some(_) => return Err(Failure::refused("This plan was run already (a plan is run once, history has its record), so nothing was backed up; make a new plan.", "done")),
    };
    let c = Claim { _lock: plan_lock, plans, id: id.to_string(), keep: false };
    let body = serde_json::to_vec_pretty(&RunMark { state: "claimed".into(), plan: id.to_string(), job_id: job.id.clone(), job_name: job.name.clone(), owner_pid: Some(std::process::id()), owner_started: cli_runs::own_start(), ..RunMark::default() }).unwrap_or_default();
    match c.plans.write(&c.mark_name(), &body, !fresh) {
        Ok(()) => Ok(c),
        Err(AtError::Exists) => Err(Failure::new("busy", "Another run of this plan is going, so nothing was backed up.").with_state("running")),
        Err(e) => Err(Failure::new("io", "The plan could not be marked as run, so nothing was backed up.").with_detail(at_words(&e))),
    }
}

// ---------- run ----------

/// What a background run (`start run`) hears while the engine runs: the live numbers (about every
/// 100 ms; its run file is saved from them) and whether a stop was asked. Plain `run` hears
/// nothing. Both are called from the run's watcher thread.
pub struct Hooks<'h> {
    progress: Option<&'h (dyn Fn(&crate::run::Live) + Sync)>,
    stop: Option<&'h (dyn Fn() -> bool + Sync)>,
}

impl Hooks<'_> {
    fn none() -> Hooks<'static> {
        Hooks { progress: None, stop: None }
    }
}

/// The job as saved now is still the job the plan was made of: the same folders (as saved), mode,
/// exclusions, old-version days, safety limit, hour tolerance and "Use this folder anyway" (its
/// name, schedule and creation aside).
fn same_job(now: &Job, then: &Job) -> bool {
    now.id == then.id && now.source == then.source && now.dest == then.dest && now.mode == then.mode && now.exclusions == then.exclusions && now.keep_days == then.keep_days && now.safety == then.safety && now.hour_tolerance == then.hour_tolerance && now.adopt == then.adopt
}

fn needs_window(why: &[&str]) -> Failure {
    Failure::refused("This needs the person's yes or choice in VibeBackup's window or tray (error.items says why), so nothing was done.", "needs_window").with_items(why.iter().map(|w| J::from(*w)).collect())
}

const FILE_LIST_DIRECTORY: u32 = 0x0001;
const FILE_READ_DATA: u32 = 0x0001;
const FILE_TRAVERSE: u32 = 0x0020;
const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const FILE_SYNCHRONIZE: u32 = 0x0010_0000;
/// Shared for reading and writing, never for deleting: a held folder cannot be renamed, moved or
/// removed, nor any folder above it.
const SHARE_NO_DELETE: u32 = 0x1 | 0x2;
const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;

/// A file or folder opened as itself (FILE_FLAG_OPEN_REPARSE_POINT: a link at the last part is the
/// link, never its target) with `access` and `share`; None when it cannot be.
fn open_held(path: &Path, access: u32, share: u32) -> Option<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, OPEN_EXISTING};
    let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-ended path; the handle is owned by the File made from it.
    let h = unsafe { CreateFileW(w.as_ptr(), access | FILE_SYNCHRONIZE, share, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut()) };
    // SAFETY: a handle CreateFileW just opened.
    (h != INVALID_HANDLE_VALUE).then(|| unsafe { std::fs::File::from_raw_handle(h as _) })
}

/// An open handle's attributes and identity, the handle staying its owner's.
fn raw_facts(raw: HANDLE) -> (Option<(u32, u32)>, Option<FileId>) {
    let h = H(raw);
    let r = (h.attributes(), h.id());
    std::mem::forget(h); // the owner's handle: closed by the owner
    r
}

fn file_facts(f: &std::fs::File) -> (Option<(u32, u32)>, Option<FileId>) {
    use std::os::windows::io::AsRawHandle;
    raw_facts(f.as_raw_handle() as HANDLE)
}

/// A held handle's identity when it is a plain folder (no reparse point).
fn folder_ident(f: &std::fs::File) -> Option<FileId> {
    match file_facts(f) {
        (Some((a, _)), id) if a & ATTR_DIRECTORY != 0 && a & ATTR_REPARSE == 0 => id,
        _ => None,
    }
}

/// A run's folder by the path the engine opens (the last part looked at as itself): still the held
/// folder, and still no link. Asked before the run, before every step and every half second.
fn root_still(path: &Path, ident: FileId) -> bool {
    open_held(path, FILE_READ_ATTRIBUTES, SHARE_ALL).and_then(|f| folder_ident(&f)) == Some(ident)
}

/// What a run holds until it ends (`hold_sides`): each folder opened again as itself and kept with
/// reading and writing shared but NEVER deleting. A held folder cannot be renamed, moved or
/// removed, nor any folder above it (NTFS refuses to rename a folder with a handle open below it);
/// a folder that is not empty cannot be made a junction in place. So the backup folder is held with
/// its `.vibebackup` folder and its marker in it (the marker shared for reading only: it cannot be
/// replaced or removed meanwhile; the engine only reads a marker that is adopted), and the source,
/// which the engine never writes, with one entry inside it (a plain file, else a folder): it can be
/// neither renamed nor emptied into a link while the run lives. The engine's own opens ask for
/// reading (and its moves into `.vibebackup` for writing), with every sharing they need: they are
/// not in the holds' way.
struct Holds {
    /// The folders as the engine opens them (`scan::long` of the saved paths).
    src_path: PathBuf,
    dst_path: PathBuf,
    src_ident: FileId,
    dst_ident: FileId,
    _src_root: std::fs::File,
    _src_entry: Option<std::fs::File>,
    _dst_root: std::fs::File,
    _store: std::fs::File,
    _marker: std::fs::File,
}

impl Holds {
    fn still(&self) -> bool {
        root_still(&self.src_path, self.src_ident) && root_still(&self.dst_path, self.dst_ident)
    }
}

/// A job's folder walked from its drive down by the guard (no link of any kind followed, a share
/// refused: `network`, which is the window's this round), its last folder held by the walk; and its
/// identity as the walk's handle says, and as the engine will open it (by its saved path:
/// `copy::identity`): one folder, or `side_changed`.
fn walk_end(which: &str, c: &Checked, saved: &Path) -> Result<(guard::Walked, FileId), Failure> {
    let walked = match guard::walk(c, guard::WalkRules::default()) {
        Ok(w) if w.is_folder() => w,
        Ok(_) | Err(guard::WalkRefusal::NotAFolder) => return Err(Failure::refused(format!("The job's {which} is a file, not a folder, so nothing was done."), "not_a_folder").with_path(saved)),
        Err(guard::WalkRefusal::Link) => return Err(Failure::refused(format!("A folder on the way to the job's {which} is a link (a symbolic link or junction), which the command line never follows, so nothing was done."), "link_in_path").with_path(saved)),
        Err(guard::WalkRefusal::Network) => return Err(needs_window(&["share"])),
        Err(guard::WalkRefusal::Missing { at: 0 }) => return Err(Failure::refused(format!("The drive of the job's {which} is not there now, so nothing was done."), "not_connected").with_path(saved)),
        Err(guard::WalkRefusal::Missing { .. }) => {
            let (word, sentence) = if which == "source" { ("no_source", "The job's source folder is not there (moved or deleted, or the drive is another), so nothing was done.") } else { ("no_destination", "The job's backup folder is not there: the first run into a new folder belongs to the window, so nothing was done.") };
            return Err(Failure::refused(sentence, word).with_path(saved));
        }
        Err(guard::WalkRefusal::Changed) => return Err(Failure::new("changed", format!("The job's {which} changed while it was looked at, so nothing was done.")).with_state("side_changed").with_path(saved)),
        Err(guard::WalkRefusal::Os(code)) => return Err(Failure::refused(format!("The job's {which} could not be opened, so nothing was done."), "unreadable").with_path(saved).with_detail(core::os_words(&std::io::Error::from_raw_os_error(code as i32)))),
        Err(r) => return Err(Failure::refused(format!("The job's {which} is not a plain folder on this PC's own disks, so nothing was done."), r.word()).with_path(saved)),
    };
    let changed = || Failure::new("changed", format!("The job's {which} is not the folder its saved path leads to now, so nothing was done.")).with_state("side_changed").with_path(saved);
    let held = walked.folder().and_then(|h| raw_facts(std::os::windows::io::AsRawHandle::as_raw_handle(h) as HANDLE).1).ok_or_else(changed)?;
    let engine = crate::copy::identity(&crate::scan::long(saved)).ok().filter(|i| i.full).map(|i| (i.volume, i.file));
    if engine != Some(held) {
        return Err(changed());
    }
    Ok((walked, held))
}

/// Both folders of the job walked and held for its run (`Holds`), the marker read again through its
/// held handle: this job's and adopted (F20), else nothing is done.
fn hold_sides(job: &Job, src_c: &Checked, dst_c: &Checked) -> Result<Holds, Failure> {
    let (sw, src_ident) = walk_end("source", src_c, &job.source)?;
    let (dw, dst_ident) = walk_end("destination", dst_c, &job.dest)?;
    let changed = |which: &str, p: &Path| Failure::new("changed", format!("The job's {which} is not the folder its saved path leads to now, so nothing was done.")).with_state("side_changed").with_path(p);
    // Each walk's handle keeps every folder on the way where it is while the holds are opened.
    let src_root = open_held(sw.as_path(), FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES, SHARE_NO_DELETE).ok_or_else(|| changed("source", &job.source))?;
    if folder_ident(&src_root) != Some(src_ident) {
        return Err(changed("source", &job.source));
    }
    let dst_root = open_held(dw.as_path(), FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES, SHARE_NO_DELETE).ok_or_else(|| changed("destination", &job.dest))?;
    if folder_ident(&dst_root) != Some(dst_ident) {
        return Err(changed("destination", &job.dest));
    }
    let store_path = dw.as_path().join(crate::plan::STORE_DIR);
    let store = open_held(&store_path, FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES, SHARE_NO_DELETE).filter(|f| folder_ident(f).is_some()).ok_or_else(|| linked_store_failure(job))?;
    let marker = open_held(&store_path.join("job.json"), FILE_READ_DATA | FILE_READ_ATTRIBUTES, 0x1).ok_or_else(|| Failure::refused("The job's backup folder has no marker of this job that can be held for the run, so nothing was done.", "no_marker").with_path(&job.dest))?;
    match file_facts(&marker).0 {
        Some((a, _)) if a & (ATTR_DIRECTORY | ATTR_REPARSE) == 0 => {}
        _ => return Err(linked_store_failure(job)),
    }
    let mut text = Vec::new();
    {
        use std::io::Read;
        let _ = (&marker).take(MARKER_CAP + 1).read_to_end(&mut text);
    }
    match std::str::from_utf8(&text).ok().and_then(|t| serde_json::from_str::<Marker>(t).ok()) {
        Some(m) if m.job == job.id && m.adopted => {}
        Some(m) if m.job == job.id => return Err(needs_window(&["older_marker"])),
        Some(_) => return Err(Failure::refused("The job's backup folder is another backup's destination, not this job's, so nothing was done.", "not_this_job").with_path(&job.dest)),
        None => return Err(Failure::refused("The job's backup folder has files but no marker of this job (another disk on the same letter, say), so nothing was done.", "no_marker").with_path(&job.dest)),
    }
    // One entry of the source, held so the source cannot be emptied (and so made a junction in
    // place) while the run lives: a plain file shared for reading and writing (the person can
    // still save it), else a folder.
    let entries = sw.folder().map(|h| guard::list_at(h, 256).map(|l| l.entries).unwrap_or_default()).unwrap_or_default();
    let mut src_entry = None;
    for e in entries.iter().filter(|e| e.is_plain_file()).chain(entries.iter().filter(|e| e.is_folder() && !e.is_placeholder())) {
        let access = if e.is_folder() { FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES } else { FILE_READ_DATA | FILE_READ_ATTRIBUTES };
        if let Some(f) = open_held(&sw.as_path().join(&e.name), access, SHARE_NO_DELETE)
            && matches!(file_facts(&f), (Some((a, _)), Some(id)) if a & ATTR_REPARSE == 0 && id.1 == e.id)
        {
            src_entry = Some(f);
            break;
        }
    }
    let h = Holds {
        src_path: crate::scan::long(&job.source),
        dst_path: crate::scan::long(&job.dest),
        src_ident,
        dst_ident,
        _src_root: src_root,
        _src_entry: src_entry,
        _dst_root: dst_root,
        _store: store,
        _marker: marker,
    };
    drop((sw, dw));
    if !h.still() {
        return Err(Failure::new("changed", "A folder of the job is not the folder this run holds (its path leads elsewhere now), so nothing was done.").with_state("side_changed"));
    }
    Ok(h)
}

/// The job's own data folder (its history, file lists and run lock) held as itself, made where
/// missing (as the engine makes it), no link of any kind in it.
fn hold_data(id: &str, s: &Services) -> Result<guard::OwnFolder, Failure> {
    let path = s.data_dir(id);
    let f = match guard::own_folder(&s.paths.local_data, &["jobs", id], true) {
        Ok(f) => f,
        Err(guard::WalkRefusal::Link) => return Err(Failure::refused("The job's own data folder leads elsewhere through a link, so nothing was done.", "data_link").with_path(&path)),
        Err(guard::WalkRefusal::Os(c)) => return Err(Failure::new("io", "The job's own data folder could not be opened, so nothing was done.").with_detail(core::os_words(&std::io::Error::from_raw_os_error(c as i32))).with_path(&path)),
        Err(w) => return Err(Failure::refused("The job's own data folder is not a plain folder of VibeBackup's own on this PC, so nothing was done.", w.word()).with_path(&path)),
    };
    match f.list(10_000) {
        Ok(l) if l.entries.iter().any(|e| e.is_link()) => Err(Failure::refused("A link is in the job's own data folder (where its history is written), so nothing was done.", "data_link").with_path(&path)),
        Ok(_) => Ok(f),
        Err(e) => Err(Failure::new("io", "The job's own data folder could not be listed, so nothing was done.").with_detail(at_words(&e)).with_path(&path)),
    }
}

/// The job's run lock (`run.lock` in its data folder: the very file the tray's `instance::lock_run`
/// takes with no sharing), taken through the held folder as itself (`OwnFolder::lock`: no sharing,
/// deleted when let go, a link or hard link there refused). Held by the tray's run or restore, or
/// another command's run: `busy`.
fn take_run_lock(data: &guard::OwnFolder) -> Result<guard::Lock, Failure> {
    match data.lock("run.lock") {
        Ok(l) => Ok(l),
        Err(AtError::Busy) => Err(Failure::new("busy", "The job is being backed up or restored right now (by VibeBackup or another command), so nothing was done.").with_state("job_busy")),
        Err(e @ AtError::Io(_)) => Err(Failure::new("io", "The job's run lock could not be taken, so nothing was done.").with_state("lock_failed").with_detail(at_words(&e))),
        Err(e) => Err(Failure::refused("Something VibeBackup did not make (a link, a folder or a hard link) is where the job's run lock goes, so nothing was done.", e.word())),
    }
}

/// The rows that differ between the saved plan's and the new plan's (by their lines; the saved
/// ones may be cut at `ROWS_SAVED`): `{ path, plan { op } | null, now { op } | null }`.
fn diff_rows(saved: &[String], now: &[String]) -> (Vec<J>, u64) {
    use std::collections::{BTreeMap, HashSet};
    let a: HashSet<&String> = saved.iter().collect();
    let b: HashSet<&String> = now.iter().collect();
    let op = |l: &str| -> Option<(String, J)> {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        let a = v.as_array()?;
        let w = a.first()?.as_str().and_then(|w| OP_VALUES.iter().copied().find(|x| *x == w))?;
        Some((a.get(1)?.as_str()?.to_string(), obj! { "op" => w }))
    };
    let mut rows: BTreeMap<String, (Option<J>, Option<J>)> = BTreeMap::new();
    for l in saved.iter().filter(|l| !b.contains(l)) {
        if let Some((p, j)) = op(l) {
            rows.entry(p).or_default().0 = Some(j);
        }
    }
    for l in now.iter().filter(|l| !a.contains(l)) {
        if let Some((p, j)) = op(l) {
            rows.entry(p).or_default().1 = Some(j);
        }
    }
    let total = rows.len() as u64;
    let list = rows.into_iter().take(DIFF_LISTED).map(|(p, (was, now))| obj! { "path" => p, "plan" => was.unwrap_or(J::Null), "now" => now.unwrap_or(J::Null) }).collect();
    (list, total)
}

fn rows_changed(items: Vec<J>, total: u64) -> Failure {
    Failure::new("changed", "The job's folders are no longer as the plan saw them (error.items lists the rows that differ), so nothing was backed up; make a new plan.").with_state("rows_changed").with_items(items).with_detail(format!("{total} rows differ"))
}

/// `run <plan id>` (and the background copy's): every check, then the tray's own run.
fn run_cmd(q: &RunLine, s: &Services, hooks: &Hooks) -> Outcome<J> {
    match run_inner(q, s, hooks) {
        Ok(o) => o,
        Err(f) => Outcome::fail(f),
    }
}

/// Live checks only: `VIBEBACKUP_DEV_PAUSE` names a point (`locked`, `started`, `step:N`,
/// `removal`, `copy`, `outcome`, `restore-pending`, `restore-copied`): there the command says so in
/// the dev home (`paused-<point>`, VibeBackup's own local folder) and waits until that file is
/// removed (it goes on) or for ten minutes, to be killed or to have a file changed under it (the
/// kill tests and the changes during a run). Never in a shipped build.
#[cfg(feature = "dev-hooks")]
fn dev_pause(local: &Path, point: &str) {
    if std::env::var("VIBEBACKUP_DEV_PAUSE").as_deref() != Ok(point) {
        return;
    }
    let name = format!("paused-{}", point.replace(':', "-"));
    let Ok(f) = guard::own_folder(local, &[], true) else { return };
    if f.write(&name, b"", true).is_err() {
        return;
    }
    for _ in 0..3000 {
        std::thread::sleep(Duration::from_millis(200));
        if matches!(f.read_capped(&name, 16), Err(ReadRefusal::Missing)) {
            return;
        }
    }
}

#[cfg(not(feature = "dev-hooks"))]
fn dev_pause(_: &Path, _: &str) {}

fn run_inner(q: &RunLine, s: &Services, hooks: &Hooks) -> Result<Outcome<J>, Failure> {
    let started = Instant::now();
    let max = s.max_override.unwrap_or(q.max);
    let deadline = started + max;
    // The plan, read as itself from the held plans folder; then its claim (lock and mark).
    let plans = plans_folder(s, false)?.ok_or_else(|| no_plan(&q.plan))?;
    let pf = load_plan(&plans, &q.plan, s)?;
    let mut taken = take_claim(plans, &q.plan, &pf.job)?;
    // The job as saved now, by its id, still the plan's; paused, "Use this folder anyway" and a
    // share are the person's (judged by what was saved: nothing is opened).
    let (job, _) = pick(&pf.job.id, s)?;
    if !same_job(&job, &pf.job) {
        return Err(Failure::new("changed", "The job was changed in the window since the plan was made (its folders, mode, exclusions, old-version days or safety limit), so nothing was backed up; make a new plan.").with_state("job_changed"));
    }
    if read_state(&job, s).state().is_none_or(|x| x.paused) {
        return Err(Failure::refused("The job is paused (or its state could not be read): the person said not now, so nothing was backed up.", "paused"));
    }
    if job.adopt {
        return Err(needs_window(&["use_anyway_pending"]));
    }
    if on_share(&job.source) || on_share(&job.dest) {
        return Err(needs_window(&["share"]));
    }
    // The job's own data folder held, and the job's run lock taken in it: the tray's run of this
    // job (and its restore) waits from here until this run ends, and one of theirs makes this busy.
    let data_hold = Arc::new(hold_data(&job.id, s)?);
    let run_lock = take_run_lock(&data_hold)?;
    dev_pause(&s.paths.local_data, "locked");
    // Both folders walked and held until the end; the plan made again by the same rules plan
    // judged, on the folders held.
    let ends = check_ends(&job, &saved_jobs(s)?, s)?;
    let holds = hold_sides(&job, &ends.places_ok.0, &ends.places_ok.1)?;
    let b = build(&job.id, max, s)?;
    if !same_job(&b.job, &pf.job) {
        return Err(Failure::new("changed", "The job was changed in the window since the plan was made (its folders, mode, exclusions, old-version days or safety limit), so nothing was backed up; make a new plan.").with_state("job_changed"));
    }
    if !b.complete() {
        return Err(Failure::refused("The new plan was cut short (time or entry limits), so nothing was backed up.", "time_limit"));
    }
    // The same folders on the same volume as the plan saw (F20), and as this run holds them.
    if ident_text(b.src_id) != pf.source || ident_text(b.dst_id) != pf.dest || b.serial != pf.dest_serial || b.src_id != Some(holds.src_ident) || b.dst_id != Some(holds.dst_ident) {
        return Err(Failure::new("changed", "A folder of the job is another folder or volume than the plan's (another drive, a folder replaced), so nothing was backed up; make a new plan.").with_state("side_changed"));
    }
    // Every rule plan judged, again (`ready` in a plan file is never a key).
    let words = not_ready_words(&b);
    let window: Vec<&str> = words.iter().copied().filter(|w| matches!(*w, "safety_stop" | "use_anyway_pending" | "older_marker" | "share")).collect();
    if !window.is_empty() {
        return Err(needs_window(&window));
    }
    if words.contains(&"paused") {
        return Err(Failure::refused("The job is paused (or its state could not be read): the person said not now, so nothing was backed up.", "paused"));
    }
    if words.contains(&"no_space") {
        return Err(Failure::refused("The backup's drive has fewer free bytes than the plan copies, so nothing was backed up.", "no_space"));
    }
    if words.contains(&"nothing_to_do") {
        return Err(Failure::refused("The plan has nothing to do, so nothing was backed up.", "nothing_to_do"));
    }
    // Row for row: the digest of the new plan's rows is the saved one's.
    let bound = bind(&b)?;
    if bound.digest != pf.digest {
        let now: Vec<String> = bound.rows.iter().map(|(_, l)| l.clone()).collect();
        let (items, total) = diff_rows(&pf.rows, &now);
        return Err(rows_changed(items, total));
    }
    if !holds.still() {
        return Err(Failure::new("changed", "A folder of the job is not the folder this run holds (its path leads elsewhere now), so nothing was backed up.").with_state("side_changed"));
    }
    // From here the engine may change the backup: the record says so, on the disk first.
    let start = (s.now)();
    let data = s.data_dir(&job.id);
    let run_id = crate::versions::fresh_run_id(&job.dest, &data, &*s.zone, start);
    let mut mark = RunMark {
        state: "started".into(),
        plan: pf.id.clone(),
        job_id: job.id.clone(),
        job_name: job.name.clone(),
        owner_pid: Some(std::process::id()),
        owner_started: cli_runs::own_start(),
        run_id: Some(run_id.clone()),
        started_ms: Some((s.now_ms)()),
        ..RunMark::default()
    };
    if let Err(e) = taken.write(&mark) {
        return Err(Failure::new("io", "The run's record could not be written first, so nothing was backed up.").with_state("unmarked").with_detail(at_words(&e)));
    }
    taken.keep = true;
    dev_pause(&s.paths.local_data, "started");
    let eng = engine_run(&b, &bound, &holds, data_hold.clone(), s, hooks, deadline, start);
    dev_pause(&s.paths.local_data, "outcome");
    let side_moved = eng.side_moved || !holds.still();
    drop(holds);
    drop(run_lock);
    // A link that appeared in the job's data folder while the engine wrote there by path.
    let data_link = data_hold.list(10_000).is_ok_and(|l| l.entries.iter().any(|e| e.is_link()));
    drop(data_hold);
    let (result, mut error) = ran_result(&b, &bound, &eng, side_moved, q.limit, started, &mut mark, s);
    if data_link && error.as_ref().is_none_or(|e| e.code != "refused") {
        let f = Failure::new("partial", "A link appeared in the job's own data folder during the run; result says what was done.").with_state("data_link");
        mark.error_code = Some(f.code.into());
        mark.error_state = f.state.map(str::to_string);
        error = Some(f);
    }
    mark.ended_ms = Some((s.now_ms)());
    mark.owner_pid = None;
    mark.owner_started = None;
    let began = eng.out.record.is_some();
    mark.state = if began { "done".into() } else { "refused".into() };
    // Refused before it began (an end not there): nothing changed, the plan stays runnable.
    let _ = taken.write(&mark);
    Ok(Outcome { result: if began { Some(result) } else { None }, error })
}

/// The jobs as saved now (for the saved servers of the path rule).
fn saved_jobs(s: &Services) -> Result<Vec<Job>, Failure> {
    match read_jobs(s) {
        JobsFile::Read(v) => Ok(v),
        JobsFile::Missing => Ok(Vec::new()),
        JobsFile::Damaged => Err(Failure::refused("VibeBackup's job list is damaged, so no job could be read from it.", "jobs_damaged")),
        JobsFile::Unreadable(..) => Err(Failure::new("io", "VibeBackup's job list could not be read.").with_state("unreadable")),
    }
}

/// What the engine's run came to, beside its own output.
struct EngineOut {
    out: crate::run::Output,
    /// Rows the step check refused: key -> why (`changed`).
    refused: HashMap<String, &'static str>,
    /// Rows the engine offered the step check (refused or not).
    offered: std::collections::HashSet<String>,
    stopped: Option<&'static str>,
    side_moved: bool,
    /// Steps whose file or entry was gone by the time the engine acted (the operations saw it).
    gone: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Copies done whose extended attributes could not be carried.
    ea_lost: Arc<Mutex<std::collections::HashSet<String>>>,
}

/// The tray's own run of the job (`run::run`, as the tray calls it, `allow: None`: no Run anyway),
/// on this thread, a watcher beside it for the deadline, a stop request, the live numbers and the
/// two folders. Two hooks the tray never sets: the engine lists both trees through this companion's
/// `Tree` (`Control::list_with`: no link followed, each folder opened from the held folder by
/// identity), and right before each step (`Control::check_step`) both folders, by the paths the
/// engine opens, must still be the held ones (else the run stops there, `side_changed`), the
/// backup's old-versions folders must be no links, and the step must be one of the plan's rows with
/// the very entries the plan saw in both trees (kind, size, time, file id): a step that is not is
/// left as `changed` and the run goes on. The stop is the tray's Cancel: between two files.
#[allow(clippy::too_many_arguments)]
fn engine_run(b: &Built, bound: &Bound, holds: &Holds, data: Arc<guard::OwnFolder>, s: &Services, hooks: &Hooks, deadline: Instant, start: i64) -> EngineOut {
    use std::os::windows::io::AsRawHandle;
    let mut ctl = Control::default();
    // Every file operation of the run by handle, through the folders this run holds.
    let gone: Arc<Mutex<std::collections::HashSet<String>>> = Default::default();
    let ea_lost: Arc<Mutex<std::collections::HashSet<String>>> = Default::default();
    ctl.ops = Some(Box::new(HandleOps {
        src: Borrowed(holds._src_root.as_raw_handle() as HANDLE),
        dst: Borrowed(holds._dst_root.as_raw_handle() as HANDLE),
        store: Borrowed(holds._store.as_raw_handle() as HANDLE),
        roots: [(holds.src_path.clone(), holds.src_ident), (holds.dst_path.clone(), holds.dst_ident)],
        data,
        local: s.paths.local_data.clone(),
        job_id: b.job.id.clone(),
        token: crate::plan::temp_token(&b.job.id),
        kept: b.kept.clone(),
        src_ents: bound.src_ents.clone(),
        gone: gone.clone(),
        ea_lost: ea_lost.clone(),
    }));
    let cancel: Arc<AtomicI32> = ctl.cancel.clone();
    let side_moved = Arc::new(AtomicBool::new(false));
    let roots: Arc<[(PathBuf, FileId); 2]> = Arc::new([(holds.src_path.clone(), holds.src_ident), (holds.dst_path.clone(), holds.dst_ident)]);
    // The folders as they are, and if not: the run stops before anything more.
    let sides_hold = {
        let (roots, side_moved, cancel) = (roots.clone(), side_moved.clone(), cancel.clone());
        move || -> bool {
            if roots.iter().all(|(p, id)| root_still(p, *id)) {
                return true;
            }
            side_moved.store(true, Ordering::Relaxed);
            cancel.store(1, Ordering::Relaxed);
            false
        }
    };
    // The engine's listing: both trees by this companion's own Tree, within the run's deadline.
    let left = deadline.saturating_duration_since(Instant::now());
    let budget = Arc::new(Budget::new(left, s.entry_cap));
    let src_tree = Arc::new(Tree::source(b.src_c.clone(), b.src_id, budget.clone()));
    let dst_tree = Arc::new(Tree::new(b.dst_c.clone(), b.dst_id, budget));
    ctl.list_with = Some(Box::new(move |side: Side, rel: &str| match side {
        Side::Source => src_tree.list(rel),
        Side::Backup => dst_tree.list(rel),
    }));
    // The plan's rows by key, each taken once.
    let rows: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(bound.rows.iter().cloned().collect()));
    let refused: Arc<Mutex<HashMap<String, &'static str>>> = Default::default();
    let offered: Arc<Mutex<std::collections::HashSet<String>>> = Default::default();
    {
        let (src_c, src_id, dst_c, dst_id) = (b.src_c.clone(), b.src_id, b.dst_c.clone(), b.dst_id);
        let (rows, refused, offered, sides_hold) = (rows.clone(), refused.clone(), offered.clone(), sides_hold.clone());
        let probe = s.test_step.clone();
        ctl.check_step = Some(Box::new(move |op: &Op| {
            let (path, s_rel, d_rel) = op_paths(op);
            if let Some(p) = &probe {
                p(path);
            }
            if !sides_hold() {
                return false;
            }
            let key = op_key(op);
            locked(&offered).insert(key.clone());
            let Some(saved) = locked(&rows).remove(&key) else {
                locked(&refused).insert(key, "changed");
                return false;
            };
            let src = ent_or_word(s_rel.map_or(Ok(None), |r| ent_at(&src_c, src_id, r)));
            let dst = ent_or_word(d_rel.map_or(Ok(None), |r| ent_at(&dst_c, dst_id, r)));
            // A temp of the job's that a copy step already set aside (a run killed mid-copy left
            // it): the engine's own set-aside then finds nothing, as the tray's would.
            if matches!(op, Op::CleanTemp { .. }) && dst.is_null() {
                return true;
            }
            if op_line(op, &src, &dst) != saved {
                locked(&refused).insert(key, "changed");
                return false;
            }
            true
        }));
        let (local, steps, removal_seen) = (s.paths.local_data.clone(), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        // The dev pause points only (live checks): the checks are `check_step`'s, after it.
        let removals: std::collections::HashSet<String> = b.p.ops.iter().filter(|o| matches!(o, Op::Remove { .. } | Op::Leftover { .. })).map(|o| op_paths(o).0.to_string()).collect();
        ctl.before_step = Some(Box::new(move |rel: &str| {
            let n = steps.fetch_add(1, Ordering::Relaxed) + 1;
            dev_pause(&local, &format!("step:{n}"));
            if removals.contains(rel) && !removal_seen.swap(true, Ordering::Relaxed) {
                dev_pause(&local, "removal");
            }
        }));
        let local = s.paths.local_data.clone();
        let copied = Arc::new(AtomicBool::new(false));
        ctl.during_copy = Some(Box::new(move |_: &str| {
            if !copied.swap(true, Ordering::Relaxed) {
                dev_pause(&local, "copy");
            }
        }));
    }
    let data = s.data_dir(&b.job.id);
    let req = crate::run::Request { job: &b.job, allow: None, zone: &*s.zone, start, data: &data };
    let finished = AtomicBool::new(false);
    let why: Mutex<Option<&'static str>> = Mutex::new(None);
    let out = std::thread::scope(|sc| {
        sc.spawn(|| {
            let mut looks = 0u64;
            while !finished.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(LOOK_MS));
                looks += 1;
                // The folders between steps too (a long copy), about every half second.
                if looks.is_multiple_of(5) {
                    sides_hold();
                }
                let mut w = locked(&why);
                if w.is_none() && Instant::now() >= deadline {
                    *w = Some("time_limit");
                    ctl.cancel();
                }
                if w.is_none() && hooks.stop.is_some_and(|f| f()) {
                    *w = Some("stopped");
                    ctl.cancel();
                }
                drop(w);
                if let Some(f) = hooks.progress {
                    f(&ctl.snapshot());
                }
            }
        });
        let out = crate::run::run(&req, &ctl);
        finished.store(true, Ordering::Relaxed);
        out
    });
    let moved = side_moved.load(Ordering::Relaxed);
    let stopped = if moved { Some("side_changed") } else { *locked(&why) };
    let refused = locked(&refused).clone();
    let offered = locked(&offered).clone();
    EngineOut { out, refused, offered, stopped, side_moved: moved, gone, ea_lost }
}

fn counts_of(r: &Record) -> Counts {
    Counts { copied: r.copied, new: r.new, changed: r.changed, removed: r.removed, versioned: r.versioned, failed: r.failed, skipped: r.skipped, encrypted: r.encrypted, bytes: r.bytes }
}

fn counts_json(c: &Counts) -> J {
    obj! {
        "copied" => c.copied, "new" => c.new, "changed" => c.changed, "removed" => c.removed, "versioned" => c.versioned,
        "failed" => c.failed, "skipped" => c.skipped, "encrypted" => c.encrypted, "bytes" => c.bytes,
    }
}

fn rows_json(r: &RowCounts) -> J {
    obj! { "planned" => r.planned, "done" => r.done, "changed" => r.changed, "failed" => r.failed, "left" => r.left, "gone" => r.gone, "not_reached" => r.not_reached, "problems" => r.problems, "ea_not_copied" => r.ea_not_copied }
}

fn record_row_json(r: &RecordRow) -> J {
    let op = OP_VALUES.iter().copied().find(|w| *w == r.op);
    obj! { "path" => r.path.clone(), "op" => op, "result" => r.result.clone(), "why" => r.why.clone(), "step" => r.step.clone(), "cause" => r.cause.clone() }
}

/// The run's own file list (`runs\<id>.tsv`), read back through the job's data folder as itself:
/// each line's kind, path and note.
fn read_run_list(s: &Services, job_id: &str, run_id: &str) -> Vec<(crate::history::Kind, String, String)> {
    let Ok(runs) = guard::own_folder(&s.paths.local_data, &["jobs", job_id, "runs"], false) else { return Vec::new() };
    let Ok(b) = runs.read_capped(&format!("{run_id}.tsv"), LIST_CAP) else { return Vec::new() };
    String::from_utf8_lossy(&b)
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(4, '\t');
            let kind = kind_of_word(p.next()?)?;
            let path = p.next()?.to_string();
            p.next()?;
            Some((kind, path, p.next().unwrap_or("").trim_end_matches('\r').to_string()))
        })
        .collect()
}

/// run's result from the engine's own record, its file list and the step check's verdicts, and its
/// error: none (every step done), `partial` (some not done, or stopped: exactly what was done is
/// in the result), `refused` when the engine held the run or failed before it changed anything,
/// `not_found` when an end was not there. Every planned step is counted once: done, changed (not as
/// planned, left as it is), failed (the engine's own failure), left (the engine's own check before a
/// removal found it changed in the backup, or back in the source), gone (its file or entry was gone
/// by then) or not_reached (the run stopped first); the plan's problems are listed beside them. The
/// record (`mark`) gets the same.
#[allow(clippy::too_many_arguments)]
fn ran_result(b: &Built, bound: &Bound, eng: &EngineOut, side_moved: bool, limit: usize, started: Instant, mark: &mut RunMark, s: &Services) -> (J, Option<Failure>) {
    use crate::history::Kind as K;
    let Some(rec) = eng.out.record.as_ref() else {
        let f = Failure::new("not_found", "A folder of the job was not there when the run began (a drive or share went), so nothing was backed up.").with_state("not_connected");
        mark.error_code = Some(f.code.into());
        mark.error_state = f.state.map(str::to_string);
        return (J::Null, Some(f));
    };
    let (code, _) = message_code(rec);
    let result_word = result_word(rec.result);
    let stopped = if side_moved { Some("side_changed") } else { eng.stopped.filter(|_| rec.result == RunResult::Cancelled) };
    let was_stopped = rec.result == RunResult::Cancelled || side_moved;
    let lines = read_run_list(s, &b.job.id, &rec.id);
    let mut by_path: HashMap<&str, Vec<(K, &str)>> = HashMap::new();
    for (k, p, n) in &lines {
        by_path.entry(p.as_str()).or_default().push((*k, n.as_str()));
    }
    let failures: HashMap<&str, &str> = rec.failures.iter().map(|f| (f.path.as_str(), f.reason.as_str())).collect();
    let mut rows = RowCounts { planned: bound.rows.len() as u64, ..RowCounts::default() };
    let mut items: Vec<RecordRow> = Vec::new();
    let mut planned_paths = std::collections::HashSet::new();
    for (key, _) in &bound.rows {
        let v: serde_json::Value = serde_json::from_str(key).unwrap_or_default();
        let (op, path) = (v.get(0).and_then(|x| x.as_str()).unwrap_or_default().to_string(), v.get(1).and_then(|x| x.as_str()).unwrap_or_default().to_string());
        planned_paths.insert(path.clone());
        let row = |result: &str, why: Option<&str>, r: Option<Reason>| RecordRow { path: path.clone(), op: op.clone(), result: result.into(), why: why.map(str::to_string).or(r.map(|r| r.why.to_string())), step: r.and_then(|r| r.step).map(str::to_string), cause: r.and_then(|r| r.cause).map(str::to_string) };
        let lined = |kinds: &[K]| by_path.get(path.as_str()).is_some_and(|v| v.iter().any(|(k, _)| kinds.contains(k)));
        let skipped_note = by_path.get(path.as_str()).and_then(|v| v.iter().find(|(k, n)| *k == K::Skipped && note_code(*k, n).is_some_and(|c| c == "back_in_source" || c == "changed_since_compare")).map(|(k, n)| note_code(*k, n).unwrap_or("other")));
        if let Some(why) = eng.refused.get(key) {
            rows.changed += 1;
            items.push(row("changed", Some(why), None));
        } else if !eng.offered.contains(key) {
            // Never offered: the run stopped first, or the engine's own plan no longer had it.
            if was_stopped {
                rows.not_reached += 1;
                items.push(row("not_reached", None, None));
            } else {
                rows.changed += 1;
                items.push(row("changed", Some("changed"), None));
            }
        } else if let Some(reason) = failures.get(path.as_str()) {
            let r = reason_code(reason);
            if r.why == "changed_since_plan" {
                rows.changed += 1;
                items.push(row("changed", Some("changed"), None));
            } else {
                rows.failed += 1;
                items.push(row("failed", None, Some(r)));
            }
        } else if let Some(note) = skipped_note {
            rows.left += 1;
            items.push(row("left", Some(note), None));
        } else if matches!(op.as_str(), "make_folder" | "set_aside_temp") || lined(&[K::New, K::Changed, K::Removed, K::Renamed]) {
            // A folder made and a temp set aside leave no line; a temp the copy step already set
            // aside (after a run killed mid-copy) counts as done too.
            rows.done += 1;
            if locked(&eng.ea_lost).contains(&path) {
                rows.ea_not_copied += 1;
                items.push(row("done", Some("ea_not_copied"), None));
            }
        } else if locked(&eng.gone).contains(&path) {
            rows.gone += 1;
            items.push(row("gone", None, None));
        } else if was_stopped {
            // The step the stop cut short (a copy cancelled mid-file leaves the backup as it was).
            rows.not_reached += 1;
            items.push(row("not_reached", None, None));
        } else {
            rows.gone += 1;
            items.push(row("gone", None, None));
        }
    }
    // The plan's own problems (a folder that could not be read, a name that cannot be copied):
    // failed, outside the planned steps.
    for f in rec.failures.iter().filter(|f| !planned_paths.contains(&f.path)) {
        let r = reason_code(&f.reason);
        rows.problems += 1;
        items.push(RecordRow { path: f.path.clone(), op: String::new(), result: "failed".into(), why: Some(r.why.into()), step: r.step.map(str::to_string), cause: r.cause.map(str::to_string) });
    }
    let items_total = items.len() as u64;
    let counts = counts_of(rec);
    let versions_folder = (rec.versioned > 0).then(|| crate::versions::run_dir(&b.job.dest, &rec.id).to_string_lossy().into_owned());
    let name = named(&b.job);
    mark.run_id = Some(rec.id.clone());
    mark.result = Some(result_word.into());
    mark.message_code = Some(code.into());
    mark.counts = Some(counts.clone());
    mark.rows = Some(rows.clone());
    mark.items = items.iter().take(RECORD_ROWS).cloned().collect();
    mark.items_total = items_total;
    mark.versions_folder = versions_folder.clone();
    mark.stopped = stopped.map(str::to_string);
    let nothing_done = counts.copied == 0 && counts.removed == 0 && counts.versioned == 0;
    let not_done = rows.changed + rows.failed + rows.left + rows.gone + rows.not_reached;
    let error = match rec.result {
        RunResult::Held => Some(needs_window(&["safety_stop"]).with_detail(format!("The engine held the run before changing anything (it would remove {} and replace {}); its history records a held run, and the tray offers Run anyway.", rec.would_remove, rec.would_replace))),
        RunResult::Failed if nothing_done => Some(Failure::refused("The run failed before it changed anything (message_code says why), so nothing was backed up.", "run_failed")),
        RunResult::Failed => Some(Failure::new("partial", "The run failed part way (message_code says why); result says what was done before.").with_state("run_failed")),
        RunResult::Cancelled => Some(Failure::new("partial", "The run stopped before it was done (result says what was done); plan again for the rest.").with_state(stopped.unwrap_or("stopped"))),
        _ if rows.changed > 0 => Some(Failure::new("partial", "The run ran and some steps were left as they were because the folders changed since the plan (result says which); plan again for the rest.").with_state("rows_changed")),
        _ if not_done > 0 || rows.problems > 0 || rec.result == RunResult::Warnings => Some(Failure::new("partial", "The run ran and some steps or files were not done (result says which and why); plan again for the rest.").with_state("files_failed")),
        _ => None,
    };
    if let Some(e) = &error {
        mark.error_code = Some(e.code.into());
        mark.error_state = e.state.map(str::to_string);
    }
    let mut summary = match rec.result {
        RunResult::Held => format!("{name}: the run was stopped by the safety limit before it changed anything."),
        RunResult::Failed if nothing_done => format!("{name}: the run failed before it changed anything ({})", code.replace('_', " ")),
        _ => {
            let mut t = format!("{name}: {} copied, {} kept as old versions", count(counts.copied), count(counts.versioned));
            if not_done > 0 {
                t.push_str(&format!("; {} of {} steps not done", count(not_done), count(rows.planned)));
            }
            t.push('.');
            if counts.versioned > 0 {
                t.push_str(" Every file it replaced or removed was kept as an old version first.");
            }
            t
        }
    };
    if let Some(w) = stopped {
        summary = format!("The run stopped before it was done ({}): {summary}", w.replace('_', " "));
    }
    let list: Vec<J> = items.iter().take(limit).map(record_row_json).collect();
    let r = J::result(
        summary,
        vec![
            ("plan", J::from(mark.plan.clone())),
            ("job", job_ref(&b.job)),
            ("run_id", J::from(rec.id.clone())),
            ("result", J::from(result_word)),
            ("message_code", J::from(code)),
            ("counts", counts_json(&counts)),
            ("rows", rows_json(&rows)),
            ("items", J::Arr(list)),
            ("items_total", J::from(items_total)),
            ("more", J::from(items_total > limit as u64)),
            ("versions_folder", J::from(versions_folder)),
            ("stopped", J::from(stopped)),
            ("elapsed_ms", J::from(started.elapsed().as_millis() as u64)),
        ],
    );
    (r, error)
}

// ---------- the companion's own records: settled when their process died ----------

/// Whether a run had begun changing the backup, by its file list (the engine makes it right after
/// the safety limit and before its first step) and its history line: `yes` / `no`, and the record
/// when the engine wrote one (it ran to its end).
fn began_now(m: &RunMark, s: &Services) -> (&'static str, Option<Record>) {
    let Some(id) = m.run_id.as_deref().filter(|id| crate::time::parse_run_id(id).is_some()) else { return ("unknown", None) };
    if !crate::job::id_ok(&m.job_id) {
        return ("unknown", None);
    }
    let dir = s.data_dir(&m.job_id);
    let h = read_history(&Job { id: m.job_id.clone(), ..Job::default() }, s);
    if let Some(r) = h.runs.iter().rev().find(|r| r.id == id) {
        return ("yes", Some(r.clone()));
    }
    let list = guard::check_path(&crate::history::list_file(&dir, id), &s.cwd, s).ok().map(|c| std::fs::symlink_metadata(c.as_path()).is_ok());
    match list {
        Some(true) => ("yes", None),
        Some(false) => ("no", None),
        None => ("unknown", None),
    }
}

/// Every `started` mark whose owner is gone (no process of that pid with that start), settled as
/// `interrupted` under the plan's own lock (a live run holds it: then left), from a fresh read,
/// with what the job's own files say now (`began_now`). Only `only` when given. How many.
fn settle_orphans(s: &Services, only: Option<&str>) -> usize {
    let Ok(Some(plans)) = plans_folder(s, false) else { return 0 };
    let Ok(listing) = plans.list(100_000) else { return 0 };
    let mut settled = 0;
    for e in &listing.entries {
        let Some(id) = e.name.to_str().and_then(|n| n.strip_suffix(".applied")).filter(|id| is_plan_id(id)) else { continue };
        if only.is_some_and(|o| o != id) || !e.is_plain_file() {
            continue;
        }
        let Some(m) = read_run_mark(&plans, id) else { continue };
        if !matches!(m.state.as_str(), "started" | "claimed") || m.owner_pid.is_some_and(|pid| (s.alive)(pid, m.owner_started)) {
            continue;
        }
        let Ok(_lock) = plans.lock(&format!("{id}.lock")) else { continue };
        let Some(mut m) = read_run_mark(&plans, id).filter(|m| matches!(m.state.as_str(), "started" | "claimed")) else { continue };
        if m.owner_pid.is_some_and(|pid| (s.alive)(pid, m.owner_started)) {
            continue;
        }
        // Killed while it checked: nothing was changed, the plan may be run again.
        if m.state == "claimed" {
            m.state = "refused".into();
            m.ended_ms = Some((s.now_ms)());
            m.owner_pid = None;
            m.owner_started = None;
            m.error_code = Some("io".into());
            m.error_state = Some("interrupted".into());
            if plans.write(&format!("{id}.applied"), &serde_json::to_vec_pretty(&m).unwrap_or_default(), true).is_ok() {
                settled += 1;
            }
            continue;
        }
        let (began, rec) = began_now(&m, s);
        m.state = "interrupted".into();
        m.began = Some(began.into());
        if let Some(r) = &rec {
            m.result = Some(result_word(r.result).into());
            m.message_code = Some(message_code(r).0.into());
            m.counts = Some(counts_of(r));
        }
        m.ended_ms = Some((s.now_ms)());
        m.owner_pid = None;
        m.owner_started = None;
        m.error_code = Some("io".into());
        m.error_state = Some("interrupted".into());
        if plans.write(&format!("{id}.applied"), &serde_json::to_vec_pretty(&m).unwrap_or_default(), true).is_ok() {
            settled += 1;
        }
    }
    settled
}

fn ms_time(ms: Option<i64>) -> J {
    J::from(ms.and_then(core::rfc3339_ms))
}

/// An error recorded on the disk, rebuilt from its words (each one judged).
fn error_json(code: &Option<String>, state: &Option<String>) -> Option<J> {
    match code {
        None => Some(J::Null),
        Some(c) => {
            let code = ["partial", "io", "changed", "refused", "busy", "not_found"].into_iter().find(|x| x == c)?;
            let state = state.as_deref().and_then(|w| core::declared_state(&APP, w));
            Some(obj! { "code" => code, "state" => state })
        }
    }
}

/// A mark from the disk, rebuilt from its typed fields only, each one judged (words from the
/// lists, texts capped): None when it is not one of this app's.
fn mark_json(m: &RunMark, id: &str) -> Option<J> {
    let state = MARK_VALUES.iter().copied().find(|w| *w == m.state)?;
    let word = |list: &[&'static str], v: &Option<String>| -> Option<J> {
        match v {
            None => Some(J::Null),
            Some(t) => list.iter().copied().find(|w| *w == t).map(J::from),
        }
    };
    Some(obj! {
        "plan" => id,
        "state" => state,
        "began" => word(BEGAN_VALUES, &m.began)?,
        "run_id" => m.run_id.as_deref().filter(|r| crate::time::parse_run_id(r).is_some()).map(str::to_string),
        "started" => ms_time(m.started_ms),
        "ended" => ms_time(m.ended_ms),
        "result" => word(RESULT_VALUES, &m.result)?,
        "message_code" => word(MESSAGE_VALUES, &m.message_code)?,
        "counts" => m.counts.as_ref().map_or(J::Null, counts_json),
        "rows" => m.rows.as_ref().map_or(J::Null, rows_json),
        "stopped" => word(STOPPED_VALUES, &m.stopped)?,
        "error" => error_json(&m.error_code, &m.error_state)?,
    })
}

/// The companion's own records of a job, newest first: its runs' marks and its restores (each
/// rebuilt from typed fields; a thousand past what is shown read at most).
fn own_records(job: &Job, s: &Services) -> Result<(Vec<J>, Vec<J>), Failure> {
    let Some(plans) = plans_folder(s, false)? else { return Ok((Vec::new(), Vec::new())) };
    let listing = plans.list(100_000).map_err(|e| Failure::new("io", "VibeBackup's plans folder could not be listed.").with_detail(at_words(&e)))?;
    let names = |suffix: &str| -> Vec<String> {
        let mut v: Vec<String> = listing.entries.iter().filter(|e| e.is_plain_file()).filter_map(|e| e.name.to_str().and_then(|n| n.strip_suffix(suffix)).filter(|id| is_plan_id(id)).map(str::to_string)).collect();
        v.sort_unstable_by(|a, b| b.cmp(a));
        v.truncate(1020);
        v
    };
    let applies = names(".applied").iter().filter_map(|id| read_run_mark(&plans, id).filter(|m| m.job_id == job.id).and_then(|m| mark_json(&m, id))).collect();
    let restores = names(".restore").iter().filter_map(|id| read_restore(&plans, id).filter(|r| r.job_id == job.id).and_then(|r| restore_json(&r, id))).collect();
    Ok((applies, restores))
}

// ---------- restore ----------

/// A restore's record, `<id>.restore` in the plans folder: `pending` with its owner on the disk
/// before the temporary file is made, `copied` (with the copy's SHA-256) once the copy is checked
/// and before it takes its name, then `done` or `not_done`. A pending or copied record whose owner
/// is gone is settled by whether the file is there with the kept version's bytes
/// (`settle_restores`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct RestoreRec {
    state: String,
    job_id: String,
    path: String,
    run: String,
    /// The folder as checked (`Checked::shown`), and the names in it.
    to: String,
    name: String,
    temp: String,
    owner_pid: Option<u32>,
    owner_started: Option<i64>,
    started_ms: Option<i64>,
    ended_ms: Option<i64>,
    bytes: Option<u64>,
    sha256: Option<String>,
    error_code: Option<String>,
    error_state: Option<String>,
}

fn read_restore(plans: &guard::OwnFolder, id: &str) -> Option<RestoreRec> {
    plans.read_capped(&format!("{id}.restore"), MARK_CAP).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

fn restore_json(r: &RestoreRec, id: &str) -> Option<J> {
    let state = RESTORE_STATE_VALUES.iter().copied().find(|w| *w == r.state)?;
    let text = |t: &str| t.chars().take(PATH_CAP).collect::<String>();
    let file = Path::new(&r.to).join(&r.name);
    Some(obj! {
        "id" => id,
        "state" => state,
        "path" => text(&r.path),
        "run" => crate::time::parse_run_id(&r.run).map(|_| r.run.clone()),
        "to" => text(&r.to),
        "file" => text(&file.to_string_lossy()),
        "temp" => (state == "interrupted" && is_restore_temp(&r.temp)).then(|| r.temp.clone()),
        "bytes" => r.bytes,
        "started" => ms_time(r.started_ms),
        "ended" => ms_time(r.ended_ms),
        "error" => error_json(&r.error_code, &r.error_state)?,
    })
}

/// Every pending or copied restore record whose owner is gone, settled (`interrupted`) from a fresh
/// read: done when the file is in its folder, a plain file whose SHA-256 is the recorded copy's,
/// else not done (a temporary file it left is said by its record). How many.
fn settle_restores(s: &Services) -> usize {
    let Ok(Some(plans)) = plans_folder(s, false) else { return 0 };
    let Ok(listing) = plans.list(100_000) else { return 0 };
    let mut settled = 0;
    for e in listing.entries.iter().filter(|e| e.is_plain_file()) {
        let Some(id) = e.name.to_str().and_then(|n| n.strip_suffix(".restore")).filter(|id| is_plan_id(id)) else { continue };
        let Some(mut r) = read_restore(&plans, id) else { continue };
        if !matches!(r.state.as_str(), "pending" | "copied") || !restore_shape(&r) || r.owner_pid.is_some_and(|pid| (s.alive)(pid, r.owner_started)) {
            continue;
        }
        // Done only from a `copied` record (its hash taken from the checked copy) whose file is
        // there with that very hash.
        let there = r.state == "copied" && r.sha256.as_ref().is_some_and(|want| {
            let Ok(c) = guard::check_path(&Path::new(&r.to).join(&r.name), &s.cwd, s) else { return false };
            let Ok(w) = guard::walk(&c, guard::WalkRules { junctions: true, ..guard::WalkRules::default() }) else { return false };
            let Some(folder) = w.folder() else { return false };
            hash_at(folder, OsStr::new(&r.name)).is_some_and(|(h, _)| &h == want)
        });
        r.state = if there { "done".into() } else { "interrupted".into() };
        if !there {
            r.error_code = Some("io".into());
            r.error_state = Some("interrupted".into());
        }
        r.ended_ms = Some((s.now_ms)());
        r.owner_pid = None;
        r.owner_started = None;
        if plans.write(&format!("{id}.restore"), &serde_json::to_vec_pretty(&r).unwrap_or_default(), true).is_ok() {
            settled += 1;
        }
    }
    settled
}

/// A file in a held folder read whole as itself (`open_at`: no link followed, no placeholder
/// opened), hashed: its SHA-256 and its size.
fn hash_at(folder: &guard::Held, name: &OsStr) -> Option<(String, u64)> {
    use std::io::Read;
    let mut f = guard::open_at(folder, name).ok()?;
    let mut d = Digest::new()?;
    let mut buf = vec![0u8; RESTORE_PART];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf).ok()?;
        if k == 0 {
            break;
        }
        n += k as u64;
        if !d.add(&buf[..k]) {
            return None;
        }
    }
    Some((d.hex()?, n))
}

/// A restore record of this app's own writer's shape: a usable job id, a run id, a version path and
/// a file name as `restore` takes them, its temporary name's pattern, a SHA-256 when it says
/// copied, an owner, a start within the records' 30 days. Anything else is never settled.
fn restore_shape(r: &RestoreRec) -> bool {
    crate::job::id_ok(&r.job_id)
        && crate::time::parse_run_id(&r.run).is_some()
        && rel_path(&r.path).as_deref() == Some(r.path.as_str())
        && guard::check_new_name(OsStr::new(&r.name)).is_ok()
        && is_restore_temp(&r.temp)
        && r.owner_pid.is_some()
        && r.started_ms.is_some()
        && (r.state != "copied" || r.sha256.as_ref().is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())))
}

/// A restore's temporary name, as `restore_temp` makes it (a record's text is judged before it is
/// shown).
fn is_restore_temp(t: &str) -> bool {
    t.len() == 19 && t.starts_with("~vb") && t.ends_with(".tmp") && t[3..15].bytes().all(|b| b.is_ascii_hexdigit())
}

/// A random temporary name for a restore's copy (`~vb` and 12 hex digits `.tmp`).
fn restore_temp() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u32(std::process::id());
    format!("~vb{:012x}.tmp", h.finish() & 0xFFFF_FFFF_FFFF)
}

/// The guard's walk refusal for `--to`, in the family's words.
fn to_refused(given: &Path, w: guard::WalkRefusal) -> Failure {
    match w {
        guard::WalkRefusal::Missing { .. } => core::path_refusal(&APP, "--to folder", given, guard::Refusal::NoFolder),
        guard::WalkRefusal::NotAFolder => core::path_refusal(&APP, "--to folder", given, guard::Refusal::NotAFolder),
        guard::WalkRefusal::Changed => Failure::new("changed", "The --to folder changed while it was looked at, so nothing was written.").with_path(given),
        guard::WalkRefusal::Os(c) => Failure::refused("The --to folder could not be opened, so nothing was written.", "unknown_folder").with_path(given).with_detail(core::os_words(&std::io::Error::from_raw_os_error(c as i32))),
        w => Failure::refused("The --to folder is not a plain folder on this PC's own disks (a link at it or on the way to it, a share, a mapped drive), so nothing was written.", w.word()).with_path(given),
    }
}

/// `restore <job> <path> --run <id> --to <folder>`: the version picked from the backup's own store,
/// a copy written new into `--to` and checked, every step recorded first.
fn restore_cmd(q: &RestoreLine, s: &Services, call: &Call) -> Result<J, Failure> {
    let started = Instant::now();
    let deadline = started + s.max_override.unwrap_or(q.max);
    let (job, jobs) = pick(&q.job, s)?;
    let Some(to_text) = q.to.as_ref() else { return Err(needs_window(&["into_backup"])) };
    let ends = check_ends(&job, &jobs, s)?;
    if on_share(&job.dest) {
        return Err(Failure::refused("The job's backup is on a network share: restore reads this PC's own disks only this round, so nothing was written.", "share").with_path(&job.dest));
    }
    // --to: the path rule (an argument: a share only on a server with a drive letter mapped), the
    // output folder's rule (there, not VibeBackup's own, not Windows' when elevated), then walked
    // from its drive down (no link at it or on the way, this PC's own disks only).
    let given = Path::new(to_text);
    let to_c = guard::check_path(given, &s.cwd, s).map_err(|r| core::path_refusal(&APP, "--to folder", given, r))?;
    let (protected, _) = protected_with(vec![s.paths.config.clone(), s.paths.local_data.clone()], s.protect_system);
    guard::check_output_folder(&to_c, &protected, &*s.probe).map_err(|r| core::path_refusal(&APP, "--to folder", given, r))?;
    // A junction on the way (a Documents folder moved to another local disk) is judged by its
    // target and passed; a symbolic link is refused.
    let to_w = guard::walk(&to_c, guard::WalkRules { junctions: true, ..guard::WalkRules::default() }).map_err(|w| to_refused(given, w))?;
    if !to_w.is_folder() {
        return Err(core::path_refusal(&APP, "--to folder", given, guard::Refusal::NotAFolder));
    }
    // Never into a job's source or backup, or a folder inside one: by where the folders really
    // are (`guard::inside`: final paths and identities), each job's folders on this PC's own disks
    // (a share holds no local folder, and is never opened here).
    let local: Vec<PathBuf> = jobs.iter().filter(|j| crate::job::id_ok(&j.id)).flat_map(|j| [j.source.clone(), j.dest.clone()]).filter(|p| p.to_str().and_then(guard::server_of).is_none() && !on_share(p)).collect();
    match guard::inside(&to_c, &local) {
        Ok(false) => {}
        Ok(true) => return Err(needs_window(&["into_job_folder"])),
        Err(r) => return Err(core::path_refusal(&APP, "--to folder", given, r)),
    }
    // The version: the backup proven this job's (F20), then the store's own entries walked from
    // the backup's drive down by their exact names as versions lists them (no link, no odd or
    // short name, no placeholder: the walk refuses each), the last a regular file, no temp.
    let (dh, _) = open_destination(&job, &ends.places_ok.1)?;
    drop(dh);
    let no_version = || Failure::new("not_found", "The backup holds no old version at that path from that run (the path and the run must be exactly as versions lists them).").with_state("no_such_version").with_value(OsStr::new(&q.path));
    let parts: Vec<&str> = [crate::plan::STORE_DIR, "versions", q.run.as_str()].into_iter().chain(q.path.split('\\')).collect();
    let name = parts.last().copied().unwrap_or_default().to_string();
    if crate::plan::is_any_temp(&name) {
        return Err(no_version());
    }
    let vpath = guard::check_path(&parts.iter().fold(ends.places_ok.1.as_path().to_path_buf(), |p, x| p.join(x)), &s.cwd, s).map_err(|_| no_version())?;
    let vw = match guard::walk(&vpath, guard::WalkRules::default()) {
        Ok(w) if !w.is_folder() => w,
        Ok(_) | Err(guard::WalkRefusal::Missing { .. } | guard::WalkRefusal::NotAFolder | guard::WalkRefusal::Link | guard::WalkRefusal::OddName | guard::WalkRefusal::Placeholder) => return Err(no_version()),
        Err(w) => return Err(Failure::refused("The backup's old versions could not be read.", w.word()).with_path(&crate::versions::store(&job.dest))),
    };
    let stored = vw.names();
    if stored.len() < parts.len() || stored[stored.len() - parts.len()..].iter().zip(&parts).any(|(a, b)| a.to_str() != Some(*b)) {
        return Err(no_version());
    }
    guard::check_new_name(OsStr::new(&name)).map_err(|r| core::path_refusal(&APP, "restored file", Path::new(&name), r))?;
    let to_held = to_w.folder().ok_or_else(|| Failure::new("changed", "The --to folder changed while it was looked at, so nothing was written.").with_path(given))?;
    if guard::stat_at(to_held, OsStr::new(&name)).is_ok() {
        return Err(core::path_refusal(&APP, "restored file", &to_c.shown().join(&name), guard::Refusal::Exists));
    }
    // The record first (F17's order): pending, with its owner, before anything is made in --to.
    let plans = plans_folder(s, true)?.ok_or_else(|| Failure::new("io", "VibeBackup's plans folder could not be made, so nothing was written."))?;
    let rid = (0..50).map(|k| format!("{:015}-{:05}", (s.now_ms)().max(0) + k, std::process::id() % 100_000)).find(|id| matches!(plans.read_capped(&format!("{id}.restore"), 16), Err(ReadRefusal::Missing))).ok_or_else(|| Failure::new("io", "No free record id, so nothing was written."))?;
    let temp = restore_temp();
    let mut rec = RestoreRec {
        state: "pending".into(),
        job_id: job.id.clone(),
        path: q.path.clone(),
        run: q.run.clone(),
        to: to_c.shown().to_string_lossy().into_owned(),
        name: name.clone(),
        temp: temp.clone(),
        owner_pid: Some(std::process::id()),
        owner_started: cli_runs::own_start(),
        started_ms: Some((s.now_ms)()),
        ..RestoreRec::default()
    };
    let save = |r: &RestoreRec| plans.write(&format!("{rid}.restore"), &serde_json::to_vec_pretty(r).unwrap_or_default(), true);
    save(&rec).map_err(|e| Failure::new("io", "The restore's record could not be written first, so nothing was written.").with_state("unmarked").with_detail(at_words(&e)))?;
    dev_pause(&s.paths.local_data, "restore-pending");
    let made = AtomicBool::new(false);
    let outcome = restore_copy(&vw, &name, to_held, &temp, deadline, &mut rec, &save, s, &made);
    // The temp it made is never left on a failure this process lives through; one it did not make
    // (its name taken by something else) is never touched.
    if outcome.is_err() && made.load(Ordering::Relaxed) {
        let _ = guard::delete_at(to_held, OsStr::new(&temp));
    }
    rec.ended_ms = Some((s.now_ms)());
    rec.owner_pid = None;
    rec.owner_started = None;
    match &outcome {
        Ok(_) => rec.state = "done".into(),
        Err(f) => {
            rec.state = "not_done".into();
            rec.error_code = Some(f.code.into());
            rec.error_state = f.state.map(str::to_string);
        }
    }
    let _ = save(&rec);
    let bytes = outcome?;
    let _ = call;
    let file = to_c.shown().join(&name);
    Ok(J::result(
        format!("{}: an old version ({}) was saved as a new file and checked byte for byte; nothing else was changed.", named(&job), crate::format::bytes(bytes)),
        vec![
            ("job", job_ref(&job)),
            ("path", J::from(q.path.clone())),
            ("run", J::from(q.run.clone())),
            ("to", J::from(to_c.shown().to_string_lossy().into_owned())),
            ("file", J::from(core::lossy_os(file.as_os_str()).0)),
            ("bytes", J::from(bytes)),
            ("verified", J::from(true)),
            ("record", J::from(rid)),
        ],
    ))
}

/// The copy itself: the kept version read in parts as itself (each part through the store walked
/// again from the backup's drive, its identity, size and time the first part's: else
/// `changed_while_reading`), written into a temporary file made new inside the held `--to` folder,
/// flushed, read back and compared (SHA-256), recorded `copied`, then renamed to its name by the
/// folder's handle, never replacing anything. The bytes copied.
#[allow(clippy::too_many_arguments)]
fn restore_copy(vw: &guard::Walked, name: &str, to: &guard::Held, temp: &str, deadline: Instant, rec: &mut RestoreRec, save: &dyn Fn(&RestoreRec) -> Result<(), AtError>, s: &Services, made: &AtomicBool) -> Result<u64, Failure> {
    use std::io::Write;
    let mut out = guard::create_new_at(to, OsStr::new(temp)).map_err(|e| match e {
        AtError::Exists => Failure::new("io", "The restore's temporary name was taken, so nothing was written."),
        e => Failure::new("io", "The copy could not be made in the --to folder, so nothing was written.").with_detail(at_words(&e)),
    })?;
    made.store(true, Ordering::Relaxed);
    let mut d = Digest::new().ok_or_else(|| Failure::new("io", "SHA-256 is not available, so nothing was written."))?;
    let changed = || Failure::refused("The kept version changed while it was copied, so nothing was written.", "changed_while_reading");
    let (mut offset, mut stamp) = (0u64, None::<guard::Stamp>);
    loop {
        if Instant::now() >= deadline {
            return Err(Failure::refused("The copy was not done within --max, so nothing was written (the part copied was removed).", "time_limit"));
        }
        // The store walked again for each part (no handle in it kept between parts).
        let w = vw.rewalk().map_err(|_| changed())?;
        let folder = w.folder().ok_or_else(changed)?;
        let part = guard::read_part_at(folder, OsStr::new(name), offset, RESTORE_PART, stamp.as_ref()).map_err(|_| changed())?;
        drop(w);
        let (bytes, st) = match part {
            guard::Part::Read(b, st) => (b, st),
            guard::Part::Changed(_) => return Err(changed()),
        };
        stamp = Some(st);
        if bytes.is_empty() {
            break;
        }
        out.write_all(&bytes).map_err(|e| Failure::new("io", "The copy could not be written, so nothing was written.").with_detail(core::os_words(&e)))?;
        if !d.add(&bytes) {
            return Err(Failure::new("io", "SHA-256 failed, so nothing was written."));
        }
        offset += bytes.len() as u64;
    }
    if stamp.as_ref().is_some_and(|st| st.size != offset) {
        return Err(changed());
    }
    out.sync_all().map_err(|e| Failure::new("io", "The copy could not be flushed to the disk, so nothing was written.").with_detail(core::os_words(&e)))?;
    drop(out);
    let want = d.hex().ok_or_else(|| Failure::new("io", "SHA-256 failed, so nothing was written."))?;
    // Read back as itself and compared: only a whole, checked copy takes the name.
    match hash_at(to, OsStr::new(temp)) {
        Some((h, n)) if h == want && n == offset => {}
        _ => return Err(Failure::refused("The copy's bytes were not the kept version's, so it was removed and nothing was written.", "not_verified")),
    }
    rec.state = "copied".into();
    rec.bytes = Some(offset);
    rec.sha256 = Some(want);
    save(rec).map_err(|e| Failure::new("io", "The restore's record could not be written, so the copy was removed and nothing was written.").with_state("unmarked").with_detail(at_words(&e)))?;
    dev_pause(&s.paths.local_data, "restore-copied");
    guard::rename_at(to, OsStr::new(temp), OsStr::new(name)).map_err(|e| match e {
        AtError::Exists => core::path_refusal(&APP, "restored file", Path::new(name), guard::Refusal::Exists),
        e => Failure::new("io", "The copy could not take its name, so it was removed and nothing was written.").with_detail(at_words(&e)),
    })?;
    Ok(offset)
}

// ---------- background runs: `start run` on the family's run module (src/cli_runs.rs) ----------

/// A background run's last saved result (its whole `result` object), once its copy has taken its
/// file over: the panic's mark (`mark_failed`) writes it again with state failed.
static LIVE_RUN: Mutex<Option<J>> = Mutex::new(None);

/// The runs folder, for `refused_copy` (core's hooks get no services): set once in `run`.
static RUNS_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn runs_config(s: &Services) -> cli_runs::Config {
    let mut c = cli_runs::Config::new("vibebackup", s.paths.local_data.join("runs"), CHILD);
    c.read_cap = RUN_FILE_CAP;
    c.elevated = s.protect_system;
    c
}

/// A background run's document as its run file holds it: the envelope of `run`.
fn run_document(result: &J, error: Option<&Failure>) -> String {
    core::render(&APP, guard::elevation(), Some("run"), Some(result), error)
}

/// Core's panic hook, last (`App.on_panic`): a background run's file marked failed
/// (`cli_runs::panic_mark`), from its last saved result with only `state` and `summary` changed.
fn mark_failed(at: Option<&str>) {
    let last = match LIVE_RUN.try_lock() {
        Ok(g) => g.clone(),
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().clone(),
        Err(std::sync::TryLockError::WouldBlock) => None,
    };
    if let Some(result) = last {
        cli_runs::panic_mark(failed_document(result, at).as_bytes());
    }
}

/// The run file a panic leaves: the last saved result with only its state (failed) and summary
/// changed, and error internal with the panic's place in the code: `status` and `runs` read it back
/// as any other run file.
fn failed_document(mut result: J, at: Option<&str>) -> String {
    result.set("summary", "The background run failed before it was done; history has its record.");
    result.set("state", "failed");
    let f = Failure { detail: at.map(str::to_string), ..Failure::new("internal", INTERNAL) };
    run_document(&result, Some(&f))
}

/// Core refused the background copy's line before its body ran (`App.on_refused`): `start` hears
/// of it (`cli_runs::refuse_start`) instead of waiting in vain.
fn refused_copy(args: &[OsString], f: &Failure, _doc: &str) {
    let Some(id) = args.get(1).and_then(|a| a.to_str()).filter(|a| cli_runs::is_id(a)) else { return };
    let Some(dir) = RUNS_DIR.get().cloned() else { return };
    let r = with_state(cli_runs::Refusal::new(f.code, "The background run did not begin."), f.state);
    cli_runs::refuse_start(&cli_runs::Config::new("vibebackup", dir, CHILD), id, &r);
}

/// The run machinery's refusal with a failure's state word beside it, when it has one.
fn with_state(r: cli_runs::Refusal, st: Option<&'static str>) -> cli_runs::Refusal {
    match st {
        Some(w) => r.state(w),
        None => r,
    }
}

/// What the run machinery needs from VibeBackup: its error type, its path rule and reader, its
/// waits and its copy.
struct RunHost<'a> {
    svc: &'a Services,
}

impl cli_runs::Host for RunHost<'_> {
    type Err = Failure;
    fn refuse(&self, r: cli_runs::Refusal) -> Failure {
        let mut f = Failure::new(r.code, r.message);
        if let Some(p) = &r.path {
            f = f.with_path(p);
        }
        f.state = r.state.as_deref().and_then(|w| core::declared_state(&APP, w));
        f.detail = r.detail;
        f.items = r.items.into_iter().map(J::from).collect();
        f.value = r.value;
        f
    }
    fn read(&self, path: &Path, cap: u64, what: &'static str) -> Result<Vec<u8>, Failure> {
        let c = guard::check_path(path, &self.svc.cwd, self.svc).map_err(|r| core::path_refusal(&APP, what, path, r))?;
        guard::read_capped(&c, cap).map_err(|e| {
            let shown = c.shown();
            let p = shown.as_path();
            match e {
                ReadRefusal::Missing => Failure::new("not_found", "There is no such run file.").with_path(p),
                ReadRefusal::Io(io) => Failure::new("io", "The run file could not be read.").with_path(p).with_detail(core::os_words(&io)),
                ReadRefusal::TooBig => Failure::refused("That file is too big to be a run file.", "too_big").with_path(p),
                ReadRefusal::Device => Failure::refused("That names a device, not a file, so it is no run file.", "device").with_path(p),
                ReadRefusal::Link | ReadRefusal::Elsewhere => Failure::refused("That name leads elsewhere, so it is no run file.", e.word()).with_path(p),
                ReadRefusal::NotAFile => Failure::refused("That is not a file, so it is no run file.", "not_a_file").with_path(p),
            }
        })
    }
    fn check_output(&self, path: &Path) -> Result<(), Failure> {
        run_file_place(path, self.svc).map(|_| ())
    }
    fn pause(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn spawn(&self, args: &[OsString], dir: &Path) -> Result<cli_runs::Process, String> {
        (self.svc.spawn)(args, dir)
    }
    fn alive(&self, pid: u32, started: Option<i64>) -> bool {
        (self.svc.alive)(pid, started)
    }
}

/// A run file's place, as its background copy takes it over or the machinery reads a recorded
/// one: the path rule first, then the output rule (a file already there allowed), except that the
/// runs folder's own `<id>.json` is VibeBackup writing its own data.
fn run_file_place(p: &Path, s: &Services) -> Result<Checked, Failure> {
    let refused = |r: guard::Refusal| core::file_refusal(&APP, "run file", &[".json"], p, r);
    let c = guard::check_path(p, &s.cwd, s).map_err(refused)?;
    let own_name = c.as_path().file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".json")).is_some_and(cli_runs::is_id);
    let runs = s.paths.local_data.join("runs");
    if own_name && let Some(folder) = c.parent() {
        let is_runs = guard::inside(&folder, std::slice::from_ref(&runs)).map_err(refused)? && guard::contains(&folder, std::slice::from_ref(&runs)).map_err(refused)?;
        if is_runs {
            return match (s.probe)(&folder) {
                Probe::Folder => Ok(c),
                Probe::Unknown => Err(refused(guard::Refusal::UnknownFolder)),
                Probe::Elsewhere => Err(refused(guard::Refusal::LinkElsewhere)),
                Probe::Missing | Probe::File | Probe::Device => Err(refused(guard::Refusal::NoFolder)),
            };
        }
    }
    let (protected, _) = protected_with(vec![s.paths.config.clone(), s.paths.local_data.clone()], s.protect_system);
    guard::check_output(&c, &[".json"], true, &protected, &*s.probe).map_err(refused)?;
    Ok(c)
}

/// The local time now as `YYYYMMDD-HHMMSS` (a run id's start).
fn stamp(s: &Services) -> String {
    let now = (s.now_ms)();
    let off = core::local_offset_min(now.div_euclid(1000)).unwrap_or(0);
    let local = now.div_euclid(1000) + i64::from(off) * 60;
    let (y, m, d) = core::civil_from_days(local.div_euclid(86_400));
    let t = local.rem_euclid(86_400);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// A background run's brief result once it ended (counts only; history has the rows).
#[derive(Clone, Debug, PartialEq)]
struct RanBrief {
    result: &'static str,
    counts: Counts,
    rows: RowCounts,
    stopped: Option<&'static str>,
}

/// What a background run's run file says.
#[derive(Clone, Debug, PartialEq)]
struct RunNow {
    id: String,
    file: PathBuf,
    pid: Option<u32>,
    pid_started: Option<i64>,
    plan: String,
    state: cli_runs::RunState,
    phase: &'static str,
    files_done: u64,
    files_total: u64,
    bytes_done: u64,
    bytes_total: u64,
    ran: Option<RanBrief>,
    /// The error the run ended with: its code and state.
    error: Option<(&'static str, Option<&'static str>)>,
}

fn phase_word(p: crate::run::Phase) -> &'static str {
    use crate::run::Phase as P;
    match p {
        P::Starting => "starting",
        P::Comparing => "comparing",
        P::Copying => "copying",
        P::Removing => "removing",
        P::Tidying => "tidying",
    }
}

impl RunNow {
    fn summary(&self) -> String {
        match (self.state, &self.ran) {
            (cli_runs::RunState::Failed, _) => "The background run failed before it was done; history has its record.".to_string(),
            (cli_runs::RunState::Stopped, Some(a)) => format!("The background run was stopped: {} files copied, {} kept as old versions.", count(a.counts.copied), count(a.counts.versioned)),
            (cli_runs::RunState::Stopped, None) => "The background run was stopped before it backed up anything.".to_string(),
            (_, Some(a)) => format!(
                "The background run has ended ({}): {} files copied, {} kept as old versions, {} steps not done.",
                a.result,
                count(a.counts.copied),
                count(a.counts.versioned),
                count(a.rows.failed + a.rows.changed + a.rows.left + a.rows.gone + a.rows.not_reached)
            ),
            (cli_runs::RunState::Waiting, _) => "The background run is about to begin.".to_string(),
            _ if self.phase == "planning" || self.phase == "starting" => "The background run is checking the plan.".to_string(),
            _ => format!("The background run is backing up: {} of {} files.", count(self.files_done), count(self.files_total)),
        }
    }

    fn json(&self) -> J {
        let (file, lossy) = core::lossy_os(self.file.as_os_str());
        let mut run = obj! { "id" => self.id.clone(), "file" => file, "pid" => self.pid, "pid_started" => self.pid_started, "plan" => self.plan.clone() };
        if lossy {
            run.set("lossy", true);
        }
        let ran = self.ran.as_ref().map_or(J::Null, |a| obj! { "result" => a.result, "counts" => counts_json(&a.counts), "rows" => rows_json(&a.rows), "stopped" => a.stopped });
        J::result(
            self.summary(),
            vec![
                ("state", J::from(self.state.word())),
                ("run", run),
                ("phase", J::from(self.phase)),
                ("files_done", J::from(self.files_done)),
                ("files_total", J::from(self.files_total)),
                ("bytes_done", J::from(self.bytes_done)),
                ("bytes_total", J::from(self.bytes_total)),
                ("ran", ran),
            ],
        )
    }

    fn document(&self) -> String {
        let f = self.error.map(|(code, st)| {
            let mut f = Failure::new(code, run_error_message(code));
            f.state = st;
            f
        });
        run_document(&self.json(), f.as_ref())
    }

    /// A run file's result, rebuilt from its typed fields (each one judged); None when it is not a
    /// VibeBackup run's document.
    fn from_value(doc: &serde_json::Value, cfg: &cli_runs::Config) -> Option<RunNow> {
        use serde_json::Value as V;
        if doc.get("app")?.as_str()? != "vibebackup" || doc.get("command")?.as_str()? != "run" {
            return None;
        }
        let r = doc.get("result")?;
        let state = cfg.state(r.get("state")?.as_str()?)?;
        let m = r.get("run")?;
        let u = |v: &V, k: &str| v.get(k)?.as_u64();
        let ran = match r.get("ran")? {
            V::Null => None,
            a => {
                let c = a.get("counts")?;
                let w = a.get("rows")?;
                Some(RanBrief {
                    result: RESULT_VALUES.iter().copied().find(|x| Some(*x) == a.get("result").and_then(V::as_str))?,
                    counts: Counts {
                        copied: u(c, "copied")?,
                        new: u(c, "new")?,
                        changed: u(c, "changed")?,
                        removed: u(c, "removed")?,
                        versioned: u(c, "versioned")?,
                        failed: u(c, "failed")?,
                        skipped: u(c, "skipped")?,
                        encrypted: u(c, "encrypted")?,
                        bytes: u(c, "bytes")?,
                    },
                    rows: RowCounts { planned: u(w, "planned")?, done: u(w, "done")?, changed: u(w, "changed")?, failed: u(w, "failed")?, left: u(w, "left")?, gone: u(w, "gone")?, not_reached: u(w, "not_reached")?, problems: u(w, "problems")?, ea_not_copied: u(w, "ea_not_copied")? },
                    stopped: match a.get("stopped")? {
                        V::Null => None,
                        V::String(t) => Some(STOPPED_VALUES.iter().copied().find(|x| x == t)?),
                        _ => return None,
                    },
                })
            }
        };
        let error = match doc.get("error") {
            None => None,
            Some(e) => {
                let code = ["partial", "io", "internal", "refused", "busy", "not_found", "changed", "usage"].into_iter().find(|c| e.get("code").and_then(V::as_str) == Some(*c))?;
                let st = match e.get("state") {
                    None => None,
                    Some(x) => Some(core::declared_state(&APP, x.as_str()?)?),
                };
                Some((code, st))
            }
        };
        Some(RunNow {
            id: m.get("id")?.as_str().filter(|x| cli_runs::is_id(x))?.to_string(),
            file: PathBuf::from(m.get("file")?.as_str()?),
            pid: match m.get("pid")? {
                V::Null => None,
                x => Some(u32::try_from(x.as_u64()?).ok()?),
            },
            pid_started: match m.get("pid_started")? {
                V::Null => None,
                x => Some(x.as_i64()?),
            },
            plan: m.get("plan")?.as_str().filter(|x| is_plan_id(x))?.to_string(),
            state,
            phase: PHASE_VALUES.iter().copied().find(|x| Some(*x) == r.get("phase").and_then(V::as_str))?,
            files_done: u(r, "files_done")?,
            files_total: u(r, "files_total")?,
            bytes_done: u(r, "bytes_done")?,
            bytes_total: u(r, "bytes_total")?,
            ran,
            error,
        })
    }
}

/// A run's error, in our own fixed words (a run file's own message is never reprinted).
fn run_error_message(code: &str) -> &'static str {
    match code {
        "partial" => "The background run ended with part of its work not done.",
        "internal" => "The background run failed.",
        "io" => "The background run did not finish.",
        _ => "The background run did not do what was asked.",
    }
}

/// `start run <plan id>`: the run detached. The plan is read now as run reads it (gone, damaged,
/// run or being run: answered here, before a copy starts; the copy asks again).
fn start_run(q: &RunLine, call: &Call, s: &Services) -> Result<J, Failure> {
    plan_usable(q, s)?;
    let cfg = runs_config(s);
    let host = RunHost { svc: s };
    let out = call.file("--out");
    let shown_out = out.map(|o| o.path.shown());
    let first = |id: &str, file: &Path| {
        let r = RunNow { id: id.into(), file: shown_out.clone().unwrap_or_else(|| file.to_path_buf()), pid: None, pid_started: None, plan: q.plan.clone(), state: cli_runs::RunState::Waiting, phase: "starting", files_done: 0, files_total: 0, bytes_done: 0, bytes_total: 0, ran: None, error: None };
        r.document().into_bytes()
    };
    let line = core::command_line(call.parsed(), &call.world.cwd);
    let args = |_: &str, _: &Path| line.clone();
    let place = out.map(|o| (o.path.as_path(), call.overwrite));
    let st = cli_runs::start(&cfg, &host, cli_runs::Detach { place, stamp: stamp(s), first: &first, args: &args })?;
    let file = shown_out.unwrap_or_else(|| st.file.clone());
    let (file_text, lossy) = core::lossy_os(file.as_os_str());
    let mut run = obj! { "id" => st.id.as_str(), "file" => file_text, "pid" => st.pid, "pid_started" => st.pid_started, "plan" => q.plan.as_str() };
    if lossy {
        run.set("lossy", true);
    }
    Ok(J::result("A background run of the plan has begun.", vec![("run", run)]))
}

/// The plan of `q` as run would take it now, without claiming it: there, sound, not run, not being
/// run.
fn plan_usable(q: &RunLine, s: &Services) -> Result<(), Failure> {
    let plans = plans_folder(s, false)?.ok_or_else(|| no_plan(&q.plan))?;
    load_plan(&plans, &q.plan, s)?;
    match read_run_mark(&plans, &q.plan) {
        None => Ok(()),
        Some(m) if m.state == "refused" => Ok(()),
        Some(m) if m.state == "claimed" || (m.state == "started" && m.owner_pid.is_some_and(|pid| (s.alive)(pid, m.owner_started))) => Err(Failure::new("busy", "Another run of this plan is going, so nothing was backed up.").with_state("running")),
        Some(m) if m.state == "done" => Err(Failure::refused("This plan was run already (a plan is run once, history has its record), so nothing was backed up; make a new plan.", "done")),
        Some(_) => Err(Failure::refused("This plan's run was interrupted (its process ended), and a plan is run once, so nothing was backed up; make a new plan.", "interrupted")),
    }
}

/// The run file saved whole (`cli_runs::save`) and the panic's version kept current.
fn run_save(file: &Path, r: &RunNow) {
    let _ = cli_runs::save(file, r.document().as_bytes());
    if let Ok(mut g) = LIVE_RUN.lock() {
        *g = Some(r.json());
    }
}

/// The background copy: `_detached <id> <file> run <plan id> [...]`. Its own checks first (the
/// plan may have gone or been run since `start`): a refusal goes back to `start`; then it takes
/// over only the file `start` prepared (`cli_runs::take_over`: a slot and the run's lock), runs
/// with its numbers saved into the run file about every second, and a stop asked through `stop`
/// cancels the engine between two files as the tray's Cancel does.
fn detached(id: String, file: PathBuf, q: &RunLine, s: &Services) -> Outcome<J> {
    let cfg = runs_config(s);
    let host = RunHost { svc: s };
    if let Err(f) = plan_usable(q, s) {
        let r = with_state(cli_runs::Refusal::new(f.code, "The background run did not begin."), f.state);
        cli_runs::refuse_start(&cfg, &id, &r);
        return Outcome::fail(f);
    }
    let c = cli_runs::Child { id: id.clone(), file: file.clone(), command: "run".into(), rest: Vec::new() };
    let taken = match cli_runs::take_over(&cfg, &host, &c, false) {
        Ok(t) => t,
        Err(f) => return Outcome::fail(f),
    };
    let shown = guard::check_path(&file, &s.cwd, s).map(|k| k.shown()).unwrap_or_else(|_| file.clone());
    let now = Mutex::new(RunNow {
        id: id.clone(),
        file: shown,
        pid: Some(std::process::id()),
        pid_started: cli_runs::own_start(),
        plan: q.plan.clone(),
        state: cli_runs::RunState::Running,
        phase: "planning",
        files_done: 0,
        files_total: 0,
        bytes_done: 0,
        bytes_total: 0,
        ran: None,
        error: None,
    });
    run_save(&file, &locked(&now));
    #[cfg(feature = "dev-hooks")]
    if std::env::var("VIBEBACKUP_DEV_PANIC").as_deref() == Ok("detached") {
        panic!("a panic on purpose in a background run (VIBEBACKUP_DEV_PANIC)");
    }
    let last_save = Mutex::new(Instant::now());
    let progress = |live: &crate::run::Live| {
        let mut g = locked(&now);
        g.phase = phase_word(live.phase);
        g.files_done = live.files_done;
        g.files_total = live.files_total;
        g.bytes_done = live.bytes_done;
        g.bytes_total = live.bytes_total;
        let mut t = locked(&last_save);
        if t.elapsed() >= Duration::from_millis(RUN_SAVE_MS) {
            *t = Instant::now();
            run_save(&file, &g);
        }
    };
    let stop = || cli_runs::pending(&cfg, &id, "stop");
    let outcome = run_cmd(q, s, &Hooks { progress: Some(&progress), stop: Some(&stop) });
    let brief = outcome.result.as_ref().and_then(brief_of);
    let stopped_by_ask = brief.as_ref().is_some_and(|b| b.stopped == Some("stopped"));
    let state = if stopped_by_ask {
        cli_runs::RunState::Stopped
    } else if brief.is_some() {
        cli_runs::RunState::Done
    } else {
        cli_runs::RunState::Failed
    };
    {
        let mut g = locked(&now);
        g.state = state;
        g.phase = "ended";
        g.ran = brief;
        g.error = outcome.error.as_ref().map(|e| (e.code, e.state));
        run_save(&file, &g);
    }
    cli_runs::finish(&cfg, &id, state);
    drop(taken);
    outcome
}

/// The counts of a run's result, read back from the result just made (our own value).
fn brief_of(r: &J) -> Option<RanBrief> {
    let n = |o: &J, k: &str| match o.get(k) {
        Some(J::Uint(v)) => Some(*v),
        Some(J::Int(v)) => u64::try_from(*v).ok(),
        _ => None,
    };
    let c = r.get("counts")?;
    let w = r.get("rows")?;
    Some(RanBrief {
        result: RESULT_VALUES.iter().copied().find(|x| r.get("result").and_then(J::as_str) == Some(*x))?,
        counts: Counts {
            copied: n(c, "copied")?,
            new: n(c, "new")?,
            changed: n(c, "changed")?,
            removed: n(c, "removed")?,
            versioned: n(c, "versioned")?,
            failed: n(c, "failed")?,
            skipped: n(c, "skipped")?,
            encrypted: n(c, "encrypted")?,
            bytes: n(c, "bytes")?,
        },
        rows: RowCounts { planned: n(w, "planned")?, done: n(w, "done")?, changed: n(w, "changed")?, failed: n(w, "failed")?, left: n(w, "left")?, gone: n(w, "gone")?, not_reached: n(w, "not_reached")?, problems: n(w, "problems")?, ea_not_copied: n(w, "ea_not_copied")? },
        stopped: r.get("stopped").and_then(J::as_str).and_then(|t| STOPPED_VALUES.iter().copied().find(|x| *x == t)),
    })
}

/// A run whose copy is gone (killed, or ended by a crash the panic hook could not mark), settled
/// (F22, `cli_runs::settle`: only once no copy holds the run's lock): its file rewritten from its
/// own typed fields with state failed and error io `ended_unfinished`; its run's record is settled
/// too (`settle_orphans`). None when it could not be.
fn settle_dead(cfg: &cli_runs::Config, host: &RunHost, id: &str) -> Option<cli_runs::Settle> {
    let plan: Mutex<Option<String>> = Mutex::new(None);
    let rewrite = |rf: &cli_runs::RunFile| -> cli_runs::Settled {
        let mut r = RunNow::from_value(&rf.doc, cfg).filter(|r| r.id == id)?;
        *locked(&plan) = Some(r.plan.clone());
        r.state = cli_runs::RunState::Failed;
        r.phase = "ended";
        r.error = Some(("io", Some("ended_unfinished")));
        Some((cli_runs::RunState::Failed, r.document().into_bytes()))
    };
    let out = cli_runs::settle(cfg, host, id, &rewrite).ok();
    if let Some(p) = plan.into_inner().unwrap_or_else(|e| e.into_inner()) {
        settle_orphans(host.svc, Some(&p));
    }
    out
}

fn not_run_file(p: &Path) -> Failure {
    Failure::refused("That is not a VibeBackup run file.", "not_run_file").with_path(p)
}

fn status_cmd(arg: &OsStr, s: &Services) -> Result<J, Failure> {
    let cfg = runs_config(s);
    let host = RunHost { svc: s };
    let mut st = cli_runs::status(&cfg, &host, arg)?;
    let mut settled = false;
    if st.stale()
        && st.run.pid.is_some()
        && let cli_runs::Source::Id(id) = &st.source
        && matches!(settle_dead(&cfg, &host, id), Some(cli_runs::Settle::Rewritten(_)))
    {
        settled = true;
        st = cli_runs::status(&cfg, &host, arg)?;
    }
    let file = if st.source == cli_runs::Source::File { st.file.clone() } else { guard::check_path(&st.file, &s.cwd, s).map(|c| c.shown()).unwrap_or_else(|_| st.file.clone()) };
    let mut r = RunNow::from_value(&st.run.doc, &cfg).ok_or_else(|| not_run_file(&file))?;
    r.file = file;
    let mut result = r.json();
    if let Some((code, err_state)) = r.error {
        let mut e = obj! { "code" => code, "message" => run_error_message(code) };
        if let Some(sw) = err_state {
            e.set("state", sw);
        }
        result.set("error", e);
    }
    if st.stale() {
        result.set("stale", true);
    }
    if st.run.going {
        result.set("quiet_ms", st.run.quiet_ms());
    }
    if st.source == cli_runs::Source::File {
        result.set("source", J::from("file"));
    }
    if settled {
        result.set("settled", true);
    }
    Ok(result)
}

fn stop_said(ended: Option<&str>) -> String {
    match ended {
        Some(w) => format!("The run has ended: {w}."),
        None => "The run has ended.".to_string(),
    }
}

fn stop_cmd(id: &str, s: &Services) -> Outcome<J> {
    let (cfg, host) = (runs_config(s), RunHost { svc: s });
    match cli_runs::stop(&cfg, &host, id) {
        Err(f) if f.state == Some("gone") => match settle_dead(&cfg, &host, id) {
            Some(cli_runs::Settle::Rewritten(st) | cli_runs::Settle::Ended(st)) => Outcome::ok(J::result(stop_said(Some(st.word())), vec![("id", J::from(id)), ("state", J::from(st.word())), ("settled", J::from(true))])),
            _ => Outcome::fail(f),
        },
        Err(f) => Outcome::fail(f),
        Ok(cli_runs::Asked::Answer(state)) => {
            let state = cfg.state(&state).map(cli_runs::RunState::word);
            Outcome::ok(J::result(stop_said(state), vec![("id", J::from(id)), ("state", J::from(state))]))
        }
        Ok(cli_runs::Asked::Ended(st)) => Outcome::ok(J::result(stop_said(Some(st.word())), vec![("id", J::from(id)), ("state", J::from(st.word()))])),
        Ok(cli_runs::Asked::NoAnswer { state, quiet_ms }) => Outcome {
            result: Some(J::result("The run was asked to stop and has not finished yet.", vec![("id", J::from(id)), ("state", J::from(state.map(cli_runs::RunState::word))), ("quiet_ms", J::from(quiet_ms))])),
            error: Some(Failure::new("busy", "The run was asked to stop and has not finished within 10 seconds.").with_state("not_finished")),
        },
    }
}

/// The runs, newest first. A runs folder refused (a link at it or at the data folder, a share, ...)
/// is that refusal, never "no runs"; one that is simply not there is no runs.
fn runs_cmd(limit: usize, s: &Services) -> Result<J, Failure> {
    let cfg = runs_config(s);
    let host = RunHost { svc: s };
    let mut going = 0;
    let listing = cli_runs::list_checked(&cfg, &host, limit, |id, file, run, held| {
        let rewritten = run.stale(held) && run.pid.is_some() && matches!(settle_dead(&cfg, &host, id), Some(cli_runs::Settle::Rewritten(_)));
        let run = if rewritten { cli_runs::read_run(&cfg, &host, file).ok()? } else { run };
        let stale = run.stale(cli_runs::held(&cfg, id));
        let r = RunNow::from_value(&run.doc, &cfg).filter(|r| r.id == id)?;
        going += usize::from(run.going && !stale);
        let shown = guard::check_path(file, &s.cwd, s).map(|c| c.shown()).unwrap_or_else(|_| file.to_path_buf());
        Some(obj! { "id" => id, "file" => core::lossy_os(shown.as_os_str()).0, "state" => r.state.word(), "stale" => stale, "plan" => r.plan.clone(), "summary" => r.summary() })
    })?;
    Ok(core::runs_result(&APP, listing.total, listing.skipped, going, listing.more, listing.rows))
}
