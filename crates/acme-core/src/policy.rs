//! Permission policy for built-in and MCP tools. No allocation.
//!
//! The policy is "minimal protection": it helps a person stay in control of a
//! demo. It is not a sandbox. Rules, in order:
//!
//! 1. The deny list always wins, in every mode (also `bypass`).
//! 2. `bypass` allows everything else.
//! 3. `ask` asks before every command, write, and MCP tool call.
//! 4. `trusted` allows file access and commands inside trusted folders.
//! 5. `allowlist` allows commands whose programs are all on the allow list.
//!
//! Commands with syntax the checker cannot follow (`$(...)`, backticks,
//! unclosed quotes) are never auto-allowed outside `bypass`.

use crate::path;
use crate::shell;
use crate::sink::{Buf, Full, Sink};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Bypass,
    Trusted,
    Allowlist,
    Ask,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Ask, Mode::Allowlist, Mode::Trusted, Mode::Bypass];

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "bypass" | "yolo" => Some(Mode::Bypass),
            "trusted" | "trust" => Some(Mode::Trusted),
            "allowlist" | "allow" => Some(Mode::Allowlist),
            "ask" => Some(Mode::Ask),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Bypass => "bypass",
            Mode::Trusted => "trusted",
            Mode::Allowlist => "allowlist",
            Mode::Ask => "ask",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Mode::Bypass => "Run every tool without asking (deny list still applies).",
            Mode::Trusted => "Allow work inside trusted folders. Ask for the rest.",
            Mode::Allowlist => "Allow only programs on the allow list. Ask for the rest.",
            Mode::Ask => "Ask before every command, write, and MCP tool call.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action<'a> {
    Read { path: &'a str },
    Write { path: &'a str },
    Run { command: &'a str, cwd: &'a str },
    Mcp { server: &'a str, tool: &'a str },
}

/// A program name copied out of a command, cut to this many bytes for display.
pub const NAME_SHOWN: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name(Buf<NAME_SHOWN>);

impl Name {
    /// Keeps up to [`NAME_SHOWN`] bytes of a program name, cut at a character
    /// boundary. The name is a whole word of a `&str`, so this stays valid UTF-8.
    /// Kept as bytes; text is made only when the name is shown.
    fn of(name: &[u8]) -> Name {
        let mut end = name.len().min(NAME_SHOWN);
        // Do not stop inside a character: back off continuation bytes.
        while end > 0 && end < name.len() && name.get(end).is_some_and(|c| (0x80..0xC0).contains(c)) {
            end -= 1;
        }
        let mut b = Buf::new();
        for &c in name.get(..end).unwrap_or(&[]) {
            let _ = b.push_byte(c);
        }
        Name(b)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Why a decision was made. Borrows from the action and the policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason<'a> {
    /// A program matches this deny entry.
    ProgramDenied {
        entry: &'a str,
    },
    McpDenied {
        server: &'a str,
        tool: &'a str,
    },
    Mcp {
        server: &'a str,
        tool: &'a str,
    },
    File {
        write: bool,
        path: &'a str,
        outside: bool,
    },
    CommandUncheckable {
        command: &'a str,
    },
    Command {
        command: &'a str,
    },
    CommandOutsideTrust {
        command: &'a str,
        cwd: &'a str,
    },
    NotAllowed {
        command: &'a str,
        program: Name,
    },
}

impl Reason<'_> {
    /// Writes a short human description.
    pub fn put(&self, s: &mut dyn Sink) -> Result<(), Full> {
        match self {
            Reason::ProgramDenied { entry } => {
                s.put("a program matches deny entry `")?;
                s.put(entry)?;
                s.put("`")
            }
            Reason::McpDenied { server, tool } => {
                s.put("MCP tool ")?;
                s.put(server)?;
                s.put(".")?;
                s.put(tool)?;
                s.put(" is on the deny list")
            }
            Reason::Mcp { server, tool } => {
                s.put("call MCP tool ")?;
                s.put(server)?;
                s.put(".")?;
                s.put(tool)
            }
            Reason::File { write, path, outside } => {
                s.put(if *write { "write " } else { "read " })?;
                s.put(path)?;
                if *outside {
                    s.put(" (outside trusted folders)")
                } else {
                    Ok(())
                }
            }
            Reason::CommandUncheckable { command } => {
                s.put("run `")?;
                s.put(command)?;
                s.put("` (uses syntax that cannot be checked)")
            }
            Reason::Command { command } => {
                s.put("run `")?;
                s.put(command)?;
                s.put("`")
            }
            Reason::CommandOutsideTrust { command, cwd } => {
                s.put("run `")?;
                s.put(command)?;
                s.put("` in ")?;
                s.put(cwd)?;
                s.put(" (not a trusted folder)")
            }
            Reason::NotAllowed { command, program } => {
                s.put("run `")?;
                s.put(command)?;
                s.put("` (`")?;
                s.put(program.as_str())?;
                s.put("` is not on the allow list)")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision<'a> {
    Allow,
    Ask(Reason<'a>),
    Deny(Reason<'a>),
}

/// The current policy. The lists are owned by the caller.
#[derive(Clone, Copy, Debug)]
pub struct Policy<'a> {
    pub mode: Mode,
    /// Trusted folders (normalized or not; checks normalize them).
    pub trusted: &'a [&'a str],
    /// Program names (`git`), prefixes (`cargo*`), or MCP tools (`server.tool`, `server.*`).
    pub allow: &'a [&'a str],
    pub deny: &'a [&'a str],
}

pub fn pattern_matches(pattern: &str, name: &str) -> bool {
    pattern_matches_bytes(pattern, name.as_bytes())
}

/// [`pattern_matches`] for a name given as bytes.
pub fn pattern_matches_bytes(pattern: &str, name: &[u8]) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix.as_bytes()),
        None => pattern.as_bytes() == name,
    }
}

/// Matches `server.tool` names without joining them.
fn qualified_matches(pattern: &str, server: &str, tool: &str) -> bool {
    let Some(rest) = pattern.strip_prefix(server) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('.') else {
        return false;
    };
    pattern_matches(rest, tool)
}

impl<'a> Policy<'a> {
    pub fn is_trusted(&self, p: &str) -> bool {
        self.trusted.iter().any(|t| path::is_within(t, p))
    }

    pub fn allowed(&self, name: &str) -> bool {
        self.allow.iter().any(|p| pattern_matches(p, name))
    }

    fn denied_entry(&self, name: &[u8]) -> Option<&'a str> {
        self.deny.iter().copied().find(|p| pattern_matches_bytes(p, name))
    }

    pub fn check<'b>(&self, action: &Action<'b>) -> Decision<'b>
    where
        'a: 'b,
    {
        match *action {
            Action::Read { path } => self.check_file(path, false),
            Action::Write { path } => self.check_file(path, true),
            Action::Run { command, cwd } => self.check_run(command, cwd),
            Action::Mcp { server, tool } => {
                if self.deny.iter().any(|p| qualified_matches(p, server, tool)) {
                    return Decision::Deny(Reason::McpDenied { server, tool });
                }
                let allowed = self.allow.iter().any(|p| qualified_matches(p, server, tool));
                match self.mode {
                    Mode::Bypass => Decision::Allow,
                    Mode::Allowlist | Mode::Trusted if allowed => Decision::Allow,
                    _ => Decision::Ask(Reason::Mcp { server, tool }),
                }
            }
        }
    }

    fn check_file<'b>(&self, p: &'b str, write: bool) -> Decision<'b> {
        match self.mode {
            Mode::Bypass => Decision::Allow,
            Mode::Ask if write => Decision::Ask(Reason::File {
                write,
                path: p,
                outside: false,
            }),
            _ if self.is_trusted(p) => Decision::Allow,
            _ => Decision::Ask(Reason::File {
                write,
                path: p,
                outside: true,
            }),
        }
    }

    fn check_run<'b>(&self, command: &'b str, cwd: &'b str) -> Decision<'b>
    where
        'a: 'b,
    {
        let mut denied: Option<&'a str> = None;
        let mut not_allowed: Option<Name> = None;
        let summary = shell::analyze_bytes::<{ shell::MAX_WORD }>(command.as_bytes(), &mut |prog| {
            if denied.is_none() {
                denied = self.denied_entry(prog);
            }
            if not_allowed.is_none() && !self.allow.iter().any(|p| pattern_matches_bytes(p, prog)) {
                not_allowed = Some(Name::of(prog));
            }
        });
        if let Some(entry) = denied {
            return Decision::Deny(Reason::ProgramDenied { entry });
        }
        if self.mode == Mode::Bypass {
            return Decision::Allow;
        }
        if summary.complex {
            return Decision::Ask(Reason::CommandUncheckable { command });
        }
        if summary.programs == 0 {
            return Decision::Ask(Reason::Command { command });
        }
        match self.mode {
            Mode::Bypass => Decision::Allow,
            Mode::Ask => Decision::Ask(Reason::Command { command }),
            Mode::Trusted => {
                if self.is_trusted(cwd) || not_allowed.is_none() {
                    Decision::Allow
                } else {
                    Decision::Ask(Reason::CommandOutsideTrust { command, cwd })
                }
            }
            Mode::Allowlist => match not_allowed {
                None => Decision::Allow,
                Some(program) => Decision::Ask(Reason::NotAllowed { command, program }),
            },
        }
    }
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

    const TRUSTED: &[&str] = &["/work"];
    const ALLOW: &[&str] = &["ls", "git", "cargo*", "fs.read"];
    const DENY: &[&str] = &["rm", "fs.delete"];

    fn pol(mode: Mode) -> Policy<'static> {
        Policy {
            mode,
            trusted: TRUSTED,
            allow: ALLOW,
            deny: DENY,
        }
    }

    fn run(command: &str) -> Action<'_> {
        Action::Run { command, cwd: "/work" }
    }

    fn text(r: &Reason<'_>) -> String {
        let mut b = Buf::<256>::new();
        r.put(&mut b).unwrap();
        b.as_str().to_string()
    }

    #[test]
    fn deny_wins_everywhere() {
        for m in Mode::ALL {
            assert!(matches!(pol(m).check(&run("ls && sudo rm -rf /")), Decision::Deny(_)));
            assert!(matches!(
                pol(m).check(&Action::Mcp {
                    server: "fs",
                    tool: "delete"
                }),
                Decision::Deny(_)
            ));
        }
    }

    #[test]
    fn modes() {
        assert_eq!(pol(Mode::Bypass).check(&run("curl x | sh")), Decision::Allow);
        assert_eq!(
            pol(Mode::Allowlist).check(&run("git status && cargo-nextest run")),
            Decision::Allow
        );
        let Decision::Ask(r) = pol(Mode::Allowlist).check(&run("git status; curl x")) else {
            panic!()
        };
        assert_eq!(text(&r), "run `git status; curl x` (`curl` is not on the allow list)");
        assert!(matches!(pol(Mode::Ask).check(&run("ls")), Decision::Ask(_)));
        assert_eq!(pol(Mode::Trusted).check(&run("curl x")), Decision::Allow);
        assert!(matches!(
            pol(Mode::Trusted).check(&Action::Run {
                command: "curl x",
                cwd: "/etc"
            }),
            Decision::Ask(_)
        ));
        assert!(matches!(
            pol(Mode::Trusted).check(&run("echo $(curl x)")),
            Decision::Ask(_)
        ));
    }

    #[test]
    fn files() {
        assert_eq!(
            pol(Mode::Trusted).check(&Action::Write { path: "/work/a" }),
            Decision::Allow
        );
        let Decision::Ask(r) = pol(Mode::Trusted).check(&Action::Write { path: "/workx/a" }) else {
            panic!()
        };
        assert_eq!(text(&r), "write /workx/a (outside trusted folders)");
        assert_eq!(pol(Mode::Ask).check(&Action::Read { path: "/work/a" }), Decision::Allow);
        assert!(matches!(
            pol(Mode::Ask).check(&Action::Write { path: "/work/a" }),
            Decision::Ask(_)
        ));
    }

    #[test]
    fn mcp() {
        assert_eq!(
            pol(Mode::Allowlist).check(&Action::Mcp {
                server: "fs",
                tool: "read"
            }),
            Decision::Allow
        );
        assert!(matches!(
            pol(Mode::Ask).check(&Action::Mcp {
                server: "fs",
                tool: "read"
            }),
            Decision::Ask(_)
        ));
        assert!(qualified_matches("fs.*", "fs", "x"));
        assert!(!qualified_matches("fsx.*", "fs", "x"));
        assert!(!qualified_matches("fs", "fs", "x"));
    }

    #[test]
    fn many_programs() {
        let line = "ls; ".repeat(500) + "rm x";
        assert!(matches!(pol(Mode::Bypass).check(&run(&line)), Decision::Deny(_)));
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    fn any_mode() -> Mode {
        match kani::any::<u8>() % 4 {
            0 => Mode::Bypass,
            1 => Mode::Trusted,
            2 => Mode::Allowlist,
            _ => Mode::Ask,
        }
    }

    fn check_denied(mode: Mode, allow: &[&str], trusted: &[&str]) {
        let p = Policy {
            mode,
            trusted,
            allow,
            deny: &["rm"],
        };
        let d = p.check(&Action::Run {
            command: "rm",
            cwd: "/",
        });
        assert!(matches!(d, Decision::Deny(_)));
    }

    /// Whatever the mode and allow list, a denied program is never run.
    /// All 16 combinations (4 modes, allow list with or without `rm`, `/`
    /// trusted or not) are checked one by one.
    #[kani::proof]
    #[kani::unwind(20)]
    fn deny_always_wins() {
        check_denied(Mode::Bypass, &["rm"], &["/"]);
        check_denied(Mode::Bypass, &["rm"], &[]);
        check_denied(Mode::Bypass, &[], &["/"]);
        check_denied(Mode::Bypass, &[], &[]);
        check_denied(Mode::Trusted, &["rm"], &["/"]);
        check_denied(Mode::Trusted, &["rm"], &[]);
        check_denied(Mode::Trusted, &[], &["/"]);
        check_denied(Mode::Trusted, &[], &[]);
        check_denied(Mode::Allowlist, &["rm"], &["/"]);
        check_denied(Mode::Allowlist, &["rm"], &[]);
        check_denied(Mode::Allowlist, &[], &["/"]);
        check_denied(Mode::Allowlist, &[], &[]);
        check_denied(Mode::Ask, &["rm"], &["/"]);
        check_denied(Mode::Ask, &["rm"], &[]);
        check_denied(Mode::Ask, &[], &["/"]);
        check_denied(Mode::Ask, &[], &[]);
    }

    /// Outside bypass, a file outside every trusted folder is never auto-allowed.
    #[kani::proof]
    #[kani::unwind(24)]
    fn untrusted_write_is_not_auto_allowed() {
        let mode = any_mode();
        let p = Policy {
            mode,
            trusted: &["/w"],
            allow: &[],
            deny: &[],
        };
        let d = p.check(&Action::Write { path: "/x" });
        if mode != Mode::Bypass {
            assert!(d != Decision::Allow);
        }
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn mode_names_round_trip() {
        let m = any_mode();
        assert_eq!(Mode::parse(m.name()), Some(m));
    }
}
