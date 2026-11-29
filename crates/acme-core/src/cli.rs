//! Command line parsing. No allocation: arguments are borrowed, and repeated
//! flags are passed to a callback, so there is no limit on how many there are.

use crate::models::Choice;
use crate::policy::Mode;
use crate::sink::{Full, Sink};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt<'a> {
    /// From `-p TEXT`.
    Text(&'a str),
    /// From the words after the options. Join them with spaces ([`words`]).
    Words,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command<'a> {
    /// Interactive chat, or one answer when `prompt` is set.
    Chat {
        prompt: Option<Prompt<'a>>,
    },
    /// Run as an ACP agent on stdin/stdout.
    Acp,
    /// Serve the built-in tools as an MCP server on stdin/stdout.
    Mcp,
    Personas,
    Tools,
    /// Models, availability, and quota.
    Models,
    Doctor,
    Help,
    Version,
}

/// A repeatable flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag<'a> {
    Trust(&'a str),
    Allow(&'a str),
    Deny(&'a str),
    /// One item of `--disable a,b`.
    Disable(&'a str),
    /// `--mcp NAME=COMMAND ARGS`: `argv` is split on spaces by the caller.
    Mcp {
        name: &'a str,
        argv: &'a str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options<'a> {
    pub command: Command<'a>,
    pub permission: Option<Mode>,
    pub persona: Option<&'a str>,
    pub model: Option<Choice>,
    /// Machine-readable output for `models`.
    pub json: bool,
    pub cwd: Option<&'a str>,
    pub no_config: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<'a> {
    UnknownOption(&'a str),
    NeedsValue(&'a str),
    BadPermission(&'a str),
    BadModel(&'a str),
    BadMcp(&'a str),
    PromptWithSubcommand,
    PromptTwice,
}

impl Error<'_> {
    pub fn put_description(&self, s: &mut dyn Sink) -> Result<(), Full> {
        let quoted = |s: &mut dyn Sink, pre: &str, v: &str, post: &str| -> Result<(), Full> {
            s.put(pre)?;
            s.put(v)?;
            s.put(post)
        };
        match self {
            Error::UnknownOption(o) => quoted(s, "unknown option `", o, "` (see acme --help)"),
            Error::NeedsValue(o) => quoted(s, "", o, " needs a value"),
            Error::BadPermission(v) => quoted(s, "unknown permission mode `", v, "`"),
            Error::BadModel(v) => quoted(s, "unknown model `", v, "` (use on-device, pcc, or auto)"),
            Error::BadMcp(v) => quoted(s, "bad --mcp value `", v, "` (use NAME=COMMAND ARGS)"),
            Error::PromptWithSubcommand => s.put("-p cannot be used with a subcommand"),
            Error::PromptTwice => s.put("give the prompt with -p or as words, not both"),
        }
    }
}

pub const HELP: &str = "acme - a small coding agent on Apple Foundation Models

USAGE
  acme [OPTIONS]              Start a chat
  acme [OPTIONS] -p PROMPT    Answer one prompt and exit
  acme [OPTIONS] PROMPT...    Same as -p
  acme acp                    Run as an ACP agent (stdin/stdout)
  acme mcp                    Serve built-in tools over MCP (stdin/stdout)
  acme personas               List personas
  acme tools                  List tools
  acme models [--json]        List models, their context size, and quota
  acme doctor                 Check that the model is available

OPTIONS
  -p, --prompt TEXT        One prompt, then exit
  --permission MODE        bypass | trusted | allowlist | ask   (default: trusted)
  --trust DIR              Trust a folder (repeat). The project folder is trusted in 'trusted' mode
  --allow PROGRAM          Allow a program, for example git or cargo* (repeat)
  --deny PROGRAM           Never run a program (repeat). Wins over everything
  --disable NAME           Turn off agents_md | files | shell | subagents | mcp | a tool name (repeat)
  --persona NAME           Persona for the main agent (default: default)
  -m, --model MODEL        on-device | pcc | auto   (default: on-device)
                           pcc is Private Cloud Compute (macOS 27+, has a quota).
                           auto uses pcc while quota remains, else on-device
  --mcp 'NAME=CMD ARGS'    Add an MCP server (repeat)
  -C, --cwd DIR            Work in DIR
  --no-config              Ignore config files
  -h, --help               Show this help
  -V, --version            Show the version
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    Opt(&'a str, Option<&'a str>),
}

/// Splits arguments into words and options with their values.
struct Tokens<'a> {
    args: &'a [&'a str],
    i: usize,
    only_words: bool,
}

/// Options that take a value.
const WITH_VALUE: &[&str] = &[
    "-p",
    "--prompt",
    "--permission",
    "--trust",
    "--allow",
    "--deny",
    "--disable",
    "--persona",
    "-m",
    "--model",
    "--mcp",
    "-C",
    "--cwd",
];

impl<'a> Iterator for Tokens<'a> {
    type Item = Result<Token<'a>, Error<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        let a: &'a str = self.args.get(self.i).copied()?;
        self.i += 1;
        if self.only_words || !a.starts_with('-') || a == "-" {
            return Some(Ok(Token::Word(a)));
        }
        if a == "--" {
            self.only_words = true;
            return self.next();
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (a, None),
        };
        if !WITH_VALUE.contains(&flag) {
            return Some(Ok(Token::Opt(flag, None)));
        }
        if let Some(v) = inline {
            return Some(Ok(Token::Opt(flag, Some(v))));
        }
        match self.args.get(self.i).copied() {
            Some(v) => {
                self.i += 1;
                Some(Ok(Token::Opt(flag, Some(v))))
            }
            None => Some(Err(Error::NeedsValue(flag))),
        }
    }
}

/// The prompt words (for [`Prompt::Words`]).
pub fn words<'a>(args: &'a [&'a str]) -> impl Iterator<Item = &'a str> {
    Tokens {
        args,
        i: 0,
        only_words: false,
    }
    .filter_map(|t| match t {
        Ok(Token::Word(w)) => Some(w),
        _ => None,
    })
}

pub fn parse<'a>(args: &'a [&'a str], mut on_flag: impl FnMut(Flag<'a>)) -> Result<Options<'a>, Error<'a>> {
    let mut o = Options {
        command: Command::Chat { prompt: None },
        permission: None,
        persona: None,
        model: None,
        json: false,
        cwd: None,
        no_config: false,
    };
    let mut help_or_version: Option<Command<'a>> = None;
    let mut prompt: Option<&'a str> = None;
    let mut first_word: Option<&'a str> = None;
    let mut word_count = 0usize;
    for t in (Tokens {
        args,
        i: 0,
        only_words: false,
    }) {
        match t? {
            Token::Word(w) => {
                if first_word.is_none() {
                    first_word = Some(w);
                }
                word_count += 1;
            }
            Token::Opt(flag, value) => {
                let v = value.unwrap_or("");
                match flag {
                    "-h" | "--help" => help_or_version = Some(Command::Help),
                    "-V" | "--version" => help_or_version = Some(Command::Version),
                    "--json" => o.json = true,
                    "--no-config" => o.no_config = true,
                    "-p" | "--prompt" => prompt = Some(v),
                    "--permission" => o.permission = Some(Mode::parse(v).ok_or(Error::BadPermission(v))?),
                    "-m" | "--model" => o.model = Some(Choice::parse(v).ok_or(Error::BadModel(v))?),
                    "--persona" => o.persona = Some(v),
                    "-C" | "--cwd" => o.cwd = Some(v),
                    "--trust" => on_flag(Flag::Trust(v)),
                    "--allow" => on_flag(Flag::Allow(v)),
                    "--deny" => on_flag(Flag::Deny(v)),
                    "--disable" => {
                        for d in v.split(',') {
                            let d = d.trim();
                            if !d.is_empty() {
                                on_flag(Flag::Disable(d));
                            }
                        }
                    }
                    "--mcp" => {
                        let (name, argv) = v.split_once('=').ok_or(Error::BadMcp(v))?;
                        if !crate::config::valid_server_name(name) || argv.trim().is_empty() {
                            return Err(Error::BadMcp(v));
                        }
                        on_flag(Flag::Mcp {
                            name,
                            argv: argv.trim(),
                        });
                    }
                    other => return Err(Error::UnknownOption(other)),
                }
            }
        }
    }
    if let Some(c) = help_or_version {
        o.command = c;
        return Ok(o);
    }
    let sub = match (first_word, word_count) {
        (Some("acp"), 1) => Some(Command::Acp),
        (Some("mcp"), 1) => Some(Command::Mcp),
        (Some("personas"), 1) => Some(Command::Personas),
        (Some("tools"), 1) => Some(Command::Tools),
        (Some("models" | "quota"), 1) => Some(Command::Models),
        (Some("doctor"), 1) => Some(Command::Doctor),
        (Some("help"), 1) => Some(Command::Help),
        _ => None,
    };
    o.command = match (sub, prompt) {
        (Some(_), Some(_)) => return Err(Error::PromptWithSubcommand),
        (Some(c), None) => c,
        (None, Some(p)) if word_count == 0 => Command::Chat {
            prompt: Some(Prompt::Text(p)),
        },
        (None, Some(_)) => return Err(Error::PromptTwice),
        (None, None) if word_count == 0 => Command::Chat { prompt: None },
        (None, None) => Command::Chat {
            prompt: Some(Prompt::Words),
        },
    };
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    fn p<'a>(a: &'a [&'a str]) -> Result<(Options<'a>, Vec<Flag<'a>>), Error<'a>> {
        let mut flags = Vec::new();
        parse(a, |f| flags.push(f)).map(|o| (o, flags))
    }

    #[test]
    fn basics() {
        assert_eq!(p(&[]).unwrap().0.command, Command::Chat { prompt: None });
        let a = ["hi", "--deny", "rm", "there"];
        assert_eq!(
            p(&a).unwrap().0.command,
            Command::Chat {
                prompt: Some(Prompt::Words)
            }
        );
        assert_eq!(words(&a).collect::<Vec<_>>().join(" "), "hi there");
        assert_eq!(
            p(&["-p", "x"]).unwrap().0.command,
            Command::Chat {
                prompt: Some(Prompt::Text("x"))
            }
        );
        assert_eq!(p(&["acp"]).unwrap().0.command, Command::Acp);
        assert_eq!(p(&["--", "acp"]).unwrap().0.command, Command::Acp);
        assert_eq!(
            p(&["acp", "now"]).unwrap().0.command,
            Command::Chat {
                prompt: Some(Prompt::Words)
            }
        );
        assert_eq!(p(&["quota"]).unwrap().0.command, Command::Models);
        assert_eq!(p(&["--help", "--bogus"]).unwrap_err(), Error::UnknownOption("--bogus"));
        let (o, _) = p(&["models", "--json", "-m", "auto"]).unwrap();
        assert!(o.json && o.model == Some(Choice::Auto));
    }

    #[test]
    fn flags() {
        let (o, f) = p(&[
            "--permission=allowlist",
            "--allow",
            "git",
            "--deny=rm",
            "--disable",
            "shell, subagents",
            "--mcp",
            "fs=npx -y server",
            "-C",
            "/w",
        ])
        .unwrap();
        assert_eq!(o.permission, Some(Mode::Allowlist));
        assert_eq!(
            f,
            [
                Flag::Allow("git"),
                Flag::Deny("rm"),
                Flag::Disable("shell"),
                Flag::Disable("subagents"),
                Flag::Mcp {
                    name: "fs",
                    argv: "npx -y server"
                }
            ]
        );
        assert_eq!(o.cwd, Some("/w"));
        let many: Vec<&str> = core::iter::repeat_n(["--trust", "/x"], 500).flatten().collect();
        assert_eq!(p(&many).unwrap().1.len(), 500);
    }

    #[test]
    fn errors() {
        assert_eq!(p(&["--permission"]).unwrap_err(), Error::NeedsValue("--permission"));
        assert!(p(&["--permission", "root"]).is_err());
        assert!(p(&["--model", "gpt-9"]).is_err());
        assert!(p(&["--mcp", "noequals"]).is_err());
        assert_eq!(p(&["-p", "x", "y"]).unwrap_err(), Error::PromptTwice);
        assert_eq!(p(&["-p", "x", "acp"]).unwrap_err(), Error::PromptWithSubcommand);
    }
}
