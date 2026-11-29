#![no_main]
use acme_core::acp::{self, Incoming};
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
    match acp::classify(s) {
        Incoming::Error { id, code, message } => {
            let mut out = S(String::new());
            acp::reply_error(&mut out, id, code, message).unwrap();
            assert!(acme_core::json::parse(&out.0).is_ok());
        }
        Incoming::NewSession { cwd, mcp_servers, .. } => {
            assert!(cwd.raw().starts_with('/'));
            for srv in acp::stdio_servers(mcp_servers) {
                let _ = (srv.args().count(), srv.env().count());
            }
        }
        Incoming::Prompt { prompt, .. } => {
            let mut out = S(String::new());
            acp::put_prompt_text(prompt, &mut out).unwrap();
        }
        Incoming::Response { result, .. } => {
            let _ = acp::parse_permission(result);
        }
        _ => {}
    }
});
