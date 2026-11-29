#![no_main]
use acme_core::agents_md::{self, Source};
use acme_core::sink::Sink;
use libfuzzer_sys::fuzz_target;

struct S(String);
impl Sink for S {
    fn put(&mut self, s: &str) -> Result<(), acme_core::sink::Full> {
        self.0.push_str(s);
        Ok(())
    }
}

fuzz_target!(|input: (u16, &str, &str)| {
    let (budget, a, b) = input;
    let budget = usize::from(budget);
    let s = [Source { path: "/r/AGENTS.md", text: a }, Source { path: "/r/x/AGENTS.md", text: b }];
    let mut out = S(String::new());
    agents_md::compose(&s, budget, &mut out).unwrap();
    assert!(out.0.len() <= budget);
    let mut c = S(String::new());
    agents_md::clean(a, &mut c).unwrap();
    assert_eq!(c.0.trim(), c.0);
});
