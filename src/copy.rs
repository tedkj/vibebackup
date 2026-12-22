//! Moving bytes and names on the disk: one file copied with `CopyFileExW` (attributes and times
//! carried, progress reported, cancellable mid-file), renames and moves that never replace,
//! the source's modified time stamped on the result, and a delete that does not follow links.
//! Every path here is already in the `\\?\` form (see `scan::long`).

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};

fn wide(p: &Path) -> Vec<u16> {
    crate::host::wide_path(p)
}

pub const ERROR_SHARING_VIOLATION: i32 = 32;
pub const ERROR_LOCK_VIOLATION: i32 = 33;
pub const ERROR_HANDLE_DISK_FULL: i32 = 39;
pub const ERROR_DISK_FULL: i32 = 112;
pub const ERROR_FILE_TOO_LARGE: i32 = 223;
pub const ERROR_REQUEST_ABORTED: i32 = 1235;

/// A reason people can read, without the "(os error 32)".
pub fn describe(e: &io::Error) -> String {
    let code = e.raw_os_error().unwrap_or(-1);
    let s = match code {
        2 => "Not found",
        3 => "The folder is not there",
        5 => "Access denied",
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => "In use by another program",
        ERROR_HANDLE_DISK_FULL | ERROR_DISK_FULL => "The disk is full",
        15 | 21 | 53 | 55 | 64 | 67 | 1167 => "The drive or network share went away",
        80 | 183 => "Something of that name is already there",
        206 => "The name is too long for the destination",
        123 => "The destination does not accept this name",
        ERROR_FILE_TOO_LARGE => "Too large for the drive it goes to (a FAT32 drive holds files of up to 4 GB)",
        1920 => "The file cannot be accessed by the system",
        ERROR_REQUEST_ABORTED => "Cancelled",
        _ => "",
    };
    if !s.is_empty() {
        return s.to_string();
    }
    let t = e.to_string();
    match t.find(" (os error") {
        Some(i) => t[..i].trim_end_matches('.').to_string(),
        None => t,
    }
}

pub fn is_locked(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION))
}

pub fn is_disk_full(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL))
}

/// The most one file can hold on a FAT or FAT32 drive: 4 GB less one byte.
const FAT_FILE_MAX: u64 = u32::MAX as u64;

/// A failed copy's "disk full" told from "this file is too big for that drive". Windows answers
/// disk full when a file of 4 GB or more goes to a FAT32 drive (many USB sticks), however much
/// room the drive has: freeing space never helps, and every later file would still fit. So a file
/// past that limit (`size`) that failed as disk full on such a drive with room for all of it
/// (`fat_free`, asked once the temp copy is gone) fails as too large instead, and the run goes on.
/// Any other drive, too little room, a smaller file or another error stay as they are.
pub fn full_or_too_big(e: io::Error, size: u64, fat_free: impl FnOnce() -> Option<u64>) -> io::Error {
    if is_disk_full(&e) && size > FAT_FILE_MAX && fat_free().is_some_and(|f| f >= size) { io::Error::from_raw_os_error(ERROR_FILE_TOO_LARGE) } else { e }
}

/// The bytes free for this user on the drive a folder is on, when that drive is FAT or FAT32; None
/// for any other file system, or when Windows does not say.
pub fn fat_free_space(dir: &Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let root = crate::portable::volume_root(dir)?;
    let mut name = [0u16; 32];
    // SAFETY: a NUL-ended volume root, a buffer and its length; the other answers are not asked for.
    let ok = unsafe { GetVolumeInformationW(root.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), name.as_mut_ptr(), name.len() as u32) } != 0;
    let end = name.iter().position(|&c| c == 0).unwrap_or(0);
    if ok && matches!(String::from_utf16_lossy(&name[..end]).as_str(), "FAT" | "FAT32") { crate::job::free_space(dir) } else { None }
}

pub fn is_cancelled(e: &io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_REQUEST_ABORTED)
}

struct Ctx<'a> {
    cancel: &'a AtomicI32,
    progress: &'a dyn Fn(u64),
}

/// CopyFileExW's progress routine. It runs on the thread that called `copy_file`, inside that call,
/// so the `Ctx` it is handed is alive and used by nobody else meanwhile.
unsafe extern "system" fn on_progress(
    _total: i64,
    done: i64,
    _stream_size: i64,
    _stream_done: i64,
    _stream: u32,
    _reason: u32,
    _src: windows_sys::Win32::Foundation::HANDLE,
    _dst: windows_sys::Win32::Foundation::HANDLE,
    data: *const core::ffi::c_void,
) -> u32 {
    use windows_sys::Win32::Storage::FileSystem::{PROGRESS_CANCEL, PROGRESS_CONTINUE};
    // SAFETY: `data` is the context `copy_file` passed: a `Ctx` on its stack that outlives the
    // synchronous CopyFileExW call this routine runs inside. Only shared access is taken.
    let ctx = unsafe { &*(data as *const Ctx) };
    (ctx.progress)(done.max(0) as u64);
    if ctx.cancel.load(Ordering::Relaxed) != 0 { PROGRESS_CANCEL } else { PROGRESS_CONTINUE }
}

/// Copy `src` to `dst` (which must not exist). `progress` hears the bytes copied of this file so
/// far; a nonzero `cancel` stops mid-file (`ERROR_REQUEST_ABORTED`) and Windows removes the part.
pub fn copy_file(src: &Path, dst: &Path, cancel: &AtomicI32, progress: &dyn Fn(u64)) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{COPY_FILE_FAIL_IF_EXISTS, CopyFileExW};
    let (s, d) = (wide(src), wide(dst));
    let ctx = Ctx { cancel, progress };
    // SAFETY: two NUL-ended wide paths alive for the call; the context points at `ctx` and the
    // cancel flag at `cancel`, both alive until CopyFileExW returns (it returns only when done).
    let ok = unsafe {
        CopyFileExW(
            s.as_ptr(),
            d.as_ptr(),
            Some(on_progress),
            &ctx as *const Ctx as *const core::ffi::c_void,
            cancel.as_ptr(),
            COPY_FILE_FAIL_IF_EXISTS,
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Stamp a file's modified time (FILETIME ticks). Works on read-only files: it asks only for
/// the right to change attributes, which read-only does not take away.
pub fn set_mtime(path: &Path, ticks: u64) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
    };
    let w = wide(path);
    // SAFETY: an open for attribute writes on a NUL-ended wide path; one time set through a
    // FILETIME on the stack (null for the two left alone); the handle is closed once.
    unsafe {
        let h = CreateFileW(
            w.as_ptr(),
            FILE_WRITE_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let ok = SetFileTime(h, std::ptr::null(), std::ptr::null(), &ft);
        let err = io::Error::last_os_error();
        CloseHandle(h);
        if ok == 0 { Err(err) } else { Ok(()) }
    }
}

/// Rename or move within one volume, never replacing what is at `to` (files and folders alike;
/// a folder moves whole, in one step).
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let (f, t) = (wide(from), wide(to));
    // SAFETY: two NUL-ended wide paths alive for the call.
    if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), 0) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Move `from` to `to`, making `to`'s parent folders first.
pub fn move_into(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    rename(from, to)
}

/// Give a new backup folder the source folder's hidden, system and not-indexed attributes (a
/// hidden `.git` stays hidden). Best effort. Read-only is left out: on a folder it only flags
/// Explorer customisation, and it can get in the way of moving the folder to versions.
pub fn copy_dir_attributes(src: &Path, dst: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_SYSTEM, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, SetFileAttributesW,
    };
    let keep = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
    let (s, d) = (wide(src), wide(dst));
    // SAFETY: attribute reads and one write on two NUL-ended wide paths alive for the block.
    unsafe {
        let a = GetFileAttributesW(s.as_ptr());
        if a != INVALID_FILE_ATTRIBUTES && a & keep != 0 {
            let cur = GetFileAttributesW(d.as_ptr());
            if cur != INVALID_FILE_ATTRIBUTES {
                SetFileAttributesW(d.as_ptr(), cur | (a & keep));
            }
        }
    }
}

/// Is this file encrypted by Windows (EFS, `FILE_ATTRIBUTE_ENCRYPTED`)? A copy of an encrypted
/// file to NTFS stays encrypted with this Windows account's key.
pub fn encrypted(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_ENCRYPTED: u32 = 0x4000;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_ENCRYPTED != 0)
}

/// Size and modified time (ticks) of a file, without following a link.
pub fn stat(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path)?;
    Ok((m.file_size(), m.last_write_time()))
}

/// Which file or folder a path leads to (through links), to tell two paths to one folder from
/// two folders: the volume's full serial and the 128-bit file id (`FileIdInfo`), and the
/// volume's GUID name where Windows has one (local volumes; a sector clone keeps even the
/// serial, but is mounted as a volume of its own). From VibeSync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub volume: u64,
    pub file: [u8; 16],
    /// From `FileIdInfo` (else the 32-bit serial and 64-bit index of `GetFileInformationByHandle`).
    pub full: bool,
    pub guid: Option<String>,
}

impl Identity {
    /// The same file or folder. A zero id or serial is unknown, never "the same".
    pub fn same(&self, o: &Identity) -> bool {
        if self.file == [0; 16] || o.file == [0; 16] || self.volume == 0 || o.volume == 0 {
            return false;
        }
        let ids = if self.full && o.full {
            self.volume == o.volume && self.file == o.file
        } else {
            // One side only told the short form (some shares): compare that much of both.
            self.volume as u32 == o.volume as u32 && self.file[..8] == o.file[..8]
        };
        ids && match (&self.guid, &o.guid) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true, // a share has no GUID name: its serial and id are all there is
        }
    }
}

pub fn identity(path: &Path) -> io::Result<Identity> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_GUID,
    };
    let w = wide(path);
    // SAFETY: an open for attributes only on a NUL-ended wide path; queries into zeroed structs and
    // a buffer of the sizes given; the handle is closed once on every path that opened it.
    unsafe {
        let h = CreateFileW(w.as_ptr(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut());
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut id: FILE_ID_INFO = std::mem::zeroed();
        let r = if GetFileInformationByHandleEx(h, FileIdInfo, (&mut id as *mut FILE_ID_INFO).cast(), std::mem::size_of::<FILE_ID_INFO>() as u32) != 0 {
            Ok((id.VolumeSerialNumber, id.FileId.Identifier, true))
        } else {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            if GetFileInformationByHandle(h, &mut info) != 0 {
                let mut file = [0u8; 16];
                file[..8].copy_from_slice(&(((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64).to_le_bytes());
                Ok((info.dwVolumeSerialNumber as u64, file, false))
            } else {
                Err(io::Error::last_os_error())
            }
        };
        let mut buf = vec![0u16; 1024];
        let mut n = GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_GUID) as usize;
        if n >= buf.len() {
            buf = vec![0u16; n + 1]; // a long path: the size it needs
            n = GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_GUID) as usize;
        }
        CloseHandle(h);
        let (volume, file, full) = r?;
        // `\\?\Volume{...}\rest`: the volume part is all that is kept.
        let guid = (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n])).and_then(|s| s.find('}').map(|k| s[..=k].to_string()));
        Ok(Identity { volume, file, full, guid })
    }
}

fn clear_readonly(path: &Path) {
    if let Ok(m) = std::fs::symlink_metadata(path) {
        let mut p = m.permissions();
        if p.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            let _ = std::fs::set_permissions(path, p);
        }
    }
}

/// Delete a file, read-only or not.
pub fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            clear_readonly(path);
            std::fs::remove_file(path)
        }
        r => r,
    }
}

/// Delete a folder and everything in it. A link or junction inside is removed itself; what it
/// points at is never touched. Read-only files go too. The first error stops it.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    if md.file_type().is_symlink() {
        // A directory link is removed with RemoveDirectory, a file link with DeleteFile.
        return std::fs::remove_dir(path).or_else(|_| remove_file(path));
    }
    if !md.is_dir() {
        return remove_file(path);
    }
    for e in std::fs::read_dir(path)? {
        let e = e?;
        let p = e.path();
        let ft = e.file_type()?;
        if ft.is_symlink() {
            std::fs::remove_dir(&p).or_else(|_| remove_file(&p))?;
        } else if ft.is_dir() {
            remove_tree(&p)?;
        } else {
            remove_file(&p)?;
        }
    }
    match std::fs::remove_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            clear_readonly(path);
            std::fs::remove_dir(path)
        }
        r => r,
    }
}
