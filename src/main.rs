// VibeBackup: one process, no browser engine, the software renderer. It lives in the tray;
// the window exists only while it is open.
#![windows_subsystem = "windows"]

use slint::{Timer, TimerMode};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use vibebackup::controller::{App, Env, Shell};
use vibebackup::instance::{self, Begin, Reach, Refusal};
use vibebackup::tray::{self, Tray};

/// The real release-list fetcher (WinHTTP), the exe's alone: it is in no test build, not the
/// lib's, not the integration tests', not this exe's own unit tests', so no test can go online
/// (tests/pe.rs checks this line).
#[cfg(not(test))]
mod net;

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Live checks only (dev-hooks): a line in VIBEBACKUP_DEV_HOME\dev.log.
#[allow(unused_variables)]
fn dev_log(what: &str) {
    #[cfg(feature = "dev-hooks")]
    if let Some(home) = std::env::var_os("VIBEBACKUP_DEV_HOME") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(PathBuf::from(home).join("dev.log")) {
            let _ = writeln!(f, "{} {what}", vibebackup::time::now());
        }
    }
}

/// A start that does not run says why, in a plain message box (there is no window yet).
fn tell(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
    let (text, title) = (vibebackup::host::wide(text), vibebackup::host::wide("VibeBackup"));
    // SAFETY: NUL-terminated strings that live through the call; no owner window.
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

/// What a start beside a running VibeBackup says (None: nothing, it was asked to open its
/// window, or this is a login start). Each fits its case.
fn already_running(reach: Reach) -> Option<&'static str> {
    match reach {
        Reach::Asked | Reach::Quiet => None,
        Reach::Alone => Some("VibeBackup is already running: open it from its icon in the tray."),
        Reach::Elevated => Some("VibeBackup is already running as administrator: open it from its icon in the tray. To run it without administrator rights, quit that one from the tray first."),
        Reach::Normal => Some("VibeBackup is already running without administrator rights: open it from its icon in the tray. To run it as administrator instead, quit that one from the tray first."),
    }
}

/// A login start that cannot run says so without a window, the way the app tells a
/// problem: its tray icon, red, and a balloon. A click on either (or the menu) shows the whole
/// text, and the start leaves. With no tray, the message box.
fn tell_at_login(text: &str) {
    let full = text.to_string();
    let Some(icon) = Tray::new(tray::State::Error, "VibeBackup is not running: click for why", move |ev| {
        if ev != tray::Event::Quit {
            tell(&full);
        }
        let _ = slint::quit_event_loop();
    }) else {
        return tell(text);
    };
    icon.notify("VibeBackup is not running", text, 2);
    #[cfg(feature = "dev-hooks")]
    if let Ok(secs) = std::env::var("VIBEBACKUP_DEV_QUIT_AFTER").map(|s| s.parse::<u64>().unwrap_or(10)) {
        Timer::single_shot(Duration::from_secs(secs), || {
            dev_log("dev quit");
            let _ = slint::quit_event_loop();
        });
    }
    let _ = slint::run_event_loop_until_quit();
    drop(icon);
}

fn with_app(f: impl FnOnce(&App)) {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(a) = app {
        f(&a);
    }
}

#[derive(Default)]
struct WindowsShell {
    tray: RefCell<Option<Rc<Tray>>>,
}

impl Shell for WindowsShell {
    fn pick_folder(&self, owner: Option<isize>, title: &str, start: Option<PathBuf>, done: Box<dyn FnOnce(Option<PathBuf>) + Send>) {
        vibebackup::dialogs::pick_folder(owner, title, start, done);
    }

    fn save_file(&self, owner: Option<isize>, title: &str, start: Option<PathBuf>, name: &str, done: Box<dyn FnOnce(Option<PathBuf>) + Send>) {
        vibebackup::dialogs::save_file(owner, title, start, name, done);
    }

    fn reveal(&self, path: &Path, select: bool) -> Result<(), String> {
        vibebackup::host::reveal(path, select)
    }

    fn tray(&self, state: tray::State, tip: &str) {
        if let Some(t) = self.tray.borrow().as_ref() {
            t.set(state, tip);
        }
    }

    fn notify(&self, title: &str, text: &str, kind: u8) {
        if let Some(t) = self.tray.borrow().as_ref() {
            t.notify(title, text, kind);
        }
    }

    fn menu(&self, entries: &[(u32, String, bool, bool)]) -> Option<u32> {
        let t = self.tray.borrow().clone();
        t.and_then(|t| t.menu(entries))
    }

    fn quit(&self) {
        let r = slint::quit_event_loop();
        dev_log(&format!("quit_event_loop: {r:?}"));
    }
}

fn main() -> Result<(), slint::PlatformError> {
    // DLL hardening, first of all: every DLL loaded from here on comes from
    // System32, never from the exe's own folder (the per-user install folder, which an elevated
    // VibeBackup runs from too). The static imports are covered by the link flag
    // /DEPENDENTLOADFLAG:0x800 (build.rs).
    // SAFETY: a process-wide setting with a valid flag; nothing has been loaded by name yet.
    unsafe {
        use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
    // No Windows "No Disk" box: a file call on an empty card reader or drive gets its error back
    // instead of a modal box. tests/pe.rs checks this block comes next.
    // SAFETY: a process-wide setting with a valid flag, the bits already set kept.
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{GetErrorMode, SEM_FAILCRITICALERRORS, SetErrorMode};
        SetErrorMode(GetErrorMode() | SEM_FAILCRITICALERRORS);
    }
    // The command line: `--tray` (the login start), `--quit` (an update's installer), nothing, or
    // files dropped on the exe or its shortcut (a normal start, and a toast that they were left
    // alone: launch.rs). Anything else ends the process before any window or file (exit code 2).
    // args_os: an argument that is not Unicode must not panic (panic = abort ends the app).
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut dropped = None;
    if args.iter().any(|a| a != "--tray" && a != "--quit") {
        // Only plain paths get past this, so none of them is `--tray` or `--quit`.
        match vibebackup::launch::start(&args) {
            vibebackup::launch::Start::Dropped(note) => dropped = Some(note),
            vibebackup::launch::Start::Window | vibebackup::launch::Start::Refused => std::process::exit(2),
        }
    }
    let tray_only = args.iter().any(|a| a == "--tray");
    // Portable (a removable disk, or a file named `portable` beside the exe): the folders beside
    // the exe, a single-instance name of that folder's own (a portable copy runs beside an
    // installed one, each over its own jobs), and the Run key never touched.
    let exe = vibebackup::portable::final_path(&std::env::current_exe().unwrap_or_default());
    #[allow(unused_mut)]
    let mut place = vibebackup::portable::detect(&exe);
    #[allow(unused_mut)]
    let (mut paths, mut name) = match place.dir() {
        Some(d) => (vibebackup::portable::paths(d), vibebackup::portable::instance_name(instance::NAME, d)),
        None => (vibebackup::host::paths(), instance::NAME.to_string()),
    };
    #[allow(unused_mut)]
    let mut autostart = vibebackup::autostart::Autostart::real();
    // For measurements and live checks: the app's folders, its single-instance name and its
    // Run key in a place of the developer's choosing. Never in a shipped build.
    #[cfg(feature = "dev-hooks")]
    if let Some(home) = std::env::var_os("VIBEBACKUP_DEV_HOME") {
        (paths, name, autostart) = vibebackup::host::dev_overrides(&PathBuf::from(home));
        place = vibebackup::portable::Mode::Installed;
    }
    // The probe hands back the value it was asked about, and `main` goes on with that one only: the
    // old binding is gone (`dev_probe`).
    #[cfg(feature = "dev-hooks")]
    let paths = dev_probe(paths);
    // An update's installer: the running one quits (and is waited for) before its exe is replaced.
    // Exit 0: it quit, so the installer starts VibeBackup again; 2: none ran; 1: it stays.
    if args.iter().any(|a| a == "--quit") {
        std::process::exit(instance::ask_to_quit(&name).code());
    }
    // One scheduler per profile: the app lock first, then the events. A start
    // beside a running VibeBackup asks it to open its window, or says where it is; at login it
    // just leaves. A lock that cannot be taken for any other reason is said, at login too:
    // a login start waits a little longer for a program that has the file open.
    let wait = Duration::from_secs(if tray_only { 5 } else { 1 });
    // A portable copy's lock is a plain file beside the exe; one whose folder cannot be written
    // takes none (it writes nothing).
    let locks = match &place {
        vibebackup::portable::Mode::Installed => Some(instance::Locks::Profile),
        vibebackup::portable::Mode::Portable { .. } => Some(instance::Locks::Plain),
        vibebackup::portable::Mode::ReadOnly { .. } => None,
    };
    let (inst, app_lock) = match instance::begin(&name, &paths.local_data, locks, !tray_only, wait) {
        Begin::Run(i, l) => (i, l),
        Begin::Running(reach) => {
            dev_log(&format!("already running: {reach:?}"));
            if let Some(text) = already_running(reach) {
                tell(text);
            }
            return Ok(());
        }
        Begin::Refused(why) => {
            let text = match &why {
                Refusal::Held(names) => format!(
                    "VibeBackup could not start: its lock file ({}) is in use by {}. Close that program, then start VibeBackup again.",
                    paths.local_data.join("app.lock").display(),
                    if names.is_empty() { "another program".to_string() } else { names.join(", ") }
                ),
                Refusal::Failed(e) => format!("VibeBackup could not start: its lock in {} could not be taken ({}).", paths.local_data.display(), vibebackup::copy::describe(e)),
            };
            dev_log(&format!("start refused: {text}"));
            if tray_only { tell_at_login(&text) } else { tell(&text) }
            return Ok(());
        }
    };

    let shell = Rc::new(WindowsShell::default());
    // The one place that names the real release-list fetcher (tests/pe.rs checks it): every test
    // hands the app a fake, so no test goes online. This exe's unit-test build has no `net` and
    // never runs `main`: it gets a stand-in that fetches nothing.
    #[cfg(not(test))]
    let fetch = Arc::new(net::fetch_release_list);
    #[cfg(test)]
    let fetch = Arc::new(|_: &str| vibebackup::check::Fetched::Failed("a test build has no fetcher".into()));
    let env = Env {
        config: paths.config.clone(),
        local: paths.local_data.clone(),
        zone: Arc::new(vibebackup::time::WindowsZone),
        clock: Rc::new(vibebackup::time::now),
        autostart,
        shell: shell.clone(),
        // From any thread: run the app's poll on the UI thread.
        wake: Arc::new(|| {
            let _ = slint::invoke_from_event_loop(|| with_app(|a| a.poll()));
        }),
        step_hook: None,
        about: vibebackup::controller::About::system(fetch),
        stick: place.portable() && vibebackup::portable::on_removable(&exe),
        place,
    };
    let app = App::new(env);
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    *shell.tray.borrow_mut() = Tray::new(tray::State::Idle, "VibeBackup", |ev| {
        dev_log(&format!("tray {ev:?}"));
        with_app(|a| a.on_tray(ev))
    });
    app.boot();

    // The schedule's beat: wall-clock based, so a sleep is noticed (and caught up) on waking.
    let beat = Timer::default();
    beat.start(TimerMode::Repeated, Duration::from_secs(30), || {
        dev_log("beat");
        with_app(|a| a.tick())
    });

    // A second start opens the window here.
    inst.on_signal(|| {
        let _ = slint::invoke_from_event_loop(|| {
            with_app(|a| {
                a.open_window();
            })
        });
    });

    // A `--quit` start (the installer, before it swaps the exe): as Quit from the tray.
    inst.on_quit(|| {
        let _ = slint::invoke_from_event_loop(|| with_app(|a| a.quit()));
    });

    #[cfg(feature = "dev-hooks")]
    if let Ok(secs) = std::env::var("VIBEBACKUP_DEV_QUIT_AFTER").map(|s| s.parse::<u64>().unwrap_or(10)) {
        Timer::single_shot(Duration::from_secs(secs), || {
            dev_log("dev quit");
            with_app(|a| a.quit())
        });
    }
    #[cfg(feature = "dev-hooks")]
    if std::env::var("VIBEBACKUP_DEV_RUN_ALL").is_ok() {
        Timer::single_shot(Duration::from_secs(2), || with_app(|a| a.run_all()));
    }

    if !tray_only {
        app.open_window();
    }
    if let Some(note) = dropped {
        app.toast(note, vibebackup::ToastKind::Info);
    }
    dev_log("loop starts");
    let ran = slint::run_event_loop_until_quit();
    dev_log(&format!("loop ended: {ran:?}"));
    app.close_window();
    app.prefs.drain();
    // The icon goes with the app (NIM_DELETE): no ghost in the tray.
    shell.tray.borrow_mut().take();
    APP.with(|a| a.borrow_mut().take());
    // The app lock goes before the events: an installer's restart after `--quit` (which waits
    // for the events to go) never finds it still held.
    drop(app_lock);
    drop(inst);
    ran
}

/// Live checks only: with VIBEBACKUP_DEV_PROBE set, `main` writes the
/// app's data folders, one a line on stdout, and ends (exit 0) right after the dev home, before
/// any of them is used and before any window. Else it hands back the value it was given,
/// unchanged, and `main` goes on with it (`let paths = dev_probe(paths);`), so the folders the
/// probe names are the ones `main` uses. tests/pe.rs asks this before it starts the exe for real
/// (`run_exe`): every folder must be inside the scratch dev home it gave, so an override that is
/// gone, compiled out or too late fails there, by what the exe does.
#[cfg(feature = "dev-hooks")]
fn dev_probe(paths: vibebackup::host::Paths) -> vibebackup::host::Paths {
    use std::io::Write;
    if std::env::var_os("VIBEBACKUP_DEV_PROBE").is_some() {
        let mut out = std::io::stdout().lock();
        for f in [&paths.config, &paths.local_data] {
            let _ = writeln!(out, "{}", f.display());
        }
        let _ = out.flush();
        std::process::exit(0);
    }
    paths
}
