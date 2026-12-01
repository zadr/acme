//! Finds the programs a shell command line would run. No allocation.
//!
//! This is a conservative reader of POSIX `sh` syntax, not a full parser.
//! When it sees syntax it cannot follow (command substitution, unclosed
//! quotes, a word longer than [`MAX_WORD`]), it reports `complex`, and the
//! policy treats the command as unknown.
//!
//! Programs are reported one at a time through a callback, so there is no
//! limit on how many a command has.
//!
//! The reader works on bytes. Every character it acts on is ASCII, and in
//! UTF-8 the bytes of other characters are never ASCII, so words come out
//! whole. Like `/bin/sh`, it splits words only at ASCII whitespace.

use crate::sink::Buf;

/// Longest single word, in bytes.
pub const MAX_WORD: usize = crate::path::MAX_PATH;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// True when the command uses syntax we cannot check safely.
    pub complex: bool,
    /// How many programs were reported.
    pub programs: usize,
}

// Word lists as slice patterns: each compiles to a length check and byte
// comparisons (no `memcmp`), which keeps this cheap for the Kani model checker.

/// Programs that run another program given as an argument.
fn is_wrapper(w: &[u8]) -> bool {
    matches!(
        w,
        [b's', b'u', b'd', b'o']
            | [b'd', b'o', b'a', b's']
            | [b'e', b'n', b'v']
            | [b'n', b'o', b'h', b'u', b'p']
            | [b't', b'i', b'm', b'e']
            | [b'c', b'o', b'm', b'm', b'a', b'n', b'd']
            | [b'e', b'x', b'e', b'c']
            | [b'n', b'i', b'c', b'e']
            | [b'x', b'a', b'r', b'g', b's']
            | [b't', b'i', b'm', b'e', b'o', b'u', b't']
            | [b'c', b'a', b'f', b'f', b'e', b'i', b'n', b'a', b't', b'e']
            | [b'b', b'u', b'i', b'l', b't', b'i', b'n']
    )
}

fn is_keyword(w: &[u8]) -> bool {
    matches!(
        w,
        [b'i', b'f']
            | [b't', b'h', b'e', b'n']
            | [b'e', b'l', b's', b'e']
            | [b'e', b'l', b'i', b'f']
            | [b'f', b'i']
            | [b'f', b'o', b'r']
            | [b'w', b'h', b'i', b'l', b'e']
            | [b'u', b'n', b't', b'i', b'l']
            | [b'd', b'o']
            | [b'd', b'o', b'n', b'e']
            | [b'c', b'a', b's', b'e']
            | [b'e', b's', b'a', b'c']
            | [b'!']
            | [b'{']
            | [b'}']
            | [b'i', b'n']
    )
}

/// Facts about the current word, kept up to date as bytes are added, so that
/// finishing a word needs no loops.
#[derive(Clone, Copy)]
struct WordFacts {
    /// Where the name after the last `/` starts.
    name_start: usize,
    /// `NAME=...`: 0 = still reading NAME, 1 = an assignment, 2 = not one.
    assign: u8,
    /// Only digits and dots so far.
    number_like: bool,
    /// Only digits so far.
    all_digits: bool,
}

impl WordFacts {
    const EMPTY: WordFacts = WordFacts {
        name_start: 0,
        assign: 0,
        number_like: true,
        all_digits: true,
    };

    /// Updates the facts for byte `b`, added at position `at`.
    fn add(&mut self, b: u8, at: usize) {
        if b == b'/' {
            self.name_start = at + 1;
        }
        if self.assign == 0 {
            self.assign = if b == b'=' {
                if at > 0 { 1 } else { 2 }
            } else if b.is_ascii_alphanumeric() || b == b'_' {
                0
            } else {
                2
            };
        }
        self.number_like &= b.is_ascii_digit() || b == b'.';
        self.all_digits &= b.is_ascii_digit();
    }
}

/// Per-command state: which word is the program.
struct Cmd {
    want_program: bool,
    after_wrapper: bool,
    after_for: bool,
}

impl Cmd {
    fn new() -> Self {
        Cmd {
            want_program: true,
            after_wrapper: false,
            after_for: false,
        }
    }

    /// Handles one finished word. Returns the program name, if this word is one.
    fn word<'w>(&mut self, w: &'w [u8], facts: WordFacts) -> Option<&'w [u8]> {
        if self.after_for {
            // `for NAME in ...`: NAME is a variable, the rest are data.
            self.after_for = false;
            self.want_program = false;
            return None;
        }
        if !self.want_program {
            if matches!(w, [b'd', b'o'] | [b't', b'h', b'e', b'n'] | [b'e', b'l', b's', b'e']) {
                self.want_program = true;
            }
            return None;
        }
        if is_keyword(w) {
            if matches!(w, [b'f', b'o', b'r'] | [b'c', b'a', b's', b'e']) {
                self.after_for = true;
            }
            return None;
        }
        if facts.assign == 1 {
            return None;
        }
        if self.after_wrapper && (w.first() == Some(&b'-') || facts.number_like) {
            return None;
        }
        let name = w.get(facts.name_start..).unwrap_or(w);
        let wraps = is_wrapper(name);
        self.after_wrapper = wraps;
        self.want_program = wraps;
        Some(name)
    }
}

struct State<'f, const N: usize> {
    word: Buf<N>,
    facts: WordFacts,
    in_word: bool,
    word_too_long: bool,
    skip_next_word: bool,
    cmd: Cmd,
    out: Summary,
    f: &'f mut dyn FnMut(&[u8]),
}

impl<const N: usize> State<'_, N> {
    fn push(&mut self, b: u8) {
        self.in_word = true;
        self.facts.add(b, self.word.len());
        if self.word.push_byte(b).is_err() {
            self.word_too_long = true;
            self.out.complex = true;
        }
    }

    fn end_word(&mut self) {
        if self.in_word {
            if self.skip_next_word {
                self.skip_next_word = false;
            } else if !self.word_too_long
                && let Some(p) = self.cmd.word(self.word.as_bytes(), self.facts)
            {
                self.out.programs += 1;
                (self.f)(p);
            }
        }
        self.clear_word();
        self.in_word = false;
        self.word_too_long = false;
    }

    fn clear_word(&mut self) {
        self.word.clear();
        self.facts = WordFacts::EMPTY;
    }

    fn end_command(&mut self) {
        self.end_word();
        self.skip_next_word = false;
        self.cmd = Cmd::new();
    }
}

/// Reports each program in `line` to `f`, in order (duplicates included).
pub fn analyze(line: &str, mut f: impl FnMut(&str)) -> Summary {
    // Program names are whole words of `line`, so they are valid UTF-8.
    analyze_bytes::<MAX_WORD>(line.as_bytes(), &mut |p| f(core::str::from_utf8(p).unwrap_or("")))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Nothing,
    Word,
    Command,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    /// Inside `'...'`.
    Single,
    /// Inside `"..."`.
    Double,
    /// After `\` inside `"..."`.
    DoubleEscape,
    /// After `\` outside quotes.
    Escape,
    /// After `#`, until the end of the line.
    Comment,
    /// After `<` or `>`: more operator characters, or a file descriptor digit.
    Redirect,
}

/// [`analyze`] on bytes with a word buffer of `N` bytes. Program names are
/// passed as bytes.
///
/// One flat state machine that looks at each byte once (no inner loops), so
/// words end in few places. The behavior is the same as reading with nested
/// loops, and much cheaper for the Kani model checker.
pub fn analyze_bytes<const N: usize>(line: &[u8], f: &mut dyn FnMut(&[u8])) -> Summary {
    let mut st = State::<N> {
        word: Buf::new(),
        facts: WordFacts::EMPTY,
        in_word: false,
        word_too_long: false,
        skip_next_word: false,
        cmd: Cmd::new(),
        out: Summary::default(),
        f,
    };
    let mut mode = Mode::Normal;
    let mut i = 0usize;
    while let Some(c) = line.get(i).copied() {
        let next = line.get(i + 1).copied();
        // Most bytes are used up here; `Redirect` may hand a byte on to `Normal`.
        let mut again = false;
        // Ending a word or command happens in one place below, so the
        // verifier sees one copy of that code per byte.
        let mut end = End::Nothing;
        match mode {
            Mode::Single => {
                if c == b'\'' {
                    mode = Mode::Normal;
                } else {
                    st.push(c);
                }
            }
            Mode::Double => match c {
                b'"' => mode = Mode::Normal,
                b'\\' => mode = Mode::DoubleEscape,
                b'`' => st.out.complex = true,
                b'$' if next == Some(b'(') => st.out.complex = true,
                _ => st.push(c),
            },
            Mode::DoubleEscape => {
                st.push(c);
                mode = Mode::Double;
            }
            Mode::Escape => {
                if c != b'\n' {
                    st.push(c);
                }
                mode = Mode::Normal;
            }
            Mode::Comment => {
                if c == b'\n' {
                    end = End::Command;
                    mode = Mode::Normal;
                }
            }
            Mode::Redirect => match c {
                b'<' | b'>' | b'&' | b'|' => {}
                // `>&2`: a file descriptor, not a path.
                b'0'..=b'9' => mode = Mode::Normal,
                _ => {
                    st.skip_next_word = true;
                    mode = Mode::Normal;
                    again = true;
                }
            },
            Mode::Normal => match c {
                b'\'' => {
                    st.in_word = true;
                    mode = Mode::Single;
                }
                b'"' => {
                    st.in_word = true;
                    mode = Mode::Double;
                }
                b'\\' => {
                    st.in_word = true;
                    mode = Mode::Escape;
                }
                b'`' => st.out.complex = true,
                b'$' if next == Some(b'(') => st.out.complex = true,
                b'<' | b'>' => {
                    if next == Some(b'(') {
                        st.out.complex = true;
                    }
                    // `2>&1` style: digits before the operator are part of it.
                    if st.in_word && st.facts.all_digits {
                        st.clear_word();
                        st.in_word = false;
                    }
                    end = End::Word;
                    mode = Mode::Redirect;
                }
                b';' | b'&' | b'|' | b'\n' | b'(' | b')' => end = End::Command,
                b'#' if !st.in_word => mode = Mode::Comment,
                b' ' | b'\t' | b'\r' | 0x0B | 0x0C => end = End::Word,
                _ => st.push(c),
            },
        }
        match end {
            End::Nothing => {}
            End::Word => st.end_word(),
            End::Command => st.end_command(),
        }
        if !again {
            i += 1;
        }
    }
    match mode {
        Mode::Single | Mode::Double | Mode::DoubleEscape => st.out.complex = true,
        // At the end of input after `<` or `>`, a following word would be a path.
        Mode::Redirect => st.skip_next_word = true,
        Mode::Normal | Mode::Escape | Mode::Comment => {}
    }
    st.end_command();
    st.out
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

    fn progs(s: &str) -> Vec<String> {
        let mut v = Vec::new();
        analyze(s, |p| v.push(p.to_string()));
        v
    }

    fn complex(s: &str) -> bool {
        analyze(s, |_| {}).complex
    }

    #[test]
    fn simple() {
        assert_eq!(progs("ls -la /tmp"), ["ls"]);
        assert_eq!(progs("/bin/rm -rf x"), ["rm"]);
        assert_eq!(progs("FOO=1 BAR=2 make test"), ["make"]);
    }

    #[test]
    fn compound() {
        assert_eq!(
            progs("cd x && cargo build; echo ok | tee log || true &"),
            ["cd", "cargo", "echo", "tee", "true"]
        );
        assert_eq!(progs("(cd a; ls)"), ["cd", "ls"]);
        assert_eq!(progs("if test -f x; then rm x; fi"), ["test", "rm"]);
        assert_eq!(progs("for f in a b; do cat $f; done"), ["cat"]);
    }

    #[test]
    fn wrappers() {
        assert_eq!(progs("sudo rm -rf /"), ["sudo", "rm"]);
        assert_eq!(progs("env A=1 python3 x.py"), ["env", "python3"]);
        assert_eq!(progs("timeout 5 curl x"), ["timeout", "curl"]);
        assert_eq!(progs("find . | xargs -0 rm"), ["find", "xargs", "rm"]);
    }

    #[test]
    fn redirects_and_quotes() {
        assert_eq!(progs("echo hi > out.txt 2>&1"), ["echo"]);
        assert_eq!(progs("cat < in.txt >> rm"), ["cat"]);
        assert_eq!(progs("echo 'a; rm -rf /' \"b && c\""), ["echo"]);
        assert_eq!(progs("echo x # ; rm y"), ["echo"]);
        assert_eq!(progs("r\\m x"), ["rm"]);
    }

    #[test]
    fn complex_syntax() {
        assert!(complex("echo $(rm x)"));
        assert!(complex("echo `rm x`"));
        assert!(complex("echo \"$(rm x)\""));
        assert!(complex("diff <(ls a) <(ls b)"));
        assert!(complex("echo 'unclosed"));
        assert!(!complex("echo $HOME"));
    }

    #[test]
    fn many_programs_and_long_words() {
        let line = "true; ".repeat(1000);
        assert_eq!(analyze(&line, |_| {}).programs, 1000);
        let mut seen = 0;
        let s = analyze_bytes::<4>(b"abcdef; ls", &mut |_| seen += 1);
        assert!(s.complex);
        assert_eq!(seen, 1);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// No panic on any 4 bytes (not only valid UTF-8: the byte reader accepts
    /// any input), and the count matches the callbacks. A word of 4 input
    /// bytes is at most 4 bytes long, so a 4-byte word buffer never fills and
    /// behaves like the full one.
    #[kani::proof]
    #[kani::unwind(10)]
    fn analyze_never_panics() {
        let bytes: [u8; 4] = kani::any();
        let mut n = 0usize;
        let sum = analyze_bytes::<4>(&bytes, &mut |_| n += 1);
        assert!(sum.programs == n && n <= 4);
    }
}
