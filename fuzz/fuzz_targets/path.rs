#![no_main]
use acme_core::path::{self, MAX_PATH};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: (&str, &str)| {
    let (base, p) = input;
    let Ok(n) = path::normalize::<MAX_PATH>(base, p) else { return };
    let n = n.as_str();
    assert!(n.starts_with('/'));
    assert!(!n.contains("//"));
    assert!(!n.split('/').any(|s| s == ".." || s == "."));
    assert_eq!(path::normalize::<MAX_PATH>("/", n).unwrap().as_str(), n);
    assert!(path::is_within(n, n));
    let _ = path::chain(base, p, |_| {});
});
