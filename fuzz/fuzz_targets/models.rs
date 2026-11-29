#![no_main]
use acme_core::models::{self, Choice, ModelId, Usage};
use acme_core::sink::Sink;
use libfuzzer_sys::fuzz_target;

struct S(String);
impl Sink for S {
    fn put(&mut self, s: &str) -> Result<(), acme_core::sink::Full> {
        self.0.push_str(s);
        Ok(())
    }
}

fuzz_target!(|s: &str| {
    for c in Choice::ALL {
        if let Ok(id) = models::pick(c, s, &[]) {
            assert!(models::find(s, id).is_some_and(|m| m.usable()));
        }
        assert!(models::pick(c, s, &[ModelId::Pcc]) != Ok(ModelId::Pcc));
    }
    for m in models::parse_models(s) {
        let mut out = S(String::new());
        m.put_description(&mut out).unwrap();
    }
    let u = Usage::parse(s);
    let mut out = S(String::new());
    let mut w = acme_core::json::Writer::new(&mut out);
    u.write(&mut w);
    w.finish().unwrap();
    assert_eq!(Usage::parse(&out.0), u);
    let _ = models::parse_error(s);
});
