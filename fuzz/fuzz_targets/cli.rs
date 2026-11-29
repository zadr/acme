#![no_main]
use acme_core::cli;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|args: Vec<String>| {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut flags = 0usize;
    let _ = cli::parse(&refs, |_| flags += 1);
    let _ = cli::words(&refs).count();
});
