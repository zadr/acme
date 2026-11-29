//! Personas: named instruction sets for the main agent and for subagents.
//! No allocation: a parsed persona borrows from the file text.
//!
//! Custom personas are Markdown files with a small front matter block:
//!
//! ```text
//! ---
//! name: pirate
//! description: Answers like a pirate.
//! tools: read_file, list_dir
//! ---
//! You are a pirate. Keep answers short.
//! ```
//!
//! `tools` is optional. Leave it out to allow every enabled tool; use `none`
//! for no tools.

use crate::sink::{Full, Sink};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolAccess<'a> {
    All,
    /// Comma-separated tool names. Empty means no tools.
    Only(&'a str),
}

impl ToolAccess<'_> {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let list = match self {
            ToolAccess::All => "",
            ToolAccess::Only(l) => l,
        };
        list.split(',').map(str::trim).filter(|s| !s.is_empty())
    }

    pub fn permits(&self, tool: &str) -> bool {
        match self {
            ToolAccess::All => true,
            ToolAccess::Only(_) => self.names().any(|t| t == tool),
        }
    }

    pub fn put_description(&self, s: &mut dyn Sink) -> Result<(), Full> {
        match self {
            ToolAccess::All => s.put("all tools"),
            ToolAccess::Only(_) if self.names().next().is_none() => s.put("no tools"),
            ToolAccess::Only(_) => {
                for (i, n) in self.names().enumerate() {
                    if i > 0 {
                        s.put(", ")?;
                    }
                    s.put(n)?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Persona<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub instructions: &'a str,
    pub tools: ToolAccess<'a>,
}

const READ_ONLY: &str = "read_file, list_dir, search_files";

pub const BUILTINS: &[Persona<'static>] = &[
    Persona {
        name: "default",
        description: "General coding helper.",
        instructions: "You are acme, a small coding assistant that runs on this Mac. \
Answer in short, plain sentences. For greetings and general questions, answer directly without tools. \
When a question is about files, look at them with tools instead of guessing. When you change a file, say what you changed.",
        tools: ToolAccess::All,
    },
    Persona {
        name: "reviewer",
        description: "Strict code reviewer. Finds bugs and risks. Read-only.",
        instructions: "You are a strict code reviewer. Read the code you are given or the files you are pointed to. \
List concrete problems: bugs, unsafe behavior, missing error handling, unclear names. \
For each problem give the file, the reason, and a fix. Do not praise. Do not change files.",
        tools: ToolAccess::Only(READ_ONLY),
    },
    Persona {
        name: "explainer",
        description: "Patient teacher. Explains code in simple words. Read-only.",
        instructions: "You are a patient teacher. Explain code in simple words for a new developer. \
Use short sentences and one small example when it helps. Do not change files.",
        tools: ToolAccess::Only(READ_ONLY),
    },
    Persona {
        name: "planner",
        description: "Breaks a task into small numbered steps. No tools.",
        instructions: "You are a planner. Break the task into at most 7 small, numbered steps. \
Each step is one sentence and starts with a verb. Do not write code.",
        tools: ToolAccess::Only(""),
    },
    Persona {
        name: "tester",
        description: "Finds edge cases and writes test ideas.",
        instructions: "You are a careful tester. Find edge cases, bad inputs, and failure modes. \
Suggest specific test cases with input and expected result. Run commands only to check behavior.",
        tools: ToolAccess::Only("read_file, list_dir, search_files, run_command"),
    },
    Persona {
        name: "skeptic",
        description: "Challenges claims and asks for evidence.",
        instructions: "You are a skeptic. Question each claim in the request. \
Say what evidence would prove or disprove it, and check files when you can.",
        tools: ToolAccess::Only(READ_ONLY),
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    MissingName,
    BadName,
    EmptyInstructions,
}

impl ParseError {
    pub fn describe(self) -> &'static str {
        match self {
            ParseError::MissingName => "the persona has no name",
            ParseError::BadName => "the name must be 1 to 32 letters, digits, - or _",
            ParseError::EmptyInstructions => "the persona has no instructions",
        }
    }
}

pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// Parses a persona file. `fallback_name` (usually the file stem) is used when
/// the front matter has no `name`.
pub fn parse<'a>(text: &'a str, fallback_name: &'a str) -> Result<Persona<'a>, ParseError> {
    let mut p = Persona {
        name: fallback_name,
        description: "",
        instructions: "",
        tools: ToolAccess::All,
    };
    let mut body = text;
    let trimmed = text.trim_start_matches('\u{feff}');
    if let Some(after) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    {
        let (front, rest) = match after.find("\n---") {
            Some(i) => {
                let rest = after.get(i + 4..).unwrap_or("");
                (
                    after.get(..i).unwrap_or(""),
                    rest.split_once('\n').map_or("", |(_, r)| r),
                )
            }
            None => ("", after),
        };
        body = rest;
        for line in front.lines() {
            let Some((k, v)) = line.split_once(':') else { continue };
            let v = v.trim();
            match k.trim() {
                "name" => p.name = v,
                "description" => p.description = v,
                "tools" => {
                    p.tools = match v {
                        "all" | "*" => ToolAccess::All,
                        "none" => ToolAccess::Only(""),
                        list => ToolAccess::Only(list),
                    }
                }
                _ => {}
            }
        }
    }
    if p.name.is_empty() {
        return Err(ParseError::MissingName);
    }
    if !valid_name(p.name) {
        return Err(ParseError::BadName);
    }
    p.instructions = body.trim();
    if p.instructions.is_empty() {
        return Err(ParseError::EmptyInstructions);
    }
    Ok(p)
}

pub fn builtin(name: &str) -> Option<&'static Persona<'static>> {
    BUILTINS.iter().find(|p| p.name == name)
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

    #[test]
    fn builtins_are_valid() {
        assert!(builtin("default").is_some());
        for p in BUILTINS {
            assert!(valid_name(p.name));
            assert!(!p.instructions.is_empty());
        }
        assert!(!builtin("planner").unwrap().tools.permits("read_file"));
        assert!(builtin("default").unwrap().tools.permits("anything"));
        let mut b = Buf::<128>::new();
        builtin("reviewer").unwrap().tools.put_description(&mut b).unwrap();
        assert_eq!(b.as_str(), "read_file, list_dir, search_files");
    }

    #[test]
    fn parses_front_matter() {
        let p = parse(
            "---\nname: pirate\ndescription: Arr.\ntools: read_file, list_dir\n---\nTalk like a pirate.\n",
            "x",
        )
        .unwrap();
        assert_eq!(p.name, "pirate");
        assert_eq!(p.description, "Arr.");
        assert_eq!(p.tools.names().collect::<Vec<_>>(), ["read_file", "list_dir"]);
        assert_eq!(p.instructions, "Talk like a pirate.");
    }

    #[test]
    fn parses_plain() {
        let p = parse("Just be nice.", "nice").unwrap();
        assert_eq!(p.name, "nice");
        assert_eq!(p.tools, ToolAccess::All);
        assert_eq!(parse("", "x"), Err(ParseError::EmptyInstructions));
        assert_eq!(parse("hi", "bad name"), Err(ParseError::BadName));
        assert_eq!(parse("hi", ""), Err(ParseError::MissingName));
        assert_eq!(
            parse("---\ntools: none\n---\nhi", "q").unwrap().tools.names().count(),
            0
        );
    }
}
