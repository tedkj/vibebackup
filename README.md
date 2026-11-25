# VibeBackup

Backups that tell you everything is fine, and otherwise stay out of the way.

VibeBackup copies your folders to another disk, a USB drive or a NAS on a schedule. Whatever
changes or disappears at the source keeps its old version in the backup, and nothing is ever
deleted by surprise. It runs from the tray and costs nothing while it waits. It is written in Rust
with a native Slint interface, with no browser engine inside.

## What it does

- **Jobs:** a source folder, a destination folder (another disk, a USB drive or a
  `\\server\share` path), a schedule (every 15 minutes up to once a day, or by hand) and what to
  leave out. A one-click "Developer folders" set leaves out the rebuildable ones (`node_modules`,
  `target`, `dist` and friends).
- **Mirror or Copy:** Mirror makes the backup an exact copy of the source; Copy only adds new and
  changed files and never removes anything.
- **Old versions:** before a run replaces or removes a file in the backup, the old copy is moved to
  `.vibebackup\versions\` in the destination and kept 30 days (or 7, 90, 365, forever). Search
  them by name, put one back into the backup, or save a copy anywhere (your source folder too).
- **Safety limit:** a run that would remove or replace more than 500 files, or more than a quarter
  of the backup, stops before touching anything and asks you. Ransomware and accidental wipes look
  exactly like that.
- **Careful copies:** each file is copied to a temporary name and renamed into place only when it
  is whole, so a failed, locked or cancelled copy leaves the backup's file as it was. Links and
  junctions are never followed, and cloud files that aren't on this PC are skipped.
- **Stays out of the way:** missed runs (the PC was asleep or off) run once when it wakes, an
  unplugged drive or an offline NAS just waits, and notifications come only when something is
  wrong.

What it doesn't do: encryption, compression, cloud targets or shadow copies of open files (those
need admin rights). A file another program keeps locked is reported and tried again next run.

## What it touches on your PC

- Its settings in `%APPDATA%\com.tedkj.vibebackup` and each job's history in
  `%LOCALAPPDATA%\com.tedkj.vibebackup`.
- A small `.vibebackup` folder in each destination: the job's marker and the old versions.
- "Start with Windows" (on once your first job is saved, and you can turn it off) adds one entry
  under your own `HKEY_CURRENT_USER\...\Run`, so VibeBackup starts in the tray at login.

A backup run only reads the source folders: it never writes to them.

## What it connects to

Nothing, unless you press About's "Check this install": then it fetches the signed release list
from getvibeware.com to check that your copy is complete and matches the published release. No
updates are fetched, nothing is sent about you or your files.

## From a script or an AI agent

`VibeBackup-cli.exe`, installed beside `VibeBackup.exe` (by default in
`%LOCALAPPDATA%\Programs\VibeBackup`), is VibeBackup for scripts and AI agents: a console program
that answers with one JSON document on stdout (exit code 0 done, 1 not done, 2 wrong command
line), so `$x = & VibeBackup-cli.exe jobs` in PowerShell waits for it and captures the answer.
`VibeBackup-cli.exe help` describes every command, option, field and error code, so an agent that
has never seen VibeBackup can use it from that alone. Every answer says whether the command line
ran `elevated` (it never elevates itself, and needs no admin rights for anything). `--out
<file.json>` also writes the document to a file, on every outcome but a wrong command line; it is
refused before any work when its name does not end in `.json`, when its folder does not exist,
when it would land in VibeBackup's own data folders, elevated also in Windows, Program Files or a
Startup folder, or when a file is already there (unless `--overwrite`). A refusal carries a word
in `error.state`, never advice.

It backs up only by a ready plan, and then by the tray's own run. `plan <job>` changes nothing and
saves a ready dry run under a `plan_id` (30 days); `run <plan id>` takes the job's own run lock
(the tray then skips that job's beat and says it is busy; a run or restore of the tray's makes
`run` busy), plans again and runs only when the new plan is the saved one row for row (else
`changed`, with the rows that differ, and nothing done); each step is checked once more right
before it acts. A plan is run once. Every file a run replaces or removes in the backup goes to
the backup's old versions first, exactly as the tray's runs do, and the tray carries on from a
command line's run (and the reverse): the same history line, file list, old versions and
kept.txt. No undo: the old versions are the record, and `restore` saves a copy of one into a
folder you name. It never changes a job, pauses or resumes one, and never answers a person's
question: Run anyway after a safety stop, Use this folder anyway, the first run into a new or
emptied folder, a run of a paused job, putting an old version back into the backup or into the
source, and backing up a folder on a network share stay in the window and the tray
(`needs_window`, `paused`). Whether the tray is running a job only VibeBackup itself can tell
(`running` is null); a run that left a file list without a record shows as `last_run:
unfinished`.

| Command | What it does |
|---|---|
| `help` | Every command, option, default, example and result field |
| `version` | The app, its version, the contract version (2) and `elevated` |
| `jobs [--limit 100]` | The saved jobs and how each one stands: folders, mode, schedule, versions kept, paused, next run, the last run's result in code words (or that it did not finish); opens no source or destination; counts only in `summary` |
| `plan <job> [--limit 200] [--max 110s]` | A dry run: what a run would copy, replace, set aside and rename now, with counts, sizes, the safety limit's verdict and the free space measured on the backup's drive; changes nothing; a ready one gets a `plan_id`, else `not_ready` says why |
| `run <plan id> [--max 110s] [--limit 200]` | Back up once by a ready plan, with the tray's own run (up to 10 minutes; longer with `start run`) |
| `start run <plan id> [--max 24h]`, `status <run id>`, `stop <run id>`, `runs` | The same run in the background, its progress, the tray's Cancel for it, the runs of the last 30 days |
| `history <job> [--run <id>] [--limit 50]` | Past runs, newest first, and the command line's own runs and restores (a killed one settled by what is on the disk); with `--run`, that run's file list (failures first) |
| `versions <job> [--find <text>] [--limit 200] [--max 110s]` | The old versions in the backup, newest first; `--find` is plain text matched in the file name, letter case ignored |
| `restore <job> <path> --run <id> --to <folder> [--max 110s]` | A copy of one old version (its path and run exactly as `versions` lists them) saved new into a folder on this PC, under its own name, checked byte for byte; never over a file there, never into a job's source or backup |

Every file operation of a command line's run goes by handle, never by path: the tray's own run is
handed the command line's operations, which open each folder step by step as itself from the
folders the run holds, refuse a link or a file in a folder's place (that step fails,
`link_in_way`, and nothing is written through it), read a source file only through a handle proved
to be the plan's file (its file id, size and time) before a byte is read, write each copy to the
run's own temporary name inside the held backup folder (with its other data streams, such as a
download's mark, and its extended attributes, as the tray's copy keeps them) and rename it into
place, move every replaced or removed file into the old versions folder by folder (and find it
there before the step counts), and write the history line and file list through the job's own data
folder. The command line never empties a backup: whatever the job's safety limit says, a source
with no file while the backup would lose files, a run that would move every file of the backup to
old versions, and (with the job's limit off) a run that would remove more than half of the
backup's files, are left to the window (`safety_stop`; `safety.command_line_stop` says which).
kept.txt lines that are not paths inside the backup refuse the plan (`kept_list_bad`). Old
versions and old file lists are pruned by the tray's next run, and a file Windows keeps encrypted
is copied only by the tray (so it stays encrypted): `plan` lists such files as
`not_for_command_line`, never as a failure.

While `run` runs it holds the job's run lock, its source folder (with one entry in it, so it can be
neither renamed nor emptied), the backup folder, its `.vibebackup` folder and marker, each opened
with no delete sharing: none of them, and no folder above them, can be renamed or swapped for a
link until the run ends, and both folders are proved to be the held ones before every step and
about every half second during a long copy (else the run stops: `partial`, `side_changed`). A
link inside a folder is never listed, read or written through; one put in a folder's place during
the run leaves that folder's steps as `changed`. A killed run needs no repair: the next plan
compares afresh, and an unfinished copy of the job's own goes to old versions, never deleted.
`restore` writes a pending record first, then a temporary `~vb<12 hex>.tmp` made new inside the
`--to` folder (held open), checked, then renamed to its name without replacing anything; a killed
restore can leave that temporary file (history names it).

A job is named by its name or its id, as the window lists it: no command takes a job's folder
(the one folder an argument names is `restore`'s `--to`, on this PC's own disks). Its folders come
from what you saved in the window, so a backup on a network share is read there by `plan` and
`versions` because you saved it (`run` and `restore` open no share this round) (Windows finds that server by its name, so a one-label name may go out by
LLMNR or mDNS to the whole local network, or as a NetBIOS query); a share on this PC itself
(`\\localhost`, `\\127.0.0.1`) is never opened. A backup folder counts only when it carries this
job's marker: an empty, missing, unmarked or other job's folder is refused (`empty`,
`no_destination`, `no_marker`, `not_this_job`) and never read as this job's, so a wrong disk on the
same drive letter is caught. A link (symbolic link or junction) is never followed: inside a folder
it is left out as a run leaves it out, and a saved folder reached through one is refused
(`link_in_path`). A file kept only in the cloud is never opened, and nothing is downloaded. `plan`
and `versions` stop at `--max` (110 s by default; then `partial`, with what they had; a plan cut
short gives no safety verdict), and folders more than 256 levels deep are counted, not walked
(`partial`, `depth_cap`). File names
from your folders appear only as values in `plan`, `history --run` and `versions` lists, exactly as
on disk; `summary` never names a file, and run results and failures are code words, never the
window's sentences.

A real run against a test job (its paths shortened), trimmed where it says `...`:

```text
> VibeBackup-cli.exe plan Projects --limit 2
{
  "app": "vibebackup",
  "version": "0.1.0-preview",
  "contract": 2,
  "elevated": false,
  "command": "plan",
  "ok": true,
  "result": {
    "summary": "Projects: a run now would copy 3 files (14 B: 2 new, 1 changed) and move 1 file the source no longer has to old versions. The safety limit would not stop it. 186 GB free on the backup's drive. 1 thing could not be compared or backed up.",
    "job": {
      "id": "aaaaaaaaaaaa",
      "name": "Projects"
    },
    "job_state": "failed",
    "paused": false,
    ...
    "complete": true,
    "up_to_date": false,
    "counts": {
      "new_files": 2,
      "changed_files": 1,
      "bytes_to_copy": 14,
      "removed_files": 1,
      ...
    },
    "safety": {
      "max_files": 500,
      "max_percent": 25,
      "would_hold": false,
      ...
    },
    "items": [
      {
        "op": "remove",
        "path": "gone.txt",
        "folder": false,
        "files": 1,
        "bytes": 19,
        "in_the_way": false
      },
      {
        "op": "copy",
        "change": "changed",
        "path": "a.txt",
        "bytes": 4
      }
    ],
    "items_total": 5,
    "more": true,
    "problems": [
      {
        "path": "bad�.txt",
        "why": "not_unicode",
        "cause": null,
        "lossy": true
      }
    ],
    ...
  }
}
```

And the run of a ready plan (its paths shortened), trimmed where it says `...`:

```text
> VibeBackup-cli.exe run 001795607063937-64176
{
  "app": "vibebackup",
  ...
  "command": "run",
  "ok": true,
  "result": {
    "summary": "Live: 4 copied, 3 moved to old versions. Every file it replaced or removed was kept as an old version first.",
    "plan": "001795607063937-64176",
    "job": {
      "id": "b0b0b0b0b0b0",
      "name": "Live"
    },
    "run_id": "2026-11-25_124424",
    "result": "ok",
    "message_code": "none",
    "counts": {
      "copied": 4,
      "new": 3,
      "changed": 1,
      "removed": 3,
      "versioned": 4,
      ...
    },
    "rows": {
      "planned": 8,
      "changed": 0,
      "failed": 0,
      "not_reached": 0
    },
    "items": [],
    ...
    "versions_folder": "D:\\Backup\\.vibebackup\\versions\\2026-11-25_124424",
    "stopped": null,
    "elapsed_ms": 120
  }
}
```

It never opens a window or a dialog, never asks for administrator rights, never changes the
window's settings, jobs or state, never takes the app's own lock (only a job's run lock, for its
own run), never starts a program other than its own background copy (`start run`) and never
checks for updates. `VibeBackup.exe` itself is unchanged; the engine gained two hooks only the
command line sets (a step check and a listing of its own).

## Download

Get the installer from [Releases](https://github.com/tedkj/vibebackup/releases) or from
[getvibeware.com](https://getvibeware.com). It installs for your user only, without admin rights.
The installer and the app are code signed by "Open Source Developer Ted Kenneth Johansen" (the
certificate's name; right-click the file, Properties › Digital Signatures). The certificate is
new, so Windows SmartScreen may still warn before it runs. Compare the installer's SHA-256 with
the one in `SHA256SUMS.txt` on the release page:

```powershell
Get-FileHash .\VibeBackup_0.1.0-preview_x64-setup.exe
```

Uninstall it from Windows' Settings › Apps. Your jobs and their backups stay where they are.

## Building from source

You need a current stable Rust toolchain on Windows (the MSVC target).

```sh
cargo build --release --locked
```

The app is then at `target\release\vibebackup.exe`. `cargo run -- --tray` starts it in the tray
only, as at login.

### Building the installer

`installer\build.ps1` builds the app and its installer,
`target\release\bundle\VibeBackup_<version>_x64-setup.exe`. It needs the official NSIS 3.13:
download `nsis-3.13.zip` from SourceForge (SHA-256
`ba63dffc4410ee89193e1cb5a41989991bd77c61068da17e3156d136b7b0b3d8`) and unpack it to
`_tools\nsis-3.13` in the folder that holds this repository (`..\_tools\nsis-3.13`). The script
checks that whole folder against a pinned hash before it runs anything from it.
`installer\notices.ps1` writes `THIRD-PARTY-NOTICES.txt` for each build (every crate the app
links, with its licence text), and the installer puts it and `LICENSE` next to the app.

`vendor/` holds Slint's `i-slint-core` 1.18.1 with one small repaint fix; `vendor/README.md` says
what changed and why.

## License

[AGPL-3.0](LICENSE). Use it, change it, share it. If you hand out a changed version, or run one as
a service for other people, you share your changes under the same license. Slint is used under
its GPLv3 option.

Made in Norway by Ted K. Johansen.
