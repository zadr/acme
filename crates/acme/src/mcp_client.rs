//! Client for external MCP servers over stdio.
//!
//! Each line from a server is read once into an owned buffer (the input edge)
//! and then parsed in place by `acme_core`.

use crate::{StringSink, text};
use acme_core::json::JStr;
use acme_core::mcp;
use acme_core::rpc::{self, Kind};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const START_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(300);

/// A server to start. Owned copy of a config or ACP entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// A tool from a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTool {
    pub name: String,
    pub description: String,
    /// JSON Schema object (raw JSON text).
    pub input_schema: String,
}

struct Shared {
    stdin: Mutex<ChildStdin>,
    /// Waiting requests: id -> the whole response line.
    pending: Mutex<HashMap<i64, Sender<Option<String>>>>,
}

impl Shared {
    fn send(&self, line: &str) -> Result<(), String> {
        let mut w = self.stdin.lock().map_err(|_| "lock poisoned")?;
        w.write_all(line.as_bytes())
            .and_then(|_| w.write_all(b"\n"))
            .and_then(|_| w.flush())
            .map_err(|e| format!("MCP server closed its input: {e}"))
    }
}

pub struct McpClient {
    pub name: String,
    pub tools: Vec<RemoteTool>,
    shared: Arc<Shared>,
    next_id: AtomicI64,
    child: Mutex<Child>,
}

fn decoded(s: JStr<'_>) -> String {
    text(|o| s.decode_into(o))
}

impl McpClient {
    pub fn start(server: &ServerSpec, cwd: &str) -> Result<McpClient, String> {
        let mut child = Command::new(&server.command)
            .args(&server.args)
            .envs(server.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start MCP server `{}` ({}): {e}", server.name, server.command))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let shared = Arc::new(Shared {
            stdin: Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
        });
        let reader = shared.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(m) = rpc::parse(&line) else { continue };
                match m.kind {
                    Kind::Response => {
                        if let Some(id) = m.int_id()
                            && let Some(tx) = reader.pending.lock().ok().and_then(|mut p| p.remove(&id))
                        {
                            let _ = tx.send(Some(line.clone()));
                        }
                    }
                    Kind::Request => {
                        // We offer no client features. Answer pings, refuse the rest.
                        let id = m.id.map(|i| i.raw());
                        let reply = if m.method_is("ping") {
                            text(|o| {
                                rpc::ok(o, id.unwrap_or("null"), |w| {
                                    w.obj().end_obj();
                                })
                            })
                        } else {
                            text(|o| rpc::err(o, id, rpc::METHOD_NOT_FOUND, "not supported by acme"))
                        };
                        let _ = reader.send(&reply);
                    }
                    Kind::Notification => {}
                }
            }
            // Server ended: fail every waiting call.
            if let Ok(mut p) = reader.pending.lock() {
                for (_, tx) in p.drain() {
                    let _ = tx.send(None);
                }
            }
        });
        let mut c = McpClient {
            name: server.name.clone(),
            tools: Vec::new(),
            shared,
            next_id: AtomicI64::new(1),
            child: Mutex::new(child),
        };
        let init = c.request(|o, id| mcp::initialize_request(o, id), START_TIMEOUT)?;
        let check = c.with_result(&init, |r| match mcp::check_initialize(r) {
            Ok(_) => Ok(()),
            Err(e) => Err(text(|o| e.put_description(o))),
        })?;
        check.map_err(|e| format!("MCP server `{}`: {e}", c.name))?;
        c.shared.send(&text(mcp::initialized_notification))?;
        let mut cursor: Option<String> = None;
        loop {
            let page = c.request(
                |o, id| match &cursor {
                    // The cursor is the raw (still escaped) text of the server's string.
                    Some(raw) => {
                        let wrapped = format!("\"{raw}\"");
                        match acme_core::json::parse(&wrapped).ok().and_then(|v| v.as_str()) {
                            Some(js) => mcp::list_tools_request(o, id, Some(js)),
                            None => mcp::list_tools_request(o, id, None),
                        }
                    }
                    None => mcp::list_tools_request(o, id, None),
                },
                START_TIMEOUT,
            )?;
            let (found, next) = c.with_result(&page, |r| {
                let found: Vec<RemoteTool> = mcp::tools(r)
                    .map(|t| RemoteTool {
                        name: decoded(t.name),
                        description: t.description.map(decoded).unwrap_or_default(),
                        input_schema: t
                            .input_schema
                            .map_or_else(|| String::from(r#"{"type":"object"}"#), |s| s.raw().to_string()),
                    })
                    .collect();
                (found, mcp::next_cursor(r).map(|c| c.raw().to_string()))
            })?;
            c.tools.extend(found);
            if next.is_none() || next == cursor {
                break;
            }
            cursor = next;
        }
        Ok(c)
    }

    /// Reads the `result` of a response line, or the error it carries.
    fn with_result<T>(&self, line: &str, f: impl FnOnce(acme_core::json::Val<'_>) -> T) -> Result<T, String> {
        let m = rpc::parse(line).map_err(|_| format!("MCP server `{}` sent an invalid response", self.name))?;
        if let Some(r) = m.result {
            return Ok(f(r));
        }
        let msg = m.error_message().map(decoded).unwrap_or_default();
        Err(format!(
            "MCP server `{}` error {}: {msg}",
            self.name,
            m.error_code().unwrap_or(rpc::INTERNAL_ERROR)
        ))
    }

    fn request(
        &self,
        build: impl FnOnce(&mut StringSink, i64) -> Result<(), acme_core::sink::Full>,
        timeout: Duration,
    ) -> Result<String, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        self.shared.pending.lock().map_err(|_| "lock poisoned")?.insert(id, tx);
        let mut line = StringSink::default();
        let _ = build(&mut line, id);
        self.shared.send(&line.0)?;
        match rx.recv_timeout(timeout) {
            Ok(Some(resp)) => Ok(resp),
            Ok(None) => Err(format!("MCP server `{}` exited", self.name)),
            Err(_) => {
                if let Ok(mut p) = self.shared.pending.lock() {
                    p.remove(&id);
                }
                Err(format!("MCP server `{}` did not answer in time", self.name))
            }
        }
    }

    /// Calls a tool. `args_json` is the JSON arguments object.
    pub fn call(&self, tool: &str, args_json: &str) -> Result<String, String> {
        let line = self.request(
            |o, id| mcp::call_tool_request(o, id, tool, Some(args_json)),
            CALL_TIMEOUT,
        )?;
        let (failed, out) = self.with_result(&line, |r| (mcp::is_error(r), text(|o| mcp::put_result_text(r, o))))?;
        if failed { Err(out) } else { Ok(out) }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub type Clients = Vec<Arc<McpClient>>;
