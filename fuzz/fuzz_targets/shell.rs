#![no_main]
use acme_core::shell;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|s: &str| {
    let mut n = 0usize;
    let sum = shell::analyze(s, |p| {
        assert!(!p.contains('/'));
        n += 1;
    });
    assert_eq!(sum.programs, n);
    // A small word buffer only adds `complex`, never hides a program it could read.
    let mut small = 0usize;
    let s2 = shell::analyze_bytes::<8>(s.as_bytes(), &mut |_| small += 1);
    assert!(small <= n);
    if !s2.complex {
        assert_eq!(small, n);
    }
});
