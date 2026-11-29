#![no_main]
use acme_core::policy::{Action, Decision, Mode, Policy};
use acme_core::shell;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: (u8, &str, &str)| {
    let (m, cmd, deny) = input;
    let mode = Mode::ALL[usize::from(m % 4)];
    let denied = !deny.is_empty() && !deny.ends_with('*');
    let deny_list: &[&str] = if denied { &[deny] } else { &[] };
    let p = Policy { mode, trusted: &["/w"], allow: &["*"], deny: deny_list };
    let d = p.check(&Action::Run { command: cmd, cwd: "/w" });
    let mut has_denied = false;
    let sum = shell::analyze(cmd, |x| has_denied |= denied && x == deny);
    // A program on the deny list is never allowed, whatever else is true.
    if has_denied {
        assert!(matches!(d, Decision::Deny(_)));
    }
    // Outside bypass, unreadable syntax is never auto-allowed.
    if mode != Mode::Bypass && sum.complex {
        assert!(d != Decision::Allow);
    }
});
