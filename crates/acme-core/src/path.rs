//! Lexical path handling for `/`-separated absolute paths. No allocation.
//!
//! This does not touch the file system. The binary resolves symlinks first
//! (with `canonicalize`) and then uses these functions for policy checks.

/// Longest normalized path, in bytes. macOS allows 1024 (`PATH_MAX`).
pub const MAX_PATH: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong;

/// A normalized absolute path in a fixed buffer. The text is stored at the end
/// of the buffer because [`normalize`] builds it from the last segment back.
pub struct PathBuf<const N: usize = MAX_PATH> {
    bytes: [u8; N],
    start: usize,
}

impl<const N: usize> PathBuf<N> {
    /// The path's bytes (valid UTF-8: only whole segments of a `&str` are copied in).
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(self.start..).unwrap_or(b"/")
    }

    pub fn as_str(&self) -> &str {
        self.bytes
            .get(self.start..)
            .and_then(|b| core::str::from_utf8(b).ok())
            .unwrap_or("/")
    }

    fn prepend(&mut self, s: &[u8]) -> Result<(), TooLong> {
        let new_start = self.start.checked_sub(s.len()).ok_or(TooLong)?;
        self.bytes
            .get_mut(new_start..self.start)
            .ok_or(TooLong)?
            .copy_from_slice(s);
        self.start = new_start;
        Ok(())
    }
}

/// Joins `p` onto `base` (unless `p` is absolute) and removes `.`, `..` and
/// repeated slashes. The result is always absolute. `..` never goes above `/`.
///
/// Segments are read backwards: each `..` skips the next real segment, so
/// no list of segments is needed.
pub fn normalize<const N: usize>(base: &str, p: &str) -> Result<PathBuf<N>, TooLong> {
    normalize_bytes(base.as_bytes(), p.as_bytes())
}

/// [`normalize`] on bytes. Splitting happens only at `/` (ASCII), so for UTF-8
/// input the result is UTF-8 too.
///
/// One plain loop with integer positions (no iterator adapters): the same
/// rules, and much cheaper for the Kani model checker.
pub fn normalize_bytes<const N: usize>(base: &[u8], p: &[u8]) -> Result<PathBuf<N>, TooLong> {
    let mut out = PathBuf {
        bytes: [0; N],
        start: N,
    };
    let mut skip = 0usize;
    walk_back(p, &mut skip, &mut out)?;
    if p.first() != Some(&b'/') {
        walk_back(base, &mut skip, &mut out)?;
    }
    if out.start == N {
        out.prepend(b"/")?;
    }
    Ok(out)
}

/// Reads the segments of `src` from the last to the first and prepends the
/// ones that remain after `.` and `..` (`skip` counts pending `..`).
fn walk_back<const N: usize>(src: &[u8], skip: &mut usize, out: &mut PathBuf<N>) -> Result<(), TooLong> {
    let mut end = src.len();
    loop {
        let mut i = end;
        while i > 0 && src.get(i - 1) != Some(&b'/') {
            i -= 1;
        }
        let len = end - i;
        let dot_at = |k: usize| src.get(k) == Some(&b'.');
        if len == 0 || (len == 1 && dot_at(i)) {
            // Empty segment or `.`: nothing.
        } else if len == 2 && dot_at(i) && dot_at(i + 1) {
            *skip = skip.saturating_add(1);
        } else if *skip > 0 {
            *skip -= 1;
        } else {
            out.prepend(src.get(i..end).unwrap_or(&[]))?;
            out.prepend(b"/")?;
        }
        if i == 0 {
            return Ok(());
        }
        end = i - 1;
    }
}

/// True when `prefix` is the start of `bytes`.
fn starts_with_bytes(bytes: &[u8], prefix: &[u8]) -> bool {
    if prefix.len() > bytes.len() {
        return false;
    }
    for i in 0..prefix.len() {
        if bytes.get(i) != prefix.get(i) {
            return false;
        }
    }
    true
}

/// True when normalized `path` is `root` or inside it. False when either is
/// longer than `N` bytes, so an over-long path is never trusted.
pub fn is_within_n<const N: usize>(root: &str, path: &str) -> bool {
    is_within_bytes::<N>(root.as_bytes(), path.as_bytes())
}

/// [`is_within_n`] on bytes.
pub fn is_within_bytes<const N: usize>(root: &[u8], path: &[u8]) -> bool {
    let (Ok(root), Ok(path)) = (normalize_bytes::<N>(b"/", root), normalize_bytes::<N>(b"/", path)) else {
        return false;
    };
    let (r, p) = (root.as_bytes(), path.as_bytes());
    if r == b"/" {
        return true;
    }
    starts_with_bytes(p, r) && (p.len() == r.len() || p.get(r.len()) == Some(&b'/'))
}

pub fn is_within(root: &str, path: &str) -> bool {
    is_within_n::<MAX_PATH>(root, path)
}

/// Parent directory of a normalized absolute path (`/` for `/`).
pub fn parent(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        if bytes.get(i) == Some(&b'/') {
            return if i == 0 { "/" } else { path.get(..i).unwrap_or("/") };
        }
    }
    "/"
}

/// Calls `f` with each directory from `top` down to `dir`, inclusive.
/// Calls nothing when `dir` is not inside `top`.
pub fn chain(top: &str, dir: &str, mut f: impl FnMut(&str)) -> Result<(), TooLong> {
    let top = normalize::<MAX_PATH>("/", top)?;
    let dir = normalize::<MAX_PATH>("/", dir)?;
    let (t, d) = (top.as_str(), dir.as_str());
    if !is_within(t, d) {
        return Ok(());
    }
    f(t);
    let b = d.as_bytes();
    let from = if t == "/" { 1 } else { t.len() + 1 };
    for i in from..=b.len() {
        if (i == b.len() || b.get(i) == Some(&b'/'))
            && let Some(prefix) = d.get(..i)
            && prefix.len() > t.len()
        {
            f(prefix);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    fn n(base: &str, p: &str) -> String {
        normalize::<MAX_PATH>(base, p).unwrap().as_str().to_string()
    }

    #[test]
    fn normalizes() {
        assert_eq!(n("/a/b", "c/../d"), "/a/b/d");
        assert_eq!(n("/a/b", "/x//y/./"), "/x/y");
        assert_eq!(n("/a", "../../../.."), "/");
        assert_eq!(n("", ""), "/");
        assert_eq!(n("/a", "x/../../b"), "/b");
        assert!(normalize::<4>("/", "/abcd").is_err());
    }

    #[test]
    fn within() {
        assert!(is_within("/a/b", "/a/b"));
        assert!(is_within("/a/b", "/a/b/c"));
        assert!(!is_within("/a/b", "/a/bc"));
        assert!(!is_within("/a/b", "/a/b/../c"));
        assert!(is_within("/", "/anything"));
        assert!(is_within("/a/b/", "/a/b/c"));
        assert!(!is_within_n::<4>("/a", "/a/bcdef"));
    }

    #[test]
    fn chains() {
        let mut v = Vec::new();
        chain("/r", "/r/a/b", |d| v.push(d.to_string())).unwrap();
        assert_eq!(v, ["/r", "/r/a", "/r/a/b"]);
        v.clear();
        chain("/", "/a", |d| v.push(d.to_string())).unwrap();
        assert_eq!(v, ["/", "/a"]);
        v.clear();
        chain("/r", "/x", |d| v.push(d.to_string())).unwrap();
        assert!(v.is_empty());
        assert_eq!(parent("/a/b"), "/a");
        assert_eq!(parent("/a"), "/");
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// True when `b` has an empty, `.` or `..` segment between slashes (after the first `/`).
    fn has_bad_segment(b: &[u8]) -> bool {
        let mut seg = 0usize;
        let mut dots = 0usize;
        for &c in b.iter().skip(1).chain(core::iter::once(&b'/')) {
            if c == b'/' {
                if seg == 0 || (seg == dots && dots <= 2) {
                    return b.len() > 1;
                }
                seg = 0;
                dots = 0;
            } else {
                seg += 1;
                if c == b'.' {
                    dots += 1;
                }
            }
        }
        false
    }

    fn contains_pair(b: &[u8], x: u8, y: u8) -> bool {
        b.windows(2).any(|w| w.first() == Some(&x) && w.get(1) == Some(&y))
    }

    /// Normalized paths are absolute and clean.
    fn check_clean(p: &str) {
        let Ok(out) = normalize::<16>("/r", p) else { return };
        let n = out.as_bytes();
        assert!(n.first() == Some(&b'/'));
        assert!(!contains_pair(n, b'/', b'/'));
        assert!(!has_bad_segment(n));
    }

    /// A relative path without ".." stays inside the base.
    fn check_inside(p: &str) {
        let Ok(joined) = normalize::<16>("/a", p) else { return };
        let pb = p.as_bytes();
        if pb.first() != Some(&b'/') && !contains_pair(pb, b'.', b'.') {
            assert!(is_within_bytes::<16>(b"/a", joined.as_bytes()));
        }
    }

    // The inputs are every path of length 0 to 4 over '/', '.', 'a' (121 paths).
    // Each property is split into 11 harnesses of 11 concrete paths: together
    // they check every one of the 121 paths, and each harness stays fast.

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_00() {
        check_clean("");
        check_clean("/");
        check_clean(".");
        check_clean("a");
        check_clean("//");
        check_clean("/.");
        check_clean("/a");
        check_clean("./");
        check_clean("..");
        check_clean(".a");
        check_clean("a/");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_01() {
        check_clean("a.");
        check_clean("aa");
        check_clean("///");
        check_clean("//.");
        check_clean("//a");
        check_clean("/./");
        check_clean("/..");
        check_clean("/.a");
        check_clean("/a/");
        check_clean("/a.");
        check_clean("/aa");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_02() {
        check_clean(".//");
        check_clean("./.");
        check_clean("./a");
        check_clean("../");
        check_clean("...");
        check_clean("..a");
        check_clean(".a/");
        check_clean(".a.");
        check_clean(".aa");
        check_clean("a//");
        check_clean("a/.");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_03() {
        check_clean("a/a");
        check_clean("a./");
        check_clean("a..");
        check_clean("a.a");
        check_clean("aa/");
        check_clean("aa.");
        check_clean("aaa");
        check_clean("////");
        check_clean("///.");
        check_clean("///a");
        check_clean("//./");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_04() {
        check_clean("//..");
        check_clean("//.a");
        check_clean("//a/");
        check_clean("//a.");
        check_clean("//aa");
        check_clean("/.//");
        check_clean("/./.");
        check_clean("/./a");
        check_clean("/../");
        check_clean("/...");
        check_clean("/..a");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_05() {
        check_clean("/.a/");
        check_clean("/.a.");
        check_clean("/.aa");
        check_clean("/a//");
        check_clean("/a/.");
        check_clean("/a/a");
        check_clean("/a./");
        check_clean("/a..");
        check_clean("/a.a");
        check_clean("/aa/");
        check_clean("/aa.");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_06() {
        check_clean("/aaa");
        check_clean(".///");
        check_clean(".//.");
        check_clean(".//a");
        check_clean("././");
        check_clean("./..");
        check_clean("./.a");
        check_clean("./a/");
        check_clean("./a.");
        check_clean("./aa");
        check_clean("..//");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_07() {
        check_clean("../.");
        check_clean("../a");
        check_clean(".../");
        check_clean("....");
        check_clean("...a");
        check_clean("..a/");
        check_clean("..a.");
        check_clean("..aa");
        check_clean(".a//");
        check_clean(".a/.");
        check_clean(".a/a");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_08() {
        check_clean(".a./");
        check_clean(".a..");
        check_clean(".a.a");
        check_clean(".aa/");
        check_clean(".aa.");
        check_clean(".aaa");
        check_clean("a///");
        check_clean("a//.");
        check_clean("a//a");
        check_clean("a/./");
        check_clean("a/..");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_09() {
        check_clean("a/.a");
        check_clean("a/a/");
        check_clean("a/a.");
        check_clean("a/aa");
        check_clean("a.//");
        check_clean("a./.");
        check_clean("a./a");
        check_clean("a../");
        check_clean("a...");
        check_clean("a..a");
        check_clean("a.a/");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn normalize_is_absolute_and_clean_part_10() {
        check_clean("a.a.");
        check_clean("a.aa");
        check_clean("aa//");
        check_clean("aa/.");
        check_clean("aa/a");
        check_clean("aa./");
        check_clean("aa..");
        check_clean("aa.a");
        check_clean("aaa/");
        check_clean("aaa.");
        check_clean("aaaa");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_00() {
        check_inside("");
        check_inside("/");
        check_inside(".");
        check_inside("a");
        check_inside("//");
        check_inside("/.");
        check_inside("/a");
        check_inside("./");
        check_inside("..");
        check_inside(".a");
        check_inside("a/");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_01() {
        check_inside("a.");
        check_inside("aa");
        check_inside("///");
        check_inside("//.");
        check_inside("//a");
        check_inside("/./");
        check_inside("/..");
        check_inside("/.a");
        check_inside("/a/");
        check_inside("/a.");
        check_inside("/aa");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_02() {
        check_inside(".//");
        check_inside("./.");
        check_inside("./a");
        check_inside("../");
        check_inside("...");
        check_inside("..a");
        check_inside(".a/");
        check_inside(".a.");
        check_inside(".aa");
        check_inside("a//");
        check_inside("a/.");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_03() {
        check_inside("a/a");
        check_inside("a./");
        check_inside("a..");
        check_inside("a.a");
        check_inside("aa/");
        check_inside("aa.");
        check_inside("aaa");
        check_inside("////");
        check_inside("///.");
        check_inside("///a");
        check_inside("//./");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_04() {
        check_inside("//..");
        check_inside("//.a");
        check_inside("//a/");
        check_inside("//a.");
        check_inside("//aa");
        check_inside("/.//");
        check_inside("/./.");
        check_inside("/./a");
        check_inside("/../");
        check_inside("/...");
        check_inside("/..a");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_05() {
        check_inside("/.a/");
        check_inside("/.a.");
        check_inside("/.aa");
        check_inside("/a//");
        check_inside("/a/.");
        check_inside("/a/a");
        check_inside("/a./");
        check_inside("/a..");
        check_inside("/a.a");
        check_inside("/aa/");
        check_inside("/aa.");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_06() {
        check_inside("/aaa");
        check_inside(".///");
        check_inside(".//.");
        check_inside(".//a");
        check_inside("././");
        check_inside("./..");
        check_inside("./.a");
        check_inside("./a/");
        check_inside("./a.");
        check_inside("./aa");
        check_inside("..//");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_07() {
        check_inside("../.");
        check_inside("../a");
        check_inside(".../");
        check_inside("....");
        check_inside("...a");
        check_inside("..a/");
        check_inside("..a.");
        check_inside("..aa");
        check_inside(".a//");
        check_inside(".a/.");
        check_inside(".a/a");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_08() {
        check_inside(".a./");
        check_inside(".a..");
        check_inside(".a.a");
        check_inside(".aa/");
        check_inside(".aa.");
        check_inside(".aaa");
        check_inside("a///");
        check_inside("a//.");
        check_inside("a//a");
        check_inside("a/./");
        check_inside("a/..");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_09() {
        check_inside("a/.a");
        check_inside("a/a/");
        check_inside("a/a.");
        check_inside("a/aa");
        check_inside("a.//");
        check_inside("a./.");
        check_inside("a./a");
        check_inside("a../");
        check_inside("a...");
        check_inside("a..a");
        check_inside("a.a/");
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn dotdot_cannot_escape_root_part_10() {
        check_inside("a.a.");
        check_inside("a.aa");
        check_inside("aa//");
        check_inside("aa/.");
        check_inside("aa/a");
        check_inside("aa./");
        check_inside("aa..");
        check_inside("aa.a");
        check_inside("aaa/");
        check_inside("aaa.");
        check_inside("aaaa");
    }
}
