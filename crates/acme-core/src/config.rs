//! Configuration files. No allocation: a [`Config`] is a view into the file text.
//!
//! - Global: `~/.config/acme/config.json`. Full control.
//! - Project: `.acme/config.json` in the project root. It can only make the
//!   policy stricter: it can add deny entries, turn off tools, pick a
//!   stricter permission mode, and move to the on-device model. It cannot
//!   trust folders, allow commands, start MCP servers, or move to Private
//!   Cloud Compute. A cloned repository must not be able to give itself more
//!   power or send data off the Mac.

use crate::json::{self, JStr, Kind, Val};
use crate::models::{Choice, ModelId};
use crate::policy::Mode;
use crate::sink::{Full, Sink};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config<'a> {
    pub permission: Option<Mode>,
    /// `on-device`, `pcc`, or `auto`.
    pub model: Option<Choice>,
    pub trusted: Option<Val<'a>>,
    pub allow: Option<Val<'a>>,
    pub deny: Option<Val<'a>>,
    /// Group names (`files`), tool names (`run_command`), `mcp`, or `server.tool`.
    pub disable: Option<Val<'a>>,
    pub persona: Option<JStr<'a>>,
    pub mcp_servers: Option<Val<'a>>,
    pub agents_md_budget: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<'a> {
    Json(json::Error),
    NotObject,
    /// This key must be a list of strings.
    NotStringList(&'static str),
    NotString(&'static str),
    UnknownPermission(JStr<'a>),
    UnknownModel(JStr<'a>),
    BadBudget,
    ServersNotObject,
    BadServerName(JStr<'a>),
    ServerNeedsCommand(JStr<'a>),
    /// `args` or `env` of this server has the wrong shape.
    BadServerField(JStr<'a>, &'static str),
}

impl Error<'_> {
    pub fn put_description(&self, s: &mut dyn Sink) -> Result<(), Full> {
        let named = |s: &mut dyn Sink, pre: &str, n: &JStr<'_>, post: &str| -> Result<(), Full> {
            s.put(pre)?;
            n.decode_into(s)?;
            s.put(post)
        };
        match self {
            Error::Json(e) => {
                s.put("invalid JSON at byte ")?;
                crate::sink::put_u64(s, e.offset as u64)
            }
            Error::NotObject => s.put("config must be a JSON object"),
            Error::NotStringList(k) => {
                s.put("`")?;
                s.put(k)?;
                s.put("` must be a list of strings")
            }
            Error::NotString(k) => {
                s.put("`")?;
                s.put(k)?;
                s.put("` must be a string")
            }
            Error::UnknownPermission(v) => named(s, "unknown permission mode `", v, "`"),
            Error::UnknownModel(v) => named(s, "unknown model `", v, "` (use on-device, pcc, or auto)"),
            Error::BadBudget => s.put("`agentsMd.budget` must be a whole number, 0 or more"),
            Error::ServersNotObject => s.put("`mcpServers` must be an object"),
            Error::BadServerName(n) => named(s, "bad MCP server name `", n, "` (use letters, digits, - and _)"),
            Error::ServerNeedsCommand(n) => named(s, "MCP server `", n, "` needs a `command`"),
            Error::BadServerField(n, f) => {
                named(s, "MCP server `", n, "`: `")?;
                s.put(f)?;
                s.put(if *f == "env" {
                    "` must be an object of strings"
                } else {
                    "` must be a list of strings"
                })
            }
        }
    }
}

fn string_list<'a>(v: Option<Val<'a>>, key: &'static str) -> Result<Option<Val<'a>>, Error<'a>> {
    match v {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) if v.kind() == Kind::Array && v.items().all(|i| i.kind() == Kind::String) => Ok(Some(v)),
        Some(_) => Err(Error::NotStringList(key)),
    }
}

/// The strings of a list checked by [`parse`].
pub fn strings<'a>(v: Option<Val<'a>>) -> impl Iterator<Item = JStr<'a>> {
    v.into_iter().flat_map(|v| v.items()).filter_map(|i| i.as_str())
}

pub fn valid_server_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn valid_server_name_j(n: &JStr<'_>) -> bool {
    n.plain().is_some_and(valid_server_name)
}

/// One `mcpServers` entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpServer<'a> {
    pub name: JStr<'a>,
    pub command: JStr<'a>,
    /// List of strings, or `None`.
    pub args: Option<Val<'a>>,
    /// Object of strings, or `None`.
    pub env: Option<Val<'a>>,
}

impl<'a> McpServer<'a> {
    pub fn args(&self) -> impl Iterator<Item = JStr<'a>> {
        strings(self.args)
    }

    pub fn env(&self) -> impl Iterator<Item = (JStr<'a>, JStr<'a>)> {
        self.env
            .into_iter()
            .flat_map(|e| e.members())
            .filter_map(|(k, v)| Some((k, v.as_str()?)))
    }
}

fn check_server<'a>(name: JStr<'a>, v: Val<'a>) -> Result<McpServer<'a>, Error<'a>> {
    if !valid_server_name_j(&name) {
        return Err(Error::BadServerName(name));
    }
    let command = v
        .str_at("command")
        .filter(|c| !c.is_empty())
        .ok_or(Error::ServerNeedsCommand(name))?;
    let args = string_list(v.get("args"), "args").map_err(|_| Error::BadServerField(name, "args"))?;
    let env = match v.get("env") {
        None => None,
        Some(e) if e.is_null() => None,
        Some(e) if e.kind() == Kind::Object && e.members().all(|(_, x)| x.kind() == Kind::String) => Some(e),
        Some(_) => return Err(Error::BadServerField(name, "env")),
    };
    Ok(McpServer {
        name,
        command,
        args,
        env,
    })
}

impl<'a> Config<'a> {
    pub fn mcp_servers(&self) -> impl Iterator<Item = McpServer<'a>> {
        self.mcp_servers
            .into_iter()
            .flat_map(|s| s.members())
            .filter_map(|(n, v)| check_server(n, v).ok())
    }

    pub fn trusted(&self) -> impl Iterator<Item = JStr<'a>> {
        strings(self.trusted)
    }

    pub fn allow(&self) -> impl Iterator<Item = JStr<'a>> {
        strings(self.allow)
    }

    pub fn deny(&self) -> impl Iterator<Item = JStr<'a>> {
        strings(self.deny)
    }

    pub fn disable(&self) -> impl Iterator<Item = JStr<'a>> {
        strings(self.disable)
    }
}

pub fn parse(text: &str) -> Result<Config<'_>, Error<'_>> {
    let v = json::parse(text).map_err(Error::Json)?;
    if v.kind() != Kind::Object {
        return Err(Error::NotObject);
    }
    let mut c = Config::default();
    if let Some(p) = v.get("permission") {
        let s = p.as_str().ok_or(Error::NotString("permission"))?;
        c.permission = Some(s.plain().and_then(Mode::parse).ok_or(Error::UnknownPermission(s))?);
    }
    if let Some(m) = v.get("model") {
        let s = m.as_str().ok_or(Error::NotString("model"))?;
        c.model = Some(s.plain().and_then(Choice::parse).ok_or(Error::UnknownModel(s))?);
    }
    c.trusted = string_list(v.get("trusted"), "trusted")?;
    c.allow = string_list(v.get("allow"), "allow")?;
    c.deny = string_list(v.get("deny"), "deny")?;
    c.disable = string_list(v.get("disable"), "disable")?;
    if let Some(p) = v.get("persona") {
        c.persona = Some(p.as_str().ok_or(Error::NotString("persona"))?);
    }
    if let Some(b) = v.path(&["agentsMd", "budget"]) {
        c.agents_md_budget = Some(b.as_i64().and_then(|n| u64::try_from(n).ok()).ok_or(Error::BadBudget)?);
    }
    match v.get("mcpServers") {
        None => {}
        Some(s) if s.is_null() => {}
        Some(s) if s.kind() == Kind::Object => {
            for (name, server) in s.members() {
                check_server(name, server)?;
            }
            c.mcp_servers = Some(s);
        }
        Some(_) => return Err(Error::ServersNotObject),
    }
    Ok(c)
}

/// Strictness rank. Higher is stricter.
pub fn strictness(m: Mode) -> u8 {
    match m {
        Mode::Bypass => 0,
        Mode::Trusted => 1,
        Mode::Allowlist => 2,
        Mode::Ask => 3,
    }
}

/// Settings a project config may change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Base {
    pub permission: Option<Mode>,
    pub model: Option<Choice>,
    pub agents_md_budget: Option<u64>,
}

/// Project settings acme ignored, so the user can be told.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ignored {
    pub looser_permission: Option<Mode>,
    pub trusted: bool,
    pub allow: bool,
    pub mcp_servers: bool,
    pub model: Option<Choice>,
}

impl Ignored {
    pub fn count(&self) -> usize {
        usize::from(self.looser_permission.is_some())
            + usize::from(self.trusted)
            + usize::from(self.allow)
            + usize::from(self.mcp_servers)
            + usize::from(self.model.is_some())
    }

    /// Calls `f` with one sentence per ignored setting.
    pub fn each(&self, mut f: impl FnMut(&str, &str)) {
        if let Some(m) = self.looser_permission {
            f("project config asked for a looser permission mode; ignored: ", m.name());
        }
        if self.trusted {
            f("project config cannot trust folders; `trusted` ignored", "");
        }
        if self.allow {
            f("project config cannot allow commands; `allow` ignored", "");
        }
        if self.mcp_servers {
            f("project config cannot start MCP servers; `mcpServers` ignored", "");
        }
        if let Some(c) = self.model {
            f("project config cannot choose this model; ignored: ", c.name());
        }
    }
}

/// Applies the parts of a project config that may only tighten `base`.
/// The caller also adds the project's `deny`, `disable`, and `persona`.
pub fn apply_project(base: Base, project: &Config<'_>) -> (Base, Ignored) {
    let mut out = base;
    let mut ignored = Ignored::default();
    if let Some(m) = project.permission {
        let cur = base.permission.unwrap_or(Mode::Trusted);
        if strictness(m) >= strictness(cur) {
            out.permission = Some(m);
        } else {
            ignored.looser_permission = Some(m);
        }
    }
    ignored.trusted = project.trusted().next().is_some();
    ignored.allow = project.allow().next().is_some();
    ignored.mcp_servers = project.mcp_servers().next().is_some();
    // Private Cloud Compute sends data off the Mac and spends quota, so a
    // project may move to the on-device model but not away from it.
    match project.model {
        Some(Choice::Fixed(ModelId::OnDevice)) => out.model = project.model,
        Some(other) => ignored.model = Some(other),
        None => {}
    }
    if let Some(b) = project.agents_md_budget {
        out.agents_md_budget = Some(base.agents_md_budget.map_or(b, |cur| cur.min(b)));
    }
    (out, ignored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::Buf;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    const FULL: &str = r#"{
        "permission": "allowlist",
        "trusted": ["/w"],
        "allow": ["git"],
        "deny": ["rm"],
        "disable": ["shell"],
        "persona": "reviewer",
        "model": "auto",
        "agentsMd": {"budget": 1000},
        "mcpServers": {"fs": {"command": "npx", "args": ["-y", "srv"], "env": {"A": "1"}}}
    }"#;

    fn err_text(t: &str) -> String {
        let mut b = Buf::<256>::new();
        parse(t).unwrap_err().put_description(&mut b).unwrap();
        b.as_str().to_string()
    }

    #[test]
    fn parses() {
        let c = parse(FULL).unwrap();
        assert_eq!(c.permission, Some(Mode::Allowlist));
        let s = c.mcp_servers().next().unwrap();
        assert!(s.name.is("fs") && s.command.is("npx"));
        assert_eq!(s.args().count(), 2);
        let (k, v) = s.env().next().unwrap();
        assert!(k.is("A") && v.is("1"));
        assert_eq!(c.agents_md_budget, Some(1000));
        assert_eq!(c.model, Some(Choice::Auto));
        assert!(c.persona.unwrap().is("reviewer"));
        assert_eq!(c.deny().count(), 1);
        assert_eq!(parse("{}").unwrap(), Config::default());
    }

    #[test]
    fn rejects() {
        for (bad, msg) in [
            ("[]", "config must be a JSON object"),
            (r#"{"permission":"root"}"#, "unknown permission mode `root`"),
            (r#"{"allow":"git"}"#, "`allow` must be a list of strings"),
            (r#"{"allow":[1]}"#, "`allow` must be a list of strings"),
            (
                r#"{"mcpServers":{"a b":{"command":"x"}}}"#,
                "bad MCP server name `a b` (use letters, digits, - and _)",
            ),
            (r#"{"mcpServers":{"a":{}}}"#, "MCP server `a` needs a `command`"),
            (
                r#"{"mcpServers":{"a":{"command":"x","args":[1]}}}"#,
                "MCP server `a`: `args` must be a list of strings",
            ),
            (
                r#"{"agentsMd":{"budget":-1}}"#,
                "`agentsMd.budget` must be a whole number, 0 or more",
            ),
            (
                r#"{"model":"gpt"}"#,
                "unknown model `gpt` (use on-device, pcc, or auto)",
            ),
        ] {
            assert_eq!(err_text(bad), msg, "{bad}");
        }
    }

    #[test]
    fn project_only_tightens() {
        let base = Base {
            permission: Some(Mode::Allowlist),
            ..Base::default()
        };
        let proj = parse(
            r#"{"permission":"bypass","trusted":["/"],"allow":["*"],"deny":["curl"],"model":"pcc","mcpServers":{"x":{"command":"y"}}}"#,
        )
        .unwrap();
        let (out, ignored) = apply_project(base, &proj);
        assert_eq!(ignored.count(), 5);
        assert_eq!(out.permission, Some(Mode::Allowlist));
        assert_eq!(out.model, None);
        let mut lines = 0;
        ignored.each(|_, _| lines += 1);
        assert_eq!(lines, 5);
        let (out, ignored) = apply_project(out, &parse(r#"{"model":"on-device","permission":"ask"}"#).unwrap());
        assert_eq!(ignored.count(), 0);
        assert_eq!(out.model, Some(Choice::Fixed(ModelId::OnDevice)));
        assert_eq!(out.permission, Some(Mode::Ask));
        let (out, _) = apply_project(
            Base {
                agents_md_budget: Some(10),
                ..Base::default()
            },
            &parse(r#"{"agentsMd":{"budget":99}}"#).unwrap(),
        );
        assert_eq!(out.agents_md_budget, Some(10));
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    fn mode(n: u8) -> Mode {
        match n % 4 {
            0 => Mode::Bypass,
            1 => Mode::Trusted,
            2 => Mode::Allowlist,
            _ => Mode::Ask,
        }
    }

    /// A project config never lowers the permission mode.
    #[kani::proof]
    #[kani::unwind(4)]
    fn project_never_loosens() {
        let base_mode = mode(kani::any());
        let proj_mode = mode(kani::any());
        let base = Base {
            permission: Some(base_mode),
            ..Base::default()
        };
        let proj = Config {
            permission: Some(proj_mode),
            ..Config::default()
        };
        let (out, _) = apply_project(base, &proj);
        let after = out.permission.unwrap_or(Mode::Bypass);
        assert!(strictness(after) >= strictness(base_mode));
    }
}
