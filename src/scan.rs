//! Listing folders on the real disk for the plan. `std::fs::read_dir` on Windows hands out each
//! entry's size, time and attributes straight from the directory listing (no extra call per
//! file). Links, junctions and mount points are never followed; online-only cloud files are
//! not read (reading one downloads it).

use crate::plan::{Item, Kind, Lister};
use std::path::{Path, PathBuf};

/// The `\\?\` form of an absolute path: no 260-character limit, no name rewriting.
/// `C:\x` becomes `\\?\C:\x`, `\\server\share\x` becomes `\\?\UNC\server\share\x`.
pub fn long(p: &Path) -> PathBuf {
    let s = p.as_os_str().to_string_lossy();
    if s.starts_with(r"\\?\") {
        return p.to_path_buf();
    }
    if let Some(rest) = s.strip_prefix(r"\\") {
        return PathBuf::from(format!(r"\\?\UNC\{rest}"));
    }
    PathBuf::from(format!(r"\\?\{s}"))
}

/// `root\rel` in the long form (rel "" is the root itself).
pub fn at(root: &Path, rel: &str) -> PathBuf {
    let base = long(root);
    if rel.is_empty() { base } else { base.join(rel) }
}

const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// What kind of entry the listing says this is.
pub fn kind_of(file_type: std::fs::FileType, attrs: u32) -> Kind {
    // `is_symlink` on Windows: a name-surrogate reparse point (symlink, junction, mount point).
    // Other reparse points (a OneDrive file that is on this PC, deduplicated files) are data.
    if file_type.is_symlink() {
        return Kind::Link;
    }
    if file_type.is_dir() {
        return Kind::Dir;
    }
    if attrs & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_OFFLINE) != 0 {
        return Kind::Placeholder;
    }
    Kind::File
}

/// One folder tree on disk.
pub struct FsLister {
    root: PathBuf,
}

impl FsLister {
    pub fn new(root: &Path) -> FsLister {
        FsLister { root: root.to_path_buf() }
    }
}

impl Lister for FsLister {
    fn list(&self, rel: &str) -> std::io::Result<Vec<Item>> {
        use std::os::windows::fs::MetadataExt;
        let mut out = Vec::new();
        for e in std::fs::read_dir(at(&self.root, rel))? {
            let e = e?;
            let name = e.file_name();
            let Some(name) = name.to_str().map(str::to_string) else {
                out.push(Item { name: name.to_string_lossy().into_owned(), kind: Kind::BadName, size: 0, mtime: 0 });
                continue;
            };
            // A name a server handed out with `\`, `/`, `:` or NUL in it is a bad name, never
            // looked at further.
            if crate::plan::not_a_name(&name) {
                out.push(crate::plan::listed(name, Kind::BadName, 0, 0));
                continue;
            }
            let (ft, md) = match (e.file_type(), e.metadata()) {
                (Ok(ft), Ok(md)) => (ft, md),
                // Gone between the listing and now: as if never listed.
                _ => continue,
            };
            out.push(crate::plan::listed(name, kind_of(ft, md.file_attributes()), md.file_size(), md.last_write_time()));
        }
        Ok(out)
    }
}

/// Does the drive or share that `path` lives on answer? (`D:\Backup` asks about `D:\`,
/// `\\nas\share\x` about `\\nas\share`.) A missing one means "waiting", not "failed".
pub fn root_of(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\") {
        let mut parts = rest.split('\\').filter(|p| !p.is_empty());
        if let (Some(server), Some(share)) = (parts.next(), parts.next()) {
            return PathBuf::from(format!(r"\\{server}\{share}\"));
        }
        return path.to_path_buf();
    }
    path.ancestors().last().map(Path::to_path_buf).unwrap_or_else(|| path.to_path_buf())
}

pub fn reachable(path: &Path) -> bool {
    std::fs::metadata(long(&root_of(path))).map(|m| m.is_dir()).unwrap_or(false)
}

/// The drive or share opens (CreateFile), not only answers a look: what the overlap check needs.
pub fn opens(path: &Path) -> bool {
    crate::copy::identity(&long(&root_of(path))).is_ok()
}

/// A folder path as the app keeps it: absolute, backslashes, no trailing separator (except a
/// drive root, `D:\`), `..` and `.` resolved.
pub fn normalize(input: &str) -> Result<PathBuf, String> {
    let t = input.trim().trim_matches('"').replace('/', "\\");
    if t.is_empty() {
        return Err("Choose a folder.".into());
    }
    let b = t.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let unc = t.starts_with(r"\\") && t[2..].split('\\').filter(|p| !p.is_empty()).count() >= 2;
    if !(drive && (b.len() == 2 || b[2] == b'\\')) && !unc {
        return Err(format!("\"{t}\" is not a full folder path (like D:\\Backup or \\\\server\\share\\folder)."));
    }
    if t.starts_with(r"\\?\") || t.starts_with(r"\\.\") {
        return Err("Type the folder without the \\\\?\\ prefix.".into());
    }
    let abs = std::path::absolute(if drive && b.len() == 2 { format!("{t}\\") } else { t.clone() }).map_err(|e| e.to_string())?;
    let mut s = abs.to_string_lossy().to_string();
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    if drive {
        s = s[..1].to_ascii_uppercase() + &s[1..];
    }
    Ok(PathBuf::from(s))
}
