//! `acme`: a small coding agent CLI on Apple Foundation Models.
//!
//! All decisions (parsing, policy, protocols) live in `acme-core`, which is
//! `no_std`, allocation-free, and has no `unsafe`. This binary does the I/O:
//! terminal, files, processes, the Swift bridge, and the ACP and MCP
//! transports. It owns all data and passes borrowed views to the core.

mod acp_server;
mod agent;
mod chat;
mod exec;
mod fm;
mod mcp_client;
mod mcp_server;

use acme_core::cli::{self, Command, Flag, Prompt};
use acme_core::sink::{Full, Sink};
use std::sync::Arc;

/// A growable sink: output from the core has no size limit.
#[derive(Default)]
pub struct StringSink(pub String);

impl Sink for StringSink {
    fn put(&mut self, s: &str) -> Result<(), Full> {
        self.0.push_str(s);
        Ok(())
    }
}

/// Collects what `f` writes. A `StringSink` never reports `Full`.
pub fn text(f: impl FnOnce(&mut dyn Sink) -> Result<(), Full>) -> String {
    let mut s = StringSink::default();
    let _ = f(&mut s);
    s.0
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut flags = agent::Flags::default();
    let opts = match cli::parse(&arg_refs, |f| match f {
        Flag::Trust(v) => flags.trust.push(v.to_string()),
        Flag::Allow(v) => flags.allow.push(v.to_string()),
        Flag::Deny(v) => flags.deny.push(v.to_string()),
        Flag::Disable(v) => flags.disable.push(v.to_string()),
        Flag::Mcp { name, argv } => {
            let mut it = argv.split_whitespace().map(str::to_string);
            let command = it.next().unwrap_or_default();
            flags.mcp.push(mcp_client::ServerSpec {
                name: name.to_string(),
                command,
                args: it.collect(),
                env: Vec::new(),
            });
        }
    }) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("acme: {}", text(|o| e.put_description(o)));
            return 2;
        }
    };
    let cwd = match opts.cwd.map_or_else(std::env::current_dir, std::fs::canonicalize) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            eprintln!("acme: bad working folder: {e}");
            return 2;
        }
    };
    match opts.command {
        Command::Help => {
            print!("{}", cli::HELP);
            return 0;
        }
        Command::Version => {
            println!("acme {}", acme_core::VERSION);
            return 0;
        }
        Command::Acp => return acp_server::run(&opts, &flags),
        _ => {}
    }
    let settings = match agent::load_settings(&opts, &flags, &cwd) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("acme: {e}");
            return 2;
        }
    };
    if let Command::Models = opts.command {
        if opts.json {
            let report = fm::models_report();
            println!(
                "{}",
                text(|o| {
                    let mut w = acme_core::json::Writer::new(o);
                    w.arr();
                    for m in acme_core::models::parse_models(&report) {
                        m.write(&mut w);
                    }
                    w.end_arr();
                    w.finish()
                })
            );
        } else {
            println!("{}", chat::models_report(settings.model));
        }
        return 0;
    }
    if matches!(opts.command, Command::Chat { .. }) {
        let report = fm::models_report();
        if let Err(e) = acme_core::models::pick(settings.model, &report, &[]) {
            eprintln!("acme: {}", text(|o| e.put_description(&report, o)));
            let a = fm::availability();
            if a != fm::Availability::Available {
                eprintln!("acme: {}", a.explain());
            }
            return 3;
        }
    }
    let events: Arc<dyn agent::Events> = match opts.command {
        Command::Mcp => Arc::new(mcp_server::Headless),
        _ => Arc::new(chat::Terminal::new()),
    };
    let start_mcp = matches!(opts.command, Command::Chat { .. } | Command::Tools | Command::Doctor);
    let settings = if start_mcp {
        settings
    } else {
        agent::Settings {
            mcp_servers: Vec::new(),
            ..settings
        }
    };
    let (agent, warnings) = agent::Agent::new(settings, &cwd, &[], events);
    for w in &warnings {
        eprintln!("acme: warning: {w}");
    }
    match opts.command {
        Command::Chat {
            prompt: Some(Prompt::Text(p)),
        } => chat::one_shot(&agent, p),
        Command::Chat {
            prompt: Some(Prompt::Words),
        } => {
            let words: Vec<&str> = cli::words(&arg_refs).collect();
            chat::one_shot(&agent, &words.join(" "))
        }
        Command::Chat { prompt: None } => chat::repl(&agent),
        Command::Mcp => mcp_server::run(agent),
        Command::Personas => {
            for p in &agent.personas {
                let tools = text(|o| p.view().tools.put_description(o));
                println!("{:10} {} [{tools}]", p.name, p.description);
            }
            0
        }
        Command::Tools => {
            let Some(p) = agent.find_persona(&agent.persona_name()).cloned() else {
                return 1;
            };
            for e in agent.tool_entries(&p, 0, true) {
                println!("{:24} {}", e.name, e.description);
            }
            0
        }
        Command::Doctor => doctor(&agent),
        Command::Help | Command::Version | Command::Acp | Command::Models => 0,
    }
}

fn doctor(agent: &Arc<agent::Agent>) -> i32 {
    println!("on-device:    {}", fm::availability().explain());
    let report = fm::models_report();
    for m in acme_core::models::parse_models(&report) {
        println!("model:        {}", text(|o| m.put_description(o)));
    }
    let picked = agent.pick_model();
    match &picked {
        Ok(m) => println!("will use:     {} (setting: {})", m.name(), agent.model_choice().name()),
        Err(e) => println!("will use:     none ({e})"),
    }
    println!("folder:       {}", agent.cwd);
    println!("project root: {}", agent.root);
    println!("config dir:   {}", agent::config_dir());
    println!("permission:   {}", agent.mode().name());
    let budget = agent.agents_md_budget(picked.unwrap_or(acme_core::models::ModelId::OnDevice));
    let (_, files) = agent.agents_md(&agent.cwd, budget);
    println!(
        "AGENTS.md:    {} (budget {budget} bytes)",
        if files.is_empty() {
            String::from("none")
        } else {
            files.join(", ")
        }
    );
    for c in &agent.mcp {
        println!("MCP server:   {} ({} tools)", c.name, c.tools.len());
    }
    if agent.pick_model().is_ok() { 0 } else { 3 }
}
