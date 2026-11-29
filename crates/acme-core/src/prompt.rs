//! Builds the instructions (system prompt) for a model session. No allocation.

use crate::persona::Persona;
use crate::sink::{Full, Sink};
use crate::text;

/// Largest tool output sent back to the model, in bytes. This protects the
/// model's context window; the full output still goes to the user's screen.
pub const MAX_TOOL_OUTPUT: usize = 6 * 1024;

pub struct Inputs<'a> {
    pub persona: &'a Persona<'a>,
    pub cwd: &'a str,
    pub agents_md: &'a str,
    pub tool_names: &'a [&'a str],
    /// Set for subagents: who asked.
    pub parent: Option<&'a str>,
}

pub fn put_instructions(i: &Inputs<'_>, s: &mut dyn Sink) -> Result<(), Full> {
    s.put(i.persona.instructions.trim())?;
    s.put("\n\nCurrent folder: ")?;
    s.put(i.cwd)?;
    if i.tool_names.is_empty() {
        s.put("\nYou have no tools. Answer from the conversation only.")?;
    } else {
        s.put("\nTools: ")?;
        for (n, name) in i.tool_names.iter().enumerate() {
            if n > 0 {
                s.put(", ")?;
            }
            s.put(name)?;
        }
        s.put(
            ". Use a tool when you need facts about files or the system. \
Relative paths start at the current folder. If a tool says the user denied it, do not try again.",
        )?;
    }
    if let Some(p) = i.parent {
        s.put("\nYou are a helper. The `")?;
        s.put(p)?;
        s.put("` agent gave you this task. Answer with the result only.")?;
    }
    if !i.agents_md.trim().is_empty() {
        s.put("\n\n# Project instructions (AGENTS.md)\n")?;
        s.put(i.agents_md.trim())?;
    }
    Ok(())
}

/// Writes tool output, cut to a size the model can take.
pub fn put_tool_output(out: &str, s: &mut dyn Sink) -> Result<(), Full> {
    text::put_truncated(s, out, MAX_TOOL_OUTPUT).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persona;
    use crate::sink::Buf;

    #[test]
    fn builds() {
        let p = persona::builtin("default").unwrap();
        let mut b = Buf::<4096>::new();
        put_instructions(
            &Inputs {
                persona: p,
                cwd: "/w",
                agents_md: "## /w/AGENTS.md\nuse tabs",
                tool_names: &["read_file"],
                parent: Some("default"),
            },
            &mut b,
        )
        .unwrap();
        let s = b.as_str();
        assert!(s.contains("/w") && s.contains("read_file") && s.contains("use tabs") && s.contains("helper"));
        let mut b = Buf::<4096>::new();
        put_instructions(
            &Inputs {
                persona: p,
                cwd: "/w",
                agents_md: "",
                tool_names: &[],
                parent: None,
            },
            &mut b,
        )
        .unwrap();
        assert!(b.as_str().contains("no tools") && !b.as_str().contains("AGENTS.md"));
        let big = [b'x'; 10_000];
        let mut b = Buf::<{ MAX_TOOL_OUTPUT }>::new();
        put_tool_output(core::str::from_utf8(&big).unwrap(), &mut b).unwrap();
        assert!(b.len() <= MAX_TOOL_OUTPUT);
    }
}
