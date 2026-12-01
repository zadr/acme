#![no_main]
//! acme-core's shell reader works on bytes so Kani can verify it. This target
//! checks it finds the same programs as the earlier char-based reader.
//! The one intended difference: words split only on ASCII whitespace (as
//! `/bin/sh` does), so inputs with other Unicode whitespace are skipped.
use acme_core::shell;
use libfuzzer_sys::fuzz_target;

#[path = "shell_reference.rs"]
mod reference;

fuzz_target!(|s: &str| {
    if s.chars().any(|c| c.is_whitespace() && !c.is_ascii()) {
        return;
    }
    let mut a = Vec::new();
    let sa = shell::analyze(s, |p| a.push(p.to_string()));
    let mut b = Vec::new();
    let sb = reference::analyze(s, |p| b.push(p.to_string()));
    assert_eq!(a, b);
    assert_eq!(sa.complex, sb.complex);
    assert_eq!(sa.programs, sb.programs);
});
