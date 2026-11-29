#![no_main]
use acme_core::json::{self, Val, Writer};
use acme_core::mcp::{self, ToolHost};
use acme_core::sink::Sink;
use acme_core::tools::{self, Shape};
use libfuzzer_sys::fuzz_target;

struct S(String);
impl Sink for S {
    fn put(&mut self, s: &str) -> Result<(), acme_core::sink::Full> {
        self.0.push_str(s);
        Ok(())
    }
}

struct Host;
impl ToolHost for Host {
    fn write_tools(&self, w: &mut Writer<'_>) {
        w.arr();
        for d in tools::BUILTIN {
            d.write(w, Shape::Mcp, &mut ["default"].into_iter());
        }
        w.end_arr();
    }
    fn has_tool(&self, name: &str) -> bool {
        tools::def(name).is_some()
    }
    fn call(&mut self, name: &str, args: Option<Val<'_>>, text: &mut dyn Sink) -> bool {
        match tools::parse_call(name, args) {
            Ok(c) => c.put_title(text).is_ok(),
            Err(e) => {
                let _ = e.put_description(text);
                false
            }
        }
    }
}

fuzz_target!(|s: &str| {
    let mut out = S(String::new());
    if mcp::serve_line(&mut Host, s, &mut out).unwrap() {
        assert!(json::parse(&out.0).is_ok(), "{}", out.0);
    }
    if let Ok(v) = json::parse(s) {
        let _ = mcp::tools(v).count();
        let mut t = S(String::new());
        mcp::put_result_text(v, &mut t).unwrap();
        let _ = mcp::check_initialize(v);
        let _ = mcp::next_cursor(v);
    }
});
