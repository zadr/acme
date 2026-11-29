#![no_main]
use acme_core::json::{self, Kind, Val, Writer};
use acme_core::sink::Sink;
use libfuzzer_sys::fuzz_target;

struct S(String);
impl Sink for S {
    fn put(&mut self, s: &str) -> Result<(), acme_core::sink::Full> {
        self.0.push_str(s);
        Ok(())
    }
}

/// Writes a value back out through the writer, re-encoding strings.
fn rewrite(v: Val<'_>, w: &mut Writer<'_>) {
    match v.kind() {
        Kind::Object => {
            w.obj();
            for (k, x) in v.members() {
                w.key(&{
                    let mut s = S(String::new());
                    k.decode_into(&mut s).unwrap();
                    s.0
                });
                rewrite(x, w);
            }
            w.end_obj();
        }
        Kind::Array => {
            w.arr();
            for x in v.items() {
                rewrite(x, w);
            }
            w.end_arr();
        }
        Kind::String => {
            let mut s = S(String::new());
            v.as_str().unwrap().decode_into(&mut s).unwrap();
            w.str(&s.0);
        }
        _ => {
            w.raw(v.raw());
        }
    }
}

/// Same structure and same decoded strings.
fn same(a: Val<'_>, b: Val<'_>) -> bool {
    if a.kind() != b.kind() {
        return false;
    }
    match a.kind() {
        Kind::Object => a.members().zip(b.members()).all(|((ka, va), (kb, vb))| ka.chars().eq(kb.chars()) && same(va, vb))
            && a.members().count() == b.members().count(),
        Kind::Array => a.items().zip(b.items()).all(|(x, y)| same(x, y)) && a.items().count() == b.items().count(),
        Kind::String => a.as_str().unwrap().chars().eq(b.as_str().unwrap().chars()),
        _ => a.raw() == b.raw(),
    }
}

fuzz_target!(|s: &str| {
    if let Ok(v) = json::parse(s) {
        let mut out = S(String::new());
        let mut w = Writer::new(&mut out);
        rewrite(v, &mut w);
        w.finish().unwrap();
        let again = json::parse(&out.0).expect("own output must parse");
        assert!(same(v, again));
    }
});
