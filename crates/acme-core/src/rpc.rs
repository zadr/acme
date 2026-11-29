//! JSON-RPC 2.0 messages, as used by MCP and ACP (one message per line).
//! Messages are views into the input line; nothing is copied.

use crate::json::{self, JStr, Kind as JKind, Val, Writer};
use crate::sink::{Full, Sink};

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Request,
    Notification,
    Response,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Msg<'a> {
    pub kind: Kind,
    /// Integer, string, or null. Echo it back with [`Val::raw`].
    pub id: Option<Val<'a>>,
    pub method: Option<JStr<'a>>,
    /// Object or array, when present.
    pub params: Option<Val<'a>>,
    pub result: Option<Val<'a>>,
    pub error: Option<Val<'a>>,
}

/// A message that cannot be handled. Reply with [`err`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bad<'a> {
    pub id: Option<Val<'a>>,
    pub code: i64,
    pub message: &'static str,
}

fn valid_id(v: &Val<'_>) -> bool {
    match v.kind() {
        JKind::Null | JKind::String => true,
        JKind::Number => v.as_i64().is_some(),
        _ => false,
    }
}

pub fn parse(line: &str) -> Result<Msg<'_>, Bad<'_>> {
    let v = json::parse(line).map_err(|_| Bad {
        id: None,
        code: PARSE_ERROR,
        message: "parse error",
    })?;
    let invalid = |id| Bad {
        id,
        code: INVALID_REQUEST,
        message: "invalid request",
    };
    if v.kind() != JKind::Object {
        return Err(invalid(None));
    }
    let id = v.get("id");
    if let Some(i) = &id
        && !valid_id(i)
    {
        return Err(invalid(None));
    }
    if !v.str_is("jsonrpc", "2.0") {
        return Err(invalid(id));
    }
    let params = v.get("params").filter(|p| !p.is_null());
    if let Some(p) = &params
        && !matches!(p.kind(), JKind::Object | JKind::Array)
    {
        return Err(invalid(id));
    }
    let base = Msg {
        kind: Kind::Request,
        id,
        method: None,
        params,
        result: None,
        error: None,
    };
    match (v.get("method"), id) {
        (Some(m), _) if m.kind() != JKind::String => Err(invalid(id)),
        (Some(m), Some(_)) => Ok(Msg {
            method: m.as_str(),
            ..base
        }),
        (Some(m), None) => Ok(Msg {
            kind: Kind::Notification,
            method: m.as_str(),
            ..base
        }),
        (None, Some(_)) => {
            let result = v.get("result");
            let error = v.get("error").filter(|e| e.kind() == JKind::Object);
            if result.is_none() && error.is_none() {
                return Err(invalid(id));
            }
            Ok(Msg {
                kind: Kind::Response,
                result,
                error,
                ..base
            })
        }
        (None, None) => Err(invalid(None)),
    }
}

impl<'a> Msg<'a> {
    pub fn method_is(&self, m: &str) -> bool {
        self.method.is_some_and(|x| x.is(m))
    }

    /// The integer id, if it is one.
    pub fn int_id(&self) -> Option<i64> {
        self.id.and_then(|i| i.as_i64())
    }

    /// `params`, or an empty view when absent.
    pub fn param(&self, key: &str) -> Option<Val<'a>> {
        self.params.and_then(|p| p.get(key))
    }

    pub fn error_code(&self) -> Option<i64> {
        self.error.and_then(|e| e.get("code")).and_then(|c| c.as_i64())
    }

    pub fn error_message(&self) -> Option<JStr<'a>> {
        self.error.and_then(|e| e.str_at("message"))
    }
}

fn header<'w, 's>(w: &'w mut Writer<'s>) -> &'w mut Writer<'s> {
    w.obj().kv("jsonrpc", "2.0")
}

/// `{"jsonrpc":"2.0","id":ID,"method":M,"params":...}`. `params` writes one value.
pub fn request(sink: &mut dyn Sink, id: i64, method: &str, params: impl FnOnce(&mut Writer<'_>)) -> Result<(), Full> {
    let mut w = Writer::new(sink);
    header(&mut w).key("id").int(id).kv("method", method).key("params");
    params(&mut w);
    w.end_obj();
    w.finish()
}

/// Notification. `params` writes one value.
pub fn notification(sink: &mut dyn Sink, method: &str, params: impl FnOnce(&mut Writer<'_>)) -> Result<(), Full> {
    let mut w = Writer::new(sink);
    header(&mut w).kv("method", method).key("params");
    params(&mut w);
    w.end_obj();
    w.finish()
}

/// Notification without params.
pub fn notification_bare(sink: &mut dyn Sink, method: &str) -> Result<(), Full> {
    let mut w = Writer::new(sink);
    header(&mut w).kv("method", method).end_obj();
    w.finish()
}

/// Success response. `id_raw` is the request's id text ([`Val::raw`]).
pub fn ok(sink: &mut dyn Sink, id_raw: &str, result: impl FnOnce(&mut Writer<'_>)) -> Result<(), Full> {
    let mut w = Writer::new(sink);
    header(&mut w).key("id").raw(id_raw).key("result");
    result(&mut w);
    w.end_obj();
    w.finish()
}

/// Error response. Uses `null` when there is no id.
pub fn err(sink: &mut dyn Sink, id_raw: Option<&str>, code: i64, message: &str) -> Result<(), Full> {
    let mut w = Writer::new(sink);
    header(&mut w).key("id").raw(id_raw.unwrap_or("null"));
    w.key("error")
        .obj()
        .key("code")
        .int(code)
        .kv("message", message)
        .end_obj();
    w.end_obj();
    w.finish()
}

/// Replies to a [`Bad`] message.
pub fn reply_bad(sink: &mut dyn Sink, bad: &Bad<'_>) -> Result<(), Full> {
    err(sink, bad.id.map(|i| i.raw()), bad.code, bad.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::Buf;

    #[test]
    fn kinds() {
        let m = parse(r#"{"jsonrpc":"2.0","id":1,"method":"x"}"#).unwrap();
        assert_eq!(m.kind, Kind::Request);
        assert!(m.method_is("x"));
        assert_eq!(m.int_id(), Some(1));
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","method":"x","params":{}}"#).unwrap().kind,
            Kind::Notification
        );
        let r = parse(r#"{"jsonrpc":"2.0","id":"a","result":3}"#).unwrap();
        assert_eq!(r.kind, Kind::Response);
        assert_eq!(r.id.unwrap().raw(), "\"a\"");
        let e = parse(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-1,"message":"m"}}"#).unwrap();
        assert_eq!(e.error_code(), Some(-1));
        assert!(e.error_message().unwrap().is("m"));
    }

    #[test]
    fn errors() {
        assert_eq!(parse("{").unwrap_err().code, PARSE_ERROR);
        assert_eq!(parse(r#"{"id":1,"method":"x"}"#).unwrap_err().id.unwrap().raw(), "1");
        assert_eq!(
            parse(r#"{"jsonrpc":"2.0","id":1,"method":"x","params":3}"#)
                .unwrap_err()
                .code,
            INVALID_REQUEST
        );
        assert!(
            parse(r#"{"jsonrpc":"2.0","id":[1],"method":"x"}"#)
                .unwrap_err()
                .id
                .is_none()
        );
        assert!(parse(r#"{"jsonrpc":"2.0","id":1}"#).is_err());
        assert!(parse(r#"{"jsonrpc":"2.0","id":1.5,"method":"x"}"#).is_err());
    }

    #[test]
    fn writing() {
        let mut b = Buf::<256>::new();
        request(&mut b, 7, "m", |w| {
            w.obj().kv("a", "b").end_obj();
        })
        .unwrap();
        let m = parse(b.as_str()).unwrap();
        assert_eq!((m.kind, m.int_id()), (Kind::Request, Some(7)));
        assert!(m.param("a").unwrap().as_str().unwrap().is("b"));

        let mut b = Buf::<256>::new();
        ok(&mut b, "\"q\"", |w| {
            w.int(3);
        })
        .unwrap();
        assert_eq!(b.as_str(), r#"{"jsonrpc":"2.0","id":"q","result":3}"#);

        let mut b = Buf::<256>::new();
        err(&mut b, None, METHOD_NOT_FOUND, "nope").unwrap();
        let m = parse(b.as_str()).unwrap();
        assert_eq!(m.error_code(), Some(METHOD_NOT_FOUND));
        assert!(m.id.unwrap().is_null());

        let mut b = Buf::<256>::new();
        notification_bare(&mut b, "notifications/initialized").unwrap();
        assert_eq!(parse(b.as_str()).unwrap().kind, Kind::Notification);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::sink::Buf;

    /// An integer id written in a response is read back unchanged.
    #[kani::proof]
    #[kani::unwind(48)]
    fn int_id_round_trips() {
        let id: i64 = kani::any();
        let mut idb = Buf::<24>::new();
        assert!(crate::sink::put_i64(&mut idb, id).is_ok());
        let mut out = Buf::<64>::new();
        assert!(
            ok(&mut out, idb.as_str(), |w| {
                w.null();
            })
            .is_ok()
        );
        let m = parse(out.as_str());
        assert!(m.is_ok_and(|m| m.int_id() == Some(id)));
    }
}
