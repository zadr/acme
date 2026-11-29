//! Terminal front end: interactive chat and one-shot prompts.

use crate::agent::{Agent, Approval, Events};
use crate::fm::{self, FmError};
use crate::text;
use acme_core::models::{self, Choice, ModelId};
use acme_core::policy::Mode;
use acme_core::tools::Kind;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::{Arc, Mutex};

pub struct Terminal {
    interactive: bool,
    color: bool,
    input: Mutex<()>,
}

impl Terminal {
    pub fn new() -> Terminal {
        Terminal {
            interactive: std::io::stdin().is_terminal(),
            color: std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
            input: Mutex::new(()),
        }
    }

    fn dim(&self, s: &str) -> String {
        if self.color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
}

impl Events for Terminal {
    fn tool_start(&self, _id: &str, _name: &str, title: &str, _kind: Kind, _args: &str) {
        eprintln!("{}", self.dim(&format!("• {title}")));
    }

    fn tool_end(&self, _id: &str, ok: bool, output: &str) {
        if !ok && !output.starts_with("The user denied") {
            let line = acme_core::text::prefix(acme_core::text::first_line(output), 160);
            eprintln!("{}", self.dim(&format!("  ✗ {line}")));
        }
    }

    fn ask(&self, _id: &str, _title: &str, _kind: Kind, reason: &str) -> Approval {
        if !self.interactive {
            eprintln!("{}", self.dim(&format!("  ✗ denied (no terminal to ask): {reason}")));
            return Approval::Reject;
        }
        let Ok(_g) = self.input.lock() else {
            return Approval::Reject;
        };
        eprint!("\nAllow: {reason}?\n  [y] yes  [a] always (this session)  [N] no > ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        if std::io::stdin().lock().read_line(&mut line).is_err() {
            return Approval::Reject;
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Approval::Once,
            "a" | "always" => Approval::Always,
            _ => Approval::Reject,
        }
    }
}

fn print_chunk(t: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(t.as_bytes());
    let _ = out.flush();
}

/// Answers one prompt. Returns the process exit code.
pub fn one_shot(agent: &Arc<Agent>, prompt: &str) -> i32 {
    let mut session = match agent.session(&agent.persona_name(), 0) {
        Ok((s, _)) => s,
        Err(e) => {
            eprintln!("acme: {e}");
            return 1;
        }
    };
    match agent.turn(&mut session, prompt, &mut print_chunk, &mut |m| eprintln!("acme: {m}")) {
        Ok(_) => {
            println!();
            if let Some(w) = agent.quota_warning(session.model()) {
                eprintln!("acme: {w}");
            }
            0
        }
        Err(e) => {
            eprintln!("\nacme: {e}");
            1
        }
    }
}

const REPL_HELP: &str = "Commands:
  /persona NAME   switch persona (starts a new conversation)
  /personas       list personas
  /tools          list tools the model can use
  /mode MODE      set permission mode: bypass | trusted | allowlist | ask
  /model MODEL    switch model: on-device | pcc | auto (starts a new conversation)
  /quota          show models, quota, and token usage
  /quota raise    ask Apple for a higher Private Cloud Compute limit, when offered
  /agents         show which AGENTS.md files are loaded
  /reset          start a new conversation
  /quit           exit (or press Ctrl-D)";

fn model_line(m: ModelId) -> String {
    let report = fm::models_report();
    match models::find(&report, m).and_then(|i| i.context_size) {
        Some(c) => format!("{} ({c} tokens)", m.name()),
        None => String::from(m.name()),
    }
}

/// Text report of every model, for `acme models` and `/quota`.
pub fn models_report(choice: Choice) -> String {
    let report = fm::models_report();
    let mut out = format!("Model setting: {}", choice.name());
    if let Ok(m) = models::pick(choice, &report, &[]) {
        out.push_str(&format!(" (uses {})", m.name()));
    }
    for m in models::parse_models(&report) {
        out.push_str("\n  ");
        out.push_str(&text(|o| m.put_description(o)));
    }
    out
}

pub fn repl(agent: &Arc<Agent>) -> i32 {
    let mut persona = agent.persona_name();
    let (mut session, mut tools) = match agent.session(&persona, 0) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("acme: {e}");
            return 1;
        }
    };
    eprintln!(
        "acme {} · {} · persona {persona} · permission {} · {} tools",
        acme_core::VERSION,
        model_line(session.model()),
        agent.mode().name(),
        tools.len(),
    );
    eprintln!("Type /help for commands. Press Ctrl-D to quit.");
    let stdin = std::io::stdin();
    loop {
        eprint!("\n> ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) | Err(_) => {
                eprintln!();
                return 0;
            }
            Ok(_) => {}
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(cmd) = line.strip_prefix('/') {
            let (name, arg) = cmd.split_once(' ').map_or((cmd, ""), |(a, b)| (a, b.trim()));
            let mut restart = false;
            match name {
                "help" => eprintln!("{REPL_HELP}"),
                "quit" | "exit" => return 0,
                "personas" => {
                    for p in &agent.personas {
                        eprintln!("  {:10} {}", p.name, p.description);
                    }
                }
                "persona" => match agent.set_persona(arg) {
                    Ok(()) => {
                        persona = arg.to_string();
                        restart = true;
                    }
                    Err(e) => eprintln!("{e}"),
                },
                "tools" => eprintln!(
                    "{}",
                    if tools.is_empty() {
                        String::from("(no tools)")
                    } else {
                        tools.join(", ")
                    }
                ),
                "mode" => match Mode::parse(arg) {
                    Some(m) => {
                        agent.set_mode(m);
                        eprintln!("permission mode is now {}", m.name());
                    }
                    None => eprintln!("use one of: bypass, trusted, allowlist, ask"),
                },
                "model" => match Choice::parse(arg) {
                    Some(c) => {
                        agent.set_model(c);
                        restart = true;
                    }
                    None => eprintln!("use one of: on-device, pcc, auto"),
                },
                "quota" if arg == "raise" => {
                    if fm::request_quota_increase() {
                        eprintln!("Opened Apple's request for a higher limit.");
                    } else {
                        eprintln!("Apple does not offer a higher limit right now.");
                    }
                }
                "quota" | "usage" => {
                    eprintln!("{}", models_report(agent.model_choice()));
                    let usage = session.usage();
                    eprintln!(
                        "This conversation ({}): {}",
                        session.model().name(),
                        text(|o| usage.put_description(o))
                    );
                }
                "agents" => {
                    let (_, files) = agent.agents_md(&agent.cwd, agent.agents_md_budget(session.model()));
                    if files.is_empty() {
                        eprintln!("No AGENTS.md files found.");
                    }
                    for f in files {
                        eprintln!("  {f}");
                    }
                }
                "reset" => restart = true,
                _ => eprintln!("unknown command /{name}. Type /help."),
            }
            if restart {
                match agent.session(&persona, 0) {
                    Ok((s, t)) => {
                        session = s;
                        tools = t;
                        eprintln!(
                            "New conversation · {} · persona {persona}.",
                            model_line(session.model())
                        );
                    }
                    Err(e) => eprintln!("acme: {e}"),
                }
            }
            continue;
        }
        agent.reset_cancel();
        match agent.turn(&mut session, line, &mut print_chunk, &mut |m| eprintln!("\nacme: {m}")) {
            Ok(_) => {
                println!();
                if let Some(w) = agent.quota_warning(session.model()) {
                    eprintln!("acme: {w}");
                }
            }
            Err(FmError::ContextFull) => {
                eprintln!(
                    "\nThe conversation is too long for the model's context. Starting a new one; please ask again."
                );
                if let Ok((s, _)) = agent.session(&persona, 0) {
                    session = s;
                }
            }
            Err(e) => eprintln!("\nacme: {e}"),
        }
    }
}
