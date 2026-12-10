//! One VibeBackup per user session. The first start owns a named event; a second start finds
//! it, signals it ("open your window") and exits. A second event asks it to quit (`--quit`: an
//! update replaces the exe and must not leave the old version running). Names carry a base the
//! tests choose, so a test never collides with a VibeBackup that is really running.
//!
//! Only an event this user made is trusted (2026-10-27): another process in the session could
//! make one of these names first, to keep VibeBackup from starting or to signal it. So the names
//! carry the user's SID (`Local\` is the session's own namespace), and an event found under one
//! is used only when this user owns it (or this process's default owner does, which may be
//! Administrators when elevated) and its integrity label is not below this process's own
//! (`trusted`). Anyone else's is left alone: this start runs on its own, as when no event can be
//! made at all, rather than not at all.
//!
//! The events are made with a descriptor of their own: only this user may open
//! them, and nothing below this process's integrity level may wait on, read or set them, so a
//! sandbox of this user can neither keep one alive after the app has gone (every later start
//! would take it for a running VibeBackup) nor signal it. A start that runs on its own would be
//! a second scheduler over the same jobs: the app lock (`lock_app`) keeps it from
//! starting while another VibeBackup of this user runs, and a job's run lock (`lock_run`)
//! keeps a run and a restore of one job apart. A start takes the app lock first and only
//! then the events (`begin`), so a start turned away by the lock never owns them.

use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetKernelObjectSecurity, GetSecurityDescriptorOwner, GetSecurityDescriptorSacl, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SetKernelObjectSecurity, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenOwner, TokenUser};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, OPEN_ALWAYS, READ_CONTROL, WRITE_DAC, WRITE_OWNER};
use windows_sys::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, INFINITE, OpenEventW, OpenProcessToken, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject};

/// The name the shipped app uses.
pub const NAME: &str = "com.tedkj.vibebackup";

/// The shipped exe's file name: a lock holder whose exe has it is a VibeBackup (another copy or
/// version of it).
const EXE: &str = "vibebackup.exe";

pub struct Instance {
    event: HANDLE,
    quit: HANDLE,
}

// The handles are kernel objects: usable from any thread.
unsafe impl Send for Instance {}

pub enum Start {
    /// This process is the one: keep `Instance` alive as long as it runs.
    First(Instance),
    /// Another one runs; it was signalled.
    Second,
}

// ---- The trust in an instance event: the same in VibeBackup and VibeCopy. ----

/// This process's user: its TOKEN_USER, its TOKEN_OWNER (the owner its new objects get: the
/// user, or when elevated the token's default owner, which may be Administrators), its integrity
/// level and the user's SID as text.
struct User {
    token_user: Vec<u64>,
    token_owner: Vec<u64>,
    /// The RID of this process's integrity label (medium; high when elevated).
    level: u32,
    text: String,
}

/// One class of the token's information, in a buffer of its own (None: unreadable).
fn token_info(tok: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Option<Vec<u64>> {
    let mut need = 0u32;
    // SAFETY: a size query, then a buffer of `buf.len() * 8` bytes.
    unsafe {
        GetTokenInformation(tok, class, std::ptr::null_mut(), 0, &mut need);
        let mut buf = vec![0u64; (need as usize).div_ceil(8).max(8)];
        (GetTokenInformation(tok, class, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut need) != 0).then_some(buf)
    }
}

/// The last sub-authority of `sid` (a label's level; None: it has none).
///
/// # Safety
/// `sid` is a valid SID.
unsafe fn last_rid(sid: PSID) -> Option<u32> {
    // SAFETY: the caller's SID.
    unsafe {
        let n = *GetSidSubAuthorityCount(sid);
        (n != 0).then(|| *GetSidSubAuthority(sid, u32::from(n) - 1))
    }
}

impl User {
    /// None: the token cannot be read.
    fn current() -> Option<User> {
        let mut tok: HANDLE = std::ptr::null_mut();
        // SAFETY: the current process's token, query only; closed once below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) } == 0 {
            return None;
        }
        let (token_user, token_owner, label) = (token_info(tok, TokenUser), token_info(tok, TokenOwner), token_info(tok, TokenIntegrityLevel));
        // SAFETY: opened above.
        unsafe { CloseHandle(tok) };
        let (token_user, token_owner, label) = (token_user?, token_owner?, label?);
        // SAFETY: each buffer holds what its class says, the SIDs pointing into it; the string is
        // NUL-terminated and freed once.
        unsafe {
            let level = last_rid((*(label.as_ptr() as *const TOKEN_MANDATORY_LABEL)).Label.Sid)?;
            let sid = (*(token_user.as_ptr() as *const TOKEN_USER)).User.Sid;
            let mut p: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(sid, &mut p) == 0 || p.is_null() {
                return None;
            }
            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            LocalFree(p.cast());
            Some(User { token_user, token_owner, level, text })
        }
    }

    fn sid(&self) -> PSID {
        // SAFETY: the buffer holds a TOKEN_USER whose SID points into it.
        unsafe { (*(self.token_user.as_ptr() as *const TOKEN_USER)).User.Sid }
    }

    /// The owners of this user's own events: the user, and this process's default owner.
    fn owners(&self) -> [PSID; 2] {
        // SAFETY: the buffer holds a TOKEN_OWNER whose SID points into it.
        [self.sid(), unsafe { (*(self.token_owner.as_ptr() as *const TOKEN_OWNER)).Owner }]
    }

    /// The level of the events this process makes and listens on: its own, never below medium.
    /// An elevated start so never trusts, nor can be signalled through, an event a normal
    /// process of this user made.
    fn bar(&self) -> u32 {
        self.level.max(MEDIUM)
    }

    /// A descriptor for this user's own objects, labelled `level`: only this user may open them
    /// (the DACL), and no process below `level` may read, wait on or change them (no-read-up,
    /// no-execute-up, no-write-up), so a sandbox of this user can neither hold one open nor set
    /// it.
    fn own(&self, level: u32) -> Option<Sd> {
        Sd::new(&format!("D:P(A;;GA;;;{})S:(ML;;NWNRNX;;;S-1-16-{level})", self.text))
    }
}

/// A security descriptor made from SDDL, freed on drop.
struct Sd(PSECURITY_DESCRIPTOR);

impl Sd {
    fn new(sddl: &str) -> Option<Sd> {
        let w: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut p: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a NUL-terminated SDDL string; freed by Drop.
        let ok = unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(w.as_ptr(), SDDL_REVISION_1, &mut p, std::ptr::null_mut()) } != 0;
        (ok && !p.is_null()).then_some(Sd(p))
    }

    /// Attributes that hand this descriptor to a create call (valid while `self` lives).
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: self.0, bInheritHandle: 0 }
    }
}

impl Drop for Sd {
    fn drop(&mut self) {
        // SAFETY: made by the conversion above.
        unsafe { LocalFree(self.0) };
    }
}

/// SYSTEM_MANDATORY_LABEL_ACE_TYPE.
const LABEL_ACE: u8 = 0x11;
/// SECURITY_MANDATORY_MEDIUM_RID: a normal (not sandboxed) process's integrity level.
const MEDIUM: u32 = 0x2000;

/// A descriptor (its owner and label) of an event this user can trust: owned by one of `mine`
/// (`User::owners`), and labelled no lower than `bar` (an event without a label is medium). A
/// process of another user cannot give an event this user (or, unelevated, Administrators) as
/// its owner, and no process can label one above its own level.
fn trusted_sd(sd: PSECURITY_DESCRIPTOR, mine: &[PSID], bar: u32) -> bool {
    let mut owner: PSID = std::ptr::null_mut();
    let mut sacl: *mut ACL = std::ptr::null_mut();
    let (mut dflt, mut present) = (0, 0);
    // SAFETY: a descriptor the caller holds; the pointers point into it; each ACE read through
    // GetAce.
    unsafe {
        if GetSecurityDescriptorOwner(sd, &mut owner, &mut dflt) == 0 || owner.is_null() || !mine.iter().any(|&m| EqualSid(owner, m) != 0) {
            return false;
        }
        if GetSecurityDescriptorSacl(sd, &mut present, &mut sacl, &mut dflt) == 0 {
            return false;
        }
        let mut level: Option<u32> = None;
        if present != 0 && !sacl.is_null() {
            for i in 0..u32::from((*sacl).AceCount) {
                let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
                if GetAce(sacl, i, &mut p) == 0 || p.is_null() {
                    return false;
                }
                if (*(p as *const ACE_HEADER)).AceType != LABEL_ACE {
                    continue;
                }
                // The header, the mask, then the label's SID (S-1-16-<level>).
                let Some(rid) = last_rid((p as *mut u8).add(8).cast()) else { return false };
                level = Some(level.map_or(rid, |l| l.min(rid)));
            }
        }
        level.unwrap_or(MEDIUM) >= bar
    }
}

/// The event behind `h` (opened with READ_CONTROL) is one to trust (`trusted_sd`).
fn trusted(h: HANDLE, mine: &[PSID], bar: u32) -> bool {
    let info = OWNER_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let mut need = 0u32;
    // SAFETY: a size query, then a buffer of `len` bytes that lives through the judgement.
    unsafe {
        GetKernelObjectSecurity(h, info, std::ptr::null_mut(), 0, &mut need);
        if need == 0 {
            return false;
        }
        let len = need;
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        GetKernelObjectSecurity(h, info, buf.as_mut_ptr().cast(), len, &mut need) != 0 && trusted_sd(buf.as_mut_ptr().cast(), mine, bar)
    }
}

/// Create the event `name` (auto-reset, not signalled) as `me`'s own (`User::own` at
/// `User::bar`), or open it when it is there and trusted at that bar. Creating it is also how a
/// second start opens it: no gap between "is there one?" and "make one" for a third start to
/// slip through. The handle (null: it cannot be made, or it is someone else's) and whether it
/// was there.
fn make(name: &[u16], me: &User) -> (HANDLE, bool) {
    let bar = me.bar();
    let Some(sd) = me.own(bar) else { return (std::ptr::null_mut(), false) };
    let sa = sd.attributes();
    // SAFETY: a NUL-terminated name, attributes that live through the call; a handle closed
    // once (here, or by the caller).
    unsafe {
        let h = CreateEventW(&sa, 0, 0, name.as_ptr());
        if h.is_null() || GetLastError() != ERROR_ALREADY_EXISTS {
            return (h, false);
        }
        if trusted(h, &me.owners(), bar) {
            return (h, true);
        }
        CloseHandle(h);
        (std::ptr::null_mut(), true)
    }
}

// ---- End of the shared part. ----

/// Open the event `name` with `access` when it is there and trusted (null otherwise). The bar is
/// medium: an elevated `--quit` may ask a normal instance.
fn open(name: &[u16], access: u32, me: &User) -> HANDLE {
    // SAFETY: a NUL-terminated name; a handle closed once (here, or by the caller).
    unsafe {
        let h = OpenEventW(access | READ_CONTROL, 0, name.as_ptr());
        if h.is_null() || trusted(h, &me.owners(), MEDIUM) {
            return h;
        }
        CloseHandle(h);
        std::ptr::null_mut()
    }
}

fn event_name(base: &str, me: &User) -> Vec<u16> {
    crate::host::wide(&format!("Local\\{base}.{}.open-window", me.text))
}

fn quit_name(base: &str, me: &User) -> Vec<u16> {
    crate::host::wide(&format!("Local\\{base}.{}.quit", me.text))
}

impl Instance {
    /// Running on its own: deaf to second starts and to `--quit`.
    fn alone() -> Instance {
        Instance { event: std::ptr::null_mut(), quit: std::ptr::null_mut() }
    }
}

/// Claim the session, or signal the instance that has it. `signal`: wake the other one
/// (false for `--tray` starts at login: an instance already running needs no window).
pub fn claim(base: &str, signal: bool) -> Start {
    let Some(me) = User::current() else { return Start::First(Instance::alone()) }; // cannot tell: run, rather than not at all
    let (h, there) = make(&event_name(base, &me), &me);
    if h.is_null() {
        return Start::First(Instance::alone()); // none can be made, or someone else's is there
    }
    if there {
        // SAFETY: a handle made above, closed once.
        unsafe {
            if signal {
                SetEvent(h);
            }
            CloseHandle(h);
        }
        return Start::Second;
    }
    // A quit event someone else made first is never heard (null: `on_quit` does nothing).
    let (quit, _) = make(&quit_name(base, &me), &me);
    Start::First(Instance { event: h, quit })
}

/// What `ask_to_quit` found. The installer starts VibeBackup again only after `Gone`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quit {
    /// One was running, was asked, and is gone.
    Gone,
    /// None was running.
    NoneRunning,
    /// One runs and stays (it did not quit in time, or is a version that cannot be asked).
    Stays,
}

impl Quit {
    /// `--quit`'s exit code (the installer reads it).
    pub fn code(self) -> i32 {
        match self {
            Quit::Gone => 0,
            Quit::Stays => 1,
            Quit::NoneRunning => 2,
        }
    }
}

/// Ask the instance running under `base` to quit, and wait (up to 15 s) until it is gone. Only
/// this user's events count: another one under the name is no VibeBackup, and is never set.
pub fn ask_to_quit(base: &str) -> Quit {
    let Some(me) = User::current() else { return Quit::Stays };
    let running = || {
        let h = open(&event_name(base, &me), SYNCHRONIZATION_SYNCHRONIZE, &me);
        if h.is_null() {
            return false;
        }
        // SAFETY: opened above, closed once.
        unsafe { CloseHandle(h) };
        true
    };
    if !running() {
        return Quit::NoneRunning;
    }
    let q = open(&quit_name(base, &me), EVENT_MODIFY_STATE, &me);
    if q.is_null() {
        return Quit::Stays;
    }
    // SAFETY: opened above, closed once.
    unsafe {
        SetEvent(q);
        CloseHandle(q);
    }
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(15) {
        if !running() {
            return Quit::Gone;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Quit::Stays
}

/// Call `f` (on a background thread) each time `event` is signalled. The thread gets its own
/// handle to the event: dropping the `Instance` never pulls it away from under a wait.
fn on_event(event: HANDLE, f: impl Fn() + Send + 'static) {
    if event.is_null() {
        return;
    }
    let mut own: HANDLE = std::ptr::null_mut();
    let ok = unsafe { DuplicateHandle(GetCurrentProcess(), event, GetCurrentProcess(), &mut own, 0, 0, DUPLICATE_SAME_ACCESS) };
    if ok == 0 {
        return;
    }
    let own = own as usize;
    std::thread::spawn(move || {
        let h = own as HANDLE;
        while unsafe { WaitForSingleObject(h, INFINITE) } == 0 {
            f();
        }
    });
}

impl Instance {
    /// Call `f` (on a background thread) each time a second start signals.
    pub fn on_signal(&self, f: impl Fn() + Send + 'static) {
        on_event(self.event, f);
    }

    /// Call `f` (on a background thread) when a `--quit` start asks this one to quit.
    pub fn on_quit(&self, f: impl Fn() + Send + 'static) {
        on_event(self.quit, f);
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        for h in [self.event, self.quit] {
            if !h.is_null() {
                unsafe { CloseHandle(h) };
            }
        }
    }
}

// ---- A lock file: the same in VibeBackup and VibeCopy. ----

/// A lock file's handle, held for as long as the lock is. The file is opened with no sharing:
/// the handle is the lock, so the OS lets go when the holder drops it or its process ends, and a
/// file left behind locks nothing. Its descriptor is this user's own at medium (`lock_file`), so
/// a sandbox of this user can neither open it nor hold the lock, while an elevated and a normal
/// instance share it.
pub struct Lock(HANDLE);

// A file handle: usable from any thread.
unsafe impl Send for Lock {}

impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: opened by `lock_file`, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The lock was refused because it is held (ERROR_SHARING_VIOLATION), not for another reason.
pub fn busy(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32)
}

/// Open the lock file `path` (its folder made when missing) with no sharing, as `me`'s own. The
/// label is medium whatever `me`'s own level: an elevated instance's lock is a
/// normal one's to take once it is free, and is only ever busy to it, never denied. The
/// descriptor is put on the file at every take, so a file that was there with another
/// one (the folder's inherited descriptor lets a sandbox of this user read it, and so hold it)
/// is this user's own again before it counts as the lock. Without `me` (the token cannot be
/// read) nothing is taken or made: fail closed, never a lock file a sandbox can hold.
fn lock_file(path: &Path, me: Option<&User>) -> std::io::Result<Lock> {
    let Some(sd) = me.and_then(|me| me.own(MEDIUM)) else {
        return Err(std::io::Error::other("this user's own descriptor for it cannot be made"));
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let sa = sd.attributes();
    let name = crate::host::wide_path(path);
    // SAFETY: a NUL-terminated path; attributes that live through the call; the handle is
    // closed once, by `Lock`.
    let h = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE | WRITE_DAC | WRITE_OWNER, 0, &sa, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut()) };
    if h == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let lock = Lock(h);
    // SAFETY: the handle above (WRITE_DAC for the DACL, WRITE_OWNER for the label); a
    // descriptor that lives through the call.
    if unsafe { SetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION, sd.0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(lock)
}

// ---- End of the shared part. ----

/// How this copy holds its lock files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Locks {
    /// An installed copy: the file stays in the profile, this user's own (`lock_file`).
    #[default]
    Profile,
    /// A portable copy: a plain file in its data folder beside the exe, held with no sharing and
    /// deleted when it is let go (`lock_plain`), as the family's guard holds its locks. It keeps
    /// the folder's inherited ACL and never gets a descriptor of its own, so it works on FAT32
    /// and exFAT, where a file has none, and for any Windows account on the PCs the stick
    /// visits. The price: a sandbox of this user can hold it too, so a start can be refused
    /// (and says by whom); nothing is ever written through it.
    Plain,
}

/// A portable copy's lock file `path` (its folder made when missing): opened with no sharing,
/// deleted on close, the link itself when one sits at the name (only the link would go, never
/// what it leads to). A file someone else still has open while it is being deleted answers
/// access denied for a moment: tried again for half a second before that counts.
fn lock_plain(path: &Path) -> std::io::Result<Lock> {
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT};
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let name = crate::host::wide_path(path);
    let t0 = std::time::Instant::now();
    loop {
        // SAFETY: a NUL-terminated path; no security attributes (the folder's inherited ACL);
        // the handle is closed once, by `Lock`.
        let h = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE | DELETE, 0, std::ptr::null(), OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL | FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut()) };
        if h != INVALID_HANDLE_VALUE {
            return Ok(Lock(h));
        }
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32) || t0.elapsed() >= std::time::Duration::from_millis(500) {
            return Err(e);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The lock file `path`, held as `how` says.
fn lock_as(path: &Path, how: Locks) -> std::io::Result<Lock> {
    match how {
        Locks::Profile => lock_file(path, User::current().as_ref()),
        Locks::Plain => lock_plain(path),
    }
}

/// A job's run lock, held while its run or a restore writes into its backup, and
/// the app lock, held for the app's life (one scheduler per profile, whatever the event
/// says): each a `Lock` in this copy's local folder (`%LOCALAPPDATA%`, a dev home's, or
/// VibeBackup-data beside a portable exe).
pub type RunLock = Lock;

/// Take the run lock in a job's data folder `dir` (made when missing). Err: a run or a restore
/// of the job holds it (`busy`), or it cannot be made.
pub fn lock_run(dir: &Path, how: Locks) -> std::io::Result<RunLock> {
    lock_as(&dir.join("run.lock"), how)
}

/// Take the app lock in the app's data folder `local` (`app.lock`; made when missing), for as
/// long as the app runs. Err: another VibeBackup of this user has it (`busy`), or it
/// cannot be made.
pub fn lock_app(local: &Path, how: Locks) -> std::io::Result<RunLock> {
    lock_as(&local.join("app.lock"), how)
}

/// How a start goes (`begin`).
pub enum Begin {
    /// This process is the one: keep both for as long as it runs (the lock goes first at exit).
    /// No lock: a portable copy that cannot write its folder takes none (it writes nothing).
    Run(Instance, Option<RunLock>),
    /// Another VibeBackup runs: this start leaves.
    Running(Reach),
    /// The app lock cannot be taken and no VibeBackup has it: this start leaves and says why, at
    /// login too.
    Refused(Refusal),
}

/// What a start beside a running VibeBackup did about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// It was asked to open its window.
    Asked,
    /// Nothing was asked: a login start, and it runs already.
    Quiet,
    /// Not asked: it runs elevated and this start does not, so its events are out of reach.
    Elevated,
    /// Not asked: this start is elevated and it is not (an elevated start trusts no normal
    /// process's event).
    Normal,
    /// Not asked: it runs on its own (its event's name was taken), so nothing reaches it.
    Alone,
}

/// Why the app lock cannot be taken.
#[derive(Debug)]
pub enum Refusal {
    /// A program that is not VibeBackup has the file open: each one's name and id ("PING.EXE
    /// (process 4242)"; empty: they cannot be listed).
    Held(Vec<String>),
    /// Another error: its folder cannot be made, access is denied, and so on.
    Failed(std::io::Error),
}

/// Start: take the app lock in `local` first, then claim the session. A
/// start that cannot take the lock never makes the instance events: when the lock's holder is a
/// VibeBackup, it only asks that one to open its window (`signal`; not at a login start) and
/// leaves. A holder that is not VibeBackup is waited for, up to `wait` (a scanner or a sync tool
/// often has a file open briefly); then the start is refused, and the caller says so. Any other
/// error refuses it at once. `how` None: no app lock (a copy that writes nothing), the events
/// alone keep one per session.
pub fn begin(base: &str, local: &Path, how: Option<Locks>, signal: bool, wait: std::time::Duration) -> Begin {
    let t0 = std::time::Instant::now();
    loop {
        let taken = match how {
            Some(how) => lock_app(local, how).map(Some),
            None => Ok(None),
        };
        let e = match taken {
            Ok(lock) => {
                return match claim(base, signal) {
                    Start::First(inst) => Begin::Run(inst, lock),
                    // A VibeBackup from before the app lock (it takes none) has the event: it
                    // was asked, as before.
                    Start::Second => Begin::Running(if signal { Reach::Asked } else { Reach::Quiet }),
                };
            }
            Err(e) => e,
        };
        if !busy(&e) {
            return Begin::Refused(Refusal::Failed(e));
        }
        match judge(holders(&local.join("app.lock")), EXE) {
            Held::App => return Begin::Running(reach(base, signal)),
            Held::Others(names) if t0.elapsed() >= wait => return Begin::Refused(Refusal::Held(names)),
            Held::Others(_) => std::thread::sleep(std::time::Duration::from_millis(200)),
        }
    }
}

/// Ask the running VibeBackup to open its window when its event is one this start trusts (at
/// `make`'s bar), and say what was done.
fn reach(base: &str, signal: bool) -> Reach {
    if !signal {
        return Reach::Quiet;
    }
    let Some(me) = User::current() else { return Reach::Alone };
    let elevated = me.level > MEDIUM;
    let name = event_name(base, &me);
    // SAFETY: a NUL-terminated name; the handle is closed once, below.
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE | READ_CONTROL, 0, name.as_ptr());
        if h.is_null() {
            // There, but out of a normal start's reach: an elevated instance's.
            return if GetLastError() == ERROR_ACCESS_DENIED && !elevated { Reach::Elevated } else { Reach::Alone };
        }
        let r = if trusted(h, &me.owners(), me.bar()) {
            SetEvent(h);
            Reach::Asked
        } else if elevated && trusted(h, &me.owners(), MEDIUM) {
            Reach::Normal
        } else {
            Reach::Alone
        };
        CloseHandle(h);
        r
    }
}

// ---- Who holds a lock file: the same in VibeBackup and VibeCopy. ----

/// A process that has a lock file open: its id and its exe (None: it cannot be read).
type Holder = (u32, Option<std::path::PathBuf>);

/// What the holders of a busy lock file come to (`judge`).
#[derive(Debug, PartialEq, Eq)]
enum Held {
    /// One of them is this app.
    App,
    /// None is: each one's name and id, for the words ("PING.EXE (process 4242)"; empty: they
    /// cannot be listed).
    Others(Vec<String>),
}

/// The holders of a busy lock file (`holders`), judged: this app only when one of them has an exe
/// of this app's (`is_app`, `exe` its file name). Holders that cannot be listed, and one whose exe
/// cannot be read, are never taken for it: what cannot be named is said, never
/// passed over in silence.
fn judge(found: Option<Vec<Holder>>, exe: &str) -> Held {
    let Some(found) = found else { return Held::Others(Vec::new()) };
    if found.iter().any(|(_, e)| e.as_deref().is_some_and(|e| is_app(e, exe))) {
        return Held::App;
    }
    Held::Others(
        found
            .into_iter()
            .map(|(pid, e)| match e.as_deref().and_then(Path::file_name) {
                Some(n) => format!("{} (process {pid})", n.to_string_lossy()),
                None => format!("process {pid}"),
            })
            .collect(),
    )
}

/// An exe of this app: this one, or one whose file name is `exe` (another copy or version).
fn is_app(path: &Path, exe: &str) -> bool {
    let lower = |p: &Path| p.as_os_str().to_string_lossy().to_lowercase();
    path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(exe)) || std::env::current_exe().is_ok_and(|me| lower(&me) == lower(path))
}

/// The processes that have `path` open (the Restart Manager's list): each one's id and its exe
/// (None: it cannot be read). None: they cannot be listed.
fn holders(path: &Path) -> Option<Vec<Holder>> {
    use windows_sys::Win32::Foundation::ERROR_MORE_DATA;
    use windows_sys::Win32::System::RestartManager::{CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources, RmStartSession};
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: a key buffer of the documented size; the session is ended once, below.
    if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != 0 {
        return None;
    }
    let name = crate::host::wide_path(path);
    let files = [name.as_ptr()];
    let list = (|| {
        // SAFETY: one NUL-terminated path that lives through the call.
        if unsafe { RmRegisterResources(session, 1, files.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) } != 0 {
            return None;
        }
        // SAFETY: an all-zero RM_PROCESS_INFO is a valid one (integers and arrays).
        let mut infos: Vec<RM_PROCESS_INFO> = vec![unsafe { std::mem::zeroed() }; 8];
        for _ in 0..4 {
            let (mut need, mut n, mut reasons) = (0u32, infos.len() as u32, 0u32);
            // SAFETY: a buffer of `n` entries.
            match unsafe { RmGetList(session, &mut need, &mut n, infos.as_mut_ptr(), &mut reasons) } {
                0 => {
                    infos.truncate(n as usize);
                    return Some(infos);
                }
                // SAFETY: as above.
                ERROR_MORE_DATA => infos.resize(need as usize + 4, unsafe { std::mem::zeroed() }),
                _ => return None,
            }
        }
        None
    })();
    // SAFETY: the session started above.
    unsafe { RmEndSession(session) };
    Some(list?.iter().map(|p| (p.Process.dwProcessId, exe_of(p.Process.dwProcessId))).collect())
}

/// The exe of process `pid` (None: it cannot be read).
fn exe_of(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    // SAFETY: a query-only handle, closed once; a buffer of `n` units.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 32768];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n) != 0;
        CloseHandle(h);
        ok.then(|| std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..n as usize])))
    }
}

// ---- End of the shared part. ----
