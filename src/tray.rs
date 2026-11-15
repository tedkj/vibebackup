//! The tray icon: Shell_NotifyIconW on a small hidden window of the UI thread (winit's message
//! pump dispatches its messages along with the app's own). Its colour follows the state; left
//! click opens the window, right click a native menu; balloons only for problems.
//!
//! The window is a hidden tool window, not a message-only one: a context menu only closes on an
//! outside click when its owner can be the foreground window, and only top-level windows hear
//! "TaskbarCreated" (Explorer restarted: add the icon again). Neither works on HWND_MESSAGE.

use std::cell::RefCell;
use std::collections::HashMap;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_BALLOONUSERCLICK,
    NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    /// No jobs yet, or nothing has run yet.
    Idle,
    Ok,
    Running,
    Warn,
    Error,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Left click (or Enter on the icon): open the window.
    Open,
    /// Right click: show the menu.
    Menu,
    /// A balloon was clicked.
    Balloon,
    /// Windows asks the app to go (a graceful taskkill, logging off): leave cleanly, icon included.
    Quit,
}

const CALLBACK: u32 = WM_APP + 1;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

/// Each tray window's handler, by its hwnd.
type Handlers = HashMap<usize, std::rc::Rc<dyn Fn(Event)>>;

thread_local! {
    static HANDLERS: RefCell<Handlers> = RefCell::new(HashMap::new());
    static TASKBAR_CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static READD: RefCell<HashMap<usize, Box<dyn Fn()>>> = RefCell::new(HashMap::new());
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == CALLBACK {
        let ev = match (lp & 0xffff) as u32 {
            NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP => Some(Event::Open),
            WM_CONTEXTMENU | WM_RBUTTONUP => Some(Event::Menu),
            NIN_BALLOONUSERCLICK => Some(Event::Balloon),
            _ => None,
        };
        if let Some(ev) = ev {
            // Called back after this message, not inside it: the handler may run a modal menu.
            let key = hwnd as usize;
            slint::Timer::single_shot(std::time::Duration::ZERO, move || fire(key, ev));
        }
        return 0;
    }
    if msg == WM_CLOSE || (msg == WM_ENDSESSION && wp != 0) {
        fire(hwnd as usize, Event::Quit);
        return 0;
    }
    if msg != 0 && msg == TASKBAR_CREATED.with(|t| t.get()) {
        let key = hwnd as usize;
        READD.with(|r| {
            if let Some(f) = r.borrow().get(&key) {
                f();
            }
        });
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Calls the handler of the tray window `key` with the map let go (VibeTrace's fix, FA2): the
/// handler may drop this very tray, whose Drop takes the map again, or run the menu's nested
/// message loop, in which a WM_CLOSE comes back here. Called inside a borrow, either would
/// panic in an `extern "system"` callback and abort the app with no message.
fn fire(key: usize, ev: Event) {
    let f = HANDLERS.with(|h| h.borrow().get(&key).cloned());
    if let Some(f) = f {
        f(ev);
    }
}

pub struct Tray {
    hwnd: HWND,
    icons: RefCell<HashMap<State, HICON>>,
    state: std::cell::Cell<State>,
    tip: RefCell<String>,
    size: i32,
}

fn copy_into(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

impl Tray {
    /// Add the icon. `handler` hears clicks (on the UI thread).
    pub fn new(state: State, tip: &str, handler: impl Fn(Event) + 'static) -> Option<std::rc::Rc<Tray>> {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        let class = crate::host::wide("VibeBackupTray");
        unsafe {
            let inst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: inst,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassExW(&wc); // fails harmlessly when already registered
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
            if hwnd.is_null() {
                return None;
            }
            TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(crate::host::wide("TaskbarCreated").as_ptr())));
            let size = GetSystemMetrics(SM_CXSMICON).clamp(16, 64);
            let tray = std::rc::Rc::new(Tray { hwnd, icons: RefCell::new(HashMap::new()), state: std::cell::Cell::new(state), tip: RefCell::new(tip.to_string()), size });
            HANDLERS.with(|h| h.borrow_mut().insert(hwnd as usize, std::rc::Rc::new(handler)));
            let weak = std::rc::Rc::downgrade(&tray);
            READD.with(|r| {
                r.borrow_mut().insert(
                    hwnd as usize,
                    Box::new(move || {
                        if let Some(t) = weak.upgrade() {
                            t.add();
                        }
                    }),
                )
            });
            tray.add();
            Some(tray)
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = self.hwnd;
        d.uID = 1;
        d
    }

    fn icon(&self, s: State) -> HICON {
        *self.icons.borrow_mut().entry(s).or_insert_with(|| make_icon(s, self.size))
    }

    fn add(&self) {
        let mut d = self.data();
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        d.uCallbackMessage = CALLBACK;
        d.hIcon = self.icon(self.state.get());
        copy_into(&mut d.szTip, &self.tip.borrow());
        unsafe {
            Shell_NotifyIconW(NIM_ADD, &d);
            d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            Shell_NotifyIconW(NIM_SETVERSION, &d);
        }
    }

    /// Colour and tooltip. One HICON per state, made once (a new one per update leaks GDI
    /// handles until the app crashes). If the shell lost the icon, it is added again.
    pub fn set(&self, s: State, tip: &str) {
        if self.state.get() == s && *self.tip.borrow() == tip {
            return;
        }
        self.state.set(s);
        *self.tip.borrow_mut() = tip.to_string();
        let mut d = self.data();
        d.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        d.hIcon = self.icon(s);
        copy_into(&mut d.szTip, tip);
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) } == 0 {
            self.add();
        }
    }

    /// A balloon (a toast on Windows 10 and 11). Problems only; `kind` 0 info, 1 warning, 2 error.
    pub fn notify(&self, title: &str, text: &str, kind: u8) {
        let mut d = self.data();
        d.uFlags = NIF_INFO;
        copy_into(&mut d.szInfoTitle, title);
        copy_into(&mut d.szInfo, text);
        d.dwInfoFlags = match kind {
            2 => NIIF_ERROR,
            1 => NIIF_WARNING,
            _ => NIIF_INFO,
        };
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
    }

    /// A native menu at the pointer; the chosen entry's id, or None. Entries: (id, label,
    /// enabled, checked); id 0 is a separator; the first entry is the default (bold).
    pub fn menu(&self, entries: &[(u32, String, bool, bool)]) -> Option<u32> {
        unsafe {
            let m = CreatePopupMenu();
            for (id, label, enabled, checked) in entries {
                if *id == 0 {
                    AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
                    continue;
                }
                let flags = MF_STRING | if *enabled { 0 } else { MF_GRAYED } | if *checked { MF_CHECKED } else { 0 };
                let w = crate::host::wide(label);
                AppendMenuW(m, flags, *id as usize, w.as_ptr());
            }
            if let Some((id, ..)) = entries.first() {
                SetMenuDefaultItem(m, *id, 0);
            }
            let mut p = POINT { x: 0, y: 0 };
            GetCursorPos(&mut p);
            SetForegroundWindow(self.hwnd);
            let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, 0, self.hwnd, std::ptr::null());
            PostMessageW(self.hwnd, WM_NULL, 0, 0); // (the documented way to let the menu go)
            DestroyMenu(m);
            if id > 0 { Some(id as u32) } else { None }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let d = self.data();
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &d);
            DestroyWindow(self.hwnd);
            for (_, h) in self.icons.borrow_mut().drain() {
                DestroyIcon(h);
            }
        }
        HANDLERS.with(|h| h.borrow_mut().remove(&(self.hwnd as usize)));
        READD.with(|r| r.borrow_mut().remove(&(self.hwnd as usize)));
    }
}

// ---------- the icon's drawing ----------

/// The graphite tile, as in the exe icon.
const GRAPHITE: [u8; 3] = [0x16, 0x19, 0x1d];

/// The mark's colour per state (the dark theme's status colours: they read on light and dark
/// taskbars alike). Running is the mark's own signal blue.
fn colour(s: State) -> [u8; 3] {
    match s {
        State::Ok => [0x4f, 0xc2, 0x83],
        State::Running => [0x7d, 0x95, 0xff],
        State::Warn => [0xe2, 0xa2, 0x4a],
        State::Error => [0xe0, 0x56, 0x4e],
        State::Paused | State::Idle => [0x9a, 0x9e, 0xa6],
    }
}

// The app's mark (Nested, assets/icon.svg) on the 24 grid, as regions: the full-bleed cut tile,
// the outline (a 2.4 stroke, mitered, centred on 4.2..19.8 with its cut from 15.5,4.2 to
// 19.8,8.5) and the small solid cut tile kept inside it. A 45-degree edge x - y = c moves by
// 1.2 * sqrt 2 when offset by half the stroke.
const HALF_DIAG: f32 = 1.2 * std::f32::consts::SQRT_2;

fn in_tile(x: f32, y: f32) -> bool {
    (0.0..=24.0).contains(&x) && (0.0..=24.0).contains(&y) && x - y <= 18.0
}

fn in_outline(x: f32, y: f32) -> bool {
    let outer = (3.0..=21.0).contains(&x) && (3.0..=21.0).contains(&y) && x - y <= 11.3 + HALF_DIAG;
    let hole = x > 5.4 && x < 18.6 && y > 5.4 && y < 18.6 && x - y < 11.3 - HALF_DIAG;
    outer && !hole
}

fn in_kept(x: f32, y: f32) -> bool {
    (8.5..=15.5).contains(&x) && (8.5..=15.5).contains(&y) && x - y <= 4.0
}

/// BGRA pixels (top-down) of the state's icon at `n` px: 8x8 supersampled. The mark in the
/// state's colour on the graphite tile; paused leaves the kept tile out (nothing is being kept).
pub fn pixels(s: State, n: i32) -> Vec<u8> {
    let ink = colour(s);
    let kept = s != State::Paused;
    const SS: i32 = 8;
    let mut out = vec![0u8; (n * n * 4) as usize];
    for py in 0..n {
        for px in 0..n {
            let (mut cov, mut sym) = (0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) * 24.0 / n as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) * 24.0 / n as f32;
                    if in_tile(x, y) {
                        cov += 1;
                        if in_outline(x, y) || (kept && in_kept(x, y)) {
                            sym += 1;
                        }
                    }
                }
            }
            let i = ((py * n + px) * 4) as usize;
            let f = if cov == 0 { 0.0 } else { sym as f32 / cov as f32 };
            for c in 0..3 {
                let v = GRAPHITE[c] as f32 * (1.0 - f) + ink[c] as f32 * f;
                out[i + 2 - c] = v.round() as u8; // BGR
            }
            out[i + 3] = (cov * 255 / (SS * SS) as u32) as u8;
        }
    }
    out
}

fn make_icon(s: State, n: i32) -> HICON {
    use windows_sys::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject};
    unsafe {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: n,
            biHeight: -n,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(std::ptr::null_mut(), &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() {
            return std::ptr::null_mut();
        }
        let px = pixels(s, n);
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
        let mask = CreateBitmap(n, n, 1, 1, std::ptr::null());
        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let h = CreateIconIndirect(&info);
        DeleteObject(color);
        DeleteObject(mask);
        h
    }
}
