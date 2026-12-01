#![no_main]
//! An integer id written in a response is read back unchanged.
//! (Kani proves the text of `put_i64(v)` reads back as `v`, and that `ok`
//! writes the id text as given; this checks the reader finds that id.)
use acme_core::rpc::{self, Kind};
use acme_core::sink::{self, Buf};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|id: i64| {
    let mut idb = Buf::<24>::new();
    sink::put_i64(&mut idb, id).unwrap();
    let mut out = Buf::<64>::new();
    rpc::ok(&mut out, idb.as_str(), |w| {
        w.null();
    })
    .unwrap();
    let m = rpc::parse_bytes(out.as_bytes()).unwrap();
    assert_eq!(m.kind, Kind::Response);
    assert_eq!(m.int_id(), Some(id));
});
