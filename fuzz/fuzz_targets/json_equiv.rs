#![no_main]
//! acme-core's JSON validator is one loop with an explicit stack so Kani can
//! verify it. This target checks it gives the same result (value kind and
//! range, or error kind and offset) as the earlier recursive validator.
use acme_core::json;
use libfuzzer_sys::fuzz_target;

#[path = "json_reference.rs"]
mod reference;

fn kind_name(k: json::Kind) -> &'static str {
    match k {
        json::Kind::Null => "null",
        json::Kind::Bool => "bool",
        json::Kind::Number => "number",
        json::Kind::String => "string",
        json::Kind::Array => "array",
        json::Kind::Object => "object",
    }
}

fn ref_kind_name(k: reference::Kind) -> &'static str {
    match k {
        reference::Kind::Null => "null",
        reference::Kind::Bool => "bool",
        reference::Kind::Number => "number",
        reference::Kind::String => "string",
        reference::Kind::Array => "array",
        reference::Kind::Object => "object",
    }
}

fuzz_target!(|data: &[u8]| {
    let ours = json::parse_bytes(data);
    let theirs = reference::validate(data);
    match (ours, theirs) {
        (Ok(v), Ok((k, start, end))) => {
            assert_eq!(kind_name(v.kind()), ref_kind_name(k));
            assert_eq!(v.raw_bytes(), &data[start..end]);
            // Items and members end where the earlier value skipper says.
            let base = data.as_ptr() as usize;
            let check = |raw: &[u8]| {
                let at = raw.as_ptr() as usize - base;
                assert_eq!(at + raw.len(), reference::skip_value(data, at), "input {data:?}");
            };
            for item in v.items() {
                check(item.raw_bytes());
            }
            for (_, m) in v.members() {
                check(m.raw_bytes());
            }
        }
        (Err(a), Err(b)) => {
            assert_eq!(format!("{:?}", a.kind), format!("{:?}", b.kind), "input {data:?}");
            assert_eq!(a.offset, b.offset, "input {data:?}");
        }
        (a, b) => panic!("different results for {data:?}: {:?} vs {:?}", a.map(|v| v.raw_bytes().to_vec()), b),
    }
});
