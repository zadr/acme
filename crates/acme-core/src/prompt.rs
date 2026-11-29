//! Builds the instructions (system prompt) for a model session. No allocation.

use crate::persona::Persona;
use crate::sink::{Full, Sink};
use crate::text;

/// Tool output limit for `acme mcp`, where the caller's context size is unknown.
pub const MCP_TOOL_OUTPUT: usize = 6 * 1024;

/// Share of a model's context window for AGENTS.md, in percent.
pub const AGENTS_MD_SHARE: usize = 10;
/// Share of a model's context window for one tool result, in percent.
pub const TOOL_OUTPUT_SHARE: usize = 15;

/// Bytes for `share` percent of a context of `tokens` tokens. Uses 2.5 bytes
/// per token: measured text (code, Markdown, numbers) is often near that, and
/// a low estimate keeps the context from overflowing.
pub fn bytes_for(tokens: usize, share: usize) -> usize {
    tokens.saturating_mul(5).saturating_mul(share) / 200
}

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
            ". Use a tool only when the user asks about files, code, or this computer. \
If the message is a greeting, a test, small talk, or a question about you, answer it directly and call no tools. \
Never search for the words of the user's message. \
Relative paths start at the current folder. Do not read the same file twice. \
If a tool says the user denied it, do not try again.",
        )?;
    }
    if let Some(p) = i.parent {
        s.put("\nYou are a helper. The `")?;
        s.put(p)?;
        s.put("` agent gave you this task. Answer with the result only.")?;
    }
    if i.agents_md.trim().is_empty() {
        // Having no AGENTS.md is normal. Say so, so the model does not go looking.
        s.put("\nThere are no project instructions (no AGENTS.md) for this folder. Do not look for them.")?;
    } else {
        s.put("\n\n# Project instructions (AGENTS.md)\n")?;
        s.put(i.agents_md.trim())?;
    }
    Ok(())
}

/// Share of a model's context window that the instructions, tool schemas, and
/// all tool results of a session may use together, in percent. The rest is
/// room for the prompts and the model's answers.
pub const FILLED_SHARE: usize = 60;

/// Below this many bytes of room, a tool result is replaced by [`CONTEXT_FULL_NOTE`].
pub const MIN_TOOL_ROOM: usize = 128;

pub const CONTEXT_FULL_NOTE: &str =
    "The context window is nearly full. Do not call more tools. Answer now with what you already have.";

/// Bytes the next tool result may use.
///
/// - `window`: the model's context window, in tokens.
/// - `base_bytes`: size of the instructions and tool schemas.
/// - `used_bytes`: tool results already given to the model in this session.
///
/// The result is at most [`TOOL_OUTPUT_SHARE`] of the window, and together
/// with `base_bytes` and `used_bytes` at most [`FILLED_SHARE`] of it.
pub fn tool_room(window: usize, base_bytes: usize, used_bytes: usize) -> usize {
    let total = bytes_for(window, FILLED_SHARE);
    let left = total.saturating_sub(base_bytes).saturating_sub(used_bytes);
    left.min(bytes_for(window, TOOL_OUTPUT_SHARE))
}

/// Writes tool output, cut to at most `max` bytes so it fits the model's context.
pub fn put_tool_output(out: &str, max: usize, s: &mut dyn Sink) -> Result<(), Full> {
    text::put_truncated(s, out, max).map(|_| ())
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn room_shrinks_to_zero() {
        let w = 4096;
        assert_eq!(tool_room(w, 0, 0), bytes_for(w, TOOL_OUTPUT_SHARE));
        let total = bytes_for(w, FILLED_SHARE);
        assert_eq!(tool_room(w, total - 10, 0), 10);
        assert_eq!(tool_room(w, total, 0), 0);
        assert_eq!(tool_room(w, total, 999), 0);
        assert_eq!(tool_room(w, usize::MAX, usize::MAX), 0);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// Instructions, schemas, earlier results, and the next result never go past
    /// the filled share of the window, and one result never passes its own share.
    #[kani::proof]
    fn tool_room_keeps_context_bounded() {
        let window: usize = kani::any_where(|w: &usize| *w <= 1 << 20);
        let base: usize = kani::any();
        let used: usize = kani::any();
        let room = tool_room(window, base, used);
        assert!(room <= bytes_for(window, TOOL_OUTPUT_SHARE));
        if base
            .checked_add(used)
            .is_some_and(|b| b <= bytes_for(window, FILLED_SHARE))
        {
            assert!(base + used + room <= bytes_for(window, FILLED_SHARE));
        } else {
            assert!(room == 0);
        }
    }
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
        assert!(b.as_str().contains("no tools"));
        assert!(b.as_str().contains("no AGENTS.md") && !b.as_str().contains("# Project instructions"));
        let big = [b'x'; 10_000];
        let max = bytes_for(4096, TOOL_OUTPUT_SHARE);
        assert_eq!(max, 1536);
        let mut b = Buf::<4096>::new();
        put_tool_output(core::str::from_utf8(&big).unwrap(), max, &mut b).unwrap();
        assert!(b.len() <= max);
        assert_eq!(bytes_for(4096, AGENTS_MD_SHARE), 1024);
        assert_eq!(bytes_for(usize::MAX, 15), usize::MAX / 200);
    }
}
