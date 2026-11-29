//! Model Context Protocol: the parts acme uses, as a client and as a server.
//! No allocation: messages are read in place and written to a sink.
//!
//! Transport is stdio with one JSON-RPC message per line. acme uses the
//! `tools` feature only: `initialize`, `tools/list`, `tools/call`, `ping`.

use crate::json::{JStr, Kind as JKind, Val, Writer};
use crate::rpc::{self, Kind as MsgKind};
use crate::sink::{Full, Sink};

/// Newest first. The first entry is what the client asks for.
pub const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const LATEST: &str = "2025-11-25";

fn info(w: &mut Writer<'_>) {
    w.obj().kv("name", crate::NAME).kv("version", crate::VERSION).end_obj();
}

// ---------- client ----------

pub fn initialize_request(sink: &mut dyn Sink, id: i64) -> Result<(), Full> {
    rpc::request(sink, id, "initialize", |w| {
        w.obj()
            .kv("protocolVersion", LATEST)
            .key("capabilities")
            .obj()
            .end_obj()
            .key("clientInfo");
        info(w);
        w.end_obj();
    })
}

pub fn initialized_notification(sink: &mut dyn Sink) -> Result<(), Full> {
    rpc::notification_bare(sink, "notifications/initialized")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitError<'a> {
    UnsupportedVersion(Option<JStr<'a>>),
    NoTools,
}

impl InitError<'_> {
    pub fn put_description(&self, s: &mut dyn Sink) -> Result<(), Full> {
        match self {
            InitError::UnsupportedVersion(v) => {
                s.put("server uses unsupported MCP version `")?;
                if let Some(v) = v {
                    v.decode_into(s)?;
                }
                s.put("`")
            }
            InitError::NoTools => s.put("server does not offer tools"),
        }
    }
}

/// Checks an `initialize` result. Returns the server's name, if given.
pub fn check_initialize(result: Val<'_>) -> Result<Option<JStr<'_>>, InitError<'_>> {
    let v = result.str_at("protocolVersion");
    if !v.is_some_and(|v| VERSIONS.iter().any(|x| v.is(x))) {
        return Err(InitError::UnsupportedVersion(v));
    }
    if result.path(&["capabilities", "tools"]).is_none() {
        return Err(InitError::NoTools);
    }
    Ok(result.path(&["serverInfo", "name"]).and_then(|n| n.as_str()))
}

/// `cursor` is the raw text of the previous page's `nextCursor` string.
pub fn list_tools_request(sink: &mut dyn Sink, id: i64, cursor: Option<JStr<'_>>) -> Result<(), Full> {
    rpc::request(sink, id, "tools/list", |w| {
        w.obj();
        if let Some(c) = cursor {
            w.key("cursor").jstr(c);
        }
        w.end_obj();
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteTool<'a> {
    pub name: JStr<'a>,
    pub description: Option<JStr<'a>>,
    /// The input schema object, if the server gave one.
    pub input_schema: Option<Val<'a>>,
}

/// Tools in a `tools/list` result. Tools without a usable name are skipped.
pub fn tools<'a>(result: Val<'a>) -> impl Iterator<Item = RemoteTool<'a>> {
    result.get("tools").into_iter().flat_map(|t| t.items()).filter_map(|t| {
        let name = t.str_at("name").filter(|n| !n.is_empty() && n.raw().len() <= 64)?;
        Some(RemoteTool {
            name,
            description: t.str_at("description"),
            input_schema: t.get("inputSchema").filter(|s| s.kind() == JKind::Object),
        })
    })
}

pub fn next_cursor(result: Val<'_>) -> Option<JStr<'_>> {
    result.str_at("nextCursor").filter(|c| !c.is_empty())
}

/// `args_json` is a JSON object (or `None` for no arguments).
pub fn call_tool_request(sink: &mut dyn Sink, id: i64, name: &str, args_json: Option<&str>) -> Result<(), Full> {
    rpc::request(sink, id, "tools/call", |w| {
        w.obj()
            .kv("name", name)
            .key("arguments")
            .raw(args_json.unwrap_or("{}"))
            .end_obj();
    })
}

/// True when a `tools/call` result reports a tool error.
pub fn is_error(result: Val<'_>) -> bool {
    result.get("isError").and_then(|v| v.as_bool()) == Some(true)
}

/// Writes a `tools/call` result as plain text for the model.
pub fn put_result_text(result: Val<'_>, s: &mut dyn Sink) -> Result<(), Full> {
    let mut any = false;
    for c in result.get("content").into_iter().flat_map(|c| c.items()) {
        if any {
            s.put("\n")?;
        }
        any = true;
        let ty = c.str_at("type");
        let is = |t: &str| ty.is_some_and(|x| x.is(t));
        if is("text") {
            if let Some(t) = c.str_at("text") {
                t.decode_into(s)?;
            }
        } else if is("resource") {
            let r = c.get("resource");
            match r.and_then(|r| r.str_at("text")) {
                Some(t) => t.decode_into(s)?,
                None => {
                    s.put("[resource ")?;
                    if let Some(u) = r.and_then(|r| r.str_at("uri")) {
                        u.decode_into(s)?;
                    }
                    s.put("]")?;
                }
            }
        } else if is("resource_link") {
            s.put("[link ")?;
            if let Some(u) = c.str_at("uri") {
                u.decode_into(s)?;
            }
            s.put("]")?;
        } else {
            s.put("[")?;
            if let Some(t) = ty {
                t.decode_into(s)?;
            }
            s.put(" content]")?;
        }
    }
    if !any && let Some(sc) = result.get("structuredContent") {
        s.put(sc.raw())?;
    }
    Ok(())
}

/// Writes the name the model sees for a tool from an MCP server:
/// `server_tool`, keeping only letters, digits, `_` and `-`.
pub fn put_qualified(server: &str, tool: &str, s: &mut dyn Sink) -> Result<(), Full> {
    let keep = |part: &str, s: &mut dyn Sink| -> Result<(), Full> {
        let mut tmp = [0u8; 4];
        for c in part.chars() {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                s.put(c.encode_utf8(&mut tmp))?;
            }
        }
        Ok(())
    };
    keep(server, s)?;
    s.put("_")?;
    keep(tool, s)
}

// ---------- server ----------

pub trait ToolHost {
    /// Writes the tool list (a JSON array of MCP tool definitions).
    fn write_tools(&self, w: &mut Writer<'_>);
    fn has_tool(&self, name: &str) -> bool;
    /// Runs a tool and writes its text output. Returns false when the tool failed.
    fn call(&mut self, name: &str, args: Option<Val<'_>>, text: &mut dyn Sink) -> bool;
}

/// Handles one incoming line. Writes a reply line to `out` when one is due and
/// returns whether it did.
pub fn serve_line(host: &mut dyn ToolHost, line: &str, out: &mut dyn Sink) -> Result<bool, Full> {
    let m = match rpc::parse(line) {
        Ok(m) => m,
        Err(bad) => return rpc::reply_bad(out, &bad).map(|_| true),
    };
    if m.kind != MsgKind::Request {
        return Ok(false);
    }
    let id = m.id.map_or("null", |i| i.raw());
    if m.method_is("initialize") {
        let asked = m.param("protocolVersion").and_then(|v| v.as_str());
        let v = VERSIONS
            .iter()
            .copied()
            .find(|x| asked.is_some_and(|a| a.is(x)))
            .unwrap_or(LATEST);
        rpc::ok(out, id, |w| {
            w.obj().kv("protocolVersion", v);
            w.key("capabilities")
                .obj()
                .key("tools")
                .obj()
                .key("listChanged")
                .bool(false)
                .end_obj()
                .end_obj();
            w.key("serverInfo");
            info(w);
            w.kv("instructions", "Built-in tools of the acme agent.").end_obj();
        })?;
    } else if m.method_is("ping") {
        rpc::ok(out, id, |w| {
            w.obj().end_obj();
        })?;
    } else if m.method_is("tools/list") {
        rpc::ok(out, id, |w| {
            w.obj().key("tools");
            host.write_tools(w);
            w.end_obj();
        })?;
    } else if m.method_is("tools/call") {
        let name = m
            .param("name")
            .and_then(|n| n.as_str())
            .and_then(|n| n.plain())
            .filter(|n| host.has_tool(n));
        match name {
            None => rpc::err(out, Some(id), rpc::INVALID_PARAMS, "unknown tool")?,
            Some(name) => {
                let args = m.param("arguments");
                let mut ok = true;
                rpc::ok(out, id, |w| {
                    w.obj().key("content").arr().obj().kv("type", "text").key("text");
                    w.str_with(|s| {
                        ok = host.call(name, args, s);
                        Ok(())
                    });
                    w.end_obj().end_arr().key("isError").bool(!ok).end_obj();
                })?;
            }
        }
    } else {
        rpc::err(out, Some(id), rpc::METHOD_NOT_FOUND, "method not found")?;
    }
    Ok(true)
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

    struct Echo;
    impl ToolHost for Echo {
        fn write_tools(&self, w: &mut Writer<'_>) {
            w.arr()
                .obj()
                .kv("name", "echo")
                .kv("description", "d")
                .key("inputSchema")
                .raw(r#"{"type":"object"}"#)
                .end_obj()
                .end_arr();
        }
        fn has_tool(&self, name: &str) -> bool {
            name == "echo"
        }
        fn call(&mut self, _: &str, args: Option<Val<'_>>, text: &mut dyn Sink) -> bool {
            match args.and_then(|a| a.str_at("x")) {
                Some(x) => x.decode_into(text).is_ok(),
                None => {
                    let _ = text.put("no x \"quoted\"\n");
                    false
                }
            }
        }
    }

    fn reply(line: &str) -> String {
        let mut b = Buf::<2048>::new();
        assert!(serve_line(&mut Echo, line, &mut b).unwrap());
        b.as_str().to_string()
    }

    fn result_text(r: &str) -> (bool, String) {
        let v = json::parse(r).unwrap();
        let res = v.get("result").unwrap();
        let mut b = Buf::<256>::new();
        put_result_text(res, &mut b).unwrap();
        (is_error(res), b.as_str().to_string())
    }

    #[test]
    fn server_flow() {
        let r = reply(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#);
        let v = json::parse(&r).unwrap();
        assert!(
            v.path(&["result", "protocolVersion"])
                .unwrap()
                .as_str()
                .unwrap()
                .is("2025-06-18")
        );
        assert!(check_initialize(v.get("result").unwrap()).unwrap().unwrap().is("acme"));
        let mut b = Buf::<64>::new();
        assert!(
            !serve_line(
                &mut Echo,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                &mut b
            )
            .unwrap()
        );
        let r = reply(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        let v = json::parse(&r).unwrap();
        assert_eq!(tools(v.get("result").unwrap()).count(), 1);
        assert!(next_cursor(v.get("result").unwrap()).is_none());
        let r =
            reply(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo","arguments":{"x":"hi"}}}"#);
        assert_eq!(result_text(&r), (false, "hi".into()));
        let r = reply(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"echo","arguments":{}}}"#);
        assert_eq!(result_text(&r), (true, "no x \"quoted\"\n".into()));
        let code = |r: &str| json::parse(r).unwrap().path(&["error", "code"]).unwrap().as_i64();
        assert_eq!(
            code(&reply(
                r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zzz"}}"#
            )),
            Some(rpc::INVALID_PARAMS)
        );
        assert_eq!(
            code(&reply(r#"{"jsonrpc":"2.0","id":6,"method":"nope"}"#)),
            Some(rpc::METHOD_NOT_FOUND)
        );
        assert_eq!(code(&reply("garbage")), Some(rpc::PARSE_ERROR));
    }

    #[test]
    fn client_helpers() {
        let mut b = Buf::<512>::new();
        initialize_request(&mut b, 1).unwrap();
        let v = json::parse(b.as_str()).unwrap();
        assert!(
            v.path(&["params", "protocolVersion"])
                .unwrap()
                .as_str()
                .unwrap()
                .is(VERSIONS[0])
        );
        assert!(check_initialize(json::parse(r#"{"protocolVersion":"1999"}"#).unwrap()).is_err());
        let res = json::parse(r#"{"tools":[{"name":"a"},{"name":""}],"nextCursor":"c"}"#).unwrap();
        assert_eq!(tools(res).count(), 1);
        assert!(next_cursor(res).unwrap().is("c"));
        let mut b = Buf::<64>::new();
        put_qualified("my-fs", "read.file", &mut b).unwrap();
        assert_eq!(b.as_str(), "my-fs_readfile");
        let r = json::parse(r#"{"content":[{"type":"text","text":"a"},{"type":"image"}]}"#).unwrap();
        let mut b = Buf::<64>::new();
        put_result_text(r, &mut b).unwrap();
        assert_eq!(b.as_str(), "a\n[image content]");
        let mut b = Buf::<256>::new();
        call_tool_request(&mut b, 9, "t", Some(r#"{"a":1}"#)).unwrap();
        assert!(
            json::parse(b.as_str())
                .unwrap()
                .path(&["params", "arguments", "a"])
                .is_some()
        );
        let mut b = Buf::<256>::new();
        list_tools_request(&mut b, 2, Some(res.str_at("nextCursor").unwrap())).unwrap();
        assert!(
            json::parse(b.as_str())
                .unwrap()
                .path(&["params", "cursor"])
                .unwrap()
                .as_str()
                .unwrap()
                .is("c")
        );
    }
}
