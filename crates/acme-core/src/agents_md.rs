//! AGENTS.md discovery and merging. No allocation.
//!
//! acme reads `AGENTS.md` from the global config folder, then from every folder
//! between the project root and the current folder. Deeper files come later and
//! win when the text budget is tight, because they are more specific.
//!
//! There is no fixed size limit. The budget is a setting; by default the binary
//! scales it with the model's context window.

use crate::path;
use crate::sink::{Buf, Count, Full, Sink};
use crate::text;

pub const FILE_NAMES: &[&str] = &["AGENTS.md", "agents.md"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source<'a> {
    pub path: &'a str,
    pub text: &'a str,
}

/// Calls `f` with each file to try, in load order. `root` is the project root
/// (for example the git top level); `global` is an optional global AGENTS.md path.
pub fn candidates(global: Option<&str>, root: &str, cwd: &str, mut f: impl FnMut(&str)) -> Result<(), path::TooLong> {
    if let Some(g) = global {
        f(g);
    }
    let mut each_dir = |d: &str| {
        for name in FILE_NAMES {
            let mut p = Buf::<{ path::MAX_PATH + 16 }>::new();
            let sep = if d == "/" { "" } else { "/" };
            if p.put(d).and_then(|_| p.put(sep)).and_then(|_| p.put(name)).is_ok() {
                f(p.as_str());
            }
        }
    };
    let mut any = false;
    path::chain(root, cwd, |d| {
        any = true;
        each_dir(d);
    })?;
    if !any {
        each_dir(path::normalize::<{ path::MAX_PATH }>("/", cwd)?.as_str());
    }
    Ok(())
}

/// The parts of `s` outside `<!-- ... -->` comments.
struct Uncommented<'a> {
    rest: &'a str,
}

impl<'a> Iterator for Uncommented<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        if self.rest.is_empty() {
            return None;
        }
        match self.rest.find("<!--") {
            None => Some(core::mem::take(&mut self.rest)),
            Some(start) => {
                let before = self.rest.get(..start).unwrap_or("");
                let after = self.rest.get(start..).unwrap_or("");
                self.rest = match after.find("-->") {
                    Some(end) => after.get(end + 3..).unwrap_or(""),
                    None => "",
                };
                Some(before)
            }
        }
    }
}

/// Writes `s` without `<!-- comments -->` and without leading or trailing whitespace.
pub fn clean(s: &str, sink: &mut dyn Sink) -> Result<(), Full> {
    let parts = || Uncommented { rest: s };
    let first = parts().position(|p| !p.trim().is_empty());
    let last = parts()
        .enumerate()
        .filter(|(_, p)| !p.trim().is_empty())
        .map(|(i, _)| i)
        .last();
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(());
    };
    for (i, p) in parts().enumerate().skip(first).take(last - first + 1) {
        let p = if i == first { p.trim_start() } else { p };
        let p = if i == last { p.trim_end() } else { p };
        sink.put(p)?;
    }
    Ok(())
}

fn cleaned_len(s: &str) -> usize {
    let mut c = Count::default();
    let _ = clean(s, &mut c);
    c.0
}

/// Writes at most `max` bytes of the cleaned text, with a cut note when cut.
fn put_clean_truncated(s: &str, max: usize, sink: &mut dyn Sink) -> Result<(), Full> {
    struct Limited<'s> {
        inner: &'s mut dyn Sink,
        room: usize,
    }
    impl Sink for Limited<'_> {
        fn put(&mut self, s: &str) -> Result<(), Full> {
            let p = text::prefix(s, self.room);
            // Once a piece is cut, stop, so the output stays a true prefix.
            self.room = if p.len() < s.len() { 0 } else { self.room - p.len() };
            self.inner.put(p)
        }
    }
    let total = cleaned_len(s);
    if total <= max {
        return clean(s, sink);
    }
    let keep = max.saturating_sub(text::CUT_NOTE.len());
    clean(
        s,
        &mut Limited {
            inner: sink,
            room: keep,
        },
    )?;
    if max >= text::CUT_NOTE.len() {
        sink.put(text::CUT_NOTE)?;
    }
    Ok(())
}

fn body_len(s: &str, room: usize) -> usize {
    let mut c = Count::default();
    let _ = put_clean_truncated(s, room, &mut c);
    c.0
}

fn header_len(src: &Source<'_>) -> usize {
    3 + src.path.len() + 1
}

/// Room for each source's body, deepest first, as in the budget rule.
/// `None` means the source is skipped (empty) or dropped (no room).
fn room_for(sources: &[Source<'_>], budget: usize, index: usize) -> Option<usize> {
    let mut used = 0usize;
    for (i, s) in sources.iter().enumerate().rev() {
        if cleaned_len(s.text) == 0 {
            if i == index {
                return None;
            }
            continue;
        }
        let room = budget.saturating_sub(used).saturating_sub(header_len(s) + 2);
        if room < 32 {
            return None;
        }
        if i == index {
            return Some(room);
        }
        used += header_len(s) + body_len(s.text, room) + 2;
    }
    None
}

/// Merges sources into one instructions block of at most `budget` bytes.
pub fn compose(sources: &[Source<'_>], budget: usize, sink: &mut dyn Sink) -> Result<(), Full> {
    let mut first = true;
    for (i, s) in sources.iter().enumerate() {
        let Some(room) = room_for(sources, budget, i) else {
            continue;
        };
        if !first {
            sink.put("\n\n")?;
        }
        first = false;
        sink.put("## ")?;
        sink.put(s.path)?;
        sink.put("\n")?;
        put_clean_truncated(s.text, room, sink)?;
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

    fn src<'a>(path: &'a str, text: &'a str) -> Source<'a> {
        Source { path, text }
    }

    fn compose_s(s: &[Source<'_>], budget: usize) -> String {
        let mut out = String::new();
        let mut b = Buf::<65536>::new();
        compose(s, budget, &mut b).unwrap();
        out.push_str(b.as_str());
        out
    }

    #[test]
    fn candidate_order() {
        let mut c = Vec::new();
        candidates(Some("/home/.config/acme/AGENTS.md"), "/r", "/r/a", |p| {
            c.push(p.to_string())
        })
        .unwrap();
        assert_eq!(c[0], "/home/.config/acme/AGENTS.md");
        assert_eq!(c[1], "/r/AGENTS.md");
        assert_eq!(c[3], "/r/a/AGENTS.md");
        let mut c = Vec::new();
        candidates(None, "/x", "/y", |p| c.push(p.to_string())).unwrap();
        assert_eq!(c[0], "/y/AGENTS.md");
    }

    #[test]
    fn cleans_comments() {
        let mut b = Buf::<64>::new();
        clean("  a<!-- hidden -->b <!-- open", &mut b).unwrap();
        assert_eq!(b.as_str(), "ab");
        let mut b = Buf::<64>::new();
        clean("<!--x--> \n", &mut b).unwrap();
        assert_eq!(b.as_str(), "");
    }

    #[test]
    fn budget_prefers_deepest() {
        let big = "x".repeat(5000);
        let out = compose_s(&[src("/r/AGENTS.md", &big), src("/r/a/AGENTS.md", "use tabs")], 600);
        assert!(out.len() <= 600, "{}", out.len());
        assert!(out.contains("use tabs"));
        assert!(out.find("/r/AGENTS.md").unwrap() < out.find("/r/a/AGENTS.md").unwrap());
        assert_eq!(compose_s(&[src("/a", "  <!--x-->  ")], 100), "");
    }

    #[test]
    fn no_size_limit() {
        let big = "y".repeat(40_000);
        let out = compose_s(&[src("/a", &big)], 50_000);
        assert!(out.ends_with(&big));
    }

    #[test]
    fn matches_previous_rule() {
        // Reference: the earlier allocating implementation of the same rule.
        fn reference(sources: &[Source<'_>], budget: usize) -> String {
            let mut parts: Vec<String> = Vec::new();
            let mut used = 0usize;
            for s in sources.iter().rev() {
                let mut b = Buf::<65536>::new();
                clean(s.text, &mut b).unwrap();
                let body = b.as_str().to_string();
                if body.is_empty() {
                    continue;
                }
                let header = format!("## {}\n", s.path);
                let room = budget.saturating_sub(used).saturating_sub(header.len() + 2);
                if room < 32 {
                    break;
                }
                let mut t = Buf::<65536>::new();
                text::put_truncated(&mut t, &body, room).unwrap();
                used += header.len() + t.len() + 2;
                parts.push(format!("{header}{}", t.as_str()));
            }
            parts.reverse();
            parts.join("\n\n")
        }
        let a = "alpha ".repeat(40);
        let b = "beta <!-- c --> ".repeat(30);
        let c = "gamma".repeat(10);
        let sets: Vec<Vec<Source<'_>>> = vec![
            vec![src("/1", &a), src("/1/2", &b), src("/1/2/3", &c)],
            vec![src("/1", ""), src("/1/2", &b)],
            vec![src("/1", &a), src("/1/2", "  "), src("/1/2/3", &c)],
        ];
        for s in &sets {
            for budget in [0, 31, 40, 80, 150, 300, 600, 2000] {
                assert_eq!(compose_s(s, budget), reference(s, budget), "budget {budget}");
            }
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// The merged text never exceeds the budget, whatever the budget is.
    #[kani::proof]
    #[kani::unwind(50)]
    fn compose_respects_budget() {
        let budget: usize = kani::any_where(|b| *b <= 64);
        let s = [Source {
            path: "/a",
            text: "hello world",
        }];
        let mut out = Buf::<128>::new();
        assert!(compose(&s, budget, &mut out).is_ok());
        assert!(out.len() <= budget);
    }
}
