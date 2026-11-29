//! Agent Client Protocol (v1), agent side. No allocation.
//!
//! This module turns incoming lines into typed views and writes outgoing
//! messages to a sink. The binary owns the I/O, threads, and the model.
//!
//! Supported: `initialize`, `session/new`, `session/prompt`, `session/cancel`,
//! `session/set_mode`, `session/set_config_option`, `session/close`,
//! `session/update` (message chunks, tool calls, available commands, current
//! mode, config options, usage, notices), and `session/request_permission`.
//! Permission modes are session modes and a config option; model and persona
//! are config options too. After each turn acme sends `usage_update`, with
//! model quota in `_meta`.

use crate::json::{JStr, Kind as JKind, Val, Writer};
use crate::models::{self, Choice, ModelId, ModelInfo, Usage};
use crate::policy::Mode;
use crate::rpc::{self, Kind as MsgKind};
use crate::sink::{Full, Sink};
use crate::tools::Kind;

pub const PROTOCOL_VERSION: i64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Incoming<'a> {
    /// `notices`: the client can show `notice` updates.
    Initialize {
        id: Val<'a>,
        notices: bool,
    },
    /// `mcp_servers` is the raw `mcpServers` list; see [`stdio_servers`].
    NewSession {
        id: Val<'a>,
        cwd: JStr<'a>,
        mcp_servers: Option<Val<'a>>,
    },
    /// `prompt` is the list of content blocks; see [`put_prompt_text`].
    Prompt {
        id: Val<'a>,
        session_id: JStr<'a>,
        prompt: Val<'a>,
    },
    Cancel {
        session_id: JStr<'a>,
    },
    SetMode {
        id: Val<'a>,
        session_id: JStr<'a>,
        mode: Mode,
    },
    SetConfig {
        id: Val<'a>,
        session_id: JStr<'a>,
        config_id: JStr<'a>,
        value: JStr<'a>,
    },
    Close {
        id: Val<'a>,
        session_id: JStr<'a>,
    },
    /// A response to a request we sent (for example a permission request).
    Response {
        id: Val<'a>,
        result: Option<Val<'a>>,
    },
    /// A notification we do not handle.
    Ignored,
    /// Reply with [`reply_error`].
    Error {
        id: Option<Val<'a>>,
        code: i64,
        message: &'static str,
    },
}

fn bad_params<'a>(id: Val<'a>, message: &'static str) -> Incoming<'a> {
    Incoming::Error {
        id: Some(id),
        code: rpc::INVALID_PARAMS,
        message,
    }
}

/// Writes the error reply for [`Incoming::Error`].
pub fn reply_error(sink: &mut dyn Sink, id: Option<Val<'_>>, code: i64, message: &str) -> Result<(), Full> {
    rpc::err(sink, id.map(|i| i.raw()), code, message)
}

pub fn classify(line: &str) -> Incoming<'_> {
    let m = match rpc::parse(line) {
        Ok(m) => m,
        Err(b) => {
            return Incoming::Error {
                id: b.id,
                code: b.code,
                message: b.message,
            };
        }
    };
    let sid = || m.param("sessionId").and_then(|s| s.as_str());
    match m.kind {
        MsgKind::Response => match m.id {
            Some(id) => Incoming::Response { id, result: m.result },
            None => Incoming::Ignored,
        },
        MsgKind::Notification => match (m.method_is("session/cancel"), sid()) {
            (true, Some(session_id)) => Incoming::Cancel { session_id },
            _ => Incoming::Ignored,
        },
        MsgKind::Request => {
            let Some(id) = m.id else { return Incoming::Ignored };
            if m.method_is("initialize") {
                let notices = m
                    .params
                    .and_then(|p| p.path(&["clientCapabilities", "session", "notices"]))
                    .is_some_and(|v| !v.is_null());
                Incoming::Initialize { id, notices }
            } else if m.method_is("session/new") {
                match m.param("cwd").and_then(|c| c.as_str()) {
                    Some(cwd) if cwd.raw().starts_with('/') => Incoming::NewSession {
                        id,
                        cwd,
                        mcp_servers: m.param("mcpServers"),
                    },
                    _ => bad_params(id, "cwd must be an absolute path"),
                }
            } else if m.method_is("session/prompt") {
                match (sid(), m.param("prompt").filter(|p| p.kind() == JKind::Array)) {
                    (Some(session_id), Some(prompt)) => Incoming::Prompt { id, session_id, prompt },
                    _ => bad_params(id, "prompt must be a list of content blocks"),
                }
            } else if m.method_is("session/set_mode") {
                let mode = m
                    .param("modeId")
                    .and_then(|v| v.as_str())
                    .and_then(|v| v.plain())
                    .and_then(Mode::parse);
                match (sid(), mode) {
                    (Some(session_id), Some(mode)) => Incoming::SetMode { id, session_id, mode },
                    _ => bad_params(id, "unknown modeId"),
                }
            } else if m.method_is("session/set_config_option") {
                let config_id = m.param("configId").and_then(|v| v.as_str());
                let value = m.param("value").and_then(|v| v.as_str());
                match (sid(), config_id, value) {
                    (Some(session_id), Some(config_id), Some(value)) => Incoming::SetConfig {
                        id,
                        session_id,
                        config_id,
                        value,
                    },
                    _ => bad_params(id, "configId and value must be strings"),
                }
            } else if m.method_is("session/close") {
                match sid() {
                    Some(session_id) => Incoming::Close { id, session_id },
                    None => bad_params(id, "sessionId must be a string"),
                }
            } else {
                Incoming::Error {
                    id: Some(id),
                    code: rpc::METHOD_NOT_FOUND,
                    message: "method not found",
                }
            }
        }
    }
}

/// One stdio MCP server from `session/new`. HTTP and SSE entries are skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StdioServer<'a> {
    pub name: JStr<'a>,
    pub command: JStr<'a>,
    pub args: Option<Val<'a>>,
    /// List of `{name, value}`.
    pub env: Option<Val<'a>>,
}

impl<'a> StdioServer<'a> {
    pub fn args(&self) -> impl Iterator<Item = JStr<'a>> {
        crate::config::strings(self.args)
    }

    pub fn env(&self) -> impl Iterator<Item = (JStr<'a>, JStr<'a>)> {
        self.env
            .into_iter()
            .flat_map(|e| e.items())
            .filter_map(|e| Some((e.str_at("name")?, e.str_at("value")?)))
    }
}

pub fn stdio_servers<'a>(list: Option<Val<'a>>) -> impl Iterator<Item = StdioServer<'a>> {
    list.into_iter().flat_map(|l| l.items()).filter_map(|s| {
        let command = s.str_at("command").filter(|c| !c.is_empty())?;
        let name = s.str_at("name")?;
        Some(StdioServer {
            name,
            command,
            args: s.get("args"),
            env: s.get("env"),
        })
    })
}

/// Writes prompt content blocks as plain text for the model.
pub fn put_prompt_text(blocks: Val<'_>, s: &mut dyn Sink) -> Result<(), Full> {
    let mut first = true;
    for b in blocks.items() {
        if !first {
            s.put("\n\n")?;
        }
        first = false;
        let ty = b.str_at("type");
        let is = |t: &str| ty.is_some_and(|x| x.is(t));
        if is("text") {
            if let Some(t) = b.str_at("text") {
                t.decode_into(s)?;
            }
        } else if is("resource") {
            let r = b.get("resource");
            let uri = r.and_then(|r| r.str_at("uri"));
            match r.and_then(|r| r.str_at("text")) {
                Some(t) => {
                    s.put("File ")?;
                    if let Some(u) = uri {
                        u.decode_into(s)?;
                    }
                    s.put(":\n```\n")?;
                    t.decode_into(s)?;
                    s.put("\n```")?;
                }
                None => {
                    s.put("(attached file ")?;
                    if let Some(u) = uri {
                        u.decode_into(s)?;
                    }
                    s.put(")")?;
                }
            }
        } else if is("resource_link") {
            s.put("(file ")?;
            if let Some(u) = b.str_at("uri") {
                u.decode_into(s)?;
            }
            s.put(")")?;
        } else {
            s.put("(")?;
            if let Some(t) = ty {
                t.decode_into(s)?;
            }
            s.put(" content not supported)")?;
        }
    }
    Ok(())
}

pub fn write_initialize_result(w: &mut Writer<'_>) {
    w.obj().key("protocolVersion").int(PROTOCOL_VERSION);
    w.key("agentCapabilities").obj().key("loadSession").bool(false);
    w.key("promptCapabilities").obj();
    w.key("image")
        .bool(false)
        .key("audio")
        .bool(false)
        .key("embeddedContext")
        .bool(true)
        .end_obj();
    w.key("mcpCapabilities")
        .obj()
        .key("http")
        .bool(false)
        .key("sse")
        .bool(false)
        .end_obj();
    w.key("sessionCapabilities")
        .obj()
        .key("close")
        .obj()
        .end_obj()
        .end_obj();
    w.end_obj();
    w.key("agentInfo")
        .obj()
        .kv("name", crate::NAME)
        .kv("title", "acme (Apple Foundation Models)");
    w.kv("version", crate::VERSION).end_obj();
    w.key("authMethods").arr().end_arr().end_obj();
}

fn write_modes(w: &mut Writer<'_>, current: Mode) {
    w.obj().kv("currentModeId", current.name()).key("availableModes").arr();
    for m in Mode::ALL {
        w.obj()
            .kv("id", m.name())
            .kv("name", m.name())
            .kv("description", m.describe())
            .end_obj();
    }
    w.end_arr().end_obj();
}

/// Current session settings, for config options.
pub struct ConfigState<'a> {
    pub mode: Mode,
    pub model: Choice,
    /// The bridge's model report (JSON).
    pub models_report: &'a str,
    pub persona: &'a str,
    /// (name, description)
    pub personas: &'a [(&'a str, &'a str)],
}

fn option(w: &mut Writer<'_>, value: &str, name: &str, description: impl FnOnce(&mut dyn Sink) -> Result<(), Full>) {
    w.obj()
        .kv("value", value)
        .kv("name", name)
        .key("description")
        .str_with(description)
        .end_obj();
}

fn select<'w, 's>(w: &'w mut Writer<'s>, id: &str, name: &str, category: &str, current: &str) -> &'w mut Writer<'s> {
    w.obj()
        .kv("id", id)
        .kv("name", name)
        .kv("category", category)
        .kv("type", "select")
        .kv("currentValue", current);
    w.key("options").arr()
}

pub fn write_config_options(w: &mut Writer<'_>, c: &ConfigState<'_>) {
    w.arr();
    select(w, "mode", "Permission", "mode", c.mode.name());
    for m in Mode::ALL {
        option(w, m.name(), m.name(), |s| s.put(m.describe()));
    }
    w.end_arr().end_obj();
    select(w, "model", "Model", "model", c.model.name());
    for id in ModelId::ALL {
        option(w, id.name(), id.title(), |s| match models::find(c.models_report, id) {
            Some(m) => m.put_description(s),
            None => {
                s.put(id.title())?;
                s.put(" (not reported)")
            }
        });
    }
    option(w, "auto", "Auto", |s| {
        s.put("Private Cloud Compute while quota remains, else on-device")
    });
    w.end_arr().end_obj();
    select(w, "persona", "Persona", "_persona", c.persona);
    for (n, d) in c.personas {
        option(w, n, n, |s| s.put(d));
    }
    w.end_arr().end_obj();
    w.end_arr();
}

pub fn write_new_session_result(w: &mut Writer<'_>, session_id: &str, c: &ConfigState<'_>) {
    w.obj().kv("sessionId", session_id).key("modes");
    write_modes(w, c.mode);
    w.key("configOptions");
    write_config_options(w, c);
    w.end_obj();
}

pub fn write_config_result(w: &mut Writer<'_>, c: &ConfigState<'_>) {
    w.obj().key("configOptions");
    write_config_options(w, c);
    w.end_obj();
}

/// A `session/update` notification. `body` writes the fields after `sessionUpdate`.
fn update(sink: &mut dyn Sink, session_id: &str, kind: &str, body: impl FnOnce(&mut Writer<'_>)) -> Result<(), Full> {
    rpc::notification(sink, "session/update", |w| {
        w.obj()
            .kv("sessionId", session_id)
            .key("update")
            .obj()
            .kv("sessionUpdate", kind);
        body(w);
        w.end_obj().end_obj();
    })
}

pub fn config_update(sink: &mut dyn Sink, session_id: &str, c: &ConfigState<'_>) -> Result<(), Full> {
    update(sink, session_id, "config_option_update", |w| {
        w.key("configOptions");
        write_config_options(w, c);
    })
}

/// Context use after a turn. Quota and token counts ride along in `_meta`.
pub fn usage_update(sink: &mut dyn Sink, session_id: &str, model: &ModelInfo<'_>, usage: &Usage) -> Result<(), Full> {
    let size = model.context_size.unwrap_or(0);
    let used = usage.used().unwrap_or(0).min(size);
    let to_i = |x: u64| i64::try_from(x).unwrap_or(i64::MAX);
    update(sink, session_id, "usage_update", |w| {
        w.key("used").int(to_i(used)).key("size").int(to_i(size));
        w.key("_meta")
            .obj()
            .key("acme")
            .obj()
            .kv("model", model.id.name())
            .key("quota");
        model.quota.write(w);
        w.key("tokens");
        usage.write(w);
        w.end_obj().end_obj();
    })
}

/// A live notice. Only send when the client advertised `session.notices`.
pub fn notice(
    sink: &mut dyn Sink,
    session_id: &str,
    severity: &str,
    title: &str,
    description: &str,
) -> Result<(), Full> {
    update(sink, session_id, "notice", |w| {
        w.kv("severity", severity)
            .kv("title", title)
            .kv("description", description);
    })
}

pub fn agent_text(sink: &mut dyn Sink, session_id: &str, message_id: &str, text: &str) -> Result<(), Full> {
    update(sink, session_id, "agent_message_chunk", |w| {
        w.kv("messageId", message_id)
            .key("content")
            .obj()
            .kv("type", "text")
            .kv("text", text)
            .end_obj();
    })
}

pub fn current_mode(sink: &mut dyn Sink, session_id: &str, mode: Mode) -> Result<(), Full> {
    update(sink, session_id, "current_mode_update", |w| {
        w.kv("currentModeId", mode.name());
    })
}

pub fn available_commands(sink: &mut dyn Sink, session_id: &str, personas: &[&str]) -> Result<(), Full> {
    update(sink, session_id, "available_commands_update", |w| {
        w.key("availableCommands").arr();
        w.obj()
            .kv("name", "persona")
            .kv("description", "Switch the persona for this session");
        w.key("input").obj().key("hint").str_with(|s| {
            s.put("one of: ")?;
            for (i, p) in personas.iter().enumerate() {
                if i > 0 {
                    s.put(", ")?;
                }
                s.put(p)?;
            }
            Ok(())
        });
        w.end_obj().end_obj();
        w.obj()
            .kv("name", "tools")
            .kv("description", "List the tools the model can use")
            .end_obj();
        w.obj()
            .kv("name", "model")
            .kv("description", "Switch model: on-device, pcc, or auto");
        w.key("input")
            .obj()
            .kv("hint", "on-device | pcc | auto")
            .end_obj()
            .end_obj();
        w.obj()
            .kv("name", "quota")
            .kv("description", "Show models, quota, and token usage")
            .end_obj();
        w.end_arr();
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    InProgress,
    Completed,
    Failed,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::InProgress => "in_progress",
            Status::Completed => "completed",
            Status::Failed => "failed",
        }
    }
}

/// `raw_input` is the tool's JSON arguments (or `None`).
pub fn tool_call(
    sink: &mut dyn Sink,
    session_id: &str,
    call_id: &str,
    name: &str,
    title: &str,
    kind: Kind,
    raw_input: Option<&str>,
) -> Result<(), Full> {
    update(sink, session_id, "tool_call", |w| {
        w.kv("toolCallId", call_id)
            .kv("title", title)
            .kv("name", name)
            .kv("kind", kind.name());
        w.kv("status", Status::Pending.name());
        if let Some(r) = raw_input {
            w.key("rawInput").raw(r);
        }
    })
}

pub fn tool_update(
    sink: &mut dyn Sink,
    session_id: &str,
    call_id: &str,
    status: Status,
    text: Option<&str>,
) -> Result<(), Full> {
    update(sink, session_id, "tool_call_update", |w| {
        w.kv("toolCallId", call_id).kv("status", status.name());
        if let Some(t) = text {
            w.key("content").arr().obj().kv("type", "content");
            w.key("content")
                .obj()
                .kv("type", "text")
                .kv("text", t)
                .end_obj()
                .end_obj()
                .end_arr();
        }
    })
}

pub fn permission_request(
    sink: &mut dyn Sink,
    id: i64,
    session_id: &str,
    call_id: &str,
    title: &str,
    kind: Kind,
) -> Result<(), Full> {
    rpc::request(sink, id, "session/request_permission", |w| {
        w.obj().kv("sessionId", session_id);
        w.key("toolCall")
            .obj()
            .kv("toolCallId", call_id)
            .kv("title", title)
            .kv("kind", kind.name())
            .end_obj();
        w.key("options").arr();
        for (id, name, kind) in [
            ("allow-once", "Allow once", "allow_once"),
            (
                "allow-always",
                "Always allow this program or tool in this session",
                "allow_always",
            ),
            ("reject-once", "Reject", "reject_once"),
        ] {
            w.obj().kv("optionId", id).kv("name", name).kv("kind", kind).end_obj();
        }
        w.end_arr().end_obj();
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    AllowOnce,
    AllowAlways,
    Reject,
    Cancelled,
}

/// Reads a permission response. Anything we do not recognize is a rejection.
/// Escaped ids are not recognized, so they are rejections too.
pub fn parse_permission(result: Option<Val<'_>>) -> Permission {
    let Some(o) = result.and_then(|r| r.get("outcome")) else {
        return Permission::Reject;
    };
    let plain = |k: &str| o.str_at(k).and_then(|s| s.plain()).unwrap_or("");
    permission_from(plain("outcome"), plain("optionId"))
}

fn permission_from(outcome: &str, option_id: &str) -> Permission {
    match (outcome, option_id) {
        ("cancelled", _) => Permission::Cancelled,
        ("selected", "allow-once") => Permission::AllowOnce,
        ("selected", "allow-always") => Permission::AllowAlways,
        _ => Permission::Reject,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    Refusal,
    Cancelled,
}

pub fn write_prompt_result(w: &mut Writer<'_>, reason: StopReason) {
    let r = match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::Refusal => "refusal",
        StopReason::Cancelled => "cancelled",
    };
    w.obj().kv("stopReason", r).end_obj();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    use crate::sink::Buf;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    fn out(f: impl FnOnce(&mut dyn Sink) -> Result<(), Full>) -> String {
        let mut b = Buf::<8192>::new();
        f(&mut b).unwrap();
        b.as_str().to_string()
    }

    #[test]
    fn classify_requests() {
        assert!(matches!(
            classify(r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":1}}"#),
            Incoming::Initialize { notices: false, .. }
        ));
        assert!(matches!(
            classify(
                r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"clientCapabilities":{"session":{"notices":{}}}}}"#
            ),
            Incoming::Initialize { notices: true, .. }
        ));
        let line = r#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/w","mcpServers":[{"name":"fs","command":"/bin/srv","args":["--stdio"],"env":[{"name":"A","value":"1"}]},{"type":"http","name":"web","url":"http://x","headers":[]}]}}"#;
        let Incoming::NewSession { cwd, mcp_servers, .. } = classify(line) else {
            panic!()
        };
        assert!(cwd.is("/w"));
        let servers: Vec<_> = stdio_servers(mcp_servers).collect();
        assert_eq!(servers.len(), 1);
        let (k, v) = servers[0].env().next().unwrap();
        assert!(k.is("A") && v.is("1"));
        assert_eq!(servers[0].args().count(), 1);
        assert!(matches!(
            classify(r#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"rel"}}"#),
            Incoming::Error {
                code: rpc::INVALID_PARAMS,
                ..
            }
        ));
        let p = classify(
            r#"{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"s","prompt":[{"type":"text","text":"hi"},{"type":"resource","resource":{"uri":"file:///a","text":"x"}}]}}"#,
        );
        let Incoming::Prompt { prompt, session_id, .. } = p else {
            panic!()
        };
        assert!(session_id.is("s"));
        assert!(out(|s| put_prompt_text(prompt, s)).starts_with("hi\n\nFile file:///a"));
        assert!(matches!(
            classify(r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}}"#),
            Incoming::Cancel { .. }
        ));
        assert!(matches!(
            classify(
                r#"{"jsonrpc":"2.0","id":3,"method":"session/set_mode","params":{"sessionId":"s","modeId":"ask"}}"#
            ),
            Incoming::SetMode { mode: Mode::Ask, .. }
        ));
        assert!(matches!(
            classify(
                r#"{"jsonrpc":"2.0","id":9,"method":"session/set_config_option","params":{"sessionId":"s","configId":"model","value":"pcc"}}"#
            ),
            Incoming::SetConfig { .. }
        ));
        assert!(matches!(
            classify(
                r#"{"jsonrpc":"2.0","id":9,"method":"session/set_config_option","params":{"sessionId":"s","configId":"x","value":true}}"#
            ),
            Incoming::Error { .. }
        ));
        assert!(matches!(
            classify(r#"{"jsonrpc":"2.0","id":3,"method":"x/y"}"#),
            Incoming::Error {
                code: rpc::METHOD_NOT_FOUND,
                ..
            }
        ));
        assert!(matches!(
            classify("nope"),
            Incoming::Error {
                code: rpc::PARSE_ERROR,
                ..
            }
        ));
        assert!(matches!(
            classify(r#"{"jsonrpc":"2.0","id":5,"result":{}}"#),
            Incoming::Response { .. }
        ));
    }

    #[test]
    fn permissions() {
        let sel = |id: &str| {
            let t = format!(r#"{{"outcome":{{"outcome":"selected","optionId":"{id}"}}}}"#);
            parse_permission(Some(json::parse(&t).unwrap()))
        };
        assert_eq!(sel("allow-once"), Permission::AllowOnce);
        assert_eq!(sel("allow-always"), Permission::AllowAlways);
        assert_eq!(sel("weird"), Permission::Reject);
        assert_eq!(parse_permission(None), Permission::Reject);
        assert_eq!(
            parse_permission(Some(json::parse(r#"{"outcome":{"outcome":"cancelled"}}"#).unwrap())),
            Permission::Cancelled
        );
        let r = out(|s| permission_request(s, 9, "s", "c", "Run `ls`", Kind::Execute));
        assert_eq!(
            json::parse(&r)
                .unwrap()
                .path(&["params", "options"])
                .unwrap()
                .items()
                .count(),
            3
        );
    }

    #[test]
    fn updates_are_valid_json() {
        let report = r#"[{"id":"pcc","available":true,"contextSize":32768,"quota":{"status":"approaching_limit"}}]"#;
        let personas = [("default", "d")];
        let c = ConfigState {
            mode: Mode::Trusted,
            model: Choice::Auto,
            models_report: report,
            persona: "default",
            personas: &personas,
        };
        let model = models::find(report, ModelId::Pcc).unwrap();
        let usage = Usage {
            input: Some(100),
            output: Some(50),
            ..Usage::default()
        };
        for line in [
            out(|s| agent_text(s, "s", "m", "hi \"x\"")),
            out(|s| tool_call(s, "s", "c", "read_file", "Read a", Kind::Read, Some(r#"{"path":"a"}"#))),
            out(|s| tool_update(s, "s", "c", Status::Completed, Some("ok"))),
            out(|s| available_commands(s, "s", &["default"])),
            out(|s| current_mode(s, "s", Mode::Ask)),
            out(|s| config_update(s, "s", &c)),
            out(|s| notice(s, "s", "warning", "t", "d")),
            out(|s| usage_update(s, "s", &model, &usage)),
        ] {
            let v = json::parse(&line).unwrap();
            assert!(v.str_is("method", "session/update"), "{line}");
        }
        let u_text = out(|s| usage_update(s, "s", &model, &usage));
        let u = json::parse(&u_text).unwrap();
        assert_eq!(u.path(&["params", "update", "used"]).unwrap().as_i64(), Some(150));
        assert!(
            u.path(&["params", "update", "_meta", "acme", "quota", "status"])
                .unwrap()
                .as_str()
                .unwrap()
                .is("approaching_limit")
        );
        let r = out(|s| {
            let mut w = Writer::new(s);
            write_new_session_result(&mut w, "s", &c);
            w.finish()
        });
        let v = json::parse(&r).unwrap();
        assert!(
            v.path(&["modes", "currentModeId"])
                .unwrap()
                .as_str()
                .unwrap()
                .is("trusted")
        );
        let opts: Vec<_> = v.get("configOptions").unwrap().items().collect();
        assert_eq!(opts.len(), 3);
        assert!(opts[1].str_is("currentValue", "auto"));
        let r = out(|s| {
            let mut w = Writer::new(s);
            write_initialize_result(&mut w);
            w.finish()
        });
        assert_eq!(
            json::parse(&r).unwrap().get("protocolVersion").unwrap().as_i64(),
            Some(1)
        );
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// Only the two exact "allow" option ids approve. Any other id, or any
    /// outcome other than "selected", never approves.
    #[kani::proof]
    #[kani::unwind(14)]
    fn only_known_options_approve() {
        let o: [u8; 9] = kani::any();
        let id: [u8; 12] = kani::any();
        let ol: usize = kani::any_where(|n| *n <= 9);
        let il: usize = kani::any_where(|n| *n <= 12);
        let (Ok(outcome), Ok(option)) = (
            core::str::from_utf8(o.get(..ol).unwrap_or(&[])),
            core::str::from_utf8(id.get(..il).unwrap_or(&[])),
        ) else {
            return;
        };
        match permission_from(outcome, option) {
            Permission::AllowOnce => assert!(outcome == "selected" && option == "allow-once"),
            Permission::AllowAlways => assert!(outcome == "selected" && option == "allow-always"),
            Permission::Cancelled => assert!(outcome == "cancelled"),
            Permission::Reject => {
                assert!(!(outcome == "selected" && (option == "allow-once" || option == "allow-always")))
            }
        }
    }
}
