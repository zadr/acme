//! `acme mcp`: serves the built-in tools as an MCP server on stdin/stdout.

use crate::StringSink;
use crate::agent::{Agent, Approval, Events, ToolEntry};
use acme_core::json::{Val, Writer};
use acme_core::mcp::{self, ToolHost};
use acme_core::models::ModelId;
use acme_core::sink::Sink;
use acme_core::tools::{Kind, Shape};
use std::io::{BufRead, Write};
use std::sync::Arc;

/// Logs to stderr. There is no person to ask, so "ask" means "no".
pub struct Headless;

impl Events for Headless {
    fn tool_start(&self, _: &str, _: &str, title: &str, _: Kind, _: &str) {
        eprintln!("acme: {title}");
    }

    fn tool_end(&self, _: &str, _: bool, _: &str) {}

    fn ask(&self, _: &str, _: &str, _: Kind, reason: &str) -> Approval {
        eprintln!("acme: denied (needs approval, none possible over MCP): {reason}");
        Approval::Reject
    }
}

struct Host {
    agent: Arc<Agent>,
    entries: Vec<ToolEntry>,
    personas: Vec<String>,
}

impl ToolHost for Host {
    fn write_tools(&self, w: &mut Writer<'_>) {
        w.arr();
        for e in &self.entries {
            if let Some(def) = e.builtin_def() {
                def.write(w, Shape::Mcp, &mut self.personas.iter().map(String::as_str));
            }
        }
        w.end_arr();
    }

    fn has_tool(&self, name: &str) -> bool {
        self.entries.iter().any(|e| e.name == name)
    }

    fn call(&mut self, name: &str, args: Option<Val<'_>>, text: &mut dyn Sink) -> bool {
        self.agent.reset_cancel();
        let args = args.map_or("{}", |a| a.raw());
        // Built-in tools served over MCP do not use a model; the model only
        // matters for the AGENTS.md budget of `load_agents_md`.
        match self.agent.handle(&self.entries, name, args, 0, "", ModelId::OnDevice) {
            Ok(out) => {
                let _ = acme_core::prompt::put_tool_output(&out, acme_core::prompt::MCP_TOOL_OUTPUT, text);
                true
            }
            Err(e) => {
                let _ = text.put(&e);
                false
            }
        }
    }
}

pub fn run(agent: Arc<Agent>) -> i32 {
    let Some(persona) = agent.find_persona(&agent.persona_name()).cloned() else {
        return 1;
    };
    // Only built-in tools: acme does not re-export other MCP servers.
    let entries = agent.tool_entries(&persona, 0, false);
    let personas = agent.personas.iter().map(|p| p.name.clone()).collect();
    let mut host = Host {
        agent,
        entries,
        personas,
    };
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let mut reply = StringSink::default();
        if matches!(mcp::serve_line(&mut host, &line, &mut reply), Ok(true)) {
            let r = &reply.0;
            if stdout
                .write_all(r.as_bytes())
                .and_then(|_| stdout.write_all(b"\n"))
                .and_then(|_| stdout.flush())
                .is_err()
            {
                break;
            }
        }
    }
    0
}
