#![no_main]
//! acme-core's path functions read segments backwards into a fixed buffer so
//! Kani can verify them. This target checks they match the original
//! allocating `split`/`rfind`/`strip_prefix` code.
use acme_core::path;
use libfuzzer_sys::fuzz_target;

fn ref_normalize(base: &str, p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let start = if p.starts_with('/') { "" } else { base };
    for seg in start.split('/').chain(p.split('/')) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let mut out = String::new();
    for s in &parts {
        out.push('/');
        out.push_str(s);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

fn ref_is_within(root: &str, path: &str) -> bool {
    let root = ref_normalize("/", root);
    let path = ref_normalize("/", path);
    if root == "/" {
        return true;
    }
    match path.strip_prefix(root.as_str()) {
        Some("") => true,
        Some(rest) => rest.starts_with('/'),
        None => false,
    }
}

fn ref_parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(i) => path.get(..i).unwrap_or("/"),
    }
}

fuzz_target!(|input: (&str, &str)| {
    let (a, b) = input;
    if let Ok(n) = path::normalize::<{ path::MAX_PATH }>(a, b) {
        assert_eq!(n.as_str(), ref_normalize(a, b));
    } else {
        assert!(ref_normalize(a, b).len() > path::MAX_PATH);
    }
    if ref_normalize("/", a).len() <= path::MAX_PATH && ref_normalize("/", b).len() <= path::MAX_PATH {
        assert_eq!(path::is_within(a, b), ref_is_within(a, b));
    }
    assert_eq!(path::parent(a), ref_parent(a));
    assert_eq!(path::parent(b), ref_parent(b));
});
