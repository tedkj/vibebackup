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
