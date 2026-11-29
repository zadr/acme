//! ACP front end: acme as an agent for editors (stdin/stdout, one JSON-RPC message per line).
//!
//! Each line is read once into a `String` (the input edge) and classified in
//! place by `acme_core::acp`. Values a background thread needs are copied out.

use crate::agent::{self, Agent, Approval, Events, Flags};
use crate::fm::{self, FmError};
use crate::mcp_client::ServerSpec;
use crate::text;
use acme_core::acp::{self, ConfigState, Incoming, Permission, StopReason};
use acme_core::cli::Options;
use acme_core::json::{self, JStr, Writer};
use acme_core::models::{self, Choice};
use acme_core::policy::Mode;
use acme_core::rpc;
use acme_core::tools::Kind;
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Out {
    stdout: Mutex<std::io::Stdout>,
    next_id: AtomicI64,
    /// Permission requests waiting for an answer: id -> the whole response line.
    pending: Mutex<HashMap<i64, Sender<String>>>,
}

impl Out {
    fn send(&self, line: &str) {
        if let Ok(mut o) = self.stdout.lock() {
            let _ = o.write_all(line.as_bytes());
            let _ = o.write_all(b"\n");
            let _ = o.flush();
        }
    }
}

fn decoded(s: JStr<'_>) -> String {
    text(|o| s.decode_into(o))
}

fn result(id_raw: &str, f: impl FnOnce(&mut Writer<'_>)) -> String {
    text(|o| rpc::ok(o, id_raw, f))
}

fn empty_result(id_raw: &str) -> String {
    result(id_raw, |w| {
        w.obj().end_obj();
    })
}

fn error(id_raw: Option<&str>, code: i64, message: &str) -> String {
    text(|o| rpc::err(o, id_raw, code, message))
}

struct AcpEvents {
    out: Arc<Out>,
    session_id: String,
    cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl Events for AcpEvents {
    fn tool_start(&self, id: &str, name: &str, title: &str, kind: Kind, args_json: &str) {
        let raw = json::parse(args_json).ok().map(|_| args_json);
        self.out.send(&text(|o| {
            acp::tool_call(o, &self.session_id, id, name, title, kind, raw)
        }));
    }

    fn tool_running(&self, id: &str) {
        self.out.send(&text(|o| {
            acp::tool_update(o, &self.session_id, id, acp::Status::InProgress, None)
        }));
    }

    fn tool_end(&self, id: &str, ok: bool, output: &str) {
        let status = if ok {
            acp::Status::Completed
        } else {
            acp::Status::Failed
        };
        let shown = acme_core::text::prefix(output, 8 * 1024);
        self.out.send(&text(|o| {
            acp::tool_update(o, &self.session_id, id, status, Some(shown))
        }));
    }

    fn ask(&self, id: &str, title: &str, kind: Kind, _reason: &str) -> Approval {
        let req = self.out.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        if let Ok(mut p) = self.out.pending.lock() {
            p.insert(req, tx);
        }
        self.out.send(&text(|o| {
            acp::permission_request(o, req, &self.session_id, id, title, kind)
        }));
        let cancel = self.cancel.lock().ok().and_then(|c| c.clone());
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(line) => {
                    let m = rpc::parse(&line).ok();
                    return match acp::parse_permission(m.and_then(|m| m.result)) {
                        Permission::AllowOnce => Approval::Once,
                        Permission::AllowAlways => Approval::Always,
                        Permission::Reject => Approval::Reject,
                        Permission::Cancelled => Approval::Cancelled,
                    };
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Approval::Reject,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // The client must answer `cancelled` after session/cancel; this is a fallback.
                    if cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
                        if let Ok(mut p) = self.out.pending.lock() {
                            p.remove(&req);
                        }
                        return Approval::Cancelled;
                    }
                }
            }
        }
    }
}

struct Session {
    id: String,
    agent: Arc<Agent>,
    fm: Mutex<Option<fm::Session>>,
    busy: AtomicBool,
}

impl Session {
    fn model(&self) -> Result<fm::Session, String> {
        let mut slot = self.fm.lock().map_err(|_| "lock poisoned")?;
        if let Some(s) = slot.as_ref() {
            return Ok(s.clone());
        }
        let (s, _) = self.agent.session(&self.agent.persona_name(), 0)?;
        *slot = Some(s.clone());
        Ok(s)
    }

    fn reset(&self) {
        if let Ok(mut slot) = self.fm.lock() {
            *slot = None;
        }
    }

    /// Calls `f` with the full config state.
    fn with_config<T>(&self, f: impl FnOnce(&ConfigState<'_>) -> T) -> T {
        let report = fm::models_report();
        let persona = self.agent.persona_name();
        let personas: Vec<(&str, &str)> = self
            .agent
            .personas
            .iter()
            .map(|p| (p.name.as_str(), p.description.as_str()))
            .collect();
        f(&ConfigState {
            mode: self.agent.mode(),
            model: self.agent.model_choice(),
            models_report: &report,
            persona: &persona,
            personas: &personas,
        })
    }

    fn config_update(&self) -> String {
        self.with_config(|c| text(|o| acp::config_update(o, &self.id, c)))
    }

    /// Applies one config change. Changing model or persona starts a new conversation.
    fn set_config(&self, config_id: &str, value: &str) -> Result<(), String> {
        match config_id {
            "mode" => self
                .agent
                .set_mode(Mode::parse(value).ok_or_else(|| format!("unknown mode `{value}`"))?),
            "model" => {
                self.agent
                    .set_model(Choice::parse(value).ok_or_else(|| format!("unknown model `{value}`"))?);
                self.reset();
            }
            "persona" => {
                self.agent.set_persona(value)?;
                self.reset();
            }
            other => return Err(format!("unknown config option `{other}`")),
        }
        Ok(())
    }
}

struct Server {
    out: Arc<Out>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    counter: AtomicU64,
    /// The client can show `notice` updates.
    notices: AtomicBool,
}

impl Server {
    fn get(&self, sid: JStr<'_>) -> Option<Arc<Session>> {
        let sid = decoded(sid);
        self.sessions.lock().ok().and_then(|m| m.get(&sid).cloned())
    }

    /// A user-facing note: a notice when the client supports it, else agent text.
    fn note(&self, sid: &str, msg_id: &str, severity: &str, title: &str, detail: &str) {
        if self.notices.load(Ordering::SeqCst) {
            self.out.send(&text(|o| acp::notice(o, sid, severity, title, detail)));
        } else {
            self.out.send(&text(|o| {
                acp::agent_text(o, sid, msg_id, &format!("\n\n({title}: {detail})"))
            }));
        }
    }
}

fn server_specs(list: Option<json::Val<'_>>) -> Vec<ServerSpec> {
    acp::stdio_servers(list)
        .filter_map(|s| {
            let mut name = decoded(s.name);
            name.retain(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if name.is_empty() || name.len() > 32 {
                return None;
            }
            Some(ServerSpec {
                name,
                command: decoded(s.command),
                args: s.args().map(decoded).collect(),
                env: s.env().map(|(k, v)| (decoded(k), decoded(v))).collect(),
            })
        })
        .collect()
}

pub fn run(opts: &Options<'_>, flags: &Flags) -> i32 {
    let out = Arc::new(Out {
        stdout: Mutex::new(std::io::stdout()),
        next_id: AtomicI64::new(1),
        pending: Mutex::new(HashMap::new()),
    });
    let server = Arc::new(Server {
        out: out.clone(),
        sessions: Mutex::new(HashMap::new()),
        counter: AtomicU64::new(1),
        notices: AtomicBool::new(false),
    });
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        match acp::classify(&line) {
            Incoming::Error { id, code, message } => out.send(&error(id.map(|i| i.raw()), code, message)),
            Incoming::Ignored => {}
            Incoming::Initialize { id, notices } => {
                server.notices.store(notices, Ordering::SeqCst);
                out.send(&result(id.raw(), acp::write_initialize_result));
            }
            Incoming::Response { id, .. } => {
                if let Some(i) = id.as_i64()
                    && let Some(tx) = out.pending.lock().ok().and_then(|mut p| p.remove(&i))
                {
                    let _ = tx.send(line.clone());
                }
            }
            Incoming::NewSession { id, cwd, mcp_servers } => {
                let sid = format!(
                    "acme_{}_{}",
                    std::process::id(),
                    server.counter.fetch_add(1, Ordering::SeqCst)
                );
                let cwd = decoded(cwd);
                let cwd = std::fs::canonicalize(&cwd)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or(cwd);
                let settings = match agent::load_settings(opts, flags, &cwd) {
                    Ok(s) => s,
                    Err(e) => {
                        out.send(&error(Some(id.raw()), rpc::INTERNAL_ERROR, &e));
                        continue;
                    }
                };
                let events = Arc::new(AcpEvents {
                    out: out.clone(),
                    session_id: sid.clone(),
                    cancel: Mutex::new(None),
                });
                let (agent, warnings) = Agent::new(settings, &cwd, &server_specs(mcp_servers), events.clone());
                if let Ok(mut c) = events.cancel.lock() {
                    *c = Some(agent.cancel.clone());
                }
                for w in &warnings {
                    eprintln!("acme: {w}");
                }
                let s = Arc::new(Session {
                    id: sid.clone(),
                    agent,
                    fm: Mutex::new(None),
                    busy: AtomicBool::new(false),
                });
                let reply = s.with_config(|c| result(id.raw(), |w| acp::write_new_session_result(w, &sid, c)));
                let names: Vec<&str> = s.agent.personas.iter().map(|p| p.name.as_str()).collect();
                let commands = text(|o| acp::available_commands(o, &sid, &names));
                if let Ok(mut m) = server.sessions.lock() {
                    m.insert(sid.clone(), s.clone());
                }
                out.send(&reply);
                out.send(&commands);
            }
            Incoming::Prompt { id, session_id, prompt } => {
                let Some(s) = server.get(session_id) else {
                    out.send(&error(Some(id.raw()), rpc::INVALID_PARAMS, "unknown sessionId"));
                    continue;
                };
                if s.busy.swap(true, Ordering::SeqCst) {
                    out.send(&error(
                        Some(id.raw()),
                        rpc::INVALID_REQUEST,
                        "a prompt is already running in this session",
                    ));
                    continue;
                }
                let id_raw = id.raw().to_string();
                let prompt_text = text(|o| acp::put_prompt_text(prompt, o));
                let server = server.clone();
                let msg_id = format!("msg_{}", server.counter.fetch_add(1, Ordering::SeqCst));
                std::thread::spawn(move || {
                    let reply = prompt_turn(&server, &s, &msg_id, &prompt_text);
                    s.busy.store(false, Ordering::SeqCst);
                    server.out.send(&match reply {
                        Ok(stop) => result(&id_raw, |w| acp::write_prompt_result(w, stop)),
                        Err(e) => error(Some(&id_raw), rpc::INTERNAL_ERROR, &e),
                    });
                });
            }
            Incoming::Cancel { session_id } => {
                if let Some(s) = server.get(session_id) {
                    s.agent.cancel_all();
                }
            }
            Incoming::SetMode { id, session_id, mode } => match server.get(session_id) {
                Some(s) => {
                    s.agent.set_mode(mode);
                    out.send(&empty_result(id.raw()));
                    out.send(&text(|o| acp::current_mode(o, &s.id, mode)));
                    out.send(&s.config_update());
                }
                None => out.send(&error(Some(id.raw()), rpc::INVALID_PARAMS, "unknown sessionId")),
            },
            Incoming::SetConfig {
                id,
                session_id,
                config_id,
                value,
            } => match server.get(session_id) {
                Some(s) => match s.set_config(&decoded(config_id), &decoded(value)) {
                    Ok(()) => {
                        out.send(&s.with_config(|c| result(id.raw(), |w| acp::write_config_result(w, c))));
                        if config_id.is("mode") {
                            out.send(&text(|o| acp::current_mode(o, &s.id, s.agent.mode())));
                        }
                    }
                    Err(e) => out.send(&error(Some(id.raw()), rpc::INVALID_PARAMS, &e)),
                },
                None => out.send(&error(Some(id.raw()), rpc::INVALID_PARAMS, "unknown sessionId")),
            },
            Incoming::Close { id, session_id } => {
                let sid = decoded(session_id);
                if let Some(s) = server.sessions.lock().ok().and_then(|mut m| m.remove(&sid)) {
                    s.agent.cancel_all();
                }
                out.send(&empty_result(id.raw()));
            }
        }
    }
    0
}

/// Sends context use and quota, and warns when quota runs low.
fn report_usage(server: &Server, s: &Session, model: &fm::Session, msg_id: &str) {
    let report = fm::models_report();
    let Some(info) = models::find(&report, model.model()) else {
        return;
    };
    let usage = model.usage();
    server.out.send(&text(|o| acp::usage_update(o, &s.id, &info, &usage)));
    if info.quota.status.is_warning() {
        let detail = text(|o| info.quota.put_description(o));
        server.note(&s.id, msg_id, "warning", &format!("{} quota", info.id.title()), &detail);
    }
}

fn slash_command(server: &Server, s: &Session, msg_id: &str, line: &str) -> Option<Result<StopReason, String>> {
    let say = |t: &str| server.out.send(&text(|o| acp::agent_text(o, &s.id, msg_id, t)));
    let (cmd, arg) = line.split_once(' ').map_or((line, ""), |(a, b)| (a, b.trim()));
    let changed = |r: Result<(), String>, what: &str| match r {
        Ok(()) => {
            say(&format!("{what}. This starts a new conversation."));
            server.out.send(&s.config_update());
        }
        Err(e) => say(&e),
    };
    match cmd {
        "/persona" if arg.is_empty() => say(&format!("Current persona: {}", s.agent.persona_name())),
        "/persona" => changed(s.set_config("persona", arg), &format!("Persona is now {arg}")),
        "/model" if arg.is_empty() => say(&crate::chat::models_report(s.agent.model_choice())),
        "/model" => changed(s.set_config("model", arg), &format!("Model is now {arg}")),
        "/quota" => {
            let mut t = crate::chat::models_report(s.agent.model_choice());
            if let Some(m) = s.fm.lock().ok().and_then(|m| m.clone()) {
                let usage = m.usage();
                t.push_str(&format!(
                    "\nThis conversation ({}): {}",
                    m.model().name(),
                    text(|o| usage.put_description(o))
                ));
            }
            say(&t);
        }
        "/tools" => {
            let names: Vec<String> = s
                .agent
                .find_persona(&s.agent.persona_name())
                .map(|p| s.agent.tool_entries(p, 0, true).into_iter().map(|e| e.name).collect())
                .unwrap_or_default();
            say(&if names.is_empty() {
                String::from("No tools.")
            } else {
                names.join(", ")
            });
        }
        _ => return None,
    }
    Some(Ok(StopReason::EndTurn))
}

fn prompt_turn(server: &Server, s: &Session, msg_id: &str, prompt: &str) -> Result<StopReason, String> {
    s.agent.reset_cancel();
    let sid = s.id.as_str();
    let say = |t: &str| server.out.send(&text(|o| acp::agent_text(o, sid, msg_id, t)));
    if let Some(r) = slash_command(server, s, msg_id, prompt.trim()) {
        return r;
    }
    let mut model = s.model()?;
    let first = model.model();
    let outcome = s.agent.turn(&mut model, prompt, &mut |t: &str| say(t), &mut |m| {
        server.note(sid, msg_id, "warning", "Model changed", m);
    });
    if model.model() != first {
        if let Ok(mut slot) = s.fm.lock() {
            *slot = Some(model.clone());
        }
        server.out.send(&s.config_update());
    }
    report_usage(server, s, &model, msg_id);
    match outcome {
        Ok(_) => Ok(StopReason::EndTurn),
        Err(FmError::Cancelled) => Ok(StopReason::Cancelled),
        Err(FmError::ContextFull) => {
            s.reset();
            say("\n\nThe conversation is too long for the model's context. The next prompt starts a new conversation.");
            Ok(StopReason::MaxTokens)
        }
        Err(FmError::Refused(m)) => {
            say(&format!("\n\n(The model refused: {m})"));
            Ok(StopReason::Refusal)
        }
        Err(e @ (FmError::Quota(_) | FmError::RateLimited(_) | FmError::NotEntitled)) => {
            s.reset();
            server.note(
                sid,
                msg_id,
                "error",
                "Model limit",
                &format!("{e}. Switch the model to on-device or auto to keep going."),
            );
            server.out.send(&s.config_update());
            Ok(StopReason::MaxTokens)
        }
        Err(e @ (FmError::Network(_) | FmError::Other(_))) => Err(e.to_string()),
    }
}
