//! A small JSON file the app remembers things in (theme, window choices, recent entries).
//! Missing or garbled means defaults, but a garbled file is never written over: the first write
//! keeps it aside as `prefs.json.broken` (replacing an older copy), and the window says so.
//! A file that is there but cannot be read right now is never overwritten. The app's changes are
//! kept as changes, not as a merged value: every write reads the file afresh and puts the
//! unwritten changes onto what it read, so a start that could not read the file (defaults) never
//! writes those defaults over it (the family's prefs design, from VibeTrace). Writes happen
//! off the UI thread, whole or not at all.

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// One change of the app's to the prefs (set a field), applied onto the newest prefs right
/// before each write. An absolute setter, never a toggle: it is put onto every fresh read until
/// it is written.
pub type Change<T> = Arc<dyn Fn(&mut T) + Send + Sync>;

/// The app's wake-up, set once it is up (`set_waker`).
type Waker = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;

pub struct Store<T> {
    path: PathBuf,
    /// The app's changes that are not in the file yet, oldest first.
    changes: Arc<Mutex<Vec<Change<T>>>>,
    /// The prefs as last read or written (None: not read yet, or unreadable when looked at):
    /// what the changes go onto when the file is missing or garbled.
    own: Arc<Mutex<Option<T>>>,
    write: Arc<Mutex<()>>,
    /// `load` found the file garbled, not yet told (`take_broken`).
    broken: Arc<AtomicBool>,
    /// The garbled file `load` found (told at start); cleared once a good file is written.
    noted: Arc<AtomicBool>,
    /// A garbled file was kept aside and the good one not written yet.
    aside: Arc<AtomicBool>,
    /// A garbled file that went bad after it was read was kept aside and replaced: not told yet
    /// (`take_went_bad`).
    went_bad: Arc<AtomicBool>,
    /// Called (on the writing thread) when `went_bad` is set: the app takes it in.
    waker: Waker,
    /// Writing threads started by `change` and not finished (`drain` waits for them).
    busy: Arc<AtomicUsize>,
    /// Reads the file and never writes it (a portable copy whose folder cannot be written): the
    /// changes stay in memory, on top of what was read, until the app closes.
    memory_only: bool,
}

impl<T> Clone for Store<T> {
    fn clone(&self) -> Self {
        Store {
            path: self.path.clone(),
            changes: self.changes.clone(),
            own: self.own.clone(),
            write: self.write.clone(),
            broken: self.broken.clone(),
            noted: self.noted.clone(),
            aside: self.aside.clone(),
            went_bad: self.went_bad.clone(),
            waker: self.waker.clone(),
            busy: self.busy.clone(),
            memory_only: self.memory_only,
        }
    }
}

/// A lock that a panic elsewhere does not turn into a second one (the test rigs flush in Drop).
fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where a garbled file is kept: `prefs.json.broken`.
pub fn broken_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".broken");
    path.with_file_name(name)
}

/// Defaults when the file is missing or garbled; an error when it is there but unreadable now.
pub fn read<T: DeserializeOwned + Default>(path: &Path) -> std::io::Result<T> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(serde_json::from_str(&t).unwrap_or_default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.kind() == std::io::ErrorKind::InvalidData => Ok(T::default()),
        Err(e) => Err(e),
    }
}

/// Whole or not at all: a crash or a power cut mid-write leaves the old file. The temp file sits
/// beside the target and is this process's own (named by its id, and made create-new), so
/// neither a second instance writing at the same moment nor a file of the user's that happens to
/// have its name is ever written into or removed: a name already taken moves on to the next.
/// It is on the disk (`sync_all`, FlushFileBuffers) before it takes the name, so a power cut
/// right after cannot leave the name on zeros, and it is removed on every error. std's
/// rename replaces with POSIX semantics on NTFS: a reader holding the file open (another
/// instance, a scanner) does not block it, where MoveFileExW is refused. The new file takes the
/// folder's attributes and ACL, as before.
pub fn write_atomic(path: &Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let pid = std::process::id();
    let mut n = 0;
    let (tmp, mut file) = loop {
        let tmp = path.with_extension(if n == 0 { format!("{pid}.tmp") } else { format!("{pid}-{n}.tmp") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 20 => n += 1,
            Err(e) => return Err(e),
        }
    };
    let r = file.write_all(body).and_then(|_| file.sync_all());
    drop(file);
    let r = r.and_then(|_| std::fs::rename(&tmp, path));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

impl<T: Serialize + DeserializeOwned + Default + Clone + Send + 'static> Store<T> {
    pub fn new(path: PathBuf) -> Store<T> {
        Store {
            path,
            changes: Default::default(),
            own: Default::default(),
            write: Default::default(),
            broken: Default::default(),
            noted: Default::default(),
            aside: Default::default(),
            went_bad: Default::default(),
            waker: Default::default(),
            busy: Default::default(),
            memory_only: false,
        }
    }

    /// A store that reads `path` and never writes it (nor sets a garbled one aside): a portable
    /// copy in a folder it cannot write to. Changes last until the app closes.
    pub fn memory_only(path: PathBuf) -> Store<T> {
        Store { memory_only: true, ..Store::new(path) }
    }

    pub fn is_memory_only(&self) -> bool {
        self.memory_only
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The app's prefs: as last read or written (read now when not read yet), with its unwritten
    /// changes on top. Defaults when missing or garbled (noted, `take_broken`; kept aside by the
    /// first write) and when unreadable now (not kept: read again next time), so a file going
    /// bad later never turns the app's prefs into defaults.
    pub fn load(&self) -> T {
        let mut v = {
            let mut own = lock(&self.own);
            match own.clone() {
                Some(v) => v,
                None => match std::fs::read(&self.path) {
                    Ok(b) => {
                        let v = serde_json::from_slice(&b).unwrap_or_else(|_| {
                            // Memory only: a garbled file is never set aside, so nothing is said.
                            if !self.memory_only {
                                self.broken.store(true, Ordering::SeqCst);
                                self.noted.store(true, Ordering::SeqCst);
                            }
                            T::default()
                        });
                        *own = Some(v.clone());
                        v
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        *own = Some(T::default());
                        T::default()
                    }
                    Err(_) => T::default(),
                },
            }
        };
        for f in lock(&self.changes).iter() {
            f(&mut v);
        }
        v
    }

    /// `load` found the file garbled and this was not asked since: the window tells the user
    /// once.
    pub fn take_broken(&self) -> bool {
        self.broken.swap(false, Ordering::SeqCst)
    }

    /// A garbled file that went bad while the app ran (a file found garbled at start is said then) was kept
    /// aside and the app's prefs written in its place: the window says so, once.
    pub fn take_went_bad(&self) -> bool {
        self.went_bad.swap(false, Ordering::SeqCst)
    }

    /// Who hears that a write kept a damaged file aside (the app's wake-up).
    pub fn set_waker(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.waker) = Some(f);
    }

    /// One change of the app's: kept until it is in the file, and written on a short-lived thread
    /// (reading the file is the disk: never on the UI thread); `flush` at exit catches the last.
    pub fn change(&self, f: Change<T>) {
        lock(&self.changes).push(f);
        self.busy.fetch_add(1, Ordering::SeqCst);
        let me = self.clone();
        std::thread::spawn(move || {
            me.flush();
            me.busy.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// At exit (and before a test removes its folder): let the writing threads finish (two
    /// seconds at most: one stuck on a share that does not answer is left to it), then write
    /// what is unwritten. Afterwards no thread of this store writes again, so the folder can go.
    pub fn drain(&self) {
        let start = std::time::Instant::now();
        while self.busy.load(Ordering::SeqCst) > 0 {
            if start.elapsed() > std::time::Duration::from_secs(2) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.flush();
    }

    /// Write the unwritten changes: read the file afresh, put every change onto it in order,
    /// write the result, and only then forget those changes (each is written once). While the
    /// file cannot be read nothing is written and the changes wait for the next write (one still
    /// waiting at exit is lost: never the app's defaults over a file it could not read). A
    /// garbled file is kept aside first (never written over), and a garbled or missing one is
    /// replaced by the app's own prefs with the changes.
    pub fn flush(&self) {
        let _w = lock(&self.write);
        let n = lock(&self.changes).len();
        // Memory only: the changes stay where `load` puts them on, nothing is read or written.
        if n == 0 || self.memory_only {
            return;
        }
        let base = match std::fs::read(&self.path) {
            Ok(b) => match serde_json::from_slice::<T>(&b) {
                Ok(v) => Some(v),
                // Garbled: kept aside (replacing an older copy), never written over.
                Err(_) if std::fs::rename(&self.path, broken_path(&self.path)).is_ok() => {
                    self.aside.store(true, Ordering::SeqCst);
                    Some(lock(&self.own).clone().unwrap_or_default())
                }
                Err(_) => None,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(lock(&self.own).clone().unwrap_or_default()),
            Err(_) => None,
        };
        let Some(mut v) = base else { return };
        let todo: Vec<Change<T>> = lock(&self.changes)[..n].to_vec();
        for f in &todo {
            f(&mut v);
        }
        let ok = serde_json::to_vec_pretty(&v).map(|b| write_atomic(&self.path, &b).is_ok()).unwrap_or(false);
        if ok {
            lock(&self.changes).drain(..n);
            *lock(&self.own) = Some(v);
            // Kept aside and replaced: now it is true to say so (unless it is the one told at
            // start).
            if self.aside.swap(false, Ordering::SeqCst) && !self.noted.load(Ordering::SeqCst) {
                self.went_bad.store(true, Ordering::SeqCst);
                let w = lock(&self.waker).clone();
                if let Some(w) = w {
                    w();
                }
            }
            self.noted.store(false, Ordering::SeqCst);
        }
    }
}
