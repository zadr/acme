#![no_main]
use acme_core::persona;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|s: &str| {
    if let Ok(p) = persona::parse(s, "fallback") {
        assert!(!p.instructions.is_empty());
        assert!(persona::valid_name(p.name));
        let _ = p.tools.names().count();
    }
});
