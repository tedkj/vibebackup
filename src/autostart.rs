//! Start with Windows: a value under HKCU's Run key, `"<exe>" --tray`. The key is a parameter so
//! the tests write to a key of their own, never the real Run key.

use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegGetValueW, RegSetValueExW,
};

use std::path::{Path, PathBuf};

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE: &str = "VibeBackup";
/// The dev-hooks build's stand-in for the Run key: inert (Windows never reads it), so a live
/// check in a dev home never points the user's login at a dev exe.
pub const DEV_RUN_KEY: &str = r"Software\VibeBackupDev\Run";

#[derive(Clone, Debug)]
pub struct Autostart {
    key: String,
    value: String,
}

impl Autostart {
    /// The real one (only the shipped app, and only when the user turns it on).
    pub fn real() -> Autostart {
        Autostart { key: RUN_KEY.into(), value: VALUE.into() }
    }

    pub fn at(key: &str, value: &str) -> Autostart {
        Autostart { key: key.into(), value: value.into() }
    }

    /// The key under HKCU it writes to.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// What it registers: this exe, starting in the tray.
    pub fn command() -> String {
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        format!("\"{exe}\" --tray")
    }

    pub fn current(&self) -> Option<String> {
        read_sz(&self.key, &self.value)
    }

    pub fn enabled(&self) -> bool {
        self.current().is_some()
    }

    pub fn set(&self, on: bool, command: &str) -> Result<(), String> {
        let k = crate::host::wide(&self.key);
        let v = crate::host::wide(&self.value);
        // SAFETY: NUL-ended wide key and value names alive for the block; the created key's
        // handle is an out-pointer, closed once after the one write; the data is a NUL-ended
        // wide string whose byte length is passed with it.
        unsafe {
            if !on {
                let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr());
                return if r == 0 || r == 2 { Ok(()) } else { Err(format!("Could not turn off starting with Windows (error {r}).")) };
            }
            let mut h: HKEY = std::ptr::null_mut();
            let r = RegCreateKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, std::ptr::null(), &mut h, std::ptr::null_mut());
            if r != 0 {
                return Err(format!("Could not turn on starting with Windows (error {r})."));
            }
            let data = crate::host::wide(command);
            let r = RegSetValueExW(h, v.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32);
            RegCloseKey(h);
            if r != 0 { Err(format!("Could not turn on starting with Windows (error {r}).")) } else { Ok(()) }
        }
    }

    /// Turned on, but pointing at another exe: it follows this one only when the exe it names is
    /// gone (an update installed elsewhere) or this is the installed exe. A stray copy started
    /// once (from Downloads, a stick, a build folder) never takes over the login entry.
    pub fn repair(&self) {
        let installed = installed_exe();
        self.repair_from(installed.as_deref(), &std::env::current_exe().unwrap_or_default(), &Self::command());
    }

    /// `repair` with its inputs: the installed exe (None: not installed), the running exe and the
    /// command it would register.
    pub fn repair_from(&self, installed: Option<&Path>, running: &Path, want: &str) {
        let Some(cur) = self.current() else { return };
        if cur == want {
            return;
        }
        let gone = registered_exe(&cur).is_none_or(|p| !p.is_file());
        let is_installed = installed.is_some_and(|i| match (crate::copy::identity(i), crate::copy::identity(running)) {
            (Ok(a), Ok(b)) => a.same(&b),
            _ => false,
        });
        if gone || is_installed {
            let _ = self.set(true, want);
        }
    }
}

/// The exe a Run value names: the quoted path at its start, else everything before ` --`.
fn registered_exe(cmd: &str) -> Option<PathBuf> {
    let c = cmd.trim();
    let p = match c.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => c.split(" --").next()?,
    };
    (!p.trim().is_empty()).then(|| PathBuf::from(p.trim()))
}

/// The installed exe, as the installer recorded its folder (`InstallLocation` in this user's
/// Installed apps entry). None when VibeBackup is not installed for this user.
fn installed_exe() -> Option<PathBuf> {
    let dir = read_sz(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\VibeBackup", "InstallLocation")?;
    (!dir.trim().is_empty()).then(|| Path::new(dir.trim()).join(crate::check::EXE))
}

/// A string value under HKCU; None when it is not there or not a string.
fn read_sz(key: &str, value: &str) -> Option<String> {
    let (k, v) = (crate::host::wide(key), crate::host::wide(value));
    let mut size: u32 = 0;
    // SAFETY: NUL-ended wide key and value names alive for the block; the first call only asks
    // the size, the second writes at most `size` bytes into a buffer of that many bytes.
    unsafe {
        if RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) != 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
        let mut size = (buf.len() * 2) as u32;
        if RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size) != 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// For tests: a Run-like key of one test's own (`Software\VibeBackupTest\<pid>-<tag>`), and
/// its removal (the parent goes too once no other test has a key under it).
pub fn test_key(tag: &str) -> String {
    format!(r"Software\VibeBackupTest\{}-{tag}", std::process::id())
}

pub fn remove_test_key(tag: &str) {
    use windows_sys::Win32::System::Registry::{RegDeleteKeyW, RegDeleteTreeW};
    let k = crate::host::wide(&test_key(tag));
    let parent = crate::host::wide(r"Software\VibeBackupTest");
    // SAFETY: NUL-ended wide key names alive for the block, under this user's own hive.
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr());
        RegDeleteKeyW(HKEY_CURRENT_USER, k.as_ptr());
        // Fails (and stays) while another test process still has its key under it.
        RegDeleteKeyW(HKEY_CURRENT_USER, parent.as_ptr());
    }
}
