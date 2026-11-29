#![no_main]
use acme_core::rpc::{self, Kind};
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
    match rpc::parse(s) {
        Ok(m) => {
            // A response that echoes a request id parses back with the same id.
            if m.kind == Kind::Request {
                let id = m.id.unwrap().raw();
                let mut out = S(String::new());
                rpc::ok(&mut out, id, |w| {
                    w.null();
                })
                .unwrap();
                let r = rpc::parse(&out.0).unwrap();
                assert_eq!(r.kind, Kind::Response);
                assert_eq!(r.id.unwrap().raw(), id);
            }
        }
        Err(bad) => {
            let mut out = S(String::new());
            rpc::reply_bad(&mut out, &bad).unwrap();
            assert!(rpc::parse(&out.0).is_ok());
        }
    }
});
