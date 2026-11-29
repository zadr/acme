#![no_main]
use acme_core::config::{self, Base};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: (u8, &str)| {
    let (m, text) = input;
    if let Ok(project) = config::parse(text) {
        let mode = acme_core::policy::Mode::ALL[usize::from(m % 4)];
        let base = Base { permission: Some(mode), ..Base::default() };
        let (out, ignored) = config::apply_project(base, &project);
        let after = out.permission.unwrap();
        assert!(config::strictness(after) >= config::strictness(mode));
        // The project never chooses Private Cloud Compute or auto.
        assert!(matches!(out.model, None | Some(acme_core::models::Choice::Fixed(acme_core::models::ModelId::OnDevice))));
        assert_eq!(ignored.trusted, project.trusted().next().is_some());
        let _ = project.mcp_servers().count();
    }
});
