//! Runs the built-in file and shell tools.

use acme_core::path;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const MAX_READ: u64 = 512 * 1024;
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_LIST: usize = 300;
const MAX_MATCHES: usize = 60;
const MAX_FILES: usize = 5000;
const MAX_DEPTH: usize = 10;
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".build",
    "DerivedData",
    ".venv",
    "__pycache__",
];

pub fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| String::from("/"))
}

/// Makes `p` absolute (relative to `cwd`, `~` is the home folder), removes
/// `..`, and resolves symlinks for the longest part that exists. Policy checks
/// run on this result, so a symlink cannot point outside a trusted folder.
pub fn resolve(cwd: &str, p: &str) -> String {
    let expanded = if p == "~" {
        home()
    } else if let Some(rest) = p.strip_prefix("~/") {
        format!("{}/{rest}", home())
    } else {
        p.to_string()
    };
    let Ok(lexical) = path::normalize::<{ path::MAX_PATH }>(cwd, &expanded) else {
        return expanded;
    };
    let lexical = lexical.as_str().to_string();
    // Find the deepest existing ancestor, canonicalize it, append the rest.
    let mut existing = lexical.clone();
    let mut rest: Vec<String> = Vec::new();
    loop {
        if let Ok(c) = fs::canonicalize(&existing) {
            let mut out = c.to_string_lossy().into_owned();
            for r in rest.iter().rev() {
                if !out.ends_with('/') {
                    out.push('/');
                }
                out.push_str(r);
            }
            return path::normalize::<{ path::MAX_PATH }>("/", &out).map_or(out, |p| p.as_str().to_string());
        }
        if existing == "/" {
            return lexical;
        }
        let parent = path::parent(&existing).to_string();
        let name = existing
            .get(parent.len()..)
            .unwrap_or("")
            .trim_start_matches('/')
            .to_string();
        rest.push(name);
        existing = parent;
    }
}

pub fn read_file(p: &str) -> Result<String, String> {
    let meta = fs::metadata(p).map_err(|e| format!("cannot read {p}: {e}"))?;
    if meta.is_dir() {
        return Err(format!("{p} is a folder; use list_dir"));
    }
    let mut buf = Vec::new();
    fs::File::open(p)
        .and_then(|f| f.take(MAX_READ).read_to_end(&mut buf))
        .map_err(|e| format!("cannot read {p}: {e}"))?;
    if buf.contains(&0) {
        return Err(format!("{p} looks like a binary file"));
    }
    let mut s = String::from_utf8_lossy(&buf).into_owned();
    if meta.len() > MAX_READ {
        s.push_str(&format!(
            "\n[... file is {} bytes; only the first {MAX_READ} were read]",
            meta.len()
        ));
    }
    Ok(s)
}

pub fn list_dir(p: &str) -> Result<String, String> {
    let mut names: Vec<String> = fs::read_dir(p)
        .map_err(|e| format!("cannot list {p}: {e}"))?
        .filter_map(Result::ok)
        .map(|e| {
            let mut n = e.file_name().to_string_lossy().into_owned();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                n.push('/');
            }
            n
        })
        .collect();
    names.sort();
    let total = names.len();
    names.truncate(MAX_LIST);
    let mut out = names.join("\n");
    if total > MAX_LIST {
        out.push_str(&format!("\n[... {} more]", total - MAX_LIST));
    }
    if out.is_empty() {
        out.push_str("(empty folder)");
    }
    Ok(out)
}

pub fn search(text: &str, root: &str) -> Result<String, String> {
    if text.is_empty() {
        return Err(String::from("search text is empty"));
    }
    let mut out = Vec::new();
    let mut files = 0usize;
    let mut stack = vec![(std::path::PathBuf::from(root), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if depth < MAX_DEPTH && !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push((e.path(), depth + 1));
                }
                continue;
            }
            files += 1;
            if files > MAX_FILES {
                out.push(String::from("[... stopped: too many files]"));
                return Ok(out.join("\n"));
            }
            let Ok(meta) = e.metadata() else { continue };
            if meta.len() > 1024 * 1024 {
                continue;
            }
            let Ok(bytes) = fs::read(e.path()) else {
                continue;
            };
            if bytes.contains(&0) {
                continue;
            }
            let content = String::from_utf8_lossy(&bytes);
            let shown = e.path();
            let shown = shown
                .strip_prefix(root)
                .unwrap_or(&shown)
                .to_string_lossy()
                .into_owned();
            for (n, line) in content.lines().enumerate() {
                if line.contains(text) {
                    let line = acme_core::text::prefix(line.trim(), 200);
                    out.push(format!("{shown}:{}: {line}", n + 1));
                    if out.len() >= MAX_MATCHES {
                        out.push(String::from("[... more matches not shown]"));
                        return Ok(out.join("\n"));
                    }
                }
            }
        }
    }
    if out.is_empty() {
        Ok(format!("no matches for \"{text}\""))
    } else {
        Ok(out.join("\n"))
    }
}

pub fn write_file(p: &str, content: &str) -> Result<String, String> {
    if Path::new(p).is_dir() {
        return Err(format!("{p} is a folder"));
    }
    if let Some(parent) = Path::new(p).parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let existed = Path::new(p).exists();
    fs::write(p, content).map_err(|e| format!("cannot write {p}: {e}"))?;
    Ok(format!(
        "{} {p} ({} bytes)",
        if existed { "replaced" } else { "created" },
        content.len()
    ))
}

pub fn edit_file(p: &str, old: &str, new: &str) -> Result<(String, String), String> {
    let before = fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"))?;
    let mut after = crate::StringSink::default();
    if let Err(e) = acme_core::tools::apply_edit(&before, old, new, &mut after) {
        return Err(e.describe().to_string());
    }
    let after = after.0;
    fs::write(p, &after).map_err(|e| format!("cannot write {p}: {e}"))?;
    Ok((before, after))
}

/// Runs `/bin/sh -c command` with no stdin, a timeout, and a cancel flag.
pub fn run_command(command: &str, cwd: &str, cancel: &AtomicBool, timeout: Duration) -> Result<String, String> {
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start /bin/sh: {e}"))?;
    let read_all = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(r) = r {
                let _ = r.take(4 * 1024 * 1024).read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = read_all(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = read_all(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let start = Instant::now();
    let mut stopped: Option<&str> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(e) => return Err(format!("wait failed: {e}")),
        }
        if cancel.load(Ordering::SeqCst) {
            stopped = Some("cancelled");
        } else if start.elapsed() > timeout {
            stopped = Some("timed out");
        }
        if stopped.is_some() {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
    let mut text = match (status, stopped) {
        (_, Some(why)) => format!("command {why}"),
        (Some(s), None) => match s.code() {
            Some(c) => format!("exit code {c}"),
            None => String::from("killed by a signal"),
        },
        (None, None) => String::from("unknown status"),
    };
    if !stdout.trim().is_empty() {
        text.push_str("\nstdout:\n");
        text.push_str(stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        text.push_str("\nstderr:\n");
        text.push_str(stderr.trim_end());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> String {
        let d = std::env::temp_dir().join(format!("acme-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::canonicalize(&d).unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn resolve_paths() {
        let d = tmp("resolve");
        assert_eq!(resolve(&d, "a/../b.txt"), format!("{d}/b.txt"));
        assert_eq!(resolve(&d, "new/dir/f"), format!("{d}/new/dir/f"));
        let home = fs::canonicalize(home()).unwrap().to_string_lossy().into_owned();
        assert_eq!(resolve("/", "~"), home);
    }

    #[test]
    #[cfg(unix)]
    fn resolve_follows_symlinks() {
        let d = tmp("symlink");
        std::os::unix::fs::symlink("/etc", format!("{d}/link")).unwrap();
        let r = resolve(&d, "link/hosts");
        assert!(!r.starts_with(&d), "{r}");
    }

    #[test]
    fn file_tools() {
        let d = tmp("files");
        let f = format!("{d}/sub/a.txt");
        assert!(write_file(&f, "hello\nworld\n").unwrap().starts_with("created"));
        assert_eq!(read_file(&f).unwrap(), "hello\nworld\n");
        assert!(read_file(&d).is_err());
        assert_eq!(list_dir(&d).unwrap(), "sub/");
        edit_file(&f, "world", "there").unwrap();
        assert_eq!(read_file(&f).unwrap(), "hello\nthere\n");
        assert!(edit_file(&f, "nope", "x").is_err());
        assert_eq!(search("there", &d).unwrap(), "sub/a.txt:2: there");
        assert!(search("zzz", &d).unwrap().starts_with("no matches"));
        fs::write(format!("{d}/bin"), [0u8, 1, 2]).unwrap();
        assert!(read_file(&format!("{d}/bin")).is_err());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri cannot spawn processes")]
    fn commands() {
        let d = tmp("cmd");
        let no = AtomicBool::new(false);
        let out = run_command("echo hi; echo err >&2; exit 3", &d, &no, COMMAND_TIMEOUT).unwrap();
        assert_eq!(out, "exit code 3\nstdout:\nhi\nstderr:\nerr");
        let out = run_command("sleep 5", &d, &no, Duration::from_millis(100)).unwrap();
        assert_eq!(out, "command timed out");
        let yes = AtomicBool::new(true);
        assert_eq!(
            run_command("sleep 5", &d, &yes, COMMAND_TIMEOUT).unwrap(),
            "command cancelled"
        );
    }
}
