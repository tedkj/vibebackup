//! Exclusions: folder names and file patterns, matched at any depth, case-insensitive, with `*`
//! and `?` wildcards. A pattern with a backslash in it is a path from the source folder instead
//! (`build\out`), for the one folder that must go but whose name is too common to exclude
//! everywhere.

/// Always skipped, at any depth: what Windows itself keeps in every drive and folder.
pub const DEFAULTS: [&str; 6] = ["$RECYCLE.BIN", "System Volume Information", "Thumbs.db", "desktop.ini", "~$*", "*.tmp"];

/// The rebuildable folders a developer's projects are full of (one click in the job form).
/// Not `.git`: that is source history and must be backed up.
pub const DEVELOPER: [&str; 10] = ["node_modules", "target", "dist", ".next", ".svelte-kit", ".cache", "__pycache__", ".vite", ".turbo", "coverage"];

/// Windows compares names by upper-casing them one character at a time; so does this (a
/// character whose upper case is longer than one character, like ß, stays as it is).
pub fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_uppercase();
    }
    s.chars().map(upper_one).collect()
}

fn upper_one(c: char) -> char {
    let mut u = c.to_uppercase();
    match (u.next(), u.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

// Wildcards consume characters. Avoid an intermediate UTF-8 string for each
// filename and path checked against the job's patterns.
fn folded_chars(s: &str) -> Vec<char> {
    if s.is_ascii() {
        return s.bytes().map(|b| char::from(b.to_ascii_uppercase())).collect();
    }
    s.chars().map(upper_one).collect()
}

/// `*` any run of characters, `?` exactly one; both sides already folded.
fn wild(p: &[char], s: &[char]) -> bool {
    // Iterative with one backtrack point: linear enough for names.
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, si));
            pi += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[derive(Clone, Debug, Default)]
pub struct Exclusions {
    names: Vec<Vec<char>>,
    paths: Vec<Vec<char>>,
}

impl Exclusions {
    pub fn new<S: AsRef<str>>(patterns: &[S]) -> Exclusions {
        let mut e = Exclusions::default();
        for p in patterns {
            let p = p.as_ref().trim().replace('/', "\\");
            let p = p.trim_matches('\\');
            if p.is_empty() {
                continue;
            }
            let f = folded_chars(p);
            if p.contains('\\') { e.paths.push(f) } else { e.names.push(f) }
        }
        e
    }

    /// Is the entry `name`, at `rel` (its path from the source folder, `a\b\name`), left out?
    pub fn excludes(&self, rel: &str, name: &str) -> bool {
        if !self.names.is_empty() {
            let n = folded_chars(name);
            if self.names.iter().any(|p| wild(p, &n)) {
                return true;
            }
        }
        if !self.paths.is_empty() {
            let r = folded_chars(rel);
            if self.paths.iter().any(|p| wild(p, &r)) {
                return true;
            }
        }
        false
    }
}

/// A pattern the job form accepts: something to match, nothing Windows cannot have in a name.
pub fn valid_pattern(p: &str) -> Result<String, String> {
    let t = p.trim().replace('/', "\\");
    let t = t.trim_matches('\\').to_string();
    if t.is_empty() {
        return Err("Type a folder name or a file pattern.".into());
    }
    if t.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '|') || (c as u32) < 32) {
        return Err(format!("\"{t}\" has a character no file name can have."));
    }
    if t.split('\\').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(format!("\"{t}\" is not a name or a path inside the source."));
    }
    if t.chars().all(|c| c == '*' || c == '?') {
        return Err("That would leave out everything.".into());
    }
    Ok(t)
}
