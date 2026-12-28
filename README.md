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
  of the backup when that is more than 20 files, stops before touching anything and asks you. It
  catches mass changes such as an accidental wipe, but it does not make the backup ransomware-proof:
  keep another copy offline or off-site too.
- **Careful copies:** each file is copied to a temporary name and renamed into place only when it
  is whole, so a failed, locked or cancelled copy leaves the backup's file as it was. Links and
  junctions are never followed, and cloud files that aren't on this PC are skipped.
- **Stays out of the way:** missed runs (the PC was asleep or off) run once when it wakes, an
  unplugged drive or an offline NAS just waits, and notifications come only when something is
  wrong.

What it doesn't do: encryption, compression, cloud targets or shadow copies of open files (those
need admin rights). A file another program keeps locked is reported and tried again next run.

Run it as yourself, not as administrator. It needs no admin rights, and it copies files by their
path, so a copy running as administrator could be steered by another program into places your
own account cannot write.

## What it touches on your PC

- Its settings in `%APPDATA%\com.tedkj.vibebackup` and each job's history in
  `%LOCALAPPDATA%\com.tedkj.vibebackup`.
- A small `.vibebackup` folder in each destination: the job's marker and the old versions.
- "Start with Windows" (on once your first job is saved, and you can turn it off) adds one entry
  under your own `HKEY_CURRENT_USER\...\Run`, so VibeBackup starts in the tray at login.
- Run from a USB stick (or with a file named `portable` next to the exe) it keeps its settings,
  jobs and history in `VibeBackup-data` beside the exe instead, and writes nothing to the PC's
  profile or registry besides the backups you make. A copy on the drive that holds Windows or your
  AppData folder is never taken for a stick; only a file named `portable` makes it portable.
  Windows itself still records that a program
  ran (Prefetch, recent-programs lists) and the folders you pick. A portable copy never starts with
  Windows: its jobs run on their schedule while it is open. Its locks are plain files in
  `VibeBackup-data\local` that go when it closes, so it works on FAT32 and exFAT sticks and for any
  Windows account. A folder on the stick's own drive is saved without its letter, so a job still
  works when the stick gets another letter; folders on other drives are saved as typed. The same
  goes for a copy made portable by the `portable` file: folders on the copy's own drive travel with
  the copy, whatever letter the drive gets. A job saved
  on another PC does not run on its schedule until you press its Run once on this PC, since a
  folder such as `C:\Users\...` is another folder here (and a mirror would carry its removals into
  the backup); after that it is this PC's. The same goes for a job with no PC saved with it, such
  as one in a job list copied over from an installed copy. A portable copy runs beside an installed one, each over
  its own jobs. On a stick that can't be written, the saved settings and jobs are read, changes
  last until VibeBackup closes, and no backup runs.

A backup run only reads the source folders: it never writes to them.

## What it connects to

Nothing, unless you press About's "Check this install": then it fetches the signed release list
from getvibeware.com to check that your copy is complete and matches the published release. No
updates are fetched, nothing is sent about you or your files.

The check of the files' signatures stays offline, so it does not ask whether the signing
certificate was revoked. It compares each file with the signed release list instead. An old copy
of that list can hide that a newer version exists. It cannot make a changed file pass.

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
kept.txt. No undo: the old versions are the record, and `restore` puts one back. What you saved in
the window decides, as in the tray: a job on a mapped drive or a network share is backed up there;
the first run into a new, empty or older VibeBackup's folder, or into one you said Use this folder
anyway to, claims it as the tray's first run does (`first_run` in the plan); a paused job runs once
by a plan, as the window's play button runs it; the job's own safety limit holds a run as the tray's
does (a limit switched off is off), and `plan --run-anyway` is the window's Run anyway, bound to
exactly the numbers that plan saw. It never adds, changes, pauses, resumes or removes a job: that
stays in the window. Whether the tray is running a job only VibeBackup itself can tell (`running`
is null); a run that left a file list without a record shows as `last_run: unfinished`.

| Command | What it does |
|---|---|
| `help` | Every command, option, default, example and result field |
| `version` | The app, its version, the contract version (2) and `elevated` |
| `jobs [--limit 100]` | The saved jobs and how each one stands: folders, mode, schedule, versions kept, paused, next run, the last run's result in code words (or that it did not finish); opens no source or destination; counts only in `summary` |
| `plan <job> [--limit 200] [--max 110s] [--entries 2000000] [--run-anyway]` | A dry run: what a run would copy, replace, set aside and rename now (a first run too), with counts, sizes, the safety limit's verdict and the free space measured on the backup's drive; changes nothing; a ready one gets a `plan_id`, else `not_ready` says why; `--max` up to 24 h, `--entries` up to 50 million |
| `run <plan id> [--max 110s] [--limit 200]` | Back up once by a ready plan, with the tray's own run (up to 10 minutes; longer with `start run`) |
| `start run <plan id> [--max 24h]`, `status <run id>`, `stop <run id>`, `runs` | The same run in the background, its progress, the tray's Cancel for it, the runs of the last 30 days |
| `history <job> [--run <id>] [--limit 50]` | Past runs, newest first, and the command line's own runs and restores (a killed one settled by what is on the disk); with `--run`, that run's file list (failures first) |
| `versions <job> [--find <text>] [--limit 200] [--max 110s]` | The old versions in the backup, newest first; `--find` is plain text matched in the file name, letter case ignored |
| `restore <job> <path> --run <id> (--into-backup \| --to <folder> [--as <name>] [--replace]) [--max 110s]` | One old version (its path and run exactly as `versions` lists them) put back, checked byte for byte: into the backup (the file there set aside as an old version first, as the window's Restore), into the source (the file there renamed `name (before restore).ext` first, as the window does) or into any folder on this PC, a mapped drive or a saved job's share (a file of that name refused unless `--replace`, which renames it aside the same way); never into a backup folder by `--to` |

Every file operation of a command line's run goes by handle, never by path: the tray's own run is
handed the command line's operations, which open each folder step by step as itself from the
folders the run holds, refuse a link or a file in a folder's place (that step fails,
`link_in_way`, and nothing is written through it), read a source file only through a handle proved
to be the plan's file (its file id, size and time) before a byte is read, write each copy to the
run's own temporary name inside the held backup folder (with its other data streams, such as a
download's mark, and its extended attributes, as the tray's copy keeps them) and rename it into
place, move every replaced or removed file into the old versions folder by folder (and find it
there before the step counts), and write the history line and file list through the job's own data
folder. On a mapped drive or a saved job's share the same operations go to that server; where it
gives no file ids, a file is proved the plan's by its size and time, and a folder by where Windows
says it is. A first run claims its folder the same way, after the new plan matched the saved one
and before anything else: missing folders made one by one as themselves, the marker written, and
for a folder you said Use this folder anyway to, what was in it recorded first in kept.txt (never
removed, replaced or renamed) and another job's old versions set aside whole. kept.txt lines that
are not paths inside the backup refuse the plan (`kept_list_bad`). Old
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
`restore` writes a pending record first, then a temporary file made new inside the folder (held
open), checked, then the file in its place renamed aside (or set aside into old versions) and the
copy renamed to its name without replacing anything; a killed restore can leave that temporary
file (history names it). A file comes back under its own name, also one Windows treats specially
(a shortcut, `desktop.ini`), as the window's Save as gives it back.

A job is named by its name or its id, as the window lists it: no command takes a job's folder
(the one folder an argument names is `restore`'s `--to`). Its folders come from what you saved in
the window, so a backup on a network share is read, backed up into and restored from there because
you saved it, as the tray does on every scheduled run (Windows finds that server by its name, so a
one-label name may go out by LLMNR or mDNS to the whole local network, or as a NetBIOS query); a
server named only in a plan file, a record, kept.txt or a marker is never contacted, and a share
on this PC itself (`\\localhost`, `\\127.0.0.1`) is never opened. A backup folder counts when it
carries this job's marker, or when the tray's first run would claim it; another job's folder, or
one with files and no marker, is refused (`not_this_job`, `no_marker`) unless you said Use this
folder anyway in the window, so a wrong disk on the same drive letter is caught. A link (symbolic
link or junction) is never followed: inside a folder
it is left out as a run leaves it out, and a saved folder reached through one is refused
(`link_in_path`). A file kept only in the cloud is never opened, and nothing is downloaded. `plan`
and `versions` stop at `--max` (110 s by default, up to 24 h; then `partial`, with what they had; a plan cut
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
  "version": "0.8.0",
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
own run or a restore into the backup), never starts a program other than its own background copy
(`start run`) and never checks for updates. Not yet from the command line: adding, changing,
pausing or removing a job (the tray keeps its jobs in memory and saves them itself), copying a file
Windows keeps encrypted (the tray's run copies it), and `start plan` / `start restore` (`--max`
goes up to 24 hours in the foreground). `VibeBackup.exe` itself is unchanged; the engine gained
hooks only the command line sets (a step check, a listing and the file operations of its own).

A background run (`start run`) leaves the terminal's job when the job allows it, so it keeps
running after the terminal closes. `stop <run id>` ends it. With `--out <file> --overwrite`, the
old file is gone once the run starts.

The command line's shared plumbing (`cli_guard`, `cli_core` and `cli_runs`) is the
[`vibeware-cli`](https://github.com/tedkj/vibeware-cli) library, the same for every VibeWare app. Not every app uses every part of it.

## Download

Get the installer from [Releases](https://github.com/tedkj/vibebackup/releases) or from
[getvibeware.com](https://getvibeware.com). It installs for your user only, without admin rights.
The installer, the uninstaller, `VibeBackup.exe` and `VibeBackup-cli.exe` are code signed by
"Open Source Developer Ted Kenneth Johansen" (the
certificate's name; right-click the file, Properties › Digital Signatures). Compare the installer's SHA-256 with
the one in `SHA256SUMS.txt` on the release page:

```powershell
Get-FileHash .\VibeBackup_0.8.0_x64-setup.exe
```

Builds are not reproducible yet. The hash and the signature show that your download is the
published file. They do not show that it was built from this source.

Uninstall it from Windows' Settings › Apps. The uninstaller removes both exes, the uninstaller
itself, the licence files, the Start menu shortcut, the install folder (by default
`%LOCALAPPDATA%\Programs\VibeBackup`) when nothing else is left in it, the "Start with Windows"
entry and the uninstall entry under `HKEY_CURRENT_USER`. Your jobs and their backups stay where
they are: the settings in `%APPDATA%\com.tedkj.vibebackup`, the history and the command line's
plans and runs in `%LOCALAPPDATA%\com.tedkj.vibebackup`, and the `.vibebackup` folder with the old
versions in each backup. A `VibeBackup-data` folder beside the exe stays too, and the uninstaller
says where it is. Delete those yourself to remove everything.

There is a portable copy too, `VibeBackup_<version>_x64-portable.zip`, on the same release page:
the same two signed exes with a file named `portable` beside them, and no installer. Unzip it
anywhere and start `VibeBackup.exe`; it keeps what it saves in `VibeBackup-data` next to the exe.
Its SHA-256 is in `SHA256SUMS.txt` as well.

## Building from source

You need Rust on Windows (the MSVC target). `rust-toolchain.toml` pins Rust 1.99.1, and rustup
picks it up by itself.

```sh
cargo build --release --locked
```

The app is then at `target\release\vibebackup.exe`. `cargo run -- --tray` starts it in the tray
only, as at login.

The test suites are kept out of this repository. Comments in the code that name a file under
`tests/` refer to them. Mentions of SPEC or DECISIONS in comments
point to the author's own notes, which are not published.

`cargo audit` reports 0 vulnerabilities, and a handful of "unmaintained" notices for crates that
the UI toolkit (Slint) pulls in. Those have no fixed version upstream yet.
One advisory is set aside in `.cargo/audit.toml`: RUSTSEC-2026-0724 in `zbus`, a crate for
Linux desktops that is not part of the Windows app.

### Building the installer

`installer\build.ps1` builds the app and its installer,
`target\release\bundle\VibeBackup_<version>_x64-setup.exe`, and the portable zip beside it. It needs the official NSIS 3.13:
download `nsis-3.13.zip` from SourceForge (SHA-256
`ba63dffc4410ee89193e1cb5a41989991bd77c61068da17e3156d136b7b0b3d8`) and unpack it to
`_tools\nsis-3.13` in the folder that holds this repository (`..\_tools\nsis-3.13`). The script
checks that whole folder against a pinned hash before it runs anything from it.
`installer\notices.ps1` writes `THIRD-PARTY-NOTICES.txt` for each build (every crate the app
links, with its licence text), and the installer puts it and `LICENSE` next to the app.

`vendor/` holds no patched crate any more: Slint 1.19.1 has the repaint fix the old copy of
`i-slint-core` carried; `vendor/README.md` says more.

## License

[AGPL-3.0](LICENSE). Use it, change it, share it. If you hand out a changed version, or run one as
a service for other people, you share your changes under the same license. Slint is used under
its GPLv3 option.

Made in Norway by Ted K. Johansen.
