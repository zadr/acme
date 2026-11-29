//! Built-in tools. They are served as the built-in MCP server `acme`, and each
//! group can be turned off. No allocation: schemas are static JSON text, and
//! parsed calls are views into the model's JSON arguments.
//!
//! Descriptions are short on purpose: every tool schema uses some of the
//! model's context window.

use crate::json::{JStr, Kind as JKind, Val, Writer};
use crate::sink::{Full, Sink};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    AgentsMd,
    Files,
    Shell,
    Subagents,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::AgentsMd, Group::Files, Group::Shell, Group::Subagents];

    pub fn name(self) -> &'static str {
        match self {
            Group::AgentsMd => "agents_md",
            Group::Files => "files",
            Group::Shell => "shell",
            Group::Subagents => "subagents",
        }
    }

    pub fn parse(s: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.name() == s)
    }
}

/// ACP tool kinds, used by editors to pick icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Read,
    Edit,
    Search,
    Execute,
    Think,
    Other,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Read => "read",
            Kind::Edit => "edit",
            Kind::Search => "search",
            Kind::Execute => "execute",
            Kind::Think => "think",
            Kind::Other => "other",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolDef {
    pub name: &'static str,
    pub group: Group,
    pub description: &'static str,
    /// JSON Schema for the arguments. For `delegate`, the persona list is added when written.
    pub parameters: &'static str,
    pub kind: Kind,
}

/// The two JSON shapes a tool list is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// `{name, description, inputSchema}`
    Mcp,
    /// `{name, description, parameters}` for the Swift bridge.
    Bridge,
}

pub const BUILTIN: &[ToolDef] = &[
    ToolDef {
        name: "load_agents_md",
        group: Group::AgentsMd,
        description: "Read the AGENTS.md project instructions that apply to a folder.",
        parameters: r#"{"type":"object","properties":{"path":{"type":"string","description":"Folder. Default: current folder."}},"required":[]}"#,
        kind: Kind::Read,
    },
    ToolDef {
        name: "read_file",
        group: Group::Files,
        description: "Read a text file.",
        parameters: r#"{"type":"object","properties":{"path":{"type":"string","description":"File path"}},"required":["path"]}"#,
        kind: Kind::Read,
    },
    ToolDef {
        name: "list_dir",
        group: Group::Files,
        description: "List files in a folder.",
        parameters: r#"{"type":"object","properties":{"path":{"type":"string","description":"Folder path. Default: current folder."}},"required":[]}"#,
        kind: Kind::Read,
    },
    ToolDef {
        name: "search_files",
        group: Group::Files,
        description: "Find lines that contain text, in files under a folder.",
        parameters: r#"{"type":"object","properties":{"text":{"type":"string","description":"Text to find"},"path":{"type":"string","description":"Folder. Default: current folder."}},"required":["text"]}"#,
        kind: Kind::Search,
    },
    ToolDef {
        name: "write_file",
        group: Group::Files,
        description: "Create or replace a text file.",
        parameters: r#"{"type":"object","properties":{"path":{"type":"string","description":"File path"},"content":{"type":"string","description":"Full new content"}},"required":["path","content"]}"#,
        kind: Kind::Edit,
    },
    ToolDef {
        name: "edit_file",
        group: Group::Files,
        description: "Replace one exact piece of text in a file.",
        parameters: r#"{"type":"object","properties":{"path":{"type":"string","description":"File path"},"old":{"type":"string","description":"Exact text to replace"},"new":{"type":"string","description":"New text"}},"required":["path","old","new"]}"#,
        kind: Kind::Edit,
    },
    ToolDef {
        name: "run_command",
        group: Group::Shell,
        description: "Run a shell command in the current folder and return its output.",
        parameters: r#"{"type":"object","properties":{"command":{"type":"string","description":"Command for /bin/sh"}},"required":["command"]}"#,
        kind: Kind::Execute,
    },
    ToolDef {
        name: "delegate",
        group: Group::Subagents,
        description: "Give a task to a helper with its own persona. Returns the helper's answer.",
        parameters: "",
        kind: Kind::Think,
    },
];

pub fn def(name: &str) -> Option<&'static ToolDef> {
    BUILTIN.iter().find(|d| d.name == name)
}

pub fn group_of(tool: &str) -> Option<Group> {
    def(tool).map(|d| d.group)
}

impl ToolDef {
    /// Writes the definition. `personas` is used by `delegate` only.
    pub fn write(&self, w: &mut Writer<'_>, shape: Shape, personas: &mut dyn Iterator<Item = &str>) {
        w.obj().kv("name", self.name).kv("description", self.description);
        w.key(match shape {
            Shape::Mcp => "inputSchema",
            Shape::Bridge => "parameters",
        });
        if self.name == "delegate" {
            w.obj().kv("type", "object").key("properties").obj();
            w.key("persona")
                .obj()
                .kv("type", "string")
                .kv("description", "Which helper to use")
                .key("enum")
                .arr();
            for p in personas {
                w.str(p);
            }
            w.end_arr().end_obj();
            w.key("task")
                .obj()
                .kv("type", "string")
                .kv("description", "Full task for the helper")
                .end_obj();
            w.end_obj()
                .key("required")
                .arr()
                .str("persona")
                .str("task")
                .end_arr()
                .end_obj();
        } else {
            w.raw(self.parameters);
        }
        w.end_obj();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call<'a> {
    LoadAgentsMd {
        path: Option<JStr<'a>>,
    },
    ReadFile {
        path: JStr<'a>,
    },
    ListDir {
        path: Option<JStr<'a>>,
    },
    SearchFiles {
        text: JStr<'a>,
        path: Option<JStr<'a>>,
    },
    WriteFile {
        path: JStr<'a>,
        content: JStr<'a>,
    },
    EditFile {
        path: JStr<'a>,
        old: JStr<'a>,
        new: JStr<'a>,
    },
    RunCommand {
        command: JStr<'a>,
    },
    Delegate {
        persona: JStr<'a>,
        task: JStr<'a>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallError<'a> {
    NotObject,
    Missing(&'static str),
    NotString(&'static str),
    EmptyCommand,
    Unknown(&'a str),
}

impl CallError<'_> {
    pub fn put_description(&self, s: &mut dyn Sink) -> Result<(), Full> {
        let quoted = |s: &mut dyn Sink, pre: &str, k: &str, post: &str| -> Result<(), Full> {
            s.put(pre)?;
            s.put(k)?;
            s.put(post)
        };
        match self {
            CallError::NotObject => s.put("arguments must be an object"),
            CallError::Missing(k) => quoted(s, "missing argument `", k, "`"),
            CallError::NotString(k) => quoted(s, "argument `", k, "` must be a string"),
            CallError::EmptyCommand => s.put("command is empty"),
            CallError::Unknown(n) => quoted(s, "unknown tool `", n, "`"),
        }
    }
}

fn req<'a>(args: Option<Val<'a>>, key: &'static str) -> Result<JStr<'a>, CallError<'a>> {
    match args.and_then(|a| a.get(key)) {
        Some(v) => v.as_str().ok_or(CallError::NotString(key)),
        None => Err(CallError::Missing(key)),
    }
}

fn opt<'a>(args: Option<Val<'a>>, key: &str) -> Option<JStr<'a>> {
    args.and_then(|a| a.str_at(key)).filter(|s| !s.is_empty())
}

/// Reads a call. `args` is the JSON arguments object (or `None`/null for none).
pub fn parse_call<'a>(name: &'a str, args: Option<Val<'a>>) -> Result<Call<'a>, CallError<'a>> {
    let args = args.filter(|a| !a.is_null());
    if args.is_some_and(|a| a.kind() != JKind::Object) {
        return Err(CallError::NotObject);
    }
    Ok(match name {
        "load_agents_md" => Call::LoadAgentsMd {
            path: opt(args, "path"),
        },
        "read_file" => Call::ReadFile {
            path: req(args, "path")?,
        },
        "list_dir" => Call::ListDir {
            path: opt(args, "path"),
        },
        "search_files" => Call::SearchFiles {
            text: req(args, "text")?,
            path: opt(args, "path"),
        },
        "write_file" => Call::WriteFile {
            path: req(args, "path")?,
            content: req(args, "content")?,
        },
        "edit_file" => Call::EditFile {
            path: req(args, "path")?,
            old: req(args, "old")?,
            new: req(args, "new")?,
        },
        "run_command" => {
            let command = req(args, "command")?;
            if command.chars().all(char::is_whitespace) {
                return Err(CallError::EmptyCommand);
            }
            Call::RunCommand { command }
        }
        "delegate" => Call::Delegate {
            persona: req(args, "persona")?,
            task: req(args, "task")?,
        },
        other => return Err(CallError::Unknown(other)),
    })
}

impl Call<'_> {
    pub fn name(&self) -> &'static str {
        match self {
            Call::LoadAgentsMd { .. } => "load_agents_md",
            Call::ReadFile { .. } => "read_file",
            Call::ListDir { .. } => "list_dir",
            Call::SearchFiles { .. } => "search_files",
            Call::WriteFile { .. } => "write_file",
            Call::EditFile { .. } => "edit_file",
            Call::RunCommand { .. } => "run_command",
            Call::Delegate { .. } => "delegate",
        }
    }

    /// Writes a short human title for UIs.
    pub fn put_title(&self, s: &mut dyn Sink) -> Result<(), Full> {
        let or_dot = |p: &Option<JStr<'_>>, s: &mut dyn Sink| match p {
            Some(p) => p.decode_into(s),
            None => s.put("."),
        };
        match self {
            Call::LoadAgentsMd { path } => {
                s.put("Load AGENTS.md ")?;
                or_dot(path, s)
            }
            Call::ReadFile { path } => {
                s.put("Read ")?;
                path.decode_into(s)
            }
            Call::ListDir { path } => {
                s.put("List ")?;
                or_dot(path, s)
            }
            Call::SearchFiles { text, .. } => {
                s.put("Search for \"")?;
                text.decode_into(s)?;
                s.put("\"")
            }
            Call::WriteFile { path, .. } => {
                s.put("Write ")?;
                path.decode_into(s)
            }
            Call::EditFile { path, .. } => {
                s.put("Edit ")?;
                path.decode_into(s)
            }
            Call::RunCommand { command } => {
                s.put("Run `")?;
                command.decode_into(s)?;
                s.put("`")
            }
            Call::Delegate { persona, .. } => {
                s.put("Ask ")?;
                persona.decode_into(s)
            }
        }
    }

    pub fn kind(&self) -> Kind {
        def(self.name()).map_or(Kind::Other, |d| d.kind)
    }
}

/// Index of `needle` in `hay` at or after `from`.
fn find_bytes(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    let last = hay.len() - needle.len();
    let mut i = from;
    while i <= last {
        let mut j = 0;
        while j < needle.len() && hay.get(i + j) == needle.get(j) {
            j += 1;
        }
        if j == needle.len() {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditError {
    EmptyOld,
    NotFound,
    NotUnique,
}

impl EditError {
    pub fn describe(self) -> &'static str {
        match self {
            EditError::EmptyOld => "`old` is empty",
            EditError::NotFound => "`old` text was not found",
            EditError::NotUnique => "`old` text is found more than once; add more context",
        }
    }
}

/// Where `old` is in `content`, when it is there exactly once.
pub fn find_unique(content: &str, old: &str) -> Result<usize, EditError> {
    if old.is_empty() {
        return Err(EditError::EmptyOld);
    }
    let (h, n) = (content.as_bytes(), old.as_bytes());
    let at = find_bytes(h, n, 0).ok_or(EditError::NotFound)?;
    if find_bytes(h, n, at + 1).is_some() {
        return Err(EditError::NotUnique);
    }
    Ok(at)
}

/// Writes `content` with the single `old` replaced by `new`.
pub fn apply_edit(content: &str, old: &str, new: &str, out: &mut dyn Sink) -> Result<Result<(), Full>, EditError> {
    let at = find_unique(content, old)?;
    Ok((|| {
        out.put(content.get(..at).unwrap_or(""))?;
        out.put(new)?;
        out.put(content.get(at + old.len()..).unwrap_or(""))
    })())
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

    fn edit(c: &str, o: &str, n: &str) -> Result<String, EditError> {
        let mut b = Buf::<256>::new();
        apply_edit(c, o, n, &mut b).map(|r| {
            r.unwrap();
            b.as_str().to_string()
        })
    }

    #[test]
    fn definitions_are_valid_json() {
        for d in BUILTIN {
            let mut b = Buf::<2048>::new();
            let mut w = Writer::new(&mut b);
            d.write(&mut w, Shape::Mcp, &mut ["reviewer", "planner"].into_iter());
            w.finish().unwrap();
            let v = json::parse(b.as_str()).unwrap();
            assert!(v.str_is("name", d.name));
            assert_eq!(
                v.path(&["inputSchema", "type"]).unwrap().as_str().unwrap().raw(),
                "object"
            );
            assert_eq!(group_of(d.name), Some(d.group));
        }
        let mut b = Buf::<2048>::new();
        let mut w = Writer::new(&mut b);
        def("delegate")
            .unwrap()
            .write(&mut w, Shape::Bridge, &mut ["reviewer"].into_iter());
        let v = json::parse(b.as_str()).unwrap();
        assert_eq!(
            v.path(&["parameters", "properties", "persona", "enum"])
                .unwrap()
                .items()
                .count(),
            1
        );
    }

    #[test]
    fn parse_calls() {
        let src = r#"{"path":"a.txt","n":1,"command":"  "}"#;
        let a = json::parse(src).unwrap();
        let Call::ReadFile { path } = parse_call("read_file", Some(a)).unwrap() else {
            panic!()
        };
        assert!(path.is("a.txt"));
        assert_eq!(parse_call("write_file", Some(a)), Err(CallError::Missing("content")));
        assert_eq!(parse_call("run_command", Some(a)), Err(CallError::EmptyCommand));
        let n = json::parse(r#"{"path":1}"#).unwrap();
        assert_eq!(parse_call("read_file", Some(n)), Err(CallError::NotString("path")));
        assert_eq!(parse_call("list_dir", None), Ok(Call::ListDir { path: None }));
        assert_eq!(parse_call("nope", Some(a)), Err(CallError::Unknown("nope")));
        assert_eq!(
            parse_call("read_file", Some(json::parse("3").unwrap())),
            Err(CallError::NotObject)
        );
        let mut b = Buf::<64>::new();
        parse_call("read_file", Some(a)).unwrap().put_title(&mut b).unwrap();
        assert_eq!(b.as_str(), "Read a.txt");
    }

    #[test]
    fn edits() {
        assert_eq!(edit("a b c", "b", "X").unwrap(), "a X c");
        assert_eq!(edit("a a", "a", "b"), Err(EditError::NotUnique));
        assert_eq!(edit("aaa", "aa", "b"), Err(EditError::NotUnique));
        assert_eq!(edit("a", "z", "b"), Err(EditError::NotFound));
        assert_eq!(edit("a", "", "b"), Err(EditError::EmptyOld));
        assert_eq!(edit("héllo", "é", "e").unwrap(), "hello");
    }

    #[test]
    fn find_matches_std() {
        let hay = "abcabcab";
        for needle in ["a", "bc", "cab", "abcabcab", "x", "abcabcabc"] {
            let ours = find_bytes(hay.as_bytes(), needle.as_bytes(), 0);
            assert_eq!(ours, hay.find(needle), "{needle}");
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::sink::Buf;

    #[kani::proof]
    fn group_names_round_trip() {
        let i: usize = kani::any_where(|i| *i < 4);
        let g = Group::ALL.get(i).copied().unwrap_or(Group::Files);
        assert_eq!(Group::parse(g.name()), Some(g));
    }

    /// Removing the one match of `old` shortens the text by exactly its length.
    #[kani::proof]
    #[kani::unwind(6)]
    fn edit_preserves_outside_text() {
        let c: [u8; 3] = kani::any();
        let o: u8 = kani::any();
        let (Ok(content), Ok(old)) = (
            core::str::from_utf8(&c),
            core::str::from_utf8(core::slice::from_ref(&o)),
        ) else {
            return;
        };
        let mut out = Buf::<8>::new();
        if let Ok(r) = apply_edit(content, old, "", &mut out) {
            assert!(r.is_ok());
            assert!(out.len() + old.len() == content.len());
        }
    }
}
