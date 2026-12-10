//! VibeBackup: backups that tell you everything is fine, and otherwise stay out of the way.
//! A VibeWare app: Rust and Slint on the software renderer, one small exe, no runtime beside it.
//!
//! The engine (`plan`, `scan`, `copy`, `run`, `versions`, `schedule`, `history`, `job`) is plain
//! Rust; `controller` owns every decision of the window and the tray; `ui/*.slint` only lays out.

pub mod autostart;
pub mod check;
pub mod cli;
// The command line's shared plumbing is the vibeware-cli library, the same for every
// VibeWare app; the module names are the ones these files had here.
pub use vibeware_cli::{cli_core, cli_guard, cli_runs};
pub mod controller;
pub mod copy;
pub mod dialogs;
pub mod exclude;
pub mod format;
pub mod history;
pub mod host;
pub mod instance;
pub mod job;
pub mod launch;
pub mod plan;
pub mod portable;
pub mod prefs;
pub mod run;
pub mod scan;
pub mod schedule;
pub mod time;
pub mod tray;
pub mod trust;
pub mod versions;

use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

slint::include_modules!();

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the app remembers between runs (prefs.json in %APPDATA%\com.tedkj.vibebackup).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// "dark" or "light" once the user has picked one; until then the system's choice.
    pub theme: Option<String>,
    /// The "keeps running in the tray" note was shown (once).
    pub told_tray: bool,
    /// The first job's "Start with Windows" question was answered (it is asked once).
    pub autostart_asked: bool,
}

impl Prefs {
    pub fn dark(&self) -> bool {
        match self.theme.as_deref() {
            Some("dark") => true,
            Some("light") => false,
            _ => host::system_dark(),
        }
    }
}

/// The window with its basics wired: theme, About, copying, the text helpers. The controller
/// adds the rest.
pub fn window(prefs: prefs::Store<Prefs>) -> Result<AppWindow, slint::PlatformError> {
    let ui = AppWindow::new()?;
    let p = prefs.load();
    ui.global::<Theme>().set_dark(p.dark());
    ui.set_version(VERSION.into());

    let weak = ui.as_weak();
    ui.on_toggle_theme(move || {
        let Some(ui) = weak.upgrade() else { return };
        let theme = ui.global::<Theme>();
        let dark = !theme.get_dark();
        theme.set_dark(dark);
        // An absolute setter, put onto prefs.json as read right before it is written.
        let t = if dark { "dark" } else { "light" };
        prefs.change(std::sync::Arc::new(move |p: &mut Prefs| p.theme = Some(t.into())));
    });
    ui.on_copy_text(|t| host::copy_text(&t).is_ok());
    ui.global::<Fmt>().on_elide(|s, n| format::elide_middle(&s, n.max(1) as usize).into());
    Ok(ui)
}
